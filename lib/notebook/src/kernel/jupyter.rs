//! Remote Jupyter Server kernel client (REST + WebSocket, Messaging Protocol
//! v5.3).

use std::{
	collections::{HashMap, VecDeque},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::Duration,
};

use http::header::{AUTHORIZATION, HeaderValue};
use jiff::Timestamp;
use parking_lot::Mutex;
use rustls::pki_types::ServerName;
use serde_json::{Value, json};
use stencil_thread::{Qos, Wake};
use tokio::{
	io::{AsyncRead, AsyncWrite},
	net::TcpStream,
	time::Instant,
};
use tokio_websockets::{ClientBuilder, Limits, MaybeTlsStream, Message, WebSocketStream};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use url::{Host, Url};

use super::{
	Completions, Done, Driver, Engine, Error, Event, Execute, Info, JupyterTarget, Request,
	RequestId, Status, Variable,
	jupyter_wire::{self, IncomingEnvelope},
	validate_kernel_id_str,
};
use crate::nbformat::{MimeBundle, Output, Stream};

/// Timeout for initial REST setup, WebSocket upgrade, and kernel info
/// handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for a single WebSocket frame write.
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
/// Interval between WebSocket Ping keepalive frames.
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Timeout for best-effort `DELETE` during [`JupyterKernel::shutdown`] or drop.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout for closing a WebSocket connection cleanly.
const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Timeout for optional `complete` and `inspect` requests ignored by a kernel.
const OPTIONAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout for interrupt REST calls.
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum bounded capacity for queued outbound WebSocket frames.
const MAX_OUTBOX_FRAMES: usize = 4096;
/// Backoff delays between bounded WebSocket reconnect attempts.
const RECONNECT_BACKOFFS: [Duration; 3] =
	[Duration::from_millis(200), Duration::from_millis(500), Duration::from_millis(1000)];
/// Maximum incoming WebSocket message payload (64 MiB for large rich
/// outputs/images).
const MAX_WS_PAYLOAD: usize = 64 * 1024 * 1024;
/// Maximum characters of a sanitized JSON error message echoed in
/// [`Error::Remote`].
const MAX_ERROR_MESSAGE: usize = 200;

/// What to connect to on a remote Jupyter Server.
#[derive(Clone, PartialEq, Eq)]
pub struct JupyterSpec {
	/// Sanitized remote server URL and optional kernelspec / existing kernel id.
	pub target: JupyterTarget,
	/// Optional auth token sent in `Authorization: token <token>` headers.
	pub token:  Option<String>,
}

impl std::fmt::Debug for JupyterSpec {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("JupyterSpec")
			.field("target", &self.target)
			.field("token", &self.token.as_ref().map(|_| "<redacted>"))
			.finish()
	}
}

/// Completed shell reply held until matching `IOPub` `status: idle` arrives.
struct ExecuteReply {
	status:         Done,
	count:          Option<u32>,
	set_next:       Vec<(String, bool)>,
	fallback_error: Option<Output>,
}

/// Tracking state for an in-flight Jupyter protocol message.
enum OutgoingKind {
	Execute {
		request:   RequestId,
		reply:     Option<ExecuteReply>,
		idle:      bool,
		saw_error: bool,
	},
	Complete {
		request: RequestId,
		sent_at: std::time::Instant,
	},
	Inspect {
		request: RequestId,
		sent_at: std::time::Instant,
	},
	Variables {
		request:   RequestId,
		variables: Option<Vec<Variable>>,
		idle:      bool,
	},
}

/// Outbound message queued for the WebSocket writer task.
struct OutboundMsg {
	msg_id:   Option<String>,
	conn_gen: Option<u64>,
	payload:  String,
}

/// Per-connection `kernel_info` + `iopub:status(idle)` handshake state.
struct HandshakeState {
	msg_id:        String,
	info:          Option<Info>,
	language_name: Option<String>,
	idle:          bool,
	complete:      bool,
	failed:        Option<String>,
}

impl HandshakeState {
	const fn new(msg_id: String) -> Self {
		Self { msg_id, info: None, language_name: None, idle: false, complete: false, failed: None }
	}
}

/// Timeout configuration for WebSocket connect, writes, and keepalive pings.
#[derive(Clone, Copy)]
struct WsTimeouts {
	connect:          Duration,
	write:            Duration,
	ping_interval:    Duration,
	optional_request: Duration,
}

/// Static parameters needed to probe and re-open the WebSocket to the same
/// kernel.
struct ReconnectTarget {
	base_url:  String,
	kernel_id: String,
	host:      String,
	port:      u16,
	tls:       bool,
	ws_uri:    String,
	token:     Option<String>,
}

/// Cleanup guard ensuring an owned remote kernel is deleted at most once on
/// shutdown, drop, or handshake failure, and never deleted for attached kernels
/// or unreachable servers.
struct OwnedCleanup {
	armed:     AtomicBool,
	base_url:  String,
	kernel_id: String,
	token:     Option<String>,
}

impl OwnedCleanup {
	const fn new(owned: bool, base_url: String, kernel_id: String, token: Option<String>) -> Self {
		Self { armed: AtomicBool::new(owned), base_url, kernel_id, token }
	}

	fn disarm(&self) {
		self.armed.store(false, Ordering::Release);
	}

	fn take(&self) -> bool {
		self.armed.swap(false, Ordering::AcqRel)
	}

	fn delete_sync(&self) {
		if self.take() {
			delete_kernel_best_effort(&self.base_url, &self.kernel_id, self.token.as_deref());
		}
	}

	fn delete_detached(self: &Arc<Self>) {
		if !self.take() {
			return;
		}
		let cleanup = Arc::clone(self);
		if let Err(error) = stencil_thread::Builder::new("notebook-jupyter-cleanup", Qos::Background)
			.spawn(move || {
				delete_kernel_best_effort(
					&cleanup.base_url,
					&cleanup.kernel_id,
					cleanup.token.as_deref(),
				);
			}) {
			tracing::warn!(%error, "failed to spawn Jupyter kernel cleanup thread");
		}
	}

	async fn delete_via_thread(&self) {
		if !self.take() {
			return;
		}
		let base_url = self.base_url.clone();
		let kernel_id = self.kernel_id.clone();
		let token = self.token.clone();
		let (tx, rx) = flume::bounded::<()>(1);
		if stencil_thread::Builder::new("notebook-jupyter-cleanup", Qos::Background)
			.spawn(move || {
				delete_kernel_best_effort(&base_url, &kernel_id, token.as_deref());
				let _ = tx.send(());
			})
			.is_ok()
		{
			let _ = rx.recv_async().await;
		}
	}
}

/// State shared between [`JupyterKernel`] and the async WebSocket task.
struct Shared {
	events:        Mutex<Vec<Event>>,
	pending:       Mutex<HashMap<String, OutgoingKind>>,
	outbox:        Mutex<VecDeque<OutboundMsg>>,
	outbox_notify: flume::Sender<()>,
	pending_input: Mutex<Option<(u64, Value)>>,
	conn_gen:      AtomicU64,
	language_name: Mutex<Option<String>>,
	handshake:     Mutex<HandshakeState>,
	closing:       AtomicBool,
	ever_ready:    AtomicBool,
	next_msg:      AtomicU64,
	session_id:    String,
	target:        JupyterTarget,
	wake:          Wake,
}

impl Shared {
	fn msg_id(&self) -> String {
		let seq = self.next_msg.fetch_add(1, Ordering::Relaxed);
		let nanos = Timestamp::now().as_nanosecond();
		let h1 = stencil_hash::stable_hash(format!("{}:{seq}:{nanos}", self.session_id).as_bytes());
		let h2 = stencil_hash::stable_hash(format!("{nanos}:{seq}:{}", self.target.url()).as_bytes());
		format_uuid(h1, h2)
	}

	fn push(&self, event: Event) {
		self.events.lock().push(event);
		self.wake.wake();
	}

	fn push_many(&self, events: impl IntoIterator<Item = Event>) {
		let mut guard = self.events.lock();
		let before = guard.len();
		guard.extend(events);
		let added = guard.len() > before;
		drop(guard);
		if added {
			self.wake.wake();
		}
	}
}

/// Outcome of handling one incoming Jupyter message.
enum IncomingOutcome {
	Continue,
	Ready,
	Restarting,
	KernelDead,
	HandshakeFailed(String),
}

