//! Notebook kernels on the daemon's machine ([`Client::notebook_session`],
//! [`HostKernel`]).

use stencil_notebook::kernel;

use super::*;
use crate::daemon::notebook::{NotebookReply, NotebookRequest};

/// What a [`NotebookSession`] shares with the reader.
#[derive(Debug)]
pub(super) struct NotebookTrack {
	/// The block whose kernel the session runs.
	pub(super) block: u64,
	/// Everything else, behind one lock so replies apply atomically.
	pub(super) state: Mutex<NotebookState>,
}

/// A [`NotebookTrack`]'s mutable state.
#[derive(Debug, Default)]
pub(super) struct NotebookState {
	/// The newest kernel event number applied (`None`: none of this
	/// kernel's yet).
	pub(super) seq:       Option<u64>,
	/// Kernel requests the daemon may not have forwarded yet (sent on a
	/// link that dropped, or while it was down), in order.
	pub(super) pending:   Vec<kernel::Request>,
	/// A kernel runs (or starts) for the session.
	pub(super) live:      bool,
	/// A kernel that ran was lost: its host's Tern restarted.
	pub(super) lost:      bool,
	/// `Attach` requests sent and not answered yet (`Attached`, or a
	/// `Failed` refusing one).
	pub(super) attaching: usize,
	/// Raw kernel events not taken yet.
	pub(super) events:    VecDeque<kernel::Event>,
	/// The other replies not taken yet.
	pub(super) replies:   VecDeque<NotebookReply>,
}

impl NotebookState {
	/// Counts an `Attach` answered.
	const fn answered_attach(&mut self) {
		self.attaching = self.attaching.saturating_sub(1);
	}
}

impl NotebookTrack {
	/// A track for block `block`.
	pub(super) fn new(block: u64) -> Self {
		Self { block, state: Mutex::new(NotebookState::default()) }
	}

	/// Files reply `json` ([`NotebookReply`]) for session `id` on `shared`,
	/// re-sending the requests an adopted kernel never got.
	pub(super) fn file(&self, shared: &Shared, id: u64, json: &str) {
		let reply = match serde_json::from_str::<NotebookReply>(json) {
			Ok(reply) => reply,
			Err(error) => {
				tracing::warn!(id, %error, "malformed notebook reply");
				return;
			},
		};
		let mut state = self.state.lock();
		match reply {
			NotebookReply::Event { seq, event } => {
				// A replay of what arrived already.
				if state.seq.is_some_and(|last| seq <= last) {
					return;
				}
				state.seq = Some(seq);
				if let Some(request) = request_of(&event) {
					// Requests go out in order: one answered means every
					// earlier one reached the kernel.
					state
						.pending
						.retain(|r| id_of(r).is_none_or(|id| id > request));
				}
				if matches!(event, kernel::Event::Died { .. }) {
					state.live = false;
				}
				state.events.push_back(event);
			},
			NotebookReply::Attached { running: Some(running) } => {
				state.answered_attach();
				state.live = true;
				state
					.pending
					.retain(|r| id_of(r).is_none_or(|id| id > running.seen));
				for request in &state.pending {
					send_notebook(shared, id, &NotebookRequest::Kernel(request.clone()));
				}
				state
					.replies
					.push_back(NotebookReply::Attached { running: Some(running) });
			},
			NotebookReply::Attached { running: None } => {
				state.answered_attach();
				state.pending.clear();
				state.seq = None;
				if std::mem::take(&mut state.live) {
					state.lost = true;
				}
				state
					.replies
					.push_back(NotebookReply::Attached { running: None });
			},
			NotebookReply::Started(result) => {
				state.seq = None;
				if let Ok(running) = &result {
					state.live = true;
					state
						.pending
						.retain(|r| id_of(r).is_none_or(|id| id > running.seen));
				} else {
					state.live = false;
					state.pending.clear();
				}
				state.replies.push_back(NotebookReply::Started(result));
			},
			NotebookReply::Failed(why) => {
				// While an `Attach` waits, a refusal answers it.
				state.answered_attach();
				state.replies.push_back(NotebookReply::Failed(why));
			},
			reply => state.replies.push_back(reply),
		}
	}

	/// Picks the kernel up again as session `id` on a new connection
	/// `shared`: the old connection's answers never come.
	pub(super) fn reconnect(&self, shared: &Shared, id: u64) {
		let live = {
			let mut state = self.state.lock();
			state.attaching = 0;
			state.live
		};
		if live {
			self.send_attach(shared, id);
		}
	}

	/// Sends session `id` on `shared` the `Attach` that picks this
	/// session's kernel up on a new connection after the last event applied.
	pub(super) fn send_attach(&self, shared: &Shared, id: u64) {
		let seq = {
			let mut state = self.state.lock();
			state.attaching += 1;
			state.seq
		};
		let attach = NotebookRequest::Attach { block: self.block, nonce: client_nonce(), seq };
		send_notebook(shared, id, &attach);
	}
}

