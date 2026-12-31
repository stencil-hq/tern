//! The control protocol's transport and vocabulary, shared by a headless
//! `serve` and a live window (`--control`).
//!
//! An [`Endpoint`] is a Unix-domain socket (also on Windows, which has
//! `AF_UNIX` since Windows 10 1803) or a loopback TCP port. Clients send one
//! command per line and get one JSON line back per command, in order:
//! `{"ok":true,…}` (an object result's fields merged in, any other result
//! as `value`) or `{"ok":false,"error":"…"}`. Several clients may connect;
//! their commands run one at a time.
//!
//! Commands are scenario lines ([`crate::scenario`]) or [`Control`]
//! inspection commands. `a11y` is both: bare, the accessibility tree
//! ([`Control::A11y`]); with arguments, the scenario's assistive-technology
//! action. `css` ([`Control::Css`]) injects or replaces a stylesheet from a
//! file on disk, or reloads every sheet whose file changed, so a running app
//! (or a headless session) can be restyled and shot without a rebuild.
//! `trace` ([`Control::Trace`]) records a profile of the process
//! ([`stencil_trace::profile`]) between `trace start` and `trace stop`.
//!
//! `ctl` ([`ctl`], [`ctl_file`]) sends lines over a [`Channel`]: an
//! endpoint's connection ([`connect`]), or without `--control` the route of
//! one of the app's control sources ([`Source`],
//! [`Harness::CONTROL_SOURCES`](crate::Harness::CONTROL_SOURCES)). It anchors
//! the paths a `css` line names to its own working directory first, so a
//! command means what it says where it was typed, wherever the app runs.
//!
//! A control source is a way lines reach a window besides its endpoint
//! (e.g. `<app> ctl` in a terminal app's pane, relayed by its daemon to the
//! window showing the pane): `ctl` sends along its [`Source::route`], and
//! the window's document hands the receiving end to its window as it
//! attaches ([`add_source`]).

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
use std::os::windows::net::{UnixListener, UnixStream};
use std::{
	collections::HashMap,
	fmt, fs,
	io::{self, BufRead, BufReader, Read, Write},
	net::{TcpListener, TcpStream},
	path::{Path, PathBuf},
	str::FromStr,
	time::{Duration, Instant},
};

use serde_json::{Map, Value, json};
use stencil_thread::{Builder, Qos, Wake};
use stencil_trace::profile::{self, Recorded, Stopping};
use stencil_ui::a11y::accesskit::{Action, Affine, AriaCurrent, Live, Node, NodeId, Role, Toggled};

pub use crate::live::{REMOTE_OUT, RemoteTarget, install_remote_source, remote_target};
use crate::scenario;

/// Where a control channel listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
	/// A Unix-domain socket file.
	Unix(PathBuf),
	/// `127.0.0.1:<port>` (0: any free port).
	Tcp(u16),
}

/// A port number is a TCP port; anything else a socket path.
impl FromStr for Endpoint {
	type Err = std::convert::Infallible;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		Ok(s
			.parse()
			.map_or_else(|_| Self::Unix(PathBuf::from(s)), Self::Tcp))
	}
}

impl fmt::Display for Endpoint {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Unix(path) => write!(f, "{}", path.display()),
			Self::Tcp(port) => write!(f, "127.0.0.1:{port}"),
		}
	}
}

impl Endpoint {
	/// The default socket `<name>.sock`: in `/tmp` on Unix (a fixed path the
	/// `just` recipes share), the user's temp directory on Windows.
	pub fn socket(name: &str) -> Self {
		#[cfg(unix)]
		let dir = PathBuf::from("/tmp");
		#[cfg(windows)]
		let dir = std::env::temp_dir();
		Self::Unix(dir.join(format!("{name}.sock")))
	}
}

/// A connection on either transport.
enum Conn {
	/// Unix-domain socket.
	Unix(UnixStream),
	/// Loopback TCP.
	Tcp(TcpStream),
}

impl Conn {
	/// A second handle on the same connection.
	fn try_clone(&self) -> io::Result<Self> {
		Ok(match self {
			Self::Unix(s) => Self::Unix(s.try_clone()?),
			Self::Tcp(s) => Self::Tcp(s.try_clone()?),
		})
	}
}

impl Read for Conn {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		match self {
			Self::Unix(s) => s.read(buf),
			Self::Tcp(s) => s.read(buf),
		}
	}
}

impl Write for Conn {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		match self {
			Self::Unix(s) => s.write(buf),
			Self::Tcp(s) => s.write(buf),
		}
	}

	fn flush(&mut self) -> io::Result<()> {
		match self {
			Self::Unix(s) => s.flush(),
			Self::Tcp(s) => s.flush(),
		}
	}
}

/// A bound control endpoint.
pub struct Listener {
	/// The socket.
	inner:        Inner,
	/// Where it listens (the TCP port resolved).
	pub endpoint: Endpoint,
}

/// A listening socket on either transport.
enum Inner {
	/// Unix-domain socket.
	Unix(UnixListener),
	/// Loopback TCP.
	Tcp(TcpListener),
}

/// Why a control endpoint could not be bound.
#[derive(Debug)]
pub enum BindError {
	/// Something other than a socket occupies the path.
	Occupied(PathBuf),
	/// Binding or cleaning up failed.
	Io {
		/// The endpoint.
		endpoint: Endpoint,
		/// The I/O error.
		source:   io::Error,
	},
}

impl fmt::Display for BindError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Occupied(path) => f.write_str(&stencil_i18n::tr!(
				"control.socket_occupied",
				path = path.to_string_lossy(),
			)),
			Self::Io { endpoint, source } => f.write_str(&stencil_i18n::tr!(
				"cli.endpoint_failed",
				endpoint = endpoint.to_string(),
				error = source.to_string(),
			)),
		}
	}
}

impl std::error::Error for BindError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::Io { source, .. } => Some(source),
			Self::Occupied(_) => None,
		}
	}
}