/// Result of probing `GET /api/kernels/{id}` during reconnect.
enum ProbeResult {
	Alive { busy: bool },
	Gone,
	Unreachable,
}

/// Restarts an existing remote kernel via `POST /api/kernels/{id}/restart`.
///
/// # Errors
/// Returns [`Error::Remote`] (never containing the auth token) if URL or kernel
/// id validation fails, `spec.target.kernel_id()` is missing, or the server
/// rejects the restart request with a non-200/204 status.
pub fn restart_remote(spec: &JupyterSpec) -> Result<(), Error> {
	let (target, url_token) = JupyterTarget::from_base_url(spec.target.url())
		.map_err(|message| Error::Remote { url: "<invalid>".to_owned(), message })?;
	let base_url = target.url().to_owned();
	let token = spec
		.token
		.as_deref()
		.filter(|value| !value.is_empty())
		.or(url_token.as_deref());
	let kernel_id = spec.target.kernel_id().ok_or_else(|| Error::Remote {
		url:     base_url.clone(),
		message: "missing kernel id for remote restart".to_owned(),
	})?;
	validate_kernel_id_str(kernel_id)
		.map_err(|message| Error::Remote { url: base_url.clone(), message })?;

	let restart_url = rest_endpoint(&base_url, &format!("api/kernels/{kernel_id}/restart"));
	let agent = http_agent(CONNECT_TIMEOUT);
	let op = "POST /api/kernels/<id>/restart";
	let (status, body) = send_rest(&agent, "POST", op, &restart_url, Some("{}"), token)
		.map_err(|message| Error::Remote { url: base_url.clone(), message })?;
	check_status(op, status, &body, &base_url, token)
}

/// A remote Jupyter Server kernel driven over REST and WebSocket, paired with
/// its [`Driver`].
pub struct JupyterKernel {
	driver:    Driver,
	shared:    Arc<Shared>,
	close:     flume::Sender<()>,
	base_url:  String,
	kernel_id: String,
	token:     Option<String>,
	cleanup:   Arc<OwnedCleanup>,
}

impl JupyterKernel {
	/// Connects to a remote Jupyter Server, creating a new kernel unless
	/// `spec.target.kernel_id()` is set, opens the channels WebSocket, and
	/// waits for the WebSocket upgrade to succeed before returning.
	///
	/// # Errors
	/// Returns [`Error::Remote`] (never containing the auth token) if URL
	/// validation, REST kernel setup, TCP/TLS dialing, or the WebSocket upgrade
	/// fails.
	pub fn connect(spec: JupyterSpec, wake: Wake) -> Result<Self, Error> {
		Self::connect_with_timeouts(
			spec,
			wake,
			CONNECT_TIMEOUT,
			WRITE_TIMEOUT,
			PING_INTERVAL,
			OPTIONAL_REQUEST_TIMEOUT,
		)
	}

	/// Connects using caller-specified connect, write, keepalive ping, and
	/// optional-request timeouts (used by tests for deterministic timeout
	/// verification).
	#[doc(hidden)]
	pub fn connect_with_timeouts(
		spec: JupyterSpec,
		wake: Wake,
		connect_timeout: Duration,
		write_timeout: Duration,
		ping_interval: Duration,
		optional_request_timeout: Duration,
	) -> Result<Self, Error> {
		let (parsed_target, url_token) = JupyterTarget::from_base_url(spec.target.url())
			.map_err(|message| Error::Remote { url: "<invalid>".to_owned(), message })?;
		let base_url = parsed_target.url().to_owned();
		let target = parsed_target
			.with_kernel(
				spec.target.kernel_name().map(str::to_owned),
				spec.target.kernel_id().map(str::to_owned),
			)
			.map_err(|message| Error::Remote { url: base_url.clone(), message })?;
		let token = spec.token.filter(|value| !value.is_empty()).or(url_token);
		let parsed_base = Url::parse(&base_url).map_err(|_| Error::Remote {
			url:     base_url.clone(),
			message: "invalid Jupyter Server URL".to_owned(),
		})?;
		let agent = http_agent(connect_timeout);

		let (kernel_id, owned) = if let Some(existing) = target.kernel_id() {
			let get_url = rest_endpoint(&base_url, &format!("api/kernels/{existing}"));
			let op = "GET /api/kernels/<id>";
			let (status, body) = send_rest(&agent, "GET", op, &get_url, None, token.as_deref())
				.map_err(|message| Error::Remote { url: base_url.clone(), message })?;
			check_status(op, status, &body, &base_url, token.as_deref())?;
			(existing.to_owned(), false)
		} else {
			let create_url = rest_endpoint(&base_url, "api/kernels");
			let payload = match target.kernel_name() {
				Some(name) => json!({ "name": name }).to_string(),
				None => "{}".to_owned(),
			};
			let op = "POST /api/kernels";
			let (status, body) =
				send_rest(&agent, "POST", op, &create_url, Some(&payload), token.as_deref())
					.map_err(|message| Error::Remote { url: base_url.clone(), message })?;
			check_status(op, status, &body, &base_url, token.as_deref())?;
			let json: Value = serde_json::from_str(&body).map_err(|error| Error::Remote {
				url:     base_url.clone(),
				message: format!("invalid kernel creation response: {error}"),
			})?;
			let id = json
				.get("id")
				.and_then(Value::as_str)
				.ok_or_else(|| Error::Remote {
					url:     base_url.clone(),
					message: "server response missing kernel id".to_owned(),
				})?;
			validate_kernel_id_str(id)
				.map_err(|message| Error::Remote { url: base_url.clone(), message })?;
			(id.to_owned(), true)
		};

		let cleanup =
			Arc::new(OwnedCleanup::new(owned, base_url.clone(), kernel_id.clone(), token.clone()));
		let session_id = new_session_id(&base_url, &kernel_id);
		let ws_uri = build_ws_uri(&parsed_base, &kernel_id, &session_id)?;
		let tls = parsed_base.scheme() == "https";
		let host = dialable(parsed_base.host().ok_or_else(|| Error::Remote {
			url:     base_url.clone(),
			message: "Jupyter Server URL must include a host".to_owned(),
		})?);
		let port = parsed_base
			.port_or_known_default()
			.ok_or_else(|| Error::Remote {
				url:     base_url.clone(),
				message: "Jupyter Server URL has no known port".to_owned(),
			})?;
		let auth_header = auth_header_value(token.as_deref());

		let (outbox_notify, outbox_rx) = flume::bounded::<()>(1);
		let shared = Arc::new(Shared {
			events: Mutex::new(Vec::new()),
			pending: Mutex::new(HashMap::new()),
			outbox: Mutex::new(VecDeque::new()),
			outbox_notify,
			pending_input: Mutex::new(None),
			conn_gen: AtomicU64::new(1),
			language_name: Mutex::new(None),
			handshake: Mutex::new(HandshakeState::new(String::new())),
			closing: AtomicBool::new(false),
			ever_ready: AtomicBool::new(false),
			next_msg: AtomicU64::new(1),
			session_id,
			target,
			wake,
		});

		let (connected_tx, connected_rx) = flume::bounded::<Result<WsStream, String>>(1);
		let runtime = stencil_os::io(Qos::User);
		{
			let host = host.clone();
			let ws_uri = ws_uri.clone();
			let token_for_err = token.clone();
			runtime.spawn(async move {
				let result = tokio::time::timeout(
					connect_timeout,
					open_ws(&host, port, tls, &ws_uri, auth_header.as_deref()),
				)
				.await
				.unwrap_or_else(|_| Err("WebSocket connection timed out".to_owned()))
				.map_err(|message| redact(&message, token_for_err.as_deref()));
				let _ = connected_tx.send(result);
			});
		}

		let ws = match connected_rx.recv_timeout(connect_timeout + Duration::from_secs(2)) {
			Ok(Ok(stream)) => stream,
			Ok(Err(message)) => {
				cleanup.delete_sync();
				return Err(Error::Remote { url: base_url, message });
			},
			Err(_) => {
				cleanup.delete_sync();
				return Err(Error::Remote {
					url:     base_url,
					message: "WebSocket connection timed out".to_owned(),
				});
			},
		};

		let (close, closed) = flume::bounded::<()>(1);
		let timeouts = WsTimeouts {
			connect: connect_timeout,
			write: write_timeout,
			ping_interval,
			optional_request: optional_request_timeout,
		};
		let reconnect = ReconnectTarget {
			base_url: base_url.clone(),
			kernel_id: kernel_id.clone(),
			host,
			port,
			tls,
			ws_uri,
			token: token.clone(),
		};
		let shared_task = Arc::clone(&shared);
		let cleanup_task = Arc::clone(&cleanup);
		runtime.spawn(async move {
			run_ws(ws, outbox_rx, closed, shared_task, cleanup_task, reconnect, timeouts).await;
		});

		Ok(Self { driver: Driver::new(), shared, close, base_url, kernel_id, token, cleanup })
	}