/// The id of kernel request `request` (an input reply has none).
pub(super) const fn id_of(request: &kernel::Request) -> Option<u64> {
	use kernel::Request;
	match request {
		Request::Execute { id, .. }
		| Request::Complete { id, .. }
		| Request::Inspect { id, .. }
		| Request::Variables { id } => Some(*id),
		Request::InputReply { .. } => None,
	}
}

/// The request kernel event `event` answers or belongs to.
pub(super) const fn request_of(event: &kernel::Event) -> Option<u64> {
	use kernel::Event;
	match event {
		Event::Started { request, .. }
		| Event::Output { request, .. }
		| Event::Clear { request, .. }
		| Event::Input { request, .. }
		| Event::SetInput { request, .. }
		| Event::Done { request, .. }
		| Event::Completions { request, .. }
		| Event::Inspection { request, .. }
		| Event::Variables { request, .. } => Some(*request),
		Event::Ready(_) | Event::Status(_) | Event::Update { .. } | Event::Died { .. } => None,
	}
}

/// Sends notebook session `id` `request` ([`Request::Notebook`]); nothing
/// goes to a daemon below [`wire::NOTEBOOK_LEVEL`].
pub(super) fn send_notebook(shared: &Shared, id: u64, request: &NotebookRequest) {
	if shared.level() < wire::NOTEBOOK_LEVEL {
		return;
	}
	match serde_json::to_string(request) {
		Ok(json) => shared.send(&Request::Notebook { id, json }),
		Err(error) => tracing::warn!(id, %error, "cannot encode a notebook request"),
	}
}

/// A notebook block's kernel session with a daemon
/// ([`Client::notebook_session`]).
pub struct NotebookSession {
	/// Its id on the connection, and the connection.
	link:  Mutex<(u64, Arc<Shared>)>,
	/// What arrived for it.
	track: Arc<NotebookTrack>,
}

impl NotebookSession {
	/// Sends `request`; a kernel request is kept until the daemon is known
	/// to have forwarded it, to go again after a reconnect.
	pub fn send(&self, request: &NotebookRequest) {
		{
			let mut state = self.track.state.lock();
			match request {
				NotebookRequest::Kernel(kernel) if id_of(kernel).is_some() => {
					state.pending.push(kernel.clone());
				},
				NotebookRequest::Start { .. } => state.live = true,
				NotebookRequest::Attach { .. } => state.attaching += 1,
				NotebookRequest::Shutdown | NotebookRequest::Close => {
					state.live = false;
					state.pending.clear();
				},
				_ => {},
			}
		}
		let (id, shared) = &*self.link.lock();
		send_notebook(shared, *id, request);
	}

	/// Sends `request` on the connection there is now, never on a later one.
	/// What it returns says whether that connection still stands: once it does
	/// not, no answer comes.
	pub fn send_once(&self, request: &NotebookRequest) -> Box<dyn Fn() -> bool> {
		let (id, shared) = &*self.link.lock();
		let generation = shared.meta.pull_gen.load(Ordering::Relaxed);
		match serde_json::to_string(request) {
			Ok(json) => shared.send_gen(&Request::Notebook { id: *id, json }, generation),
			Err(error) => tracing::warn!(id, %error, "cannot encode a notebook request"),
		}
		let shared = Arc::downgrade(shared);
		Box::new(move || shared.upgrade().is_some_and(|s| s.pull_current(generation)))
	}

	/// The replies other than kernel events that arrived since the last
	/// call, oldest first.
	pub fn take(&self) -> Vec<NotebookReply> {
		self.track.state.lock().replies.drain(..).collect()
	}

	/// The raw kernel events that arrived since the last call, in order.
	pub fn take_events(&self) -> Vec<kernel::Event> {
		self.track.state.lock().events.drain(..).collect()
	}

	/// Whether a kernel that ran was lost since the last call (its host's
	/// Tern restarted: an `Attach` found nothing).
	pub fn take_lost(&self) -> bool {
		std::mem::take(&mut self.track.state.lock().lost)
	}

	/// Whether an `Attach` it sent waits for its answer: a `Start` sent now
	/// would be read as lost by that answer, and a kernel parked on the host
	/// may come back with it instead.
	pub fn attaching(&self) -> bool {
		self.track.state.lock().attaching > 0
	}

	/// Wakes the window (an answer the driver made up waits).
	pub(super) fn wake(&self) {
		let link = self.link.lock();
		link.1.notify(Capability::Notebooks);
		link.1.wake();
	}