impl Listener {
	/// Binds `endpoint`, replacing a stale socket file but never an
	/// unrelated file.
	///
	/// # Errors
	/// The path is taken by a non-socket, or binding failed.
	pub fn bind(endpoint: &Endpoint) -> Result<Self, BindError> {
		let io_err = |source| BindError::Io { endpoint: endpoint.clone(), source };
		match endpoint {
			Endpoint::Unix(path) => {
				if let Ok(meta) = fs::symlink_metadata(path) {
					if !is_socket(&meta) {
						return Err(BindError::Occupied(path.clone()));
					}
					fs::remove_file(path).map_err(io_err)?;
				}
				let listener = UnixListener::bind(path).map_err(io_err)?;
				Ok(Self { inner: Inner::Unix(listener), endpoint: endpoint.clone() })
			},
			Endpoint::Tcp(port) => {
				let listener = TcpListener::bind(("127.0.0.1", *port)).map_err(io_err)?;
				let port = listener.local_addr().map_err(io_err)?.port();
				Ok(Self { inner: Inner::Tcp(listener), endpoint: Endpoint::Tcp(port) })
			},
		}
	}

	/// Announces the endpoint: `{"control":{"host":…,"port":…}}` on stdout
	/// for TCP (scripts read the resolved port), a note on stderr for a
	/// socket.
	pub fn announce(&self, name: &str) {
		match &self.endpoint {
			Endpoint::Tcp(port) => {
				stencil_trace::outln!(
					"{}",
					json!({ "control": { "host": "127.0.0.1", "port": port } })
				);
			},
			Endpoint::Unix(path) => stencil_trace::errln!(
				"{}",
				stencil_i18n::tr!(
					"control.socket_listening",
					name = name,
					path = path.to_string_lossy(),
				),
			),
		}
	}

	/// Accepts clients on a thread of its own, forwarding each line as a
	/// [`Request`] and calling `wake` after each; a client's next line is
	/// read only after its reply went out.
	pub fn spawn(self, wake: Wake) -> flume::Receiver<Request> {
		let (tx, rx) = flume::unbounded();
		tracing::info!(endpoint = %self.endpoint, "control endpoint listening");
		Builder::new("stencil-control", Qos::User)
			.spawn(move || {
				let next = || -> Option<io::Result<Conn>> {
					Some(match &self.inner {
						Inner::Unix(l) => l.accept().map(|(s, _)| Conn::Unix(s)),
						Inner::Tcp(l) => l.accept().map(|(s, _)| Conn::Tcp(s)),
					})
				};
				while let Some(conn) = next() {
					match conn {
						Ok(conn) => {
							let (tx, wake) = (tx.clone(), wake.clone());
							let spawned = Builder::new("stencil-control-client", Qos::User)
								.spawn(move || client(conn, &tx, &wake));
							if let Err(err) = spawned {
								tracing::warn!(error = %err, "cannot serve a control client");
							}
						},
						Err(err) => tracing::warn!(error = %err, "control accept failed"),
					}
				}
			})
			.expect("failed to spawn thread");
		rx
	}

	/// Removes the socket file (TCP: nothing to clean up).
	///
	/// # Errors
	/// The file could not be removed.
	pub fn remove(endpoint: &Endpoint) -> io::Result<()> {
		match endpoint {
			Endpoint::Unix(path) => fs::remove_file(path),
			Endpoint::Tcp(_) => Ok(()),
		}
	}
}

/// Whether `meta` (not following links) is a Unix-domain socket file.
#[cfg(unix)]
fn is_socket(meta: &fs::Metadata) -> bool {
	use std::os::unix::fs::FileTypeExt;
	meta.file_type().is_socket()
}

/// Whether `meta` (not following links) is a Unix-domain socket file.
/// Windows stores those as reparse points (tag `IO_REPARSE_TAG_AF_UNIX`);
/// std exposes only the attribute, so any reparse point that is not a
/// symbolic link counts.
#[cfg(windows)]
fn is_socket(meta: &fs::Metadata) -> bool {
	use std::os::windows::fs::MetadataExt;
	/// `FILE_ATTRIBUTE_REPARSE_POINT`.
	const REPARSE_POINT: u32 = 0x400;
	meta.file_attributes() & REPARSE_POINT != 0 && !meta.file_type().is_symlink()
}

/// The longest `quit` waits for its reply to go out before the process
/// ends ([`await_delivery`]).
pub(crate) const QUIT_REPLY_WAIT: Duration = Duration::from_secs(1);

/// Waits until the reply sent on `reply` went out, `limit` at most: an
/// endpoint client drops its end once it wrote the line ([`client`]), so
/// the process may end without losing it.
pub(crate) fn await_delivery(reply: &flume::Sender<String>, limit: Duration) {
	let deadline = Instant::now() + limit;
	while !reply.is_disconnected() && Instant::now() < deadline {
		std::thread::sleep(Duration::from_millis(5));
	}
}

/// One command line from a client and where its reply goes.
pub struct Request {
	/// The command line (trimmed, non-empty).
	pub line:  String,
	/// The client's reply channel (one [`reply`] line).
	pub reply: flume::Sender<String>,
}

/// A way control lines reach an app's windows besides their endpoint.
///
/// For example, `<app> ctl` in a terminal app's pane, relayed by its daemon to
/// the window showing the pane, is declared by the app
/// ([`Harness::CONTROL_SOURCES`](crate::Harness::CONTROL_SOURCES)).
#[derive(Clone, Copy, Debug)]
pub struct Source {
	/// What logs call it (`pane`); the name its windows add its lines
	/// under ([`add_source`]).
	pub name:  &'static str,
	/// Where a bare `<app> ctl` sends lines along it: `None` where it does
	/// not apply (outside a pane), else the connected channel or why it
	/// could not connect.
	pub route: fn() -> Option<io::Result<Box<dyn Channel>>>,
}

/// Hands the lines `requests` brings to the window attaching now.
///
/// Called from a [`Doc::attached`](stencil_window::Doc::attached) hook (e.g.
/// relayed `<app> ctl` lines): the window runs each as an endpoint client's
/// line, on itself whatever `target` names, and sends the reply on the
/// request's channel. It takes the lines when it wakes, so the sender wakes the
/// window after each one (the document's
/// [`Doc::waker`](stencil_window::Doc::waker)); the source ends once the sender
/// is dropped.
pub fn add_source(name: &'static str, requests: flume::Receiver<Request>) {
	crate::live::add_source(name, requests);
}