	/// Restarts an existing remote kernel via `POST /api/kernels/{id}/restart`.
	///
	/// # Errors
	/// See [`restart_remote`].
	pub fn restart_remote(spec: &JupyterSpec) -> Result<(), Error> {
		restart_remote(spec)
	}

	/// Runs code; its events carry the returned id.
	pub fn execute(&mut self, code: &str, options: Execute) -> RequestId {
		let (id, request) = self.driver.execute(code, options);
		self.dispatch(request);
		id
	}

	/// Asks for completions at `cursor` (in chars).
	pub fn complete(&mut self, code: &str, cursor: usize) -> RequestId {
		let (id, request) = self.driver.complete(code, cursor);
		self.dispatch(request);
		id
	}

	/// Asks for help on the object at `cursor` (in chars); `detail` 0 is
	/// `obj?`, 1 is `obj??`.
	pub fn inspect(&mut self, code: &str, cursor: usize, detail: u8) -> RequestId {
		let (id, request) = self.driver.inspect(code, cursor, detail);
		self.dispatch(request);
		id
	}

	/// Asks for the user's variables via `user_expressions` (or returns empty
	/// immediately on non-Python kernels).
	pub fn variables(&mut self) -> RequestId {
		let (id, request) = self.driver.variables();
		if let Some(Request::Variables { id: req_id }) = request {
			let is_non_python = self
				.shared
				.language_name
				.lock()
				.as_deref()
				.is_some_and(|lang| !lang.eq_ignore_ascii_case("python"));
			if is_non_python {
				self
					.shared
					.push(Event::Variables { request: req_id, variables: Vec::new() });
				return id;
			}
			self.dispatch(Some(Request::Variables { id: req_id }));
		} else {
			self.shared.wake.wake();
		}
		id
	}

	/// Answers the pending [`Event::Input`] on the `stdin` channel.
	pub fn reply_input(&mut self, value: &str) {
		self.send_input_reply(value);
	}

	/// Sends a best-effort `POST /api/kernels/{id}/interrupt` request off the UI
	/// thread.
	pub fn interrupt(&mut self) {
		if self.driver.status() == Status::Dead {
			return;
		}
		let url = rest_endpoint(&self.base_url, &format!("api/kernels/{}/interrupt", self.kernel_id));
		let token = self.token.clone();
		let _ = stencil_thread::Builder::new("jupyter-interrupt", Qos::User).spawn(move || {
			let agent = http_agent(INTERRUPT_TIMEOUT);
			let op = "POST /api/kernels/<id>/interrupt";
			match send_rest(&agent, "POST", op, &url, Some(""), token.as_deref()) {
				Ok((status, _)) if (200..300).contains(&status) => {},
				Ok((status, _)) => {
					tracing::warn!(status, op, "failed to interrupt Jupyter kernel");
				},
				Err(error) => {
					tracing::warn!(error = %redact(&error, token.as_deref()), op, "failed to interrupt Jupyter kernel");
				},
			}
		});
	}

	/// The events since the last call, in order, with [`Event::Status`]
	/// changes in between.
	pub fn events(&mut self) -> Vec<Event> {
		let raw = std::mem::take(&mut *self.shared.events.lock());
		self.driver.take(raw)
	}

	/// The current status (as of the last [`Self::events`] or request).
	pub const fn status(&self) -> Status {
		self.driver.status()
	}

	/// What the kernel reported when ready.
	pub const fn info(&self) -> Option<&Info> {
		self.driver.info()
	}

	/// Remote kernels have no local process id.
	pub const fn pid(&self) -> Option<u32> {
		let _ = self;
		None
	}

	/// Closes the WebSocket and, when this client created the kernel, sends a
	/// best-effort `DELETE /api/kernels/{id}` request synchronously.
	pub fn shutdown(self) {
		self.shared.closing.store(true, Ordering::Release);
		self.shared.outbox.lock().clear();
		let _ = self.close.try_send(());
		self.cleanup.delete_sync();
	}

	fn send_input_reply(&self, value: &str) {
		let current_gen = self.shared.conn_gen.load(Ordering::Acquire);
		let Some((conn_gen, parent)) = self.shared.pending_input.lock().take() else {
			return;
		};
		if conn_gen != current_gen {
			return;
		}
		let msg_id = self.shared.msg_id();
		let payload = jupyter_wire::input_reply(&msg_id, &self.shared.session_id, parent, value);
		self.send_raw(OutboundMsg { msg_id: None, conn_gen: Some(conn_gen), payload });
	}

	fn dispatch(&self, request: Option<Request>) {
		let Some(request) = request else {
			self.shared.wake.wake();
			return;
		};
		let msg_id = self.shared.msg_id();
		let (tracked_id, payload) = match request {
			Request::Execute { id, code, options } => {
				self
					.shared
					.pending
					.lock()
					.insert(msg_id.clone(), OutgoingKind::Execute {
						request:   id,
						reply:     None,
						idle:      false,
						saw_error: false,
					});
				let payload =
					jupyter_wire::execute_request(&msg_id, &self.shared.session_id, &code, options);
				(Some(msg_id), payload)
			},
			Request::Complete { id, code, cursor } => {
				self
					.shared
					.pending
					.lock()
					.insert(msg_id.clone(), OutgoingKind::Complete {
						request: id,
						sent_at: std::time::Instant::now(),
					});
				let payload =
					jupyter_wire::complete_request(&msg_id, &self.shared.session_id, &code, cursor);
				(Some(msg_id), payload)
			},
			Request::Inspect { id, code, cursor, detail } => {
				self
					.shared
					.pending
					.lock()
					.insert(msg_id.clone(), OutgoingKind::Inspect {
						request: id,
						sent_at: std::time::Instant::now(),
					});
				let payload = jupyter_wire::inspect_request(
					&msg_id,
					&self.shared.session_id,
					&code,
					cursor,
					detail,
				);
				(Some(msg_id), payload)
			},
			Request::Variables { id } => {
				self
					.shared
					.pending
					.lock()
					.insert(msg_id.clone(), OutgoingKind::Variables {
						request:   id,
						variables: None,
						idle:      false,
					});
				let payload = jupyter_wire::variables_request(&msg_id, &self.shared.session_id);
				(Some(msg_id), payload)
			},
			Request::InputReply { value } => {
				self.send_input_reply(&value);
				return;
			},
		};
		self.send_raw(OutboundMsg { msg_id: tracked_id, conn_gen: None, payload });
	}

	fn send_raw(&self, msg: OutboundMsg) {
		if self.shared.closing.load(Ordering::Acquire) {
			if let Some(msg_id) = msg.msg_id.as_deref() {
				abort_pending_by_id(&self.shared, msg_id);
			}
			return;
		}
		let msg_id = msg.msg_id.clone();
		let overflowed = {
			let mut outbox = self.shared.outbox.lock();
			if outbox.len() >= MAX_OUTBOX_FRAMES {
				true
			} else {
				outbox.push_back(msg);
				false
			}
		};
		if overflowed {
			tracing::warn!("Jupyter WebSocket outbox overflowed ({MAX_OUTBOX_FRAMES} frames)");
			self.shared.closing.store(true, Ordering::Release);
			self.shared.pending.lock().clear();
			*self.shared.pending_input.lock() = None;
			self.shared.outbox.lock().clear();
			let _ = self.close.try_send(());
			self.shared.push(Event::Died {
				code:    None,
				message: "Remote kernel send queue overflowed".to_owned(),
			});
			return;
		}
		if matches!(
			self.shared.outbox_notify.try_send(()),
			Err(flume::TrySendError::Disconnected(()))
		) && let Some(id) = msg_id.as_deref()
		{
			abort_pending_by_id(&self.shared, id);
		}
	}
}

