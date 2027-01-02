//! A store has one writer, even when the last pane closes and another
//! opens before Chrome has flushed its cookies and released its lock.
use std::{
	fs,
	io::{self, Write as _},
	path::{Path, PathBuf},
	sync::{Arc, LazyLock, atomic::Ordering},
};

use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use stencil_hash::{HashMap, HashSet};
use stencil_i18n::tr;
use stencil_thread::{Builder, Qos, pool};

use super::{
	Output, Session, input, install,
	pipe::Incoming,
	protocol::{self, Client, Screencast, Stream, Target},
};
use crate::{WebNav, WebProxy, WebViewEvent as Event, webengine::engine::Input};

#[cfg(all(test, feature = "webview-drive"))]
mod tests;

pub(super) type Request = (u64, Command);

pub(super) enum Command {
	Open {
		output:  Output,
		inspect: Option<u64>,
		#[cfg(feature = "webview-drive")]
		policy:  Option<Box<super::drive::Drive>>,
	},
	Close,
	Clear(Result<(), String>),
	Size(u32, u32, f64),
	Focus(bool),
	Visible(bool),
	Mute(bool),
	Load(String),
	Navigate(WebNav),
	Input(Input),
	Dispatch(&'static str, Value),
	Caret(&'static str),
	Chosen {
		session: String,
		request: u64,
		paths:   Vec<PathBuf>,
	},
	#[cfg(feature = "webview-drive")]
	Call(u64, crate::WebCall),
}

struct Running {
	requests: flume::WeakSender<Request>,
	ended:    flume::Receiver<()>,
	proxy:    Option<String>,
}
static RUNNING: LazyLock<Mutex<HashMap<PathBuf, Running>>> = LazyLock::new(Mutex::default);

fn store_key(store: &str) -> String {
	stencil_encoding::hex::encode(&Sha256::digest(store.as_bytes()))
}

fn root(store: &str) -> Result<PathBuf, String> {
	let base = stencil_os::user::Env::current()
		.state_dir(&crate::app_identity().id)
		.ok_or_else(|| tr!("webview.chromium_unavailable").into_owned())?;
	// Profile names are case sensitive even on a case-insensitive volume.
	Ok(base.join("Chromium").join(store_key(store)))
}

pub(super) fn connect(
	id: u64,
	store: Option<&str>,
	family: Option<&str>,
	proxy: Option<WebProxy<'_>>,
) -> Result<flume::Sender<Request>, String> {
	if proxy.is_some_and(|p| !p.user.is_empty()) {
		return Err(tr!("webview.chromium_proxy").into_owned());
	}
	let route = proxy.map(|p| p.url());
	let Some(store) = store else {
		let (tx, rx) = flume::unbounded();
		Builder::new(format!("chrome-private-{id}"), Qos::User)
			.spawn(move || {
				let temp = tempfile::tempdir().map_err(|e| e.to_string());
				let dir = temp
					.as_ref()
					.map(tempfile::TempDir::path)
					.map_err(Clone::clone);
				run(dir, true, route.as_deref(), &rx);
			})
			.map_err(|e| e.to_string())?;
		return Ok(tx);
	};
	let dir = root(family.unwrap_or(store))?.join(store_key(store));
	persistent(&mut RUNNING.lock(), dir, route, false)
}

fn persistent(
	live: &mut HashMap<PathBuf, Running>,
	dir: PathBuf,
	proxy: Option<String>,
	clearing: bool,
) -> Result<flume::Sender<Request>, String> {
	let previous = live.get(&dir);
	if let Some(running) = previous
		&& let Some(tx) = running.requests.upgrade()
	{
		if !clearing && running.proxy != proxy {
			return Err(tr!("webview.chromium_proxy_busy").into_owned());
		}
		return Ok(tx);
	}
	let wait = previous.map(|old| old.ended.clone());
	let (tx, rx) = flume::unbounded();
	let (end, ended) = flume::bounded(0);
	let running =
		Running { requests: tx.downgrade(), ended: ended.clone(), proxy: proxy.clone() };
	let path = dir.clone();
	Builder::new("chrome-profile", Qos::User)
		.spawn(move || {
			if let Some(wait) = wait {
				let _ = wait.recv();
			}
			run(Ok(&path), false, proxy.as_deref(), &rx);
			let mut live = RUNNING.lock();
			if live
				.get(&path)
				.is_some_and(|r| r.ended.same_channel(&ended))
			{
				live.remove(&path);
			}
			drop(end);
		})
		.map_err(|e| e.to_string())?;
	live.insert(dir, running);
	Ok(tx)
}

fn lock_store(dir: &Path) -> std::io::Result<fs::File> {
	let parent = dir.parent().unwrap();
	stencil_os::fs::private_dirs()
		.recursive(true)
		.create(parent)?;
	let lock = stencil_os::fs::open_no_follow(
		&dir.with_extension("lock"),
		stencil_os::fs::private_files()
			.write(true)
			.create(true)
			.truncate(false),
	)?;
	lock.try_lock()?;
	Ok(lock)
}

// One atomic append records a clear for the whole family, including proxy
// stores locked by another process. Each store's lock file length records
// the last clear it finished. Neither file lives inside Chrome's data.
fn record_clear(root: &Path) -> io::Result<()> {
	stencil_os::fs::open_no_follow(
		&root.join(".clears"),
		stencil_os::fs::private_files().create(true).append(true),
	)?
	.write_all(&[0])
}

fn generation(root: &Path) -> io::Result<u64> {
	match fs::metadata(root.join(".clears")) {
		Ok(file) => Ok(file.len()),
		Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
		Err(e) => Err(e),
	}
}

fn collect_stores(root: &Path, dirs: &mut HashSet<PathBuf>) -> io::Result<()> {
	for child in fs::read_dir(root)? {
		let child = child?;
		let name = child.file_name();
		let bytes = name.as_encoded_bytes();
		if bytes.len() == 64 && bytes.iter().all(u8::is_ascii_hexdigit) && child.file_type()?.is_dir()
		{
			dirs.insert(child.path());
		}
	}
	Ok(())
}

pub(super) fn clear(store: &str) {
	let root = match root(store) {
		Ok(root) => root,
		Err(why) => {
			tracing::warn!(%why, "could not clear Chromium data");
			return;
		},
	};
	// Publish before returning, not when the background scan gets a turn:
	// the next open (or process) must already see this request.
	let marked = match record_clear(&root) {
		Ok(()) => Ok(()),
		Err(e) if e.kind() == io::ErrorKind::NotFound => return, // no family yet
		Err(e) => {
			let why = format!("Cannot request Chromium data removal: {e}");
			tracing::warn!(%why, "could not clear Chromium data");
			Err(why)
		},
	};
	pool(Qos::Utility).spawn(move || {
		let mut dirs: HashSet<_> = RUNNING
			.lock()
			.keys()
			.filter(|path| path.starts_with(&root))
			.cloned()
			.collect();
		if marked.is_ok()
			&& let Err(error) = collect_stores(&root, &mut dirs)
		{
			tracing::warn!(%error, "could not list Chromium stores for removal");
		}
		for dir in dirs {
			// Drop the temporary sender under the registry lock. An immediate
			// reopen with a proxy must not join a proxy-less clear-only worker.
			let mut live = RUNNING.lock();
			match persistent(&mut live, dir, None, true) {
				Ok(tx) => {
					if tx.send((0, Command::Clear(marked.clone()))).is_err() {
						tracing::warn!("Chromium worker stopped before clearing data");
					}
				},
				Err(why) => tracing::warn!(%why, "could not clear Chromium data"),
			}
		}
	});
}

#[cfg(test)]
fn store_profile(dir: &Path) -> Profile<'_> {
	Profile {
		dir:     Ok(dir),
		private: false,
		proxy:   None,
		client:  None,
		lock:    None,
		tabs:    HashMap::default(),
	}
}

#[test]
fn a_profile_can_retry_with_another_proxy_once_the_old_window_closes() {
	let dir = tempfile::tempdir().unwrap();
	let path = dir.path().join("profile");
	let proxy = Some("http://localhost:7890".to_owned());
	let mut live = RUNNING.lock();
	let old = persistent(&mut live, path.clone(), None, false).unwrap();
	assert!(persistent(&mut live, path.clone(), proxy.clone(), false).is_err());
	drop(old);
	let new = persistent(&mut live, path.clone(), proxy.clone(), false).unwrap();
	assert!(new.same_channel(&persistent(&mut live, path.clone(), proxy, false).unwrap()));
	assert!(persistent(&mut live, path, None, false).is_err());
}

#[test]
fn locked_clear_survives_the_requester_and_spares_data_written_after_reopen() {
	let family = tempfile::tempdir().unwrap();
	let dir = family.path().join(store_key("work"));
	let cookies = dir.join("Cookies");
	fs::create_dir(&dir).unwrap();
	let owner = lock_store(&dir).unwrap();
	let mut retry = store_profile(&dir);
	assert!(retry.prepare_store().is_err());

	record_clear(family.path()).unwrap();
	assert!(
		store_profile(&dir)
			.command((0, Command::Clear(Ok(()))))
			.is_err()
	);
	// The owner can still flush data after the clearing process exits.
	fs::write(&cookies, b"old").unwrap();
	drop(owner);
	retry.prepare_store().unwrap();
	assert!(!cookies.try_exists().unwrap());

	fs::create_dir(&dir).unwrap();
	fs::write(&cookies, b"new").unwrap();
	retry.command((0, Command::Clear(Ok(())))).unwrap();
	assert_eq!(fs::read(&cookies).unwrap(), b"new");
}

#[test]
fn each_store_finishes_a_family_clear_even_if_an_erase_fails() {
	let family = tempfile::tempdir().unwrap();
	let direct = family.path().join(store_key("direct"));
	let proxied = family.path().join(store_key("proxied"));
	fs::create_dir(&direct).unwrap();
	fs::write(direct.join("Cookies"), b"direct").unwrap();
	fs::write(&proxied, b"not a directory").unwrap();
	let mut running = store_profile(&direct);
	running.prepare_store().unwrap();

	record_clear(family.path()).unwrap();
	running.prepare_store().unwrap();
	assert!(!direct.try_exists().unwrap());
	assert!(
		store_profile(&proxied)
			.command((0, Command::Clear(Ok(()))))
			.is_err()
	);
	fs::remove_file(&proxied).unwrap();
	fs::create_dir(&proxied).unwrap();
	fs::write(proxied.join("Cookies"), b"proxied").unwrap();
	store_profile(&proxied).prepare_store().unwrap();
	assert!(!proxied.try_exists().unwrap());
}

/// One decode in flight and at most one more JPEG, replaced rather than
/// queued. A busy Retina tab mustn't hold up input to the whole profile.
#[derive(Default)]
struct Frames {
	busy:     bool,
	next:     Option<Screencast>,
	painting: bool,
}

impl Frames {
	fn submit(frames: &Arc<Mutex<Self>>, output: &Output, data: Screencast) {
		{
			let mut queue = frames.lock();
			if queue.busy {
				queue.next = Some(data);
				return;
			}
			queue.busy = true;
		}
		Self::decode(frames, output.clone(), data);
	}