/// Forwards one client's lines, writing each reply before reading on.
fn client(conn: Conn, tx: &flume::Sender<Request>, wake: &Wake) {
	let read = match conn.try_clone() {
		Ok(read) => read,
		Err(err) => {
			tracing::warn!(error = %err, "cannot clone the control connection");
			return;
		},
	};
	tracing::debug!("control client connected");
	let mut write = conn;
	for line in BufReader::new(read).lines() {
		let Ok(line) = line else {
			break;
		};
		let line = line.trim();
		if line.is_empty() {
			continue;
		}
		let (reply, answer) = flume::unbounded();
		if tx.send(Request { line: line.to_owned(), reply }).is_err() {
			break;
		}
		wake.wake();
		let Ok(text) = answer.recv() else {
			break;
		};
		let written = writeln!(write, "{text}").and_then(|()| write.flush());
		// The reply is out: a `quit` waiting on it ([`await_delivery`]) may
		// end the process.
		drop(answer);
		if written.is_err() {
			break;
		}
	}
	tracing::debug!("control client disconnected");
}

/// A reply line: `{"ok":true,…}` with an object result's fields (another
/// result as `value`), or `{"ok":false,"error":…}`.
pub fn reply(result: Result<Option<Value>, String>) -> String {
	match result {
		Ok(value) => {
			let mut map = serde_json::Map::new();
			map.insert("ok".to_owned(), Value::Bool(true));
			match value {
				Some(Value::Object(fields)) => map.extend(fields),
				Some(value) => {
					map.insert("value".to_owned(), value);
				},
				None => {},
			}
			Value::Object(map).to_string()
		},
		Err(error) => json!({ "ok": false, "error": error }).to_string(),
	}
}

/// Whether a reply line reports success.
fn is_ok(reply: &str) -> bool {
	serde_json::from_str::<Value>(reply).is_ok_and(|v| v["ok"] == Value::Bool(true))
}

/// Where `ctl` sends command lines, one reply line back for each.
///
/// An [`Endpoint`]'s connection ([`connect`]), or without `--control` a
/// control source's route ([`Source::route`]). Displays as what it
/// reaches, for error messages.
pub trait Channel: fmt::Display {
	/// Sends `line`, one command, and waits for its reply line.
	///
	/// # Errors
	/// The exchange failed.
	fn send(&mut self, line: &str) -> io::Result<String>;
}

/// An endpoint's connection as a [`Channel`].
struct Socket {
	/// Where it is connected.
	endpoint: Endpoint,
	/// Lines go out here.
	write:    Conn,
	/// Replies come in here.
	read:     BufReader<Conn>,
}

impl fmt::Display for Socket {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		self.endpoint.fmt(f)
	}
}

impl Channel for Socket {
	fn send(&mut self, line: &str) -> io::Result<String> {
		writeln!(self.write, "{line}")?;
		let mut reply = String::new();
		if self.read.read_line(&mut reply)? == 0 {
			return Err(io::Error::new(
				io::ErrorKind::UnexpectedEof,
				stencil_i18n::tr!("control.closed_without_reply",).into_owned(),
			));
		}
		Ok(reply.trim_end().to_owned())
	}
}

/// Connects to `endpoint`, for [`ctl`] and [`ctl_file`].
///
/// # Errors
/// Nothing listens there.
pub fn connect(endpoint: &Endpoint) -> io::Result<Box<dyn Channel>> {
	let write = match endpoint {
		Endpoint::Unix(path) => Conn::Unix(UnixStream::connect(path)?),
		Endpoint::Tcp(port) => Conn::Tcp(TcpStream::connect(("127.0.0.1", *port))?),
	};
	let read = BufReader::new(write.try_clone()?);
	Ok(Box::new(Socket { endpoint: endpoint.clone(), write, read }))
}

/// `line` with the paths of a `css` command made absolute against `cwd`:
/// `css NAME PATH`'s file, and the directory `css reload` looks for sheet
/// files from (`cwd` itself when the line names none). Every other line
/// stays as it is.
fn anchored(line: &str, cwd: &Path) -> String {
	match Control::parse(line) {
		Some(Ok(Control::Css(CssCmd::Reload(from)))) => {
			let from = from.map_or_else(|| cwd.to_path_buf(), |dir| cwd.join(dir));
			format!("css reload {}", from.display())
		},
		Some(Ok(Control::Css(CssCmd::Load { name, path }))) => {
			format!("css {name} {}", cwd.join(path).display())
		},
		_ => line.to_owned(),
	}
}

/// [`anchored`] against this process's working directory (unchanged when it
/// has none).
fn here(line: &str) -> String {
	std::env::current_dir().map_or_else(|_| line.to_owned(), |cwd| anchored(line, &cwd))
}

/// Sends `command` over `channel` and prints the reply. Returns whether it
/// succeeded.
///
/// # Errors
/// The exchange failed.
pub fn ctl(channel: &mut dyn Channel, command: &str) -> io::Result<bool> {
	let reply = channel.send(&here(&command.replace('\n', " ")))?;
	stencil_trace::outln!("{reply}");
	Ok(is_ok(&reply))
}

/// Sends every command line of the scenario `source` over `channel`;
/// returns whether every command succeeded.
///
/// Each line goes after the previous reply (so `wait` and settles pace the
/// run); commands and replies are printed, and the first error stops it.
///
/// # Errors
/// The exchange failed.
pub fn ctl_file(channel: &mut dyn Channel, source: &str) -> io::Result<bool> {
	for line in source.lines() {
		if scenario::is_blank(line) {
			continue;
		}
		let line = line.trim();
		let reply = channel.send(&here(line))?;
		stencil_trace::outln!("> {line}\n< {}", reply.chars().take(400).collect::<String>());
		if !is_ok(&reply) {
			return Ok(false);
		}
	}
	Ok(true)
}