impl Drop for JupyterKernel {
	fn drop(&mut self) {
		self.shared.closing.store(true, Ordering::Release);
		self.shared.outbox.lock().clear();
		let _ = self.close.try_send(());
		self.cleanup.delete_detached();
	}
}

impl Engine for JupyterKernel {
	fn execute(&mut self, code: &str, options: Execute) -> RequestId {
		Self::execute(self, code, options)
	}

	fn complete(&mut self, code: &str, cursor: usize) -> RequestId {
		Self::complete(self, code, cursor)
	}

	fn inspect(&mut self, code: &str, cursor: usize, detail: u8) -> RequestId {
		Self::inspect(self, code, cursor, detail)
	}

	fn variables(&mut self) -> RequestId {
		Self::variables(self)
	}

	fn reply_input(&mut self, value: &str) {
		Self::reply_input(self, value);
	}

	fn interrupt(&mut self) {
		Self::interrupt(self);
	}

	fn events(&mut self) -> Vec<Event> {
		Self::events(self)
	}

	fn status(&self) -> Status {
		Self::status(self)
	}

	fn info(&self) -> Option<&Info> {
		Self::info(self)
	}

	fn pid(&self) -> Option<u32> {
		Self::pid(self)
	}

	fn shutdown(self: Box<Self>) {
		Self::shutdown(*self);
	}
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Closes the WebSocket with a bounded 2-second timeout so a half-open socket
/// cannot hang shutdown.
async fn close_ws<S>(ws: &mut WebSocketStream<S>)
where
	S: AsyncRead + AsyncWrite + Unpin,
{
	let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, stencil_net::ws::close(ws)).await;
}

/// Sends one WebSocket frame with write timeout, cancellable by `closed`.
async fn ws_send_cancellable(
	ws: &mut WsStream,
	closed: &flume::Receiver<()>,
	message: Message,
	timeout: Duration,
	token: Option<&str>,
) -> Result<bool, String> {
	tokio::select! {
		_ = closed.recv_async() => {
			close_ws(ws).await;
			Ok(false)
		},
		res = tokio::time::timeout(timeout, stencil_net::ws::send(ws, message)) => {
			match res {
				Ok(Ok(())) => Ok(true),
				Ok(Err(error)) => Err(format!(
					"WebSocket write failed: {}",
					redact(&error.to_string(), token)
				)),
				Err(_) => Err("WebSocket write timed out".to_owned()),
			}
		},
	}
}

async fn run_ws(
	mut ws: WsStream,
	outbox_rx: flume::Receiver<()>,
	closed: flume::Receiver<()>,
	shared: Arc<Shared>,
	cleanup: Arc<OwnedCleanup>,
	reconnect: ReconnectTarget,
	timeouts: WsTimeouts,
) {
	let mut reconnect_state = ReconnectState { attempts: 0, busy: false };
	loop {
		let drop_reason = run_ws_connection(
			&mut ws,
			&outbox_rx,
			&closed,
			&shared,
			&reconnect,
			timeouts,
			&mut reconnect_state,
		)
		.await;

		match drop_reason {
			WsExit::Closed => return,
			WsExit::KernelDead => {
				fail_all_pending(&shared);
				cleanup.disarm();
				shared.push(Event::Died {
					code:    None,
					message: "Remote kernel died on server".to_owned(),
				});
				close_ws(&mut ws).await;
				return;
			},
			WsExit::HandshakeFailed(message) => {
				fail_all_pending(&shared);
				if !shared.ever_ready.load(Ordering::Acquire) {
					cleanup.delete_via_thread().await;
				}
				shared.push(Event::Died { code: None, message });
				close_ws(&mut ws).await;
				return;
			},
			WsExit::Dropped(_reason) => {
				if shared.closing.load(Ordering::Acquire) {
					return;
				}
				shared.push(Event::Status(Status::Starting));
				fail_all_pending(&shared);

				match probe_and_reconnect(
					&closed,
					&shared,
					&reconnect,
					timeouts,
					&mut reconnect_state.attempts,
				)
				.await
				{
					ReconnectOutcome::Connected { ws: new_ws, busy } => {
						ws = *new_ws;
						reconnect_state.busy = busy;
					},
					ReconnectOutcome::Closed => return,
					ReconnectOutcome::KernelExited => {
						cleanup.disarm();
						shared.push(Event::Died {
							code:    None,
							message: "Remote kernel exited on server".to_owned(),
						});
						return;
					},
					ReconnectOutcome::Lost => {
						shared.push(Event::Died {
							code:    None,
							message: "Lost connection to remote Jupyter server".to_owned(),
						});
						return;
					},
				}
			},
		}
	}
}

enum WsExit {
	Closed,
	KernelDead,
	HandshakeFailed(String),
	Dropped(String),
}

enum ReconnectOutcome {
	Connected { ws: Box<WsStream>, busy: bool },
	Closed,
	KernelExited,
	Lost,
}

async fn send_kernel_info_handshake(
	ws: &mut WsStream,
	closed: &flume::Receiver<()>,
	shared: &Shared,
	timeouts: WsTimeouts,
	token: Option<&str>,
) -> Result<(), WsExit> {
	let msg_id = shared.msg_id();
	*shared.handshake.lock() = HandshakeState::new(msg_id.clone());
	let payload = jupyter_wire::kernel_info_request(&msg_id, &shared.session_id);
	match ws_send_cancellable(
		ws,
		closed,
		Message::text(payload),
		timeouts.write.min(timeouts.connect),
		token,
	)
	.await
	{
		Ok(true) => Ok(()),
		Ok(false) => Err(WsExit::Closed),
		Err(reason) => Err(WsExit::Dropped(reason)),
	}
}

struct ReconnectState {
	attempts: usize,
	busy:     bool,
}