	fn decode(frames: &Arc<Mutex<Self>>, output: Output, data: Screencast) {
		let weak = Arc::downgrade(frames);
		pool(Qos::User).spawn(move || {
			let still = data.decode();
			let deliver = output.clone();
			output.post(move |view| {
				// A navigation, disconnect or close retires this stream.
				let Some(frames) = weak.upgrade() else { return };
				let (next, painted) = {
					let mut queue = frames.lock();
					queue.busy = queue.next.is_some();
					(queue.next.take(), still.is_some() && std::mem::take(&mut queue.painting))
				};
				if let Some(data) = next {
					Self::decode(&frames, deliver, data);
				}
				if let Some(still) = still {
					(view.sink.frame)(super::Frame::Still(still));
					if painted {
						(view.report)(Event::Painted);
					}
				}
			});
		});
	}
}

#[cfg(feature = "webview-drive")]
struct Pending {
	id:   u64,
	call: u64,
	work: super::drive::Work,
}

struct Chooser {
	session:  String,
	driven:   bool,
	request:  u64,
	node:     i64,
	frame:    String,
	multiple: bool,
}

/// An iframe hosted in another renderer has a separate CDP session.
pub(super) struct Child {
	pub target:    Target,
	#[cfg(feature = "webview-drive")]
	pub documents: super::drive::Documents,
}

struct Tab {
	output:          Output,
	inspect:         Option<u64>,
	target:          Option<Target>,
	url:             String,
	layout:          (u32, u32, f64),
	visible:         bool,
	stream:          Stream,
	focused:         bool,
	muted:           bool,
	frames:          Arc<Mutex<Frames>>,
	history:         (bool, bool),
	history_request: Option<u64>,
	navigation:      Option<u64>,
	failed:          bool,
	#[cfg(feature = "webview-drive")]
	pending:         Vec<Pending>,
	world:           Option<String>,
	caret:           Option<u64>,
	chooser:         Option<Chooser>,
	picker:          Option<(String, i64)>,
	picker_shot:     Option<u64>,
	#[cfg(feature = "webview-drive")]
	drive:           super::drive::Drive,
	#[cfg(not(feature = "webview-drive"))]
	children:        Vec<Child>,
}

impl Tab {
	fn new(output: Output, inspect: Option<u64>) -> Self {
		Self {
			output,
			inspect,
			target: None,
			url: String::new(),
			layout: (800, 600, 1.0),
			visible: true,
			stream: Stream::Off,
			focused: false,
			muted: false,
			frames: Arc::default(),
			history: (false, false),
			history_request: None,
			navigation: None,
			failed: false,
			#[cfg(feature = "webview-drive")]
			pending: Vec::new(),
			world: None,
			caret: None,
			chooser: None,
			picker: None,
			picker_shot: None,
			#[cfg(feature = "webview-drive")]
			drive: super::drive::Drive::default(),
			#[cfg(not(feature = "webview-drive"))]
			children: Vec::new(),
		}
	}