/// `css` subcommands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CssCmd {
	/// `css NAME PATH`: replace the author sheet `name` with the CSS read
	/// from `path`, which `css reload` reads again.
	Load {
		/// The sheet to replace (a built-in's name re-styles it in place).
		name: String,
		/// The CSS file, read at command time (relative to the app's cwd).
		path: PathBuf,
	},
	/// `css NAME`: drop every sheet named `name` (a built-in counts).
	Drop(String),
	/// `css reload [DIR]`: read every sheet's file again
	/// ([`stencil_ui::Document::reload_sheets`]), restyling with those that
	/// changed. A compiled sheet's file (relative to the workspace) is looked
	/// up from `DIR` and its parents (`None`: the app's cwd).
	Reload(Option<PathBuf>),
	/// `css`: list the registered sheets.
	List,
}

/// `perf` subcommands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfCmd {
	/// The summary since the last reset.
	Summary,
	/// Start timing (fresh collection, GPU timestamps when available).
	On,
	/// Stop timing (headless; a window always times).
	Off,
	/// Restart the collection.
	Reset,
	/// Start counting the frames after now (`perf mark`).
	Mark,
	/// The frames since the mark and the first settled one (`perf since`).
	Since,
}

/// `trace` subcommands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceCmd {
	/// The file the recording profile writes to, if one records.
	Status,
	/// Starts a profile of what the directives allow
	/// (the app's default, [`stencil_trace::profile::start`], without any).
	Start(Option<String>),
	/// Stops the profile and finishes its file.
	Stop,
}

/// An inspection or driver command (not a scenario command).
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
	/// `dump [selector]`: the layout dump (the shape written next to shots).
	Dump(Option<String>),
	/// `tree [selector]`: the visible element tree, or the visible matches
	/// with their text, values and focus (and the address and title of an
	/// element's web view, `web`).
	Tree(Option<String>),
	/// `pick x y`: the element at a viewport point.
	Pick(stencil_platform::Vec2),
	/// `state`: the app's own state
	/// ([`App::state`](stencil_window::App::state)).
	State,
	/// `stats`: clocks, frames, document size, pointer, the resolved
	/// `cursor` (the CSS keyword the host is asked to show, or
	/// `custom(<id>, <angle>deg)` for a registered custom cursor), what keeps
	/// frames coming, the drag out of the window in progress (`drag`,
	/// [`drag_json`]) and what the extensions add
	/// ([`Extension::stats`](stencil_window::Extension::stats):
	/// `stencil-webview`'s `webviews`).
	Stats,
	/// `layers`: the last frame's compositing layers.
	Layers,
	/// `a11y` (bare; with arguments it is the scenario command): the
	/// document's accessibility tree as assistive technologies get it
	/// ([`a11y_json`]).
	A11y,
	/// `menus`: the document's native menus
	/// ([`Doc::menus`](stencil_window::Doc::menus)): menu bar, Dock menu,
	/// tray and open context menu, as JSON rows (actions with `id`, `label`,
	/// `enabled`, `checked`/`radio`, `accelerator`, `sublabel`; submenus with
	/// nested `items`; `{"role":…}`, `{"separator":true}`, `{"header":…}`).
	Menus,
	/// `css [reload [DIR]|NAME [PATH]]`: restyles a running app without
	/// rebuilding. `reload` reads every sheet's file again (a compiled
	/// sheet's source in the workspace, found from `DIR` or a parent, by
	/// default the app's cwd, or the file `css NAME PATH` loaded) and swaps
	/// in those that changed, in place. With a `PATH`, the file's CSS
	/// replaces the author sheet `NAME` in its place in the cascade (a
	/// built-in's name re-styles it; an earlier `css` swaps the patch); a new
	/// `NAME` goes after every sheet, so the patch overrides the page's own
	/// rules of equal specificity. `NAME` alone drops the sheet. Bare, lists
	/// the sheets (name, rule count and file) in cascade order. Parse errors
	/// are dropped and reported. `ctl` sends `reload` and `PATH` absolute,
	/// against the directory it runs in.
	Css(CssCmd),
	/// `perf [on|off|reset|mark|since]`: frame timing.
	Perf(PerfCmd),
	/// `trace [start [DIRECTIVES]|stop]`: a Chrome trace of the process's
	/// spans and events ([`trace_json`]).
	Trace(TraceCmd),
	/// `resize W H`: the viewport or window content, without a settle.
	Resize(stencil_platform::Size),
	/// `quit`: stop the server, or end the live app (every window closes,
	/// the endpoint goes and the process exits) once the reply went out.
	Quit,
}