async fn run_ws_connection(
	ws: &mut WsStream,
	outbox_rx: &flume::Receiver<()>,
	closed: &flume::Receiver<()>,
	shared: &Shared,
	reconnect: &ReconnectTarget,
	timeouts: WsTimeouts,
	reconnect_state: &mut ReconnectState,
) -> WsExit {
	let reconnected_busy = std::mem::take(&mut reconnect_state.busy);
	if let Err(exit) =
		send_kernel_info_handshake(ws, closed, shared, timeouts, reconnect.token.as_deref()).await
	{
		return exit;
	}
	if reconnected_busy {
		reconnect_state.attempts = 0;
		shared.push(Event::Status(Status::Busy));
	}
	let mut handshake_deadline = (!reconnected_busy).then(|| Instant::now() + timeouts.connect);
	let mut handshake_complete = false;

	let mut ping_tick =
		tokio::time::interval_at(Instant::now() + timeouts.ping_interval, timeouts.ping_interval);
	ping_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
	let mut missed_pongs: u8 = 0;

	loop {
		let optional_deadline = handshake_complete
			.then(|| next_optional_deadline(shared, timeouts.optional_request))
			.flatten();
		let handshake_sleep = async {
			match handshake_deadline {
				Some(deadline) => tokio::time::sleep_until(deadline).await,
				None => std::future::pending::<()>().await,
			}
		};
		let optional_sleep = async {
			match optional_deadline {
				Some(deadline) => tokio::time::sleep_until(deadline).await,
				None => std::future::pending::<()>().await,
			}
		};
		tokio::select! {
			_ = closed.recv_async() => {
				close_ws(ws).await;
				return WsExit::Closed;
			},
			() = handshake_sleep, if handshake_deadline.is_some() => {
				if shared.closing.load(Ordering::Acquire) {
					close_ws(ws).await;
					return WsExit::Closed;
				}
				return WsExit::HandshakeFailed(
					"Timed out waiting for remote kernel handshake".to_owned(),
				);
			},
			() = optional_sleep, if optional_deadline.is_some() => {
				expire_optional_requests(shared, timeouts.optional_request);
			},
			_ = ping_tick.tick() => {
				if missed_pongs >= 2 {
					return WsExit::Dropped("WebSocket keepalive timed out".to_owned());
				}
				missed_pongs += 1;
				match ws_send_cancellable(
					ws,
					closed,
					Message::ping(Vec::new()),
					timeouts.write,
					reconnect.token.as_deref(),
				)
				.await
				{
					Ok(true) => {},
					Ok(false) => return WsExit::Closed,
					Err(reason) => return WsExit::Dropped(reason),
				}
			},
			res = outbox_rx.recv_async(), if handshake_complete => {
				if res.is_err() {
					close_ws(ws).await;
					return WsExit::Closed;
				}
				let (next_msg, has_more) = pop_next_outbox(shared);
				if has_more {
					let _ = shared.outbox_notify.try_send(());
				}
				if let Some(msg) = next_msg {
					match ws_send_cancellable(
						ws,
						closed,
						Message::text(msg.payload),
						timeouts.write,
						reconnect.token.as_deref(),
					)
					.await
					{
						Ok(true) => {},
						Ok(false) => return WsExit::Closed,
						Err(reason) => return WsExit::Dropped(reason),
					}
				}
			},
			incoming = stencil_net::ws::next(ws) => {
				match incoming {
					Some(Ok(message)) => {
						missed_pongs = 0;
						if message.is_close() {
							return WsExit::Dropped("WebSocket closed by server".to_owned());
						}
						if message.is_ping() {
							match ws_send_cancellable(
								ws,
								closed,
								Message::pong(message.into_payload()),
								timeouts.write,
								reconnect.token.as_deref(),
							)
							.await
							{
								Ok(true) => continue,
								Ok(false) => return WsExit::Closed,
								Err(reason) => return WsExit::Dropped(reason),
							}
						}
						if message.is_pong() {
							continue;
						}
						let outcome = if let Some(text) = message.as_text() {
							handle_incoming_text(text, shared)
						} else if message.is_binary() {
							handle_incoming_binary(message.as_payload(), shared)
						} else {
							IncomingOutcome::Continue
						};
						match outcome {
							IncomingOutcome::Continue => {},
							IncomingOutcome::Ready => {
								handshake_deadline = None;
								handshake_complete = true;
								reconnect_state.attempts = 0;
								refresh_optional_sent_at(shared);
								if !shared.outbox.lock().is_empty() {
									let _ = shared.outbox_notify.try_send(());
								}
							},
							IncomingOutcome::Restarting => {
								handshake_complete = false;
								handshake_deadline = Some(Instant::now() + timeouts.connect);
								if let Err(exit) = send_kernel_info_handshake(
									ws,
									closed,
									shared,
									timeouts,
									reconnect.token.as_deref(),
								)
								.await
								{
									return exit;
								}
							},
							IncomingOutcome::KernelDead => {
								return WsExit::KernelDead;
							},
							IncomingOutcome::HandshakeFailed(msg) => {
								return WsExit::HandshakeFailed(msg);
							},
						}
					},
					Some(Err(error)) => {
						return WsExit::Dropped(format!(
							"WebSocket read failed: {}",
							redact(&error.to_string(), reconnect.token.as_deref())
						));
					},
					None => {
						return WsExit::Dropped("WebSocket connection closed".to_owned());
					},
				}
			},
		}
	}
}

fn next_optional_deadline(shared: &Shared, timeout: Duration) -> Option<Instant> {
	shared
		.pending
		.lock()
		.values()
		.filter_map(|kind| match kind {
			OutgoingKind::Complete { sent_at, .. } | OutgoingKind::Inspect { sent_at, .. } => {
				Some(*sent_at)
			},
			OutgoingKind::Execute { .. } | OutgoingKind::Variables { .. } => None,
		})
		.min()
		.and_then(|earliest| earliest.checked_add(timeout))
		.map(Instant::from_std)
}

fn refresh_optional_sent_at(shared: &Shared) {
	let now = std::time::Instant::now();
	for kind in shared.pending.lock().values_mut() {
		if let OutgoingKind::Complete { sent_at, .. } | OutgoingKind::Inspect { sent_at, .. } = kind {
			*sent_at = now;
		}
	}
}

fn expire_optional_requests(shared: &Shared, timeout: Duration) {
	let now = std::time::Instant::now();
	let mut pending = shared.pending.lock();
	let expired_keys: Vec<String> = pending
		.iter()
		.filter_map(|(id, kind)| match kind {
			OutgoingKind::Complete { sent_at, .. } | OutgoingKind::Inspect { sent_at, .. }
				if now.saturating_duration_since(*sent_at) >= timeout =>
			{
				Some(id.clone())
			},
			_ => None,
		})
		.collect();
	if expired_keys.is_empty() {
		return;
	}
	let mut events = Vec::with_capacity(expired_keys.len());
	for key in expired_keys {
		if let Some(kind) = pending.remove(&key) {
			events.push(aborted_event_for(kind));
		}
	}
	drop(pending);
	shared.push_many(events);
}

fn pop_next_outbox(shared: &Shared) -> (Option<OutboundMsg>, bool) {
	let current_gen = shared.conn_gen.load(Ordering::Acquire);
	let mut outbox = shared.outbox.lock();
	while let Some(msg) = outbox.pop_front() {
		if let Some(ref id) = msg.msg_id {
			let mut pending = shared.pending.lock();
			let Some(kind) = pending.get_mut(id) else {
				continue;
			};
			if let OutgoingKind::Complete { sent_at, .. } | OutgoingKind::Inspect { sent_at, .. } =
				kind
			{
				*sent_at = std::time::Instant::now();
			}
		}
		if let Some(conn_gen) = msg.conn_gen
			&& conn_gen != current_gen
		{
			continue;
		}
		let has_more = !outbox.is_empty();
		return (Some(msg), has_more);
	}
	(None, false)
}

async fn probe_and_reconnect(
	closed: &flume::Receiver<()>,
	shared: &Shared,
	reconnect: &ReconnectTarget,
	timeouts: WsTimeouts,
	attempts: &mut usize,
) -> ReconnectOutcome {
	let auth_header = auth_header_value(reconnect.token.as_deref());
	while *attempts < RECONNECT_BACKOFFS.len() {
		let delay = RECONNECT_BACKOFFS[*attempts];
		*attempts += 1;
		tokio::select! {
			_ = closed.recv_async() => return ReconnectOutcome::Closed,
			() = tokio::time::sleep(delay) => {},
		}
		if shared.closing.load(Ordering::Acquire) {
			return ReconnectOutcome::Closed;
		}
		let probe = tokio::select! {
			_ = closed.recv_async() => return ReconnectOutcome::Closed,
			res = probe_kernel_status(reconnect, timeouts.connect) => res,
		};
		let busy = match probe {
			ProbeResult::Gone => return ReconnectOutcome::KernelExited,
			ProbeResult::Unreachable => continue,
			ProbeResult::Alive { busy } => busy,
		};
		let ws_attempt = tokio::select! {
			_ = closed.recv_async() => return ReconnectOutcome::Closed,
			res = tokio::time::timeout(
				timeouts.connect,
				open_ws(
					&reconnect.host,
					reconnect.port,
					reconnect.tls,
					&reconnect.ws_uri,
					auth_header.as_deref(),
				),
			) => res,
		};
		if let Ok(Ok(stream)) = ws_attempt {
			return ReconnectOutcome::Connected { ws: Box::new(stream), busy };
		}
	}
	ReconnectOutcome::Lost
}

async fn probe_kernel_status(reconnect: &ReconnectTarget, timeout: Duration) -> ProbeResult {
	let url = rest_endpoint(&reconnect.base_url, &format!("api/kernels/{}", reconnect.kernel_id));
	let token = reconnect.token.clone();
	let (tx, rx) = flume::bounded(1);
	if stencil_thread::Builder::new("notebook-jupyter-probe", Qos::User)
		.spawn(move || {
			let agent = http_agent(timeout);
			let result =
				match send_rest(&agent, "GET", "GET /api/kernels/<id>", &url, None, token.as_deref()) {
					Ok((status, body)) if (200..300).contains(&status) => {
						let busy = serde_json::from_str::<Value>(&body)
							.ok()
							.and_then(|v| {
								v.get("execution_state")
									.and_then(Value::as_str)
									.map(|s| s == "busy")
							})
							.unwrap_or(false);
						ProbeResult::Alive { busy }
					},
					Ok((404 | 410, _)) => ProbeResult::Gone,
					Ok(_) | Err(_) => ProbeResult::Unreachable,
				};
			let _ = tx.send(result);
		})
		.is_err()
	{
		return ProbeResult::Unreachable;
	}
	rx.recv_async().await.unwrap_or(ProbeResult::Unreachable)
}