	const fn children(&mut self) -> &mut Vec<Child> {
		#[cfg(feature = "webview-drive")]
		return &mut self.drive.children;
		#[cfg(not(feature = "webview-drive"))]
		return &mut self.children;
	}

	fn owns_child(&self, session: &str) -> bool {
		#[cfg(feature = "webview-drive")]
		let children = &self.drive.children;
		#[cfg(not(feature = "webview-drive"))]
		let children = &self.children;
		children.iter().any(|child| child.target.session == session)
	}

	/// Intercept file inputs even if this tab never receives an automation
	/// call. Install any document-start policy before releasing the frame.
	fn attached(&mut self, client: &mut Client, params: &Value) -> Result<(), String> {
		let target = Target {
			id:      params["targetInfo"]["targetId"]
				.as_str()
				.ok_or("missing child target")?
				.into(),
			session: params["sessionId"]
				.as_str()
				.ok_or("missing child session")?
				.into(),
		};
		let mut cdp = Session {
			client,
			target: &target,
			#[cfg(feature = "webview-drive")]
			focused: false,
		};
		let setup = (|| -> Result<_, String> {
			cdp.send("Page.enable", json!({}))?;
			cdp.send("Page.setInterceptFileChooserDialog", json!({"enabled":true}))?;
			cdp.send("Runtime.enable", json!({}))?;
			cdp.watch_frames()?;
			cdp.client.install_select(&target.session)?;
			cdp.client.install_bridge(&target.session)?;
			cdp.client.set_agent(&target.session, None)?;
			#[cfg(feature = "webview-drive")]
			return self.drive.prepare_child(&mut cdp);
			#[cfg(not(feature = "webview-drive"))]
			Ok(())
		})();
		if params["waitingForDebugger"] == true {
			cdp.post("Runtime.runIfWaitingForDebugger", json!({}))?;
		}
		#[cfg(feature = "webview-drive")]
		let documents = setup?;
		#[cfg(not(feature = "webview-drive"))]
		setup?;
		self.children().push(Child {
			target,
			#[cfg(feature = "webview-drive")]
			documents,
		});
		Ok(())
	}