impl Control {
	/// Parses a control command; `None` when `line`'s word is not one.
	pub fn parse(line: &str) -> Option<Result<Self, String>> {
		let line = line.trim();
		let (head, rest) = line
			.split_once(char::is_whitespace)
			.map_or((line, ""), |(h, r)| (h, r.trim()));
		let numbers = || {
			let mut words = rest.split_whitespace();
			let x = words.next()?.parse::<f32>().ok()?;
			let y = words.next()?.parse::<f32>().ok()?;
			(x.is_finite() && y.is_finite() && words.next().is_none()).then_some([x, y])
		};
		let selector = || Some(rest.to_owned()).filter(|s| !s.is_empty());
		let bare = |cmd: Self| {
			if rest.is_empty() {
				Ok(cmd)
			} else {
				Err(stencil_i18n::tr!("control.no_arguments", head = head))
			}
		};
		Some(match head {
			"dump" => Ok(Self::Dump(selector())),
			"tree" => Ok(Self::Tree(selector())),
			"pick" => match numbers() {
				Some([x, y]) => Ok(Self::Pick(stencil_platform::Vec2::new(x, y))),
				_ => Err(stencil_i18n::tr!("control.pick_coordinates").into_owned()),
			},
			"resize" => match numbers() {
				Some([w, h]) if w >= 1.0 && h >= 1.0 => {
					Ok(Self::Resize(stencil_platform::Size::new(w, h)))
				},
				_ => Err(stencil_i18n::tr!("control.resize_dimensions").into_owned()),
			},
			"state" => bare(Self::State),
			"stats" => bare(Self::Stats),
			"layers" => bare(Self::Layers),
			"a11y" if rest.is_empty() => Ok(Self::A11y),
			"menus" => bare(Self::Menus),
			// The path is the rest of the line: it may hold spaces.
			"css" => Ok(Self::Css(
				match rest
					.split_once(char::is_whitespace)
					.map_or((rest, ""), |(word, path)| (word, path.trim()))
				{
					("", _) => CssCmd::List,
					("reload", "") => CssCmd::Reload(None),
					("reload", dir) => CssCmd::Reload(Some(PathBuf::from(dir))),
					(name, "") => CssCmd::Drop(name.to_owned()),
					(name, path) => CssCmd::Load { name: name.to_owned(), path: PathBuf::from(path) },
				},
			)),
			"quit" => bare(Self::Quit),
			"perf" => match rest {
				"" => Ok(Self::Perf(PerfCmd::Summary)),
				"on" => Ok(Self::Perf(PerfCmd::On)),
				"off" => Ok(Self::Perf(PerfCmd::Off)),
				"reset" => Ok(Self::Perf(PerfCmd::Reset)),
				"mark" => Ok(Self::Perf(PerfCmd::Mark)),
				"since" => Ok(Self::Perf(PerfCmd::Since)),
				_ => Err(stencil_i18n::tr!("control.perf_usage").into_owned()),
			},
			"trace" => match rest.split_once(char::is_whitespace).unwrap_or((rest, "")) {
				("", _) => Ok(Self::Trace(TraceCmd::Status)),
				("start", "") => Ok(Self::Trace(TraceCmd::Start(None))),
				("start", directives) => {
					Ok(Self::Trace(TraceCmd::Start(Some(directives.trim().to_owned()))))
				},
				("stop", "") => Ok(Self::Trace(TraceCmd::Stop)),
				_ => Err(stencil_i18n::tr!("control.trace_usage").into_owned()),
			},
			_ => return None,
		})
	}
}

/// Runs a `trace` command, waiting for a stopped profile's file.
///
/// `{"recording": PATH|null}` for the status, `{"path"}` once a profile
/// starts, [`stopped_json`] once it stops and its writer has finished the
/// file. A window's control channel replies once it is finished instead
/// ([`stop_trace`]).
pub fn trace_json(cmd: &TraceCmd) -> Result<Option<Value>, String> {
	match cmd {
		TraceCmd::Status => Ok(Some(json!({ "recording": profile::recording() }))),
		TraceCmd::Start(directives) => profile::start(directives.as_deref())
			.map(|path| Some(json!({ "path": path })))
			.map_err(|why| stencil_i18n::tr!("control.trace_failed", why = why)),
		TraceCmd::Stop => stopped_json(stop_trace()?.wait()),
	}
}

/// `trace stop`: stops the recording profile, whose writer finishes the
/// file on its own thread.
pub fn stop_trace() -> Result<Stopping, String> {
	profile::stop().ok_or_else(|| stencil_i18n::tr!("control.trace_not_recording").into_owned())
}

/// `trace stop`'s reply once the profile's writer is done:
/// `{"path", "events", "bytes"}` of the finished file.
pub fn stopped_json(done: Option<Recorded>) -> Result<Option<Value>, String> {
	done
		.map(|done| Some(json!({ "path": done.path, "events": done.events, "bytes": done.bytes })))
		.ok_or_else(|| stencil_i18n::tr!("control.trace_unfinished").into_owned())
}

/// The last frame's compositing layers of `doc` in paint order (depth,
/// bounds, effects): what renders offscreen each frame.
pub fn layers_json(doc: &stencil_ui::Document) -> Value {
	let layers: Vec<Value> = doc
		.paint()
		.scene
		.layers()
		.map(|(depth, l)| {
			let b = l.bounds;
			json!({
				"depth": depth,
				"bounds": [b.x, b.y, b.w, b.h],
				"opacity": l.opacity,
				"transformed": l.transform != stencil_ui::gfx::Layer::new(b).transform,
				"clip": l.clip.is_some(),
				"mask": l.mask.is_some(),
				"filters": l.filters.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>(),
				"backdrop": l.backdrop.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>(),
			})
		})
		.collect();
	json!({ "count": layers.len(), "layers": layers })
}

/// `a11y`: `doc`'s accessibility tree from its `Window` root, `title` its
/// name.
///
/// A stateless snapshot (a window's own tree updates are unaffected),
/// without the text runs of text fields. Each node is `{"id", "role"
/// (AccessKit's), "name"?, "description"?, "value"?, "placeholder"?,
/// "states"?, "level"?, "posinset"? (1-based, as `aria-posinset`),
/// "setsize"?, "bounds"? ([x, y, w, h] in viewport CSS px),
/// "actions"? (`a11y` scenario names), "children"?}`; empty and absent
/// fields are left out.
pub fn a11y_json(doc: &stencil_ui::Document, title: Option<&str>) -> Value {
	let tree = doc.accessibility_tree(title);
	let root = tree
		.tree
		.as_ref()
		.map_or(stencil_ui::a11y::WINDOW, |info| info.root);
	let nodes: HashMap<NodeId, &Node> = tree.nodes.iter().map(|(id, node)| (*id, node)).collect();
	a11y_node(&nodes, root, tree.focus, Affine::IDENTITY)
}

/// The exposed accessibility subtree rooted at `root`, absent when hidden.
pub fn a11y_subtree_json(doc: &mut stencil_ui::Document, root: NodeId) -> Option<Value> {
	doc.render_components();
	let tree = doc.accessibility_tree(None);
	let nodes: HashMap<NodeId, &Node> = tree.nodes.iter().map(|(id, node)| (*id, node)).collect();
	nodes
		.contains_key(&root)
		.then(|| a11y_node(&nodes, root, tree.focus, Affine::IDENTITY))
}