fn aborted_event_for(kind: OutgoingKind) -> Event {
	match kind {
		OutgoingKind::Execute { request, .. } => {
			Event::Done { request, status: Done::Aborted, count: None }
		},
		OutgoingKind::Complete { request, .. } => {
			Event::Completions { request, completions: Completions::default() }
		},
		OutgoingKind::Inspect { request, .. } => {
			Event::Inspection { request, found: false, data: MimeBundle::default() }
		},
		OutgoingKind::Variables { request, .. } => {
			Event::Variables { request, variables: Vec::new() }
		},
	}
}

fn abort_pending_by_id(shared: &Shared, msg_id: &str) {
	let removed = shared.pending.lock().remove(msg_id);
	if let Some(kind) = removed {
		shared.push(aborted_event_for(kind));
	}
}

fn fail_all_pending(shared: &Shared) {
	shared.conn_gen.fetch_add(1, Ordering::AcqRel);
	*shared.pending_input.lock() = None;
	let events: Vec<Event> = shared
		.pending
		.lock()
		.drain()
		.map(|(_, kind)| aborted_event_for(kind))
		.collect();
	shared.push_many(events);
}

fn handle_incoming_text(text: &str, shared: &Shared) -> IncomingOutcome {
	let envelope = match jupyter_wire::parse_incoming_text(text) {
		Ok(Some(envelope)) => envelope,
		Ok(None) => return IncomingOutcome::Continue,
		Err(error) => {
			tracing::warn!(%error, "unreadable Jupyter WebSocket message");
			return IncomingOutcome::Continue;
		},
	};
	handle_incoming_envelope(envelope, shared)
}

fn handle_incoming_binary(payload: &[u8], shared: &Shared) -> IncomingOutcome {
	let Some(text) = jupyter_wire::decode_binary_ws_frame(payload) else {
		tracing::warn!("unreadable Jupyter binary WebSocket frame");
		return IncomingOutcome::Continue;
	};
	handle_incoming_text(&text, shared)
}

fn finish_handshake_if_ready(hs: &mut HandshakeState) -> Option<(Info, Option<String>)> {
	if hs.complete || hs.failed.is_some() || !hs.idle {
		return None;
	}
	let info = hs.info.take()?;
	hs.complete = true;
	Some((info, hs.language_name.clone()))
}

fn emit_handshake_ready(shared: &Shared, info: Info, language_name: Option<String>) {
	*shared.language_name.lock() = language_name;
	let was_ever_ready = shared.ever_ready.swap(true, Ordering::AcqRel);
	if was_ever_ready {
		shared.push_many([Event::Ready(info), Event::Status(Status::Idle)]);
	} else {
		shared.push(Event::Ready(info));
	}
}

fn handle_incoming_envelope(mut env: IncomingEnvelope, shared: &Shared) -> IncomingOutcome {
	let channel = env.channel.as_deref();
	let parent_msg_id = env.parent_msg_id.as_deref();

	match env.msg_type.as_str() {
		"kernel_info_reply" => {
			if !jupyter_wire::channel_matches(channel, "shell") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let status_ok = env.content.get("status").and_then(Value::as_str) == Some("ok");
			let language_name = env
				.content
				.get("language_info")
				.and_then(|v| v.get("name"))
				.and_then(Value::as_str)
				.map(str::to_owned);
			let maybe_info =
				status_ok.then(|| jupyter_wire::build_info(&mut env.content, &shared.target));

			let ready = {
				let mut hs = shared.handshake.lock();
				if hs.complete || hs.failed.is_some() || hs.msg_id != id {
					return IncomingOutcome::Continue;
				}
				let Some(info) = maybe_info else {
					let message = "Remote kernel rejected kernel_info request".to_owned();
					hs.failed = Some(message.clone());
					return IncomingOutcome::HandshakeFailed(message);
				};
				if hs.info.is_some() {
					return IncomingOutcome::Continue;
				}
				hs.language_name.clone_from(&language_name);
				hs.info = Some(info);
				finish_handshake_if_ready(&mut hs)
			};

			if let Some((info, lang)) = ready {
				emit_handshake_ready(shared, info, lang);
				return IncomingOutcome::Ready;
			}
			*shared.language_name.lock() = language_name;
		},
		"status" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(state) = env.content.get("execution_state").and_then(Value::as_str) else {
				return IncomingOutcome::Continue;
			};
			if state == "dead" {
				return IncomingOutcome::KernelDead;
			}
			if state == "restarting" {
				shared.push(Event::Status(Status::Starting));
				fail_all_pending(shared);
				return IncomingOutcome::Restarting;
			}
			let status = match state {
				"starting" => Status::Starting,
				"busy" => Status::Busy,
				"idle" => Status::Idle,
				_ => return IncomingOutcome::Continue,
			};
			let ready = {
				let mut hs = shared.handshake.lock();
				if hs.complete {
					drop(hs);
					if status == Status::Idle {
						let mut events = Vec::new();
						if let Some(id) = parent_msg_id {
							let mut pending = shared.pending.lock();
							let ready_to_finish = match pending.get_mut(id) {
								Some(OutgoingKind::Execute { reply, idle, .. }) => {
									*idle = true;
									reply.is_some()
								},
								Some(OutgoingKind::Variables { variables, idle, .. }) => {
									*idle = true;
									variables.is_some()
								},
								_ => false,
							};
							if ready_to_finish && let Some(kind) = pending.remove(id) {
								drop(pending);
								finish_entry(kind, &mut events);
							}
						}
						events.push(Event::Status(Status::Idle));
						shared.push_many(events);
					} else {
						shared.push(Event::Status(status));
					}
					return IncomingOutcome::Continue;
				}
				if status == Status::Idle && parent_msg_id == Some(hs.msg_id.as_str()) {
					hs.idle = true;
					finish_handshake_if_ready(&mut hs)
				} else {
					None
				}
			};
			if let Some((info, lang)) = ready {
				emit_handshake_ready(shared, info, lang);
				return IncomingOutcome::Ready;
			}
		},
		"execute_input" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get(id) {
				Some(OutgoingKind::Execute { request, .. }) => *request,
				_ => return IncomingOutcome::Continue,
			};
			let count = env
				.content
				.get("execution_count")
				.and_then(Value::as_u64)
				.and_then(|n| u32::try_from(n).ok())
				.unwrap_or(0);
			shared.push(Event::Started { request: req_id, count });
		},
		"stream" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get(id) {
				Some(OutgoingKind::Execute { request, .. }) => *request,
				_ => return IncomingOutcome::Continue,
			};
			let stream = if env.content.get("name").and_then(Value::as_str) == Some("stderr") {
				Stream::Stderr
			} else {
				Stream::Stdout
			};
			let text = jupyter_wire::json_string(&mut env.content, "text").unwrap_or_default();
			shared.push(Event::Output {
				request: req_id,
				output:  Output::Stream { name: stream, text },
			});
		},
		"display_data" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get(id) {
				Some(OutgoingKind::Execute { request, .. }) => *request,
				_ => return IncomingOutcome::Continue,
			};
			let display_id = env
				.content
				.get("transient")
				.and_then(|v| v.get("display_id"))
				.and_then(Value::as_str)
				.filter(|s| !s.is_empty())
				.map(str::to_owned);
			let data = jupyter_wire::json_bundle(&mut env.content, "data");
			let metadata = jupyter_wire::json_map(&mut env.content, "metadata");
			shared.push(Event::Output {
				request: req_id,
				output:  Output::DisplayData { data, metadata, display_id },
			});
		},
		"update_display_data" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(display_id) = env
				.content
				.get("transient")
				.and_then(|v| v.get("display_id"))
				.and_then(Value::as_str)
				.filter(|s| !s.is_empty())
				.map(str::to_owned)
			else {
				return IncomingOutcome::Continue;
			};
			let data = jupyter_wire::json_bundle(&mut env.content, "data");
			let metadata = jupyter_wire::json_map(&mut env.content, "metadata");
			shared.push(Event::Update { display_id, data, metadata });
		},
		"execute_result" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get(id) {
				Some(OutgoingKind::Execute { request, .. }) => *request,
				_ => return IncomingOutcome::Continue,
			};
			let count = env
				.content
				.get("execution_count")
				.and_then(Value::as_u64)
				.and_then(|n| u32::try_from(n).ok());
			let data = jupyter_wire::json_bundle(&mut env.content, "data");
			let metadata = jupyter_wire::json_map(&mut env.content, "metadata");
			shared.push(Event::Output {
				request: req_id,
				output:  Output::ExecuteResult { count, data, metadata },
			});
		},
		"error" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get_mut(id) {
				Some(OutgoingKind::Execute { request, saw_error, .. }) => {
					*saw_error = true;
					*request
				},
				_ => return IncomingOutcome::Continue,
			};
			let output = jupyter_wire::parse_error_output(&mut env.content);
			shared.push(Event::Output { request: req_id, output });
		},
		"clear_output" => {
			if !jupyter_wire::channel_matches(channel, "iopub") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get(id) {
				Some(OutgoingKind::Execute { request, .. }) => *request,
				_ => return IncomingOutcome::Continue,
			};
			let wait = env
				.content
				.get("wait")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			shared.push(Event::Clear { request: req_id, wait });
		},
		"input_request" => {
			if !jupyter_wire::channel_matches(channel, "stdin") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = match shared.pending.lock().get(id) {
				Some(OutgoingKind::Execute { request, .. }) => *request,
				_ => return IncomingOutcome::Continue,
			};
			if let Some(header) = env.header {
				let conn_gen = shared.conn_gen.load(Ordering::Acquire);
				*shared.pending_input.lock() = Some((conn_gen, header));
			}
			let prompt = jupyter_wire::json_string(&mut env.content, "prompt").unwrap_or_default();
			let password = env
				.content
				.get("password")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			shared.push(Event::Input { request: req_id, prompt, password });
		},
		"execute_reply" => {
			if !jupyter_wire::channel_matches(channel, "shell") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let status = match env.content.get("status").and_then(Value::as_str) {
				Some("ok") => Done::Ok,
				Some("aborted" | "abort") => Done::Aborted,
				_ => Done::Error,
			};
			let count = env
				.content
				.get("execution_count")
				.and_then(Value::as_u64)
				.and_then(|n| u32::try_from(n).ok());

			let is_vars =
				matches!(shared.pending.lock().get(id), Some(OutgoingKind::Variables { .. }));
			if is_vars {
				let parsed_vars = jupyter_wire::parse_user_expr_vars(&env.content);
				let mut pending = shared.pending.lock();
				let Some(OutgoingKind::Variables { idle, variables, .. }) = pending.get_mut(id) else {
					return IncomingOutcome::Continue;
				};
				*variables = Some(parsed_vars);
				if *idle || status == Done::Aborted {
					let entry = pending.remove(id);
					drop(pending);
					if let Some(kind) = entry {
						let mut events = Vec::new();
						finish_entry(kind, &mut events);
						shared.push_many(events);
					}
				}
				return IncomingOutcome::Continue;
			}

			let is_exec = matches!(shared.pending.lock().get(id), Some(OutgoingKind::Execute { .. }));
			if !is_exec {
				return IncomingOutcome::Continue;
			}

			let set_next = jupyter_wire::parse_execute_payloads(&env.content);
			let fallback_error =
				(status == Done::Error).then(|| jupyter_wire::parse_error_output(&mut env.content));
			let exec_reply = ExecuteReply { status, count, set_next, fallback_error };

			let mut pending = shared.pending.lock();
			let Some(OutgoingKind::Execute { reply, idle, .. }) = pending.get_mut(id) else {
				return IncomingOutcome::Continue;
			};
			let should_finish = *idle || exec_reply.status == Done::Aborted;
			*reply = Some(exec_reply);
			if should_finish && let Some(kind) = pending.remove(id) {
				drop(pending);
				let mut events = Vec::new();
				finish_entry(kind, &mut events);
				shared.push_many(events);
			}
		},
		"complete_reply" => {
			if !jupyter_wire::channel_matches(channel, "shell") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = {
				let mut pending = shared.pending.lock();
				if !matches!(pending.get(id), Some(OutgoingKind::Complete { .. })) {
					return IncomingOutcome::Continue;
				}
				let Some(OutgoingKind::Complete { request, .. }) = pending.remove(id) else {
					return IncomingOutcome::Continue;
				};
				request
			};
			let completions = jupyter_wire::parse_completions(&env.content);
			shared.push(Event::Completions { request: req_id, completions });
		},
		"inspect_reply" => {
			if !jupyter_wire::channel_matches(channel, "shell") {
				return IncomingOutcome::Continue;
			}
			let Some(id) = parent_msg_id else {
				return IncomingOutcome::Continue;
			};
			let req_id = {
				let mut pending = shared.pending.lock();
				if !matches!(pending.get(id), Some(OutgoingKind::Inspect { .. })) {
					return IncomingOutcome::Continue;
				}
				let Some(OutgoingKind::Inspect { request, .. }) = pending.remove(id) else {
					return IncomingOutcome::Continue;
				};
				request
			};
			let found = env
				.content
				.get("found")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			let data = jupyter_wire::json_bundle(&mut env.content, "data");
			shared.push(Event::Inspection { request: req_id, found, data });
		},
		_ => {},
	}
	IncomingOutcome::Continue
}