	fn retired(&mut self, id: Option<&str>, session: Option<&str>) {
		#[cfg(feature = "webview-drive")]
		let held = self.drive.has_chooser();
		self.children().retain(|c| !c.target.matches(id, session));
		if let Some((owner, _)) = &self.picker
			&& self.target.as_ref().is_none_or(|t| t.session != *owner)
			&& !self.owns_child(owner)
		{
			self.picker = None;
			self.picker_shot = None;
		}
		#[cfg(feature = "webview-drive")]
		if held && !self.drive.has_chooser() {
			self
				.output
				.report(Event::Page(crate::WebPageEvent::ChooserClosed));
		}
		if let Some(c) = &self.chooser
			&& self.target.as_ref().is_none_or(|t| t.session != c.session)
			&& !self.owns_child(&c.session)
		{
			self.chooser = None;
		}
	}

	fn clear_document(&mut self) {
		self.world = None;
		self.chooser = None;
		self.picker = None;
		self.picker_shot = None;
		if self.caret.take().is_some() {
			self.output.caret(None);
		}
	}

	fn detach(&mut self) {
		self.clear_document();
		self.target = None;
		#[cfg(not(feature = "webview-drive"))]
		self.children.clear();
		self.stream = Stream::Off;
		self.navigation = None;
		self.frames = Arc::default();
		self
			.output
			.post(|view| (view.sink.frame)(super::Frame::Clear));
		self.history = (false, false);
		self.history_request = None;
		self.failed = false;
		#[cfg(feature = "webview-drive")]
		{
			if self.drive.has_chooser() {
				self
					.output
					.report(Event::Page(crate::WebPageEvent::ChooserClosed));
			}
			self.drive.detach();
			for pending in self.pending.drain(..) {
				self.output.report(Event::Answer {
					call:   pending.call,
					result: Err(tr!("webview.crashed").into_owned()),
				});
			}
		}
	}

	fn fail(&self, why: String) {
		self.output.report(Event::Failed(why));
	}

	fn configure(&mut self, client: &mut Client, target: &Target) -> Result<(), String> {
		if self.muted {
			client.mute(&target.id, true)?;
		}
		let mut cdp = Session {
			client,
			target,
			#[cfg(feature = "webview-drive")]
			focused: self.focused,
		};
		cdp.size(self.layout)?;
		if self.visible {
			self.stream = cdp.present(true)?;
		}
		if self.focused {
			cdp.post("Emulation.setFocusEmulationEnabled", json!({"enabled":true}))?;
		}
		if self.inspect.is_none() {
			cdp.watch_frames()?;
		}
		#[cfg(feature = "webview-drive")]
		self.drive.restore(&mut cdp)?;
		if self.inspect.is_none() && !self.url.is_empty() {
			self.navigation = Some(cdp.post("Page.navigate", json!({"url":self.url}))?);
		}
		Ok(())
	}

	#[cfg(feature = "webview-drive")]
	fn reply(&mut self, call: u64, reply: Result<super::drive::Reply, String>) {
		use super::drive::Reply;
		let result = match reply {
			Ok(Reply::Waiting { id, work }) => {
				self.pending.push(Pending { id, call, work });
				return;
			},
			Ok(Reply::Now(answer)) => Ok(answer),
			Err(why) => Err(why),
		};
		self.output.report(Event::Answer { call, result });
	}

	fn command(&mut self, client: &mut Client, cmd: Command) -> Result<(), String> {
		let Some(target) = &self.target else {
			return Err("Chromium tab is closed".into());
		};
		let mut cdp = Session {
			client,
			target,
			#[cfg(feature = "webview-drive")]
			focused: self.focused,
		};
		match cmd {
			Command::Load(url) => {
				self.url = url;
				self.navigation = Some(cdp.post("Page.navigate", json!({"url":self.url}))?);
			},
			Command::Navigate(WebNav::Reload) => {
				cdp.post("Page.reload", json!({}))?;
			},
			Command::Navigate(WebNav::Stop) => {
				cdp.post("Page.stopLoading", json!({}))?;
			},
			Command::Navigate(nav) => {
				let history = cdp.send("Page.getNavigationHistory", json!({}))?;
				if let Some(index) = history["currentIndex"].as_u64() {
					let offset = if nav == WebNav::Back { -1 } else { 1 };
					if let Some(index) = index.checked_add_signed(offset)
						&& let Some(entry) = history["entries"][index as usize]["id"].as_i64()
					{
						cdp.post("Page.navigateToHistoryEntry", json!({"entryId":entry}))?;
					}
				}
			},
			Command::Size(w, h, scale) => {
				self.layout = (w, h, scale);
				cdp.size(self.layout)?;
			},
			Command::Visible(value) => {
				if self.visible != value {
					self.visible = value;
					self.stream = cdp.present(value)?;
				}
			},
			Command::Focus(value) => {
				self.focused = value;
				if value {
					cdp.post("Page.bringToFront", json!({}))?;
				}
				cdp.post("Emulation.setFocusEmulationEnabled", json!({"enabled":value}))?;
			},
			Command::Mute(value) => {
				if self.muted != value {
					cdp.client.mute(&target.id, value)?;
					self.muted = value;
				}
			},
			Command::Input(event) => {
				if let Some((method, params)) = input::event(&event, self.layout.2) {
					cdp.post(method, params)?;
				}
			},
			Command::Dispatch(method, params) => {
				cdp.post(method, params)?;
			},
			Command::Caret(body) => {
				if let Some(world) = &self.world {
					self.caret = Some(cdp.post(
						"Runtime.evaluate",
						json!({
							"uniqueContextId":world, "expression":format!("(() => {{ {body} }})()"), "returnByValue":true
						}),
					)?);
				} else {
					self.output.caret(None);
				}
			},
			Command::Chosen { session, request, paths } => {
				if let Some(chooser) = self
					.chooser
					.take_if(|c| c.request == request && c.session == session)
					&& !paths.is_empty()
				{
					cdp.client.post(
						Some(&session),
						"DOM.setFileInputFiles",
						json!({"backendNodeId":chooser.node,"files":paths}),
					)?;
				}
			},
			#[cfg(feature = "webview-drive")]
			Command::Call(call, op) => {
				let reply = super::drive::call(&mut self.drive, &mut cdp, op, self.world.as_deref());
				self.reply(call, reply);
			},
			Command::Open { .. } | Command::Clear(_) | Command::Close => {
				unreachable!("profile command")
			},
		}
		Ok(())
	}