/// One node of [`a11y_json`] and its subtree; `space` maps its parent's
/// coordinates to viewport CSS px.
fn a11y_node(nodes: &HashMap<NodeId, &Node>, id: NodeId, focus: NodeId, space: Affine) -> Value {
	let mut out = Map::new();
	out.insert("id".to_owned(), id.0.into());
	let Some(node) = nodes.get(&id) else {
		return out.into();
	};
	let space = node
		.transform()
		.map_or(space, |transform| space * *transform);
	out.insert("role".to_owned(), format!("{:?}", node.role()).into());
	let texts = [
		("name", node.label()),
		("description", node.description()),
		("value", node.value()),
		("placeholder", node.placeholder()),
	];
	for (key, text) in texts {
		if let Some(text) = text.filter(|t| !t.is_empty()) {
			out.insert(key.to_owned(), text.into());
		}
	}
	if !out.contains_key("value")
		&& let Some(value) = node.numeric_value()
	{
		out.insert("value".to_owned(), value.into());
	}
	let states = a11y_states(node, id == focus);
	if !states.is_empty() {
		out.insert("states".to_owned(), states.into());
	}
	if let Some(level) = node.level() {
		out.insert("level".to_owned(), level.into());
	}
	if let Some(pos) = node.position_in_set() {
		out.insert("posinset".to_owned(), (pos + 1).into());
	}
	if let Some(size) = node.size_of_set() {
		out.insert("setsize".to_owned(), size.into());
	}
	if let Some(b) = node.bounds().map(|b| space.transform_rect_bbox(b)) {
		let round = |v: f64| (v * 10.0).round() / 10.0;
		let bounds = [round(b.x0), round(b.y0), round(b.x1 - b.x0), round(b.y1 - b.y0)];
		out.insert("bounds".to_owned(), json!(bounds));
	}
	let actions: Vec<&str> = scenario::A11Y_ACTIONS
		.iter()
		.filter(|(_, action)| node.supports_action(*action))
		.map(|(name, _)| *name)
		.collect();
	if !actions.is_empty() {
		out.insert("actions".to_owned(), actions.into());
	}
	let children: Vec<Value> = node
		.children()
		.iter()
		.filter(|child| nodes.get(child).is_none_or(|n| n.role() != Role::TextRun))
		.map(|child| a11y_node(nodes, *child, focus, space))
		.collect();
	if !children.is_empty() {
		out.insert("children".to_owned(), children.into());
	}
	out.into()
}

/// The states of an [`a11y_json`] node (`focused` when it has focus).
fn a11y_states(node: &Node, focused: bool) -> Vec<String> {
	let flags = [
		("focused", focused),
		("focusable", node.supports_action(Action::Focus)),
		("disabled", node.is_disabled()),
		("hidden", node.is_hidden()),
		("modal", node.is_modal()),
		("readonly", node.is_read_only()),
		("required", node.is_required()),
		("multiselectable", node.is_multiselectable()),
		("busy", node.is_busy()),
		("selected", node.is_selected() == Some(true)),
	];
	let mut states: Vec<String> = flags
		.iter()
		.filter(|(_, on)| *on)
		.map(|(name, _)| (*name).to_owned())
		.collect();
	if let Some(toggled) = node.toggled() {
		states.push(
			match toggled {
				Toggled::True => "checked",
				Toggled::False => "unchecked",
				Toggled::Mixed => "mixed",
			}
			.to_owned(),
		);
	}
	if let Some(expanded) = node.is_expanded() {
		states.push(if expanded { "expanded" } else { "collapsed" }.to_owned());
	}
	let lower = |value: &dyn fmt::Debug| format!("{value:?}").to_lowercase();
	if let Some(live) = node.live().filter(|l| *l != Live::Off) {
		states.push(format!("live:{}", lower(&live)));
	}
	if let Some(current) = node.aria_current().filter(|c| *c != AriaCurrent::False) {
		states.push(format!("current:{}", lower(&current)));
	}
	if let Some(popup) = node.has_popup() {
		states.push(format!("haspopup:{}", lower(&popup)));
	}
	states
}
/// What keeps a document's frames coming: running animations (by element
/// path), a focused caret, the next timer (ms from `now`).
pub fn animating_json(doc: &stencil_ui::Document, next_timer: Option<f64>, now: f64) -> Value {
	let running: Vec<String> = doc
		.anim()
		.running()
		.iter()
		.filter(|n| doc.contains(**n))
		.map(|n| crate::dump::paths(doc, *n).0)
		.collect();
	json!({
		"elements": running,
		"caret": doc.input().caret().is_some(),
		"nextTimer": next_timer.map(|t| t - now),
	})
}

/// The fragment canvases [`gpu_json`] lists.
const GPU_LARGEST: usize = 24;

/// The GPU memory a window's renderer holds (`stats`' `gpu`), in bytes.
///
/// The device's own total (Metal), what the renderer counts of it by kind,
/// and the fragment canvases holding the most with the element each draws
/// (`null` for a recording no element records, such as a tab still).
pub fn gpu_json(
	gpu: &stencil_ui::gfx::Gpu,
	renderer: &stencil_ui::gfx::Renderer,
	doc: &stencil_ui::Document,
) -> Value {
	use stencil_ui::gfx::CanvasMemory;
	let canvases = |m: &CanvasMemory| {
		json!({
			"count": m.count,
			"total": m.total(),
			"frames": m.frames,
			"pool": m.pool,
			"cache": m.cache,
			"backdrops": m.backdrops,
			"msaa": m.msaa,
			"frameData": m.frame_data,
		})
	};
	let memory = renderer.memory(GPU_LARGEST);
	let roots = doc.fragment_roots();
	let largest: Vec<Value> = memory
		.largest
		.iter()
		.map(|f| {
			let root = roots.iter().find(|(_, id, _)| *id == f.id);
			let mut entry = canvases(&f.bytes);
			entry["px"] = json!(f.px);
			entry["scale"] = json!(f.scale);
			entry["onScreen"] = json!(f.on_screen);
			entry["windowed"] = json!(root.map(|r| r.2));
			entry["node"] = json!(
				root
					.filter(|(node, ..)| doc.contains(*node))
					.map(|(node, ..)| crate::dump::paths(doc, *node).0)
			);
			entry
		})
		.collect();
	json!({
		"allocated": gpu.allocated(),
		"counted": memory.total(),
		"root": canvases(&memory.root),
		"scratch": canvases(&memory.scratch),
		"shown": canvases(&memory.shown),
		"hidden": canvases(&memory.hidden),
		"recycler": memory.recycler,
		"glyphs": memory.glyphs,
		"images": memory.images,
		"freeImages": memory.free_images,
		"largest": largest,
	})
}