fn finish_entry(kind: OutgoingKind, events: &mut Vec<Event>) {
	match kind {
		OutgoingKind::Execute { request, reply: Some(reply), saw_error, .. } => {
			if !saw_error && let Some(output) = reply.fallback_error {
				events.push(Event::Output { request, output });
			}
			for (text, replace) in reply.set_next {
				events.push(Event::SetInput { request, text, replace });
			}
			events.push(Event::Done { request, status: reply.status, count: reply.count });
		},
		OutgoingKind::Variables { request, variables, .. } => {
			events.push(Event::Variables { request, variables: variables.unwrap_or_default() });
		},
		_ => {},
	}
}

fn new_session_id(base_url: &str, kernel_id: &str) -> String {
	let nanos = Timestamp::now().as_nanosecond();
	let pid = std::process::id();
	let h1 = stencil_hash::stable_hash(format!("{base_url}:{kernel_id}:{pid}:{nanos}").as_bytes());
	let h2 = stencil_hash::stable_hash(format!("{nanos}:{pid}:{kernel_id}:{base_url}").as_bytes());
	format_uuid(h1, h2)
}

fn format_uuid(high: u64, low: u64) -> String {
	let mut bytes = [0u8; 16];
	bytes[..8].copy_from_slice(&high.to_be_bytes());
	bytes[8..].copy_from_slice(&low.to_be_bytes());
	bytes[6] = (bytes[6] & 0x0f) | 0x40;
	bytes[8] = (bytes[8] & 0x3f) | 0x80;
	format!(
		"{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:\
		 02x}{:02x}",
		bytes[0],
		bytes[1],
		bytes[2],
		bytes[3],
		bytes[4],
		bytes[5],
		bytes[6],
		bytes[7],
		bytes[8],
		bytes[9],
		bytes[10],
		bytes[11],
		bytes[12],
		bytes[13],
		bytes[14],
		bytes[15]
	)
}

fn http_agent(timeout: Duration) -> ureq::Agent {
	let tls = TlsConfig::builder()
		.provider(TlsProvider::Rustls)
		.root_certs(RootCerts::PlatformVerifier)
		.build();
	let config = ureq::Agent::config_builder()
		.tls_config(tls)
		.timeout_global(Some(timeout))
		.timeout_connect(Some(timeout.min(Duration::from_secs(10))))
		.http_status_as_error(false)
		.build();
	stencil_thread::ureq::agent(config)
}

fn auth_header_value(token: Option<&str>) -> Option<String> {
	token
		.filter(|value| !value.is_empty())
		.map(|value| format!("token {value}"))
}

fn send_rest(
	agent: &ureq::Agent,
	method: &str,
	op: &str,
	url: &str,
	body: Option<&str>,
	token: Option<&str>,
) -> Result<(u16, String), String> {
	let mut builder = ureq::http::Request::builder()
		.method(method)
		.uri(url)
		.header("Accept", stencil_filetype::mime::APPLICATION_JSON);
	if let Some(auth) = auth_header_value(token) {
		let mut value = ureq::http::HeaderValue::from_str(&auth)
			.map_err(|_| format!("{op} failed: invalid Authorization header"))?;
		value.set_sensitive(true);
		builder = builder.header("Authorization", value);
	}
	if body.is_some() {
		builder = builder.header("Content-Type", stencil_filetype::mime::APPLICATION_JSON);
	}
	let request = builder
		.body(body.unwrap_or(""))
		.map_err(|error| format!("{op} failed: {}", redact(&error.to_string(), token)))?;
	let mut response = agent
		.run(request)
		.map_err(|error| format!("{op} failed: {}", redact(&error.to_string(), token)))?;
	let status = response.status().as_u16();
	if status == 204 {
		return Ok((status, String::new()));
	}
	let text = match response.body_mut().read_to_string() {
		Ok(text) => text,
		Err(error) => {
			if (200..300).contains(&status) {
				return Err(format!(
					"{op} failed reading response body: {}",
					redact(&error.to_string(), token)
				));
			}
			String::new()
		},
	};
	Ok((status, text))
}