	fn update_history(&mut self, history: &Value) {
		let Some(index) = history["currentIndex"].as_u64() else {
			return;
		};
		let entries = history["entries"].as_array().map_or(&[][..], Vec::as_slice);
		let back = index > 1
			|| index == 1
				&& entries
					.first()
					.is_some_and(|entry| entry["url"] != "about:blank");
		let forward = index as usize + 1 < entries.len();
		self.history = (back, forward);
		self.output.report(Event::History { back, forward });
	}

	/// Backend node ids only identify an input in the originating renderer.
	fn chooser_event(
		&mut self,
		client: &mut Client,
		session: &str,
		method: &str,
		p: &Value,
	) -> Result<(), String> {
		if method == "Page.fileChooserOpened" {
			#[cfg(feature = "webview-drive")]
			let driven = self.drive.dialogs;
			#[cfg(not(feature = "webview-drive"))]
			let driven = false;
			if (driven || self.visible)
				&& let Some(node) = p["backendNodeId"].as_i64()
				&& let Some(frame) = p["frameId"].as_str()
			{
				let request =
					client.post(Some(session), "DOM.describeNode", json!({"backendNodeId":node}))?;
				self.chooser = Some(Chooser {
					session: session.to_owned(),
					driven,
					request,
					node,
					frame: frame.to_owned(),
					multiple: p["mode"] == "selectMultiple",
				});
			}
		} else if self.chooser.as_ref().is_some_and(|c| match method {
			"Page.frameDetached" => p["frameId"] == c.frame,
			"Page.frameNavigated" => p["frame"]["id"] == c.frame,
			"Runtime.executionContextsCleared" => c.session == session,
			_ => false,
		}) {
			self.chooser = None;
		}
		Ok(())
	}

	/// Context ids are local to a CDP session. A cross-site frame owns its
	/// picker, but only the top-level compositor can capture the widget.
	fn bridge(
		&mut self,
		client: &mut Client,
		session: &str,
		method: &str,
		p: &Value,
	) -> Result<(), String> {
		let owns = self.picker.as_ref().is_some_and(|(owner, id)| {
			owner == session
				&& (method == "Runtime.executionContextsCleared" || p["executionContextId"] == *id)
		});
		if owns
			&& matches!(
				method,
				"Runtime.executionContextDestroyed" | "Runtime.executionContextsCleared"
			) {
			self.picker = None;
			self.picker_shot = None;
		}
		if method == "Runtime.bindingCalled"
			&& let Some(open) = protocol::binding(&self.output, p, self.history)
			&& let Some(context) = p["executionContextId"].as_i64()
			&& (open || owns)
		{
			if !open {
				self.picker = None;
			} else if !owns {
				self.picker = Some((session.to_owned(), context));
			}
			// Coalesce snapshots while open. Always capture dismissal.
			if self.visible
				&& (!open || self.picker_shot.is_none())
				&& let Some(target) = &self.target
			{
				self.picker_shot = Some(client.post(
					Some(&target.session),
					"Page.captureScreenshot",
					json!({"format":"jpeg","quality":94}),
				)?);
			}
		}
		Ok(())
	}

