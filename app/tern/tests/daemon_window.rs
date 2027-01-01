//! A window on a daemon in this process, which may have restored unsaved text:
//! what the tests of such text share.
#![cfg(all(unix, hosts))]

use std::{
	io::{self, Read as _, Write as _},
	net::Shutdown,
	os::unix::net::{UnixListener, UnixStream},
	path::{Path, PathBuf},
	sync::Arc,
	thread,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use stencil_editor::Load;
use stencil_textbuf::ChangeSet;
use stencil_window::{
	Doc,
	system::{DialogResult, answer_dialog},
};
use tern::{
	daemon::{
		client::{Client, Welcome},
		private_socket, serve,
	},
	files::{
		client::{FileEvent, Files},
		hub::Hub,
	},
	session::{Session, hosts::LOCAL},
	settings::{CONFIG_DIR_ENV, ConfirmClose, Settings},
	view::{
		Tern,
		file::{self, FileRef, Open, Where},
		notebook,
	},
};

/// Calls `step` until it answers.
pub fn until<T>(what: &str, mut step: impl FnMut() -> Option<T>) -> T {
	let deadline = Instant::now() + Duration::from_secs(20);
	loop {
		if let Some(answer) = step() {
			return answer;
		}
		assert!(Instant::now() < deadline, "gave up waiting for {what}");
		thread::sleep(Duration::from_millis(2));
	}
}

/// A notebook of one cell.
pub fn cell(source: &str) -> String {
	serde_json::json!({
		"cells": [{
			"cell_type": "markdown", "id": "one", "metadata": {}, "source": [source],
		}],
		"metadata": {}, "nbformat": 4, "nbformat_minor": 5,
	})
	.to_string()
}

/// A file as its hub has it.
pub struct Held {
	pub doc:     u64,
	pub version: u64,
	pub text:    String,
}

/// Opens `path` through `files` and waits for its text.
pub fn read(files: &mut Files, path: &Path) -> Held {
	let doc = files.open(&FileRef::local(path), true);
	let mut held = Held { doc, version: 0, text: String::new() };
	until("the file", || {
		let mut loaded = false;
		for event in files.poll() {
			match event {
				FileEvent::Meta { doc: d, version, .. } if d == doc => held.version = version,
				FileEvent::Chunk { doc: d, text, .. } if d == doc => {
					held.text.push_str(&text.to_string());
				},
				FileEvent::Loaded { doc: d } => loaded |= d == doc,
				_ => {},
			}
		}
		loaded.then_some(())
	});
	held
}

/// Changes `doc` through `files` and waits until its hub has the change.
pub fn edit(files: &mut Files, doc: u64, changes: &ChangeSet) {
	files.edit(doc, changes);
	until("the change", || {
		files
			.poll()
			.any(|e| matches!(e, FileEvent::Edited { ack: true, .. }))
			.then_some(())
	});
}

/// Writes `saved` to `path` (`None`: it is not on disk) and leaves `unsaved`
/// over it in `journals`, as a daemon that stopped does.
pub fn leave_unsaved(journals: &Path, path: &Path, saved: Option<&str>, unsaved: &str) {
	if let Some(saved) = saved {
		std::fs::write(path, saved).expect("the file");
	}
	let hub = Arc::new(Hub::start(Some(journals.to_path_buf())).expect("a hub"));
	let mut files = Files::new();
	files.in_process(LOCAL, &hub);
	let Held { doc, text, .. } = read(&mut files, path);
	edit(&mut files, doc, &ChangeSet::replace(text.len(), 0..text.len(), unsaved));
	// Stopping, the hub journals what is unsaved before its thread ends.
}

/// A daemon in this process. Dropped, it stops, before the test's folder goes.
pub struct Daemon {
	pub socket: PathBuf,
	thread:     Option<thread::JoinHandle<std::io::Result<()>>>,
}

impl Daemon {
	fn start(socket: PathBuf) -> Self {
		let served = socket.clone();
		let thread = stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
			.spawn(move || serve(&served))
			.expect("daemon thread");
		Self { socket, thread: Some(thread) }
	}

	/// The files of another window on it.
	pub fn files(&self) -> (Client, Files) {
		let (client, _) = Client::connect_to(&self.socket).expect("another window");
		let mut files = Files::new();
		files.connect(LOCAL, &client);
		(client, files)
	}

	/// A client of it as of a machine far away: what it says takes a while to
	/// arrive.
	pub fn far(&self) -> (Client, Welcome) {
		let socket = self.socket.with_added_extension("far");
		let listener = UnixListener::bind(&socket).expect("the far socket");
		let near = self.socket.clone();
		stencil_thread::Builder::new("tern-test-far", stencil_thread::Qos::User)
			.spawn(move || {
				let (mut window, _) = listener.accept().expect("the window");
				let mut daemon = UnixStream::connect(near).expect("the daemon");
				let mut asks = window.try_clone().expect("its other half");
				let mut asked = daemon.try_clone().expect("its other half");
				stencil_thread::Builder::new("tern-test-asks", stencil_thread::Qos::User)
					.spawn(move || {
						io::copy(&mut asks, &mut asked).ok();
						asked.shutdown(Shutdown::Both).ok();
					})
					.expect("a thread");
				let mut said = vec![0; 1 << 16];
				while let Ok(n @ 1..) = daemon.read(&mut said) {
					thread::sleep(Duration::from_millis(50));
					if window.write_all(&said[..n]).is_err() {
						break;
					}
				}
				window.shutdown(Shutdown::Both).ok();
			})
			.expect("a thread");
		Client::connect_to(&socket).expect("the far daemon")
	}
}

/// Holds the removal a window asks a daemon for ([`Daemon::holding`]).
pub struct Removal {
	/// Hears that it was asked.
	pub asked: flume::Receiver<()>,
	/// Lets it go on; dropped, the connection ends without it.
	pub go:    flume::Sender<()>,
}

impl Daemon {
	/// A client of it as of another machine, which gets the first request to
	/// remove a notebook only once the test lets it.
	pub fn holding(&self) -> ((Client, Welcome), Removal) {
		let socket = self.socket.with_added_extension("holding");
		let listener = UnixListener::bind(&socket).expect("the socket");
		let near = self.socket.clone();
		let (tell, asked) = flume::unbounded();
		let (go, wait) = flume::unbounded::<()>();
		stencil_thread::Builder::new("tern-test-holding", stencil_thread::Qos::User)
			.spawn(move || {
				let (mut window, _) = listener.accept().expect("the window");
				let daemon = UnixStream::connect(near).expect("the daemon");
				let mut said = daemon.try_clone().expect("its other half");
				let daemon = Arc::new(Mutex::new(daemon));
				let mut wait = Some(wait);
				let mut hears = window.try_clone().expect("its other half");
				stencil_thread::Builder::new("tern-test-says", stencil_thread::Qos::User)
					.spawn(move || {
						io::copy(&mut said, &mut hears).ok();
						hears.shutdown(Shutdown::Both).ok();
					})
					.expect("a thread");
				// A frame is its length, then as many bytes.
				let mut len = [0; 4];
				while window.read_exact(&mut len).is_ok() {
					let mut frame = vec![0; u32::from_le_bytes(len) as usize];
					if window.read_exact(&mut frame).is_err() {
						break;
					}
					if frame.windows(9).any(|part| part == b"{\"Remove\"") {
						tell.send(()).ok();
						if let Some(wait) = wait.take() {
							// What the window asks next goes past it.
							let daemon = Arc::clone(&daemon);
							stencil_thread::Builder::new("tern-test-held", stencil_thread::Qos::User)
								.spawn(move || {
									let go = wait.recv().is_ok();
									let mut daemon = daemon.lock();
									if go {
										daemon.write_all(&len).expect("the daemon hears it");
										daemon.write_all(&frame).expect("the daemon hears it");
									} else {
										daemon.shutdown(Shutdown::Both).ok();
									}
								})
								.expect("a thread");
							continue;
						}
					}
					let mut daemon = daemon.lock();
					if daemon.write_all(&len).is_err() || daemon.write_all(&frame).is_err() {
						break;
					}
				}
				daemon.lock().shutdown(Shutdown::Both).ok();
				window.shutdown(Shutdown::Both).ok();
			})
			.expect("a thread");
		(Client::connect_to(&socket).expect("the daemon"), Removal { asked, go })
	}
}

impl Drop for Daemon {
	fn drop(&mut self) {
		// It does not stop while a slow disk keeps it from writing unsaved text:
		// asked again, it does.
		let deadline = Instant::now() + Duration::from_secs(20);
		let mut stopped = false;
		while !stopped && Instant::now() < deadline {
			stopped = Client::connect_to(&self.socket)
				.map_or(true, |(client, _)| client.stop(&self.socket, Duration::from_secs(5)));
		}
		if !thread::panicking() {
			assert!(stopped, "the daemon stops");
		}
		if stopped && let Some(daemon) = self.thread.take() {
			let served = daemon.join();
			if !thread::panicking() {
				served.expect("no panic").expect("it served");
			}
		}
	}
}

/// Keeps the user's settings, caches and state out of the test: all of
/// Tern's folders are in `home`.
fn isolate(home: &Path) {
	for (key, folder) in [
		("HOME", ""),
		("XDG_CONFIG_HOME", "config"),
		("XDG_CACHE_HOME", "cache"),
		("XDG_STATE_HOME", "state"),
		("XDG_DATA_HOME", "data"),
		(CONFIG_DIR_ENV, "config/tern"),
	] {
		// SAFETY: nextest runs each test in a process of its own, and the
		// threads of its one [`Window`] start after this.
		unsafe { std::env::set_var(key, home.join(folder)) };
	}
}

/// A window on a daemon.
pub struct Window {
	/// First: it stops while the window is there.
	pub daemon:   Daemon,
	pub app:      Tern,
	now:          f64,
	pub root:     PathBuf,
	/// The file the test is about.
	pub path:     PathBuf,
	/// The notebook block the test is about, once it opened one.
	pub id:       u64,
	/// The folder of the daemon's journals.
	pub journals: PathBuf,
	/// The files opened to wait for the hub ([`Self::settle`]).
	settled:      usize,
	_dir:         tempfile::TempDir,
}

impl Window {
	/// One on a daemon that starts after `before` ran with the folder and that
	/// of the daemon's journals; the test is about file `name` in the folder.
	/// One per test: it sets the process's folders.
	pub fn on_daemon(name: &str, before: impl FnOnce(&Path, &Path)) -> Self {
		let dir = tempfile::tempdir().expect("a folder");
		let root = dir.path().canonicalize().expect("canonical");
		isolate(&root.join("home"));
		let socket = private_socket(&root);
		let journals = socket.with_added_extension("buffers");
		before(&root, &journals);

		let daemon = Daemon::start(socket);
		let settings = Settings {
			shell: String::from("/bin/sh"),
			confirm_close: ConfirmClose::Never,
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, root.clone(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		let (client, welcome) = until("the daemon", || Client::connect_to(&daemon.socket).ok());
		app.session.attach(client, welcome);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.render();
		let path = root.join(name);
		Self { daemon, app, now: 0.0, root, path, id: 0, journals, settled: 0, _dir: dir }
	}

	/// Runs frames until `done` answers.
	pub fn play<T>(&mut self, what: &str, mut done: impl FnMut(&mut Tern) -> Option<T>) -> T {
		until(what, || {
			self.now += 16.0;
			let app = &mut self.app;
			Doc::tick(app, self.now);
			stencil_window::update(app, self.now);
			app.poll();
			file::poll(app);
			app.render();
			done(app)
		})
	}

	/// Waits until `done` answers, as in a window out of sight: only what was
	/// woken runs, where [`Self::play`] polls everything in each frame.
	pub fn hear<T>(&mut self, what: &str, mut done: impl FnMut(&mut Tern) -> Option<T>) -> T {
		until(what, || {
			Doc::refresh(&mut self.app);
			done(&mut self.app)
		})
	}

	/// Waits until the hub did what the window asked so far, and the window has
	/// what it sent: it answers a window in order.
	pub fn settle(&mut self) {
		self.settled += 1;
		let other = self.root.join(format!("other-{}.txt", self.settled));
		std::fs::write(&other, "other\n").expect("a file");
		let open = Open::new(FileRef::local(other), Where::Beside);
		let block = file::open(&mut self.app, open).expect("a file block");
		self
			.play("the other file", |app| (file::load(app, block) == Some(Load::Ready)).then_some(()));
	}

	/// Answers the one dialog that is open.
	pub fn answer(&mut self, result: DialogResult) {
		let [question] = self.app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("one question");
		};
		answer_dialog(&mut self.app, question, result);
	}

	/// Presses `button` of the one question that is open.
	pub fn press(&mut self, button: usize) {
		self.answer(DialogResult::Message { button, checked: false });
	}

	/// Chooses Save Notebook As… for the focused notebook, and `path`.
	pub fn save_as(&mut self, path: &Path) {
		assert!(notebook::menu_action(&mut self.app, "notebook.save_as"));
		self.answer(DialogResult::Save(Some(path.to_path_buf())));
	}
}