fn check_status(
	op: &str,
	status: u16,
	body: &str,
	base_url: &str,
	token: Option<&str>,
) -> Result<(), Error> {
	if (200..300).contains(&status) {
		return Ok(());
	}
	Err(Error::Remote {
		url:     base_url.to_owned(),
		message: http_error_message(op, status, body, token),
	})
}

fn http_error_message(op: &str, status: u16, body: &str, token: Option<&str>) -> String {
	if matches!(status, 401 | 403) {
		return format!("{op} failed: authentication failed (HTTP {status}); check the server token");
	}
	if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(body) {
		let detail = map
			.get("message")
			.and_then(Value::as_str)
			.or_else(|| map.get("reason").and_then(Value::as_str))
			.map(str::trim)
			.filter(|s| !s.is_empty());
		if let Some(raw_detail) = detail {
			let cleaned: String = raw_detail
				.chars()
				.map(|ch| if ch.is_control() { ' ' } else { ch })
				.collect();
			let redacted = redact(cleaned.trim(), token);
			let snippet = truncate_chars(&redacted, MAX_ERROR_MESSAGE);
			if !snippet.is_empty() {
				return format!("{op} failed (HTTP {status}): {snippet}");
			}
		}
	}
	format!("{op} failed (HTTP {status})")
}

fn rest_endpoint(base_url: &str, path: &str) -> String {
	let base = base_url.trim_end_matches('/');
	let suffix = path.trim_start_matches('/');
	format!("{base}/{suffix}")
}

fn build_ws_uri(base: &Url, kernel_id: &str, session_id: &str) -> Result<String, Error> {
	let scheme = if base.scheme() == "https" {
		"wss"
	} else {
		"ws"
	};
	let host = base.host_str().ok_or_else(|| Error::Remote {
		url:     base.as_str().trim_end_matches('/').to_owned(),
		message: "Jupyter Server URL must include a host".to_owned(),
	})?;
	let authority = match base.port() {
		Some(port) => format!("{host}:{port}"),
		None => host.to_owned(),
	};
	let prefix = base.path().trim_end_matches('/');
	Ok(format!(
		"{scheme}://{authority}{prefix}/api/kernels/{kernel_id}/channels?session_id={session_id}"
	))
}

fn dialable(host: Host<&str>) -> String {
	match host {
		Host::Domain(name) => name.to_owned(),
		Host::Ipv4(ip) => ip.to_string(),
		Host::Ipv6(ip) => ip.to_string(),
	}
}

fn client_tls() -> Result<Arc<rustls::ClientConfig>, String> {
	let provider = Arc::new(rustls::crypto::ring::default_provider());
	let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
		.with_safe_default_protocol_versions()
		.map_err(|error| format!("TLS configuration failed: {error}"))?;
	let verifier = rustls_platform_verifier::Verifier::new(provider)
		.map_err(|error| format!("TLS verifier setup failed: {error}"))?;
	let mut config = builder
		.dangerous()
		.with_custom_certificate_verifier(Arc::new(verifier))
		.with_no_client_auth();
	config.alpn_protocols = vec![b"http/1.1".to_vec()];
	Ok(Arc::new(config))
}

async fn open_ws(
	host: &str,
	port: u16,
	tls: bool,
	ws_uri: &str,
	auth_header: Option<&str>,
) -> Result<WsStream, String> {
	let addresses = stencil_os::lookup(host, port)
		.await
		.map_err(|error| format!("DNS lookup failed: {error}"))?;
	let tcp = TcpStream::connect(addresses.as_slice())
		.await
		.map_err(|error| format!("TCP connect failed: {error}"))?;
	let _ = tcp.set_nodelay(true);
	let stream = if tls {
		let tls_config = client_tls()?;
		let server_name =
			ServerName::try_from(host.to_owned()).map_err(|_| "invalid TLS server name".to_owned())?;
		let tls_stream = tokio_rustls::TlsConnector::from(tls_config)
			.connect(server_name, tcp)
			.await
			.map_err(|error| format!("TLS handshake failed: {error}"))?;
		MaybeTlsStream::Rustls(tls_stream)
	} else {
		MaybeTlsStream::Plain(tcp)
	};
	let mut builder = ClientBuilder::new()
		.uri(ws_uri)
		.map_err(|error| format!("invalid WebSocket URI: {error}"))?
		.limits(Limits::default().max_payload_len(Some(MAX_WS_PAYLOAD)));
	if let Some(auth) = auth_header {
		let mut value = HeaderValue::from_str(auth)
			.map_err(|_| "invalid Authorization header value".to_owned())?;
		value.set_sensitive(true);
		builder = builder
			.add_header(AUTHORIZATION, value)
			.map_err(|error| format!("failed to add Authorization header: {error}"))?;
	}
	let (ws, _) = builder
		.connect_on(stream)
		.await
		.map_err(|error| match error {
			tokio_websockets::Error::Upgrade(
				tokio_websockets::upgrade::Error::DidNotSwitchProtocols(code @ (401 | 403)),
			) => format!("WebSocket authentication failed (HTTP {code}); check the server token"),
			other => format!("WebSocket upgrade failed: {other}"),
		})?;
	Ok(ws)
}

fn delete_kernel_best_effort(base_url: &str, kernel_id: &str, token: Option<&str>) {
	let url = rest_endpoint(base_url, &format!("api/kernels/{kernel_id}"));
	let agent = http_agent(SHUTDOWN_TIMEOUT);
	let op = "DELETE /api/kernels/<id>";
	match send_rest(&agent, "DELETE", op, &url, None, token) {
		Ok((200 | 204 | 404, _)) => {},
		Ok((status, _)) => {
			tracing::warn!(status, op, "failed to delete Jupyter kernel");
		},
		Err(error) => {
			tracing::warn!(error = %redact(&error, token), op, "failed to delete Jupyter kernel");
		},
	}
}

fn redact(text: &str, token: Option<&str>) -> String {
	let Some(secret) = token.filter(|value| !value.is_empty()) else {
		return text.to_owned();
	};
	let mut out = text.replace(secret, "[redacted]");
	let form_encoded: String = url::form_urlencoded::byte_serialize(secret.as_bytes()).collect();
	if !form_encoded.is_empty() && form_encoded != secret {
		out = replace_ascii_case_insensitive(&out, &form_encoded, "[redacted]");
	}
	let pct_encoded = percent_encode_token(secret);
	if !pct_encoded.is_empty() && pct_encoded != secret && pct_encoded != form_encoded {
		out = replace_ascii_case_insensitive(&out, &pct_encoded, "[redacted]");
	}
	out
}

fn percent_encode_token(secret: &str) -> String {
	use std::fmt::Write as _;
	let mut out = String::with_capacity(secret.len());
	for &byte in secret.as_bytes() {
		if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
			out.push(byte as char);
		} else {
			let _ = write!(out, "%{byte:02X}");
		}
	}
	out
}

fn replace_ascii_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
	if needle.is_empty() || haystack.len() < needle.len() {
		return haystack.to_owned();
	}
	let h_lower = haystack.to_ascii_lowercase();
	let n_lower = needle.to_ascii_lowercase();
	let mut out = String::with_capacity(haystack.len());
	let mut last = 0;
	let mut pos = 0;
	while let Some(found) = h_lower[pos..].find(&n_lower) {
		let idx = pos + found;
		out.push_str(&haystack[last..idx]);
		out.push_str(replacement);
		pos = idx + n_lower.len();
		last = pos;
	}
	out.push_str(&haystack[last..]);
	out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
	if text.chars().count() <= max_chars {
		return text.to_owned();
	}
	let mut out: String = text.chars().take(max_chars).collect();
	out.push('…');
	out
}