	fn event(&mut self, client: &mut Client, method: &str, p: &mut Value) -> Result<(), String> {
		if method == "Runtime.executionContextsCleared"
			|| (method == "Runtime.executionContextDestroyed"
				&& self
					.world
					.as_deref()
					.is_some_and(|id| p["executionContextUniqueId"] == id))
		{
			self.clear_document();
		}
		let Some(target) = self.target.as_ref() else {
			return Ok(());
		};
		let mut cdp = Session {
			client,
			target,
			#[cfg(feature = "webview-drive")]
			focused: self.focused,
		};
		match method {
			"Page.screencastFrame" => {
				if let Some(data) = cdp.frame(p, self.layout, &mut self.stream)?
					&& self.picker.is_none()
				{
					Frames::submit(&self.frames, &self.output, data);
				}
			},
			"Page.frameStartedLoading" if p["frameId"] == target.id => {
				self.failed = false;
				self.output.report(Event::Progress(0.1));
			},
			"Page.frameStoppedLoading" if p["frameId"] == target.id => {
				if self.failed {
					// Chromium's error document isn't an active page yet at
					// frameNavigated. Its history is available after the swap.
					self.history_request = Some(cdp.post("Page.getNavigationHistory", json!({}))?);
				} else {
					self.output.report(Event::Progress(1.0));
				}
			},
			"Page.domContentEventFired" if !self.failed => self.output.report(Event::Progress(0.75)),
			"Page.frameNavigated" | "Page.navigatedWithinDocument" => {
				let frame = &p["frame"];
				let url = if method == "Page.frameNavigated" {
					if frame["parentId"].is_string() {
						return Ok(());
					}
					self.frames = Arc::new(Mutex::new(Frames { painting: true, ..Frames::default() }));
					if self.visible && self.stream == Stream::Off {
						self.stream = cdp.present(true)?;
					}
					if let Some(url) = frame["unreachableUrl"].as_str() {
						Some(url.to_owned())
					} else {
						frame["url"].as_str().map(|url| {
							format!("{url}{}", frame["urlFragment"].as_str().unwrap_or_default())
						})
					}
				} else if p["frameId"] == target.id {
					p["url"].as_str().map(str::to_owned)
				} else {
					None
				};
				if let Some(url) = url {
					self.url = url;
					self.output.report(Event::Url(self.url.clone()));
					// A link click has no Page.navigate reply with an errorText.
					if frame["unreachableUrl"].is_string() && !self.failed {
						self.failed = true;
						self.fail(tr!("web_error.not_loaded").into_owned());
					}
					// A renderer swap can retire the old page before the reply.
					// Only the newest navigation owns the toolbar's history.
					self.history_request = if self.failed {
						None
					} else {
						Some(cdp.post("Page.getNavigationHistory", json!({}))?)
					};
				}
			},
			"Runtime.executionContextCreated" => {
				let context = &p["context"];
				if context["name"] == protocol::WORLD && context["auxData"]["frameId"] == target.id {
					self.world = context["uniqueId"].as_str().map(str::to_owned);
				}
			},
			"Page.windowOpen" => {
				if let Some(url) = p["url"].as_str().filter(|url| !url.is_empty()) {
					self.output.report(Event::NewWindow(url.to_owned()));
				}
			},
			"Page.javascriptDialogOpening" => {
				#[cfg(feature = "webview-drive")]
				if self.drive.dialogs {
					return Ok(());
				}
				// Dismissing a beforeunload prompt cancels the user's navigation.
				cdp.post("Page.handleJavaScriptDialog", json!({"accept":p["type"] == "beforeunload"}))?;
			},
			_ => {},
		}
		Ok(())
	}
}

struct Profile<'a> {
	dir:     Result<&'a Path, String>,
	private: bool,
	proxy:   Option<&'a str>,
	client:  Option<Client>,
	// Drop Chrome (and flush its cookies) before releasing the store.
	lock:    Option<fs::File>,
	tabs:    HashMap<u64, Tab>,
}