/// The document's drag out of the window
/// ([`Document::start_drag`](stencil_ui::Document::start_drag)) until it
/// ends, `null` without one.
///
/// Its source element (path), data (blobs by name), allowed operations and
/// image size in device px. Headless, and after injected input, the
/// scenario's `drag-end` ends it.
pub fn drag_json(doc: &stencil_ui::Document) -> Value {
	use stencil_ui::input::DropOp;
	let Some(out) = doc.input().drag_out() else {
		return Value::Null;
	};
	let allowed: Vec<&str> = [DropOp::Copy, DropOp::Move, DropOp::Link]
		.into_iter()
		.filter(|&op| out.allowed.contains(op))
		.map(scenario::drop_op_name)
		.collect();
	let source = doc
		.contains(out.source)
		.then(|| crate::dump::paths(doc, out.source).0);
	json!({
		"source": source,
		"files": out.data.files,
		"blobs": out.data.blobs.iter().map(|b| &b.name).collect::<Vec<_>>(),
		"text": out.data.text,
		"urls": out.data.urls,
		"allowed": allowed,
		"image": out.image.as_ref().map(|image| [image.width, image.height]),
	})
}

/// Reloads the document and keeps the lookup for views mounted later
/// ([`stencil_ui::Document::use_sheet_reader`]).
///
/// Each compiled sheet's file (relative to the workspace) is looked up from
/// `from` and its parents. Serves `css reload` on a control endpoint and `<app>
/// shot --css`. Returns the sheets that changed or could not be read.
pub fn reload_sheets(
	doc: &mut stencil_ui::Document,
	from: &Path,
) -> Vec<stencil_ui::Reload<String>> {
	let from = from.to_owned();
	doc.use_sheet_reader(move |file| {
		let found = from
			.ancestors()
			.map(|dir| dir.join(file))
			.find(|path| path.is_file())
			.ok_or_else(|| {
				stencil_i18n::tr!("control.css_not_found", path = from.to_string_lossy())
			})?;
		fs::read_to_string(&found).map_err(|e| {
			stencil_i18n::tr!("cli.path_error", path = found.to_string_lossy(), error = e.to_string(),)
		})
	})
}

/// Runs a `css` command against `doc`: loads/replaces, drops or reloads
/// sheets, schedules the restyle, and reports the parse errors (invalid
/// rules are dropped, the rest applies).
///
/// `reload` replies with the sheets whose file changed (`reloaded`, each
/// with its parse errors), those it could not read (`failed`: a compiled
/// sheet's file is looked up from the command's directory, else the app's
/// cwd, and their parents, so one outside the workspace finds none) and
/// how many matched their file (`unchanged`).
///
/// # Errors
/// Reading `path` or the cwd failed.
pub fn css_json(doc: &mut stencil_ui::Document, cmd: &CssCmd) -> Result<Value, String> {
	match cmd {
		CssCmd::Load { name, path } => {
			let src = fs::read_to_string(path).map_err(|e| {
				stencil_i18n::tr!(
					"control.css_failed",
					path = path.to_string_lossy(),
					error = e.to_string(),
				)
			})?;
			let file = std::path::absolute(path).map_err(|e| {
				stencil_i18n::tr!(
					"control.css_failed",
					path = path.to_string_lossy(),
					error = e.to_string(),
				)
			})?;
			let errors = doc.load_sheet(name, &src, file);
			let rules = doc
				.sheets()
				.into_iter()
				.filter(|s| s.name == name)
				.map(|s| s.rules)
				.sum::<usize>();
			Ok(json!({ "sheet": name, "rules": rules, "errors": parse_errors_json(&errors) }))
		},
		CssCmd::Drop(name) => Ok(json!({ "dropped": doc.remove_sheet(name) })),
		CssCmd::Reload(from) => {
			let from = match from {
				Some(dir) => dir.clone(),
				None => std::env::current_dir()
					.map_err(|e| stencil_i18n::tr!("control.css_cwd", error = e.to_string(),))?,
			};
			let files = doc.sheets().iter().filter(|s| s.file.is_some()).count();
			let reloads = reload_sheets(doc, &from);
			let (mut reloaded, mut failed) = (Vec::new(), Vec::new());
			for reload in &reloads {
				match &reload.outcome {
					Ok(errors) => reloaded.push(json!({
						"sheet": reload.name,
						"file": reload.file,
						"errors": parse_errors_json(errors),
					})),
					Err(error) => failed.push(json!({
						"sheet": reload.name,
						"file": reload.file,
						"error": error,
					})),
				}
			}
			Ok(json!({
				"reloaded": reloaded,
				"failed": failed,
				"unchanged": files - reloads.len(),
			}))
		},
		CssCmd::List => Ok(json!({
			"sheets": doc
				.sheets()
				.into_iter()
				.map(|s| json!({ "name": s.name, "rules": s.rules, "file": s.file }))
				.collect::<Vec<_>>(),
		})),
	}
}