	/// Moves the session to `client`, a new connection to the same daemon
	/// (after [`Update::Lost`], a redial reached it again): a kernel it ran
	/// is attached again after the last event applied (S4 parking).
	pub fn reattach(&self, client: &Client) {
		let mut link = self.link.lock();
		if Arc::ptr_eq(&link.1, &client.shared) {
			return;
		}
		link.1.subsystems().notebooks.remove(link.0);
		let id = client
			.shared
			.subsystems()
			.notebooks
			.insert(Arc::clone(&self.track));
		*link = (id, Arc::clone(&client.shared));
		self.track.reconnect(&link.1, id);
	}
}

impl Drop for NotebookSession {
	fn drop(&mut self) {
		let (id, shared) = &*self.link.lock();
		shared.subsystems().notebooks.remove(*id);
		send_notebook(shared, *id, &NotebookRequest::Close);
	}
}

/// A kernel a daemon runs, driven like this machine's: requests numbered
/// and tracked by a [`Driver`](stencil_notebook::kernel::Driver), sent
/// through its [`NotebookSession`].
pub struct HostKernel {
	/// The request bookkeeping.
	driver:  stencil_notebook::kernel::Driver,
	/// The session.
	session: Arc<NotebookSession>,
	/// The host's name, for when its kernel is lost.
	host:    String,
}

impl HostKernel {
	/// Drives the kernel `running` describes (just started or adopted) on
	/// host `host` through `session`.
	pub fn new(
		running: &crate::daemon::notebook::Running,
		session: Arc<NotebookSession>,
		host: &str,
	) -> Self {
		let driver = stencil_notebook::kernel::Driver::adopt(
			running.seen,
			running.outstanding.clone(),
			running.info.clone(),
		);
		Self { driver, session, host: host.to_owned() }
	}

	/// Sends kernel request `request`, or wakes the window for the
	/// driver's own answer when there is none (the kernel is dead).
	pub(super) fn send(&self, request: Option<stencil_notebook::kernel::Request>) {
		match request {
			Some(request) => self
				.session
				.send(&crate::daemon::notebook::NotebookRequest::Kernel(request)),
			None => self.session.wake(),
		}
	}
}

impl stencil_notebook::kernel::Engine for HostKernel {
	fn execute(&mut self, code: &str, options: stencil_notebook::kernel::Execute) -> u64 {
		let (id, request) = self.driver.execute(code, options);
		self.send(request);
		id
	}

	fn complete(&mut self, code: &str, cursor: usize) -> u64 {
		let (id, request) = self.driver.complete(code, cursor);
		self.send(request);
		id
	}

	fn inspect(&mut self, code: &str, cursor: usize, detail: u8) -> u64 {
		let (id, request) = self.driver.inspect(code, cursor, detail);
		self.send(request);
		id
	}

	fn variables(&mut self) -> u64 {
		let (id, request) = self.driver.variables();
		self.send(request);
		id
	}

	fn reply_input(&mut self, value: &str) {
		let request = stencil_notebook::kernel::Request::InputReply { value: value.to_owned() };
		self.send(Some(request));
	}

	fn interrupt(&mut self) {
		if self.driver.status() != stencil_notebook::kernel::Status::Dead {
			self
				.session
				.send(&crate::daemon::notebook::NotebookRequest::Interrupt);
		}
	}

	fn events(&mut self) -> Vec<stencil_notebook::kernel::Event> {
		let mut raw = self.session.take_events();
		if self.session.take_lost() {
			raw.push(stencil_notebook::kernel::Event::Died {
				code:    None,
				message: format!("The kernel on {} was lost (its Tern restarted)", self.host),
			});
		}
		self.driver.take(raw)
	}

	fn status(&self) -> stencil_notebook::kernel::Status {
		self.driver.status()
	}

	fn info(&self) -> Option<&stencil_notebook::kernel::Info> {
		self.driver.info()
	}

	fn pid(&self) -> Option<u32> {
		let live = self.driver.status() != stencil_notebook::kernel::Status::Dead;
		self.driver.info().filter(|_| live).map(|info| info.pid)
	}

	fn shutdown(self: Box<Self>) {
		self
			.session
			.send(&crate::daemon::notebook::NotebookRequest::Shutdown);
	}
}

impl Client {
	/// A session for block `block`'s kernel on the daemon's machine: nothing
	/// runs there until it starts one or attaches to a parked one; replies
	/// wake the window; dropping it sends `Close`.
	pub fn notebook_session(&self, block: u64) -> NotebookSession {
		let track = Arc::new(NotebookTrack::new(block));
		let id = self
			.shared
			.subsystems()
			.notebooks
			.insert(Arc::clone(&track));
		NotebookSession { link: Mutex::new((id, Arc::clone(&self.shared))), track }
	}
}