impl Profile<'_> {
	fn prepare_store(&mut self) -> Result<bool, String> {
		if self.private {
			return Ok(false);
		}
		let dir = *self.dir.as_ref().map_err(Clone::clone)?;
		// Cache ownership, never a failure: Reload can retry after another
		// process releases this store.
		if self.lock.is_none() {
			self.lock =
				Some(lock_store(dir).map_err(|e| format!("Cannot open Chromium profile: {e}"))?);
		}
		self
			.remove_pending(dir)
			.map_err(|e| format!("Cannot clear Chromium data: {e}"))
	}

	fn remove_pending(&mut self, dir: &Path) -> io::Result<bool> {
		let lock = self.lock.as_ref().unwrap();
		let root = dir.parent().unwrap();
		let requested = generation(root)?;
		if lock.metadata()?.len() == requested {
			return Ok(false);
		}
		self.client = None;
		for tab in self.tabs.values_mut() {
			tab.detach();
		}
		if let Err(e) = fs::remove_dir_all(dir)
			&& e.kind() != io::ErrorKind::NotFound
		{
			return Err(e);
		}
		// No writer can create new data until we restart Chrome. This also
		// covers clears requested while it was stopping or we were erasing.
		lock.set_len(generation(root)?)?;
		Ok(true)
	}

	fn refresh_store(&mut self, id: u64, marked: Result<(), String>) -> Result<bool, String> {
		let erased = marked
			.and_then(|()| self.prepare_store())
			.inspect_err(|why| {
				// The command loop reports to the requesting view, or logs a
				// background clear (id 0). The other views share this failure.
				for (&other, tab) in &self.tabs {
					if other != id {
						tab.fail(why.clone());
					}
				}
			})?;
		if erased {
			let mut ids: Vec<_> = self.tabs.keys().copied().collect();
			ids.sort_unstable();
			for id in ids {
				if let Err(why) = self.attach_current(id) {
					self.tabs[&id].fail(why);
				}
			}
		}
		Ok(erased)
	}

	fn attach(&mut self, id: u64) -> Result<(), String> {
		// A different process may have cleared an already running profile.
		if self.refresh_store(id, Ok(()))? {
			return Ok(());
		}
		self.attach_current(id)
	}

	fn attach_current(&mut self, id: u64) -> Result<(), String> {
		if self.client.is_none() {
			let dir = *self.dir.as_ref().map_err(Clone::clone)?;
			let output = &self.tabs[&id].output;
			// A reload after an installation failure can start setup again.
			output.post(|view| view.waiting.set(true));
			let exe = install::ensure()?;
			if self.tabs[&id].output.closed.load(Ordering::Acquire) {
				return Ok(());
			}
			// A clear may have arrived during a long install. No targets
			// have been attached to this browser yet.
			self.prepare_store()?;
			stencil_os::fs::private_dirs()
				.recursive(true)
				.create(dir)
				.map_err(|e| e.to_string())?;
			self.client = Some(Client::new(&exe, dir, self.proxy, self.private)?);
		}
		let parent = self.tabs[&id]
			.inspect
			.map(|parent| {
				self
					.tabs
					.get(&parent)
					.and_then(|tab| tab.target.as_ref())
					.map(|t| t.id.clone())
					.ok_or("The inspected page closed")
			})
			.transpose()?;
		let client = self.client.as_mut().unwrap();
		let target = client.open(parent.as_deref())?;
		let tab = self.tabs.get_mut(&id).unwrap();
		if let Err(why) = tab.configure(client, &target) {
			tab.detach();
			let _ = client.post(None, "Target.closeTarget", json!({"targetId":target.id}));
			return Err(why);
		}
		tab.target = Some(target);
		Ok(())
	}

	fn command(&mut self, (id, cmd): Request) -> Result<(), String> {
		match cmd {
			Command::Open {
				output,
				inspect,
				#[cfg(feature = "webview-drive")]
				policy,
			} => {
				if output.closed.load(Ordering::Acquire) {
					return Ok(());
				}
				self.tabs.insert(id, Tab::new(output, inspect));
				#[cfg(feature = "webview-drive")]
				if let Some(policy) = policy {
					self.tabs.get_mut(&id).unwrap().drive = *policy;
				}
				return self.attach(id);
			},
			Command::Close => {
				if let Some(tab) = self.tabs.remove(&id)
					&& let Some(target) = tab.target
					&& let Some(client) = self.client.as_mut()
				{
					client.post(None, "Target.closeTarget", json!({"targetId":target.id}))?;
				}
				return Ok(());
			},
			Command::Clear(marked) => {
				self.refresh_store(id, marked)?;
				return Ok(());
			},
			_ => {},
		}
		let Some(tab) = self.tabs.get_mut(&id) else {
			return Ok(());
		};
		if tab.output.closed.load(Ordering::Acquire) {
			return Ok(());
		}
		if tab.target.is_none() {
			match cmd {
				Command::Load(url) => {
					let retry = !tab.url.is_empty();
					tab.url = url;
					if !retry {
						return Ok(());
					}
					install::retry();
					return self.attach(id);
				},
				Command::Navigate(WebNav::Reload) => {
					install::retry();
					return self.attach(id);
				},
				Command::Size(w, h, s) => tab.layout = (w, h, s),
				Command::Visible(on) => tab.visible = on,
				Command::Mute(on) => tab.muted = on,
				Command::Focus(on) => tab.focused = on,
				Command::Caret(_) => tab.output.caret(None),
				#[cfg(feature = "webview-drive")]
				Command::Call(call, op) => {
					let result = tab.drive.configure_detached(op);
					tab.output.report(Event::Answer { call, result });
				},
				_ => {},
			}
			return Ok(());
		}
		tab.command(self.client.as_mut().ok_or("Chrome exited")?, cmd)
	}

	fn message(&mut self, mut value: Value) -> Result<(), String> {
		let Some(client) = self.client.as_mut() else {
			return Ok(());
		};
		if let Some(id) = value["id"].as_u64() {
			for tab in self.tabs.values_mut() {
				if tab.history_request == Some(id) {
					tab.history_request = None;
					tab.update_history(&value["result"]);
					break;
				}
				if tab.navigation == Some(id) {
					tab.navigation = None;
					if let Some(why) = value["result"]["errorText"]
						.as_str()
						.or_else(|| value["error"]["message"].as_str())
						&& why != "net::ERR_ABORTED"
					{
						tab.failed = true;
						tab.fail(why.to_owned());
					}
					break;
				}
				if tab.caret == Some(id) {
					tab.caret = None;
					tab.output.caret(
						value["result"]["result"]["value"]
							.as_str()
							.map(str::to_owned),
					);
					break;
				}
				if tab.picker_shot == Some(id) {
					tab.picker_shot = None;
					if tab.visible
						&& let Some(data) = Screencast::picker(&mut value["result"], tab.layout)
					{
						Frames::submit(&tab.frames, &tab.output, data);
					}
					break;
				}
				let Some(target) = &tab.target else { continue };
				if let Some(chooser) = tab.chooser.take_if(|c| c.request == id) {
					let node = &value["result"]["node"];
					if node["backendNodeId"] != chooser.node {
						break;
					}
					let directories = node["attributes"]
						.as_array()
						.is_some_and(|list| list.iter().step_by(2).any(|a| a == "webkitdirectory"));
					if chooser.driven {
						#[cfg(feature = "webview-drive")]
						if tab.drive.dialogs
							&& tab.drive.hold_chooser(
								&chooser.session,
								&target.session,
								chooser.frame,
								chooser.node,
							) {
							tab.output.report(Event::Page(crate::WebPageEvent::Chooser {
								multiple: chooser.multiple,
								directories,
							}));
						}
					} else if tab.visible {
						tab.output
							.choose(chooser.session.clone(), id, chooser.multiple, directories);
						tab.chooser = Some(chooser);
					}
					break;
				}
				#[cfg(feature = "webview-drive")]
				if let Some(index) = tab.pending.iter().position(|p| p.work.accepts(p.id, id)) {
					let Pending { id: first, call, work } = tab.pending.swap_remove(index);
					let mut cdp = Session { client, target, focused: tab.focused };
					let files = matches!(work, super::drive::Work::Files);
					let reply = work.finish(&mut cdp, first, &mut value);
					if files && reply.is_err() && !tab.drive.has_chooser() {
						tab.output
							.report(Event::Page(crate::WebPageEvent::ChooserClosed));
					}
					tab.reply(call, reply);
					break;
				}
			}
			return Ok(());
		}
		let mut params = value["params"].take();
		let method = value["method"].as_str().unwrap_or_default();
		let session = value["sessionId"].as_str();
		let retired = match method {
			"Target.targetDestroyed" | "Target.targetCrashed" => {
				Some((params["targetId"].as_str(), None))
			},
			"Target.detachedFromTarget" => Some((None, params["sessionId"].as_str())),
			"Inspector.detached" | "Inspector.targetCrashed" => Some((None, session)),
			_ => None,
		};
		if let Some((id, session)) = retired {
			client.retired(id, session);
			for tab in self.tabs.values_mut() {
				tab.retired(id, session);
			}
			if let Some(tab) = self.tabs.values_mut().find(|tab| {
				tab.target
					.as_ref()
					.is_some_and(|target| target.matches(id, session))
			}) {
				if method != "Target.targetDestroyed"
					&& let Some(target) = &tab.target
				{
					let _ = client.post(None, "Target.closeTarget", json!({"targetId":target.id}));
				}
				tab.detach();
				tab.output
					.report(Event::Gone(tr!("webview.crashed").into_owned()));
			}
			return Ok(());
		}
		if let Some(session) = session {
			let main = |tab: &Tab| tab.target.as_ref().is_some_and(|v| v.session == session);
			let Some(tab) = self
				.tabs
				.values_mut()
				.find(|t| main(t) || t.owns_child(session))
			else {
				return Ok(());
			};
			if method == "Target.attachedToTarget" {
				return tab.attached(client, &params);
			}
			tab.chooser_event(client, session, method, &params)?;
			tab.bridge(client, session, method, &params)?;
			#[cfg(feature = "webview-drive")]
			{
				let held = matches!(
					method,
					"Page.frameDetached" | "Page.frameNavigated" | "Runtime.executionContextsCleared"
				) && tab.drive.has_chooser();
				let event = if main(tab) {
					tab.drive.event(method, &params)
				} else {
					tab.drive.child_event(session, method, &params)
				};
				if held && !tab.drive.has_chooser() {
					tab.output
						.report(Event::Page(crate::WebPageEvent::ChooserClosed));
				}
				if let Some(page) = event {
					tab.output.report(Event::Page(page));
				}
			}
			if main(tab) {
				tab.event(client, method, &mut params)?;
			}
		} else {
			let info = &params["targetInfo"];
			if method == "Target.targetInfoChanged"
				&& let Some(tab) = self
					.tabs
					.values()
					.find(|t| t.target.as_ref().is_some_and(|v| info["targetId"] == v.id))
				&& let Some(title) = info["title"].as_str()
			{
				tab.output.report(Event::Title(title.to_owned()));
			}
			// New windows are opened by the application from Page.windowOpen.
			if method == "Target.targetCreated"
				&& info["openerId"].is_string()
				&& info["type"] == "page"
				&& !self
					.tabs
					.values()
					.any(|t| t.target.as_ref().is_some_and(|v| info["targetId"] == v.id))
			{
				client.post(None, "Target.closeTarget", json!({"targetId":info["targetId"]}))?;
			}
		}
		Ok(())
	}
}