/// `errors` as the `css` replies list them.
fn parse_errors_json(errors: &[stencil_ui::css::ParseError]) -> Vec<Value> {
	errors
		.iter()
		.map(|e| {
			json!({
				"file": e.file,
				"line": e.line,
				"column": e.column,
				"message": e.message,
			})
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn endpoints_are_ports_or_paths() {
		assert_eq!("0".parse(), Ok(Endpoint::Tcp(0)));
		assert_eq!("4711".parse(), Ok(Endpoint::Tcp(4711)));
		assert_eq!("/tmp/x.sock".parse(), Ok(Endpoint::Unix(PathBuf::from("/tmp/x.sock"))));
		assert_eq!("70000".parse(), Ok(Endpoint::Unix(PathBuf::from("70000"))));
	}

	/// `quit`'s wait for its reply ends as soon as the endpoint's client
	/// wrote it (not at the limit), so the process may end right after
	/// without the client missing the reply.
	#[test]
	fn a_quit_waits_until_its_reply_went_out() {
		let listener = Listener::bind(&Endpoint::Tcp(0)).expect("binds");
		let Endpoint::Tcp(port) = listener.endpoint else {
			panic!("a TCP endpoint")
		};
		let requests = listener.spawn(Wake::Noop);
		let mut conn = TcpStream::connect(("127.0.0.1", port)).expect("connects");
		conn.write_all(b"quit\n").expect("sends");
		let request = requests
			.recv_timeout(Duration::from_secs(10))
			.expect("the line arrives");
		assert_eq!(request.line, "quit");
		request
			.reply
			.send(reply(Ok(None)))
			.expect("the client waits");
		let started = Instant::now();
		await_delivery(&request.reply, Duration::from_secs(30));
		assert!(
			started.elapsed() < Duration::from_secs(10),
			"it waited for the reply, not the limit"
		);
		conn
			.set_read_timeout(Some(Duration::from_secs(5)))
			.expect("a read timeout");
		let mut line = String::new();
		BufReader::new(conn)
			.read_line(&mut line)
			.expect("the reply");
		assert_eq!(line.trim_end(), r#"{"ok":true}"#);
	}

	#[test]
	fn replies_merge_object_results() {
		assert_eq!(reply(Ok(None)), r#"{"ok":true}"#);
		assert_eq!(reply(Ok(Some(json!({ "at": [1, 2] })))), r#"{"ok":true,"at":[1,2]}"#);
		assert_eq!(reply(Ok(Some(json!(3)))), r#"{"ok":true,"value":3}"#);
		assert_eq!(reply(Err("no\nway".to_owned())), r#"{"ok":false,"error":"no\nway"}"#);
		assert!(is_ok(&reply(Ok(None))));
		assert!(!is_ok(&reply(Err(String::new()))));
	}

	#[test]
	fn pick_and_resize_need_two_finite_numbers() {
		for command in ["pick", "resize"] {
			for args in ["NaN 1", "1 inf", "-inf 1", "1e40 2", "1", "1 2 3"] {
				let line = format!("{command} {args}");
				assert!(matches!(Control::parse(&line), Some(Err(_))), "{line}");
			}
		}
		assert_eq!(
			Control::parse("pick -1.5 0"),
			Some(Ok(Control::Pick(stencil_platform::Vec2::new(-1.5, 0.0))))
		);
		assert_eq!(
			Control::parse("resize 1 1"),
			Some(Ok(Control::Resize(stencil_platform::Size::new(1.0, 1.0))))
		);
	}

	#[test]
	fn control_words_parse_with_their_arguments() {
		assert_eq!(
			Control::parse("dump #pal .ck-item"),
			Some(Ok(Control::Dump(Some("#pal .ck-item".to_owned()))))
		);
		assert_eq!(
			Control::parse("pick 3 4.5"),
			Some(Ok(Control::Pick(stencil_platform::Vec2::new(3.0, 4.5))))
		);
		assert_eq!(
			Control::parse("resize 0 10"),
			Some(Err("resize: expected W H (positive)".to_owned()))
		);
		assert_eq!(Control::parse("state now"), Some(Err("state: takes no arguments".to_owned())));
		assert_eq!(Control::parse("perf reset"), Some(Ok(Control::Perf(PerfCmd::Reset))));
		assert_eq!(
			Control::parse("trace start stencil_ui=trace,warn"),
			Some(Ok(Control::Trace(TraceCmd::Start(Some("stencil_ui=trace,warn".to_owned())))))
		);
		assert_eq!(
			Control::parse("trace stop now"),
			Some(Err("trace: expected [start [DIRECTIVES]|stop]".to_owned()))
		);
		assert_eq!(Control::parse("css"), Some(Ok(Control::Css(CssCmd::List))));
		assert_eq!(
			Control::parse("css shell.css"),
			Some(Ok(Control::Css(CssCmd::Drop("shell.css".to_owned()))))
		);
		assert_eq!(
			Control::parse("css patch /tmp/p.css"),
			Some(Ok(Control::Css(CssCmd::Load {
				name: "patch".to_owned(),
				path: PathBuf::from("/tmp/p.css"),
			})))
		);
		assert_eq!(
			Control::parse("css patch /tmp/my styles/p.css"),
			Some(Ok(Control::Css(CssCmd::Load {
				name: "patch".to_owned(),
				path: PathBuf::from("/tmp/my styles/p.css"),
			})))
		);
		assert_eq!(Control::parse("css reload"), Some(Ok(Control::Css(CssCmd::Reload(None)))));
		assert_eq!(
			Control::parse("css reload  /src/my repo "),
			Some(Ok(Control::Css(CssCmd::Reload(Some(PathBuf::from("/src/my repo"))))))
		);
		assert_eq!(Control::parse("click .x"), None);
		// Bare `a11y` inspects; with arguments it is the scenario command.
		assert_eq!(Control::parse(" a11y "), Some(Ok(Control::A11y)));
		assert_eq!(Control::parse("a11y click .x"), None);
	}

	#[cfg(unix)]
	#[test]
	fn ctl_anchors_css_paths_where_it_runs() {
		let cwd = Path::new("/src/my repo");
		assert_eq!(anchored("css reload", cwd), "css reload /src/my repo");
		assert_eq!(anchored("css reload crates", cwd), "css reload /src/my repo/crates");
		assert_eq!(anchored("css reload /elsewhere", cwd), "css reload /elsewhere");
		assert_eq!(anchored("css patch p.css", cwd), "css patch /src/my repo/p.css");
		assert_eq!(anchored("css patch /tmp/p.css", cwd), "css patch /tmp/p.css");
		// Dropping a sheet, listing them and other commands name no path.
		for kept in ["css patch", "css", "shot reload", "tree #x"] {
			assert_eq!(anchored(kept, cwd), kept);
		}
	}
}