fn run(
	dir: Result<&Path, String>,
	private: bool,
	proxy: Option<&str>,
	requests: &flume::Receiver<Request>,
) {
	let mut profile =
		Profile { dir, private, proxy, client: None, lock: None, tabs: HashMap::default() };
	loop {
		let item = if let Some(client) = &mut profile.client {
			if let Some(message) = client.pending.pop_front() {
				Err(Incoming::Message(message))
			} else {
				flume::Selector::new()
					.recv(requests, |r| Ok(r.ok()))
					.recv(&client.incoming, |r| {
						Err(r.unwrap_or_else(|_| Incoming::Closed("Chrome exited".into())))
					})
					.wait()
			}
		} else {
			Ok(requests.recv().ok())
		};
		match item {
			Ok(None) => return,
			Ok(Some(request)) => {
				let id = request.0;
				if let Err(why) = profile.command(request) {
					if let Some(tab) = profile.tabs.get(&id) {
						tab.fail(why);
					} else {
						tracing::warn!(%why,"Chromium profile command failed");
					}
				}
			},
			Err(Incoming::Message(value)) => {
				if let Err(why) = profile.message(value) {
					tracing::debug!(%why,"Chromium event failed");
				}
			},
			Err(Incoming::Closed(why)) => {
				profile.client = None;
				for tab in profile.tabs.values_mut() {
					tab.detach();
					tab.output.report(Event::Gone(why.clone()));
				}
			},
		}
	}
}
