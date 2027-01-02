//! What the controls of a pane recording say: stopping one names the upload
//! only where the window uploads.

use std::{
	io::{Read as _, Write as _},
	net::{Ipv4Addr, TcpListener, TcpStream},
	sync::Arc,
	time::Duration,
};

use parking_lot::Mutex;
use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

use crate::{
	account::{self as store, SECRET_ACCOUNT, Stored},
	daemon::{
		client::{self, Client, Welcome},
		identity::Identity,
		wire::{self, RecordAction, RecordPhase, RecordState, Reply, Request},
	},
	session::{Session, hosts::native, tests::Played},
	settings::{CONFIG_DIR_ENV, Settings},
	view::{Tern, account, commands::Command, menus, palette, record, services::Capability},
};

/// A window on a daemon that records panes, its one pane running a
/// program; no account can sign in there, as on a phone.
fn window() -> (Tern, Client, u64) {
	let (app, client, id, _) = window_sending();
	(app, client, id)
}

/// [`window`], and what it asks its daemon.
fn window_sending() -> (Tern, Client, u64, Arc<Mutex<Vec<Request>>>) {
	let settings = Settings::default();
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	let (client, sent) = connect(&mut app);
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let id = app.session.focus_id().expect("a pane");
	app.session.pane_mut(id).expect("the pane").term = Some(stencil_term::Terminal::remote(
		stencil_term::Screen::with_config(80, 24, stencil_term::Config::default()),
		Played,
		&stencil_term::Inbox::new(),
	));
	app.render();
	(app, client, id, sent)
}

/// Attaches the window to a daemon, as a reconnect does.
fn connect(app: &mut Tern) -> (Client, Arc<Mutex<Vec<Request>>>) {
	let (client, sent) = client::recording(wire::VERSION, None);
	app.session.attach(client.clone(), Welcome {
		ids:      1,
		layout:   None,
		identity: Identity::local(),
		conn:     1,
		build:    None,
		version:  wire::VERSION,
		plugins:  None,
		window:   Some(String::new()),
	});
	(client, sent)
}

/// The open menu's row that stops a recording.
fn menu_stop(app: &Tern) -> Option<String> {
	let rows = app.ui.query_all(".pop:not(.closing) .mi");
	rows
		.expect("a selector")
		.into_iter()
		.map(|row| app.ui.text_content(row))
		.find(|name| name.starts_with("Stop recording"))
}

/// What the pane menu, the palette and the control's tooltip and
/// accessible name each call stopping pane `id`'s recording.
fn stop_names(app: &mut Tern, id: u64) -> [String; 4] {
	let press = stencil_termview::GridMenu { x: 100.0, y: 100.0, ..Default::default() };
	menus::pane_menu(app, id, press);
	app.ui.update(2000.0);
	let menu = menu_stop(app).expect("the menu stops the recording");
	menus::close(app);
	assert!(Command::RecordPane.available(app));
	let palette = Command::RecordPane.label_in(app).into_owned();
	let [stop] = app.ui.query_all(".tn-rec-stop").expect("a selector")[..] else {
		panic!("one Stop button");
	};
	let [title, name] = ["title", "aria-label"].map(|attr| {
		let value = app.ui.attr(stop, attr).and_then(|v| v.text());
		value.expect("a name").into_owned()
	});
	[menu, palette, title, name]
}

/// The daemon says that pane `id` is recorded.
fn hear_recording(app: &mut Tern, client: &Client, id: u64) {
	let state = RecordState { phase: RecordPhase::Recording, elapsed_ms: 0 };
	client.hear(Reply::Recording { pane: native(id), state: Some(state) });
	record::poll(app);
	app.render();
}

/// A settings and state directory of the test's own.
fn config_dir() -> tempfile::TempDir {
	let dir = tempfile::tempdir().expect("a config directory");
	// SAFETY: nextest runs each test in a process of its own; no other
	// thread reads the environment yet.
	unsafe { std::env::set_var(CONFIG_DIR_ENV, dir.path()) };
	dir
}

/// A wake for the account worker, and where it tells.
fn wakes() -> (stencil_thread::Wake, flume::Receiver<()>) {
	let (tx, woken) = flume::unbounded();
	let wake = stencil_thread::Wake::new(move || {
		let _ = tx.send(());
	});
	(wake, woken)
}

/// Applies what the account worker answers next.
fn heard(app: &mut Tern, woken: &flume::Receiver<()>) {
	woken
		.recv_timeout(Duration::from_secs(10))
		.expect("the account worker answers");
	account::poll(app);
}

/// Serves the account issuer and the clip service: the path of each request
/// it answers. Call it before any other thread runs.
fn services() -> flume::Receiver<String> {
	let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("listen");
	let origin = format!("http://{}", listener.local_addr().expect("address"));
	// SAFETY: as in [`config_dir`].
	unsafe {
		std::env::set_var(store::AUTH_URL_ENV, &origin);
		std::env::set_var("TERN_LIVE_URL", &origin);
	}
	let (tx, asked) = flume::unbounded();
	stencil_thread::Builder::new("test-services", stencil_thread::Qos::User)
		.spawn(move || {
			for stream in listener.incoming() {
				serve(stream.expect("a request"), &tx);
			}
		})
		.expect("spawn");
	asked
}

/// Tells `asked` the path of the request on `stream`, then answers it.
fn serve(mut stream: TcpStream, asked: &flume::Sender<String>) {
	let (mut request, mut chunk) = (Vec::new(), [0; 1024]);
	let path = loop {
		let read = stream.read(&mut chunk).expect("read");
		assert!(read > 0, "a whole request");
		request.extend_from_slice(&chunk[..read]);
		let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
			continue;
		};
		let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
		let length = head
			.lines()
			.find_map(|line| line.strip_prefix("content-length:"))
			.map_or(0, |n| n.trim().parse::<usize>().expect("a length"));
		if request.len() >= end + 4 + length {
			break head.split(' ').nth(1).expect("a path").to_owned();
		}
	};
	let body = if path == "/api/clips" {
		r#"{"url":"https://live.omp.sh/c/test"}"#
	} else {
		r#"{"access_token":"a1","refresh_token":"r2","expires_in":3600}"#
	};
	let _ = asked.send(path);
	write!(
		stream,
		"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: \
		 close\r\n\r\n{body}",
		body.len()
	)
	.expect("answer");
}

/// A saved session, as a sign-in leaves it.
fn session() -> Stored {
	Stored {
		refresh_token: Some("r1".into()),
		account:       store::Account { username: "ada".into(), ..Default::default() },
		checked:       store::now(),
		claims:        store::CLAIMS,
	}
}

/// The stopped recording of pane `id` comes back: the toast saying where its
/// clip went.
fn clip_comes_back(app: &mut Tern, client: &Client, id: u64) -> String {
	let ready = app.wakes.bus.listen(&[Capability::Recordings]);
	client.hear(Reply::Recording { pane: native(id), state: None });
	client.hear(Reply::Recorded {
		pane:  native(id),
		cast:  b"clip".as_slice().into(),
		error: None,
	});
	record::poll(app);
	loop {
		let toasts = app.ui.query_all(".toast").expect("a selector");
		let told = toasts
			.into_iter()
			.map(|t| app.ui.text_content(t))
			.find(|text| text.to_lowercase().contains("clip"));
		if let Some(told) = told {
			return told;
		}
		ready
			.recv_timeout(Duration::from_secs(10))
			.expect("the upload ends");
		app.deliver_services();
	}
}

#[test]
fn every_stop_control_names_the_upload_only_where_the_window_uploads() {
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	assert_eq!(stop_names(&mut app, id), ["Stop recording"; 4], "no account here");

	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut app).is_ok());
	assert_eq!(stop_names(&mut app, id), ["Stop recording and upload"; 4], "signed in");

	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	assert_eq!(stop_names(&mut app, id), ["Stop recording"; 4], "signed out");
}

/// Stop asks the account worker for a token even where the saved session
/// could not be read at launch (a keyring left locked), so a clip can go up.
#[test]
fn a_session_not_read_yet_still_names_the_upload() {
	let _dir = config_dir();
	stencil_secrets::boot(stencil_window::Mode::Headless);
	let secrets = stencil_secrets::secrets();
	secrets
		.set(SECRET_ACCOUNT, b"{")
		.expect("an unreadable session");
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	let (wake, woken) = wakes();
	account::launch(&mut app);
	account::attach(&mut app, wake);
	heard(&mut app, &woken);
	assert!(account::signed_out(&app));
	assert_eq!(stop_names(&mut app, id), ["Stop recording and upload"; 4], "not read");

	// The store opens and holds no session: nothing can go up.
	Stored::delete(&secrets).expect("delete");
	let access = account::access(&app).expect("a worker");
	assert!(access.token(Duration::from_secs(10)).is_err());
	heard(&mut app, &woken);
	assert_eq!(stop_names(&mut app, id), ["Stop recording"; 4], "no session");
}

/// Record pane says why it asks to sign in, also where nobody can.
#[test]
fn record_pane_says_that_recording_needs_a_sign_in() {
	let (mut app, ..) = window();
	record::toggle_focused(&mut app);
	let toasts = app.ui.query_all(".toast").expect("a selector");
	let told = toasts
		.into_iter()
		.any(|t| app.ui.text_content(t).contains("Sign in to record panes"));
	assert!(told, "the toast says why");
	assert!(account::is_shown(&app), "the sign-in card answers");
}

/// The menu's rows keep what they said when it opened, so one whose Stop
/// would do something else goes.
#[test]
fn an_open_pane_menu_never_keeps_a_stop_that_changed() {
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	let (before, after) = ("Stop recording", "Stop recording and upload");
	for (from, to, said) in [
		(&account::Script::SignedOut, &signed_in, before),
		(&signed_in, &account::Script::SignedOut, after),
	] {
		let (mut app, client, id) = window();
		hear_recording(&mut app, &client, id);
		assert!(from.run(&mut app).is_ok());
		let press = stencil_termview::GridMenu { x: 100.0, y: 100.0, ..Default::default() };
		menus::pane_menu(&mut app, id, press);
		app.render();
		assert_eq!(menu_stop(&app).as_deref(), Some(said), "open until the account changes");

		assert!(to.run(&mut app).is_ok());
		assert_eq!(menu_stop(&app), None, "{said:?} went");
	}
}

/// The open palette lists its rows again as the account changes, but not
/// under a held button: that press must not run what its row never said.
#[test]
fn a_press_held_on_the_palettes_stop_never_turns_into_an_upload() {
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	let (mut app, client, id, sent) = window_sending();
	hear_recording(&mut app, &client, id);
	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	let row = |app: &mut Tern| {
		app.ui.update(4000.0);
		let rows = app.ui.query_all("[role=option]").expect("a selector");
		rows
			.into_iter()
			.find(|&row| app.ui.text_content(row).contains("Stop recording"))
			.expect("the palette stops the recording")
	};
	palette::open_commands(&mut app);
	palette::set_query(&mut app, "Stop recording");
	let stop = row(&mut app);
	assert!(!app.ui.text_content(stop).contains("upload"));
	assert!(signed_in.run(&mut app).is_ok());
	let stop = row(&mut app);
	assert!(app.ui.text_content(stop).contains("upload"), "the open palette follows");

	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	let stop = row(&mut app);
	let at = app.ui.rect(stop).raw().center();
	let (x, y) = (at.x, at.y);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	app.ui
		.handle_input(InputEvent::PointerMove { x, y, pointer, mods });
	app.ui
		.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
	app.drain_deferred();
	assert!(app.ui.input().pressed().is_some());
	assert!(signed_in.run(&mut app).is_ok());
	app.ui
		.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
	app.drain_deferred();
	let stopped = sent
		.lock()
		.iter()
		.any(|r| matches!(r, Request::Record { action: RecordAction::Stop, .. }));
	assert!(!stopped, "pressed on Stop recording, signed in to upload by the release");
}

/// Another Tern's sign-in reaches the store, not this window: its Stop said
/// nothing of an upload.
#[test]
fn a_sign_in_the_window_has_not_heard_of_uploads_nothing() {
	let dir = config_dir();
	let asked = services();
	stencil_secrets::boot(stencil_window::Mode::Headless);
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	let (wake, woken) = wakes();
	account::launch(&mut app);
	account::attach(&mut app, wake);
	heard(&mut app, &woken);
	assert!(account::Script::SignedOut.run(&mut app).is_ok(), "past the welcome card");
	session()
		.save(&stencil_secrets::secrets())
		.expect("another process signs in");

	assert_eq!(stop_names(&mut app, id), ["Stop recording"; 4]);
	record::toggle_focused(&mut app);
	let told = clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), [""; 0], "posted: {told}");
	let saved = std::fs::read_dir(dir.path().join("recordings")).expect("recordings");
	assert_eq!(saved.count(), 1, "the clip is kept: {told}");
}

/// The clip comes back later than the press: what Stop said then holds.
#[test]
fn signing_in_after_stop_recording_uploads_nothing() {
	let dir = config_dir();
	let asked = services();
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut app).is_ok());
	let told = clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), [""; 0], "posted: {told}");
	let saved = std::fs::read_dir(dir.path().join("recordings")).expect("recordings");
	assert_eq!(saved.count(), 1, "the clip is kept: {told}");

	// The next recording's Stop names the upload, and uploads.
	hear_recording(&mut app, &client, id);
	assert_eq!(stop_names(&mut app, id), ["Stop recording and upload"; 4]);
	let stop = app.ui.query_all(".tn-rec-stop").expect("a selector")[0];
	assert!(app.ui.click(stop));
	app.drain_deferred();
	client.hear(Reply::Recorded {
		pane:  native(id),
		cast:  b"clip".as_slice().into(),
		error: None,
	});
	record::poll(&mut app);
	assert_eq!(asked.recv_timeout(Duration::from_secs(10)).as_deref(), Ok("/api/clips"));
}

/// A keyring locked at launch and open by the time of Stop, which named the
/// upload.
#[test]
fn a_session_not_read_at_launch_still_uploads() {
	let _dir = config_dir();
	let asked = services();
	stencil_secrets::boot(stencil_window::Mode::Headless);
	let secrets = stencil_secrets::secrets();
	secrets
		.set(SECRET_ACCOUNT, b"{")
		.expect("an unreadable session");
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	let (wake, woken) = wakes();
	account::launch(&mut app);
	account::attach(&mut app, wake);
	heard(&mut app, &woken);
	session().save(&secrets).expect("the keyring opens");

	assert_eq!(stop_names(&mut app, id), ["Stop recording and upload"; 4]);
	record::toggle_focused(&mut app);
	clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), ["/oauth/token", "/api/clips"]);
}

/// Another window starts recording the pane under an open menu: its row
/// said Record, so the clip it stops stays here.
#[test]
fn a_record_row_that_became_a_stop_uploads_nothing() {
	let _dir = config_dir();
	let asked = services();
	let (mut app, client, id) = window();
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut app).is_ok());
	let press = stencil_termview::GridMenu { x: 100.0, y: 100.0, ..Default::default() };
	menus::pane_menu(&mut app, id, press);
	let rows = app.ui.query_all(".pop:not(.closing) .mi");
	let row = rows
		.expect("a selector")
		.into_iter()
		.find(|&row| app.ui.text_content(row).starts_with("Record"))
		.expect("the menu records the pane");
	hear_recording(&mut app, &client, id);
	assert!(app.ui.click(row));
	app.drain_deferred();
	let told = clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), [""; 0], "posted: {told}");
}

/// A remote host's link comes back by itself on the same client: the stop
/// whose answer went with the old connection says nothing of the next
/// recording.
#[test]
fn a_stop_lost_with_its_connection_leaves_the_next_upload_alone() {
	let _dir = config_dir();
	let asked = services();
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	client.drop_and_return();
	record::poll(&mut app);

	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut app).is_ok());
	hear_recording(&mut app, &client, id);
	assert_eq!(stop_names(&mut app, id), ["Stop recording and upload"; 4]);
	record::toggle_focused(&mut app);
	let told = clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), ["/api/clips"], "saved: {told}");
}

/// The clip came, then the link dropped and came back before the window
/// looked: what its Stop said holds.
#[test]
fn a_clip_that_came_before_the_link_dropped_keeps_what_its_stop_said() {
	let dir = config_dir();
	let _asked = services();
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	client.hear(Reply::Recorded {
		pane:  native(id),
		cast:  b"clip".as_slice().into(),
		error: None,
	});
	client.drop_and_return();
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut app).is_ok());
	record::poll(&mut app);
	let saved = std::fs::read_dir(dir.path().join("recordings")).expect("recordings");
	assert_eq!(saved.count(), 1, "saved, not posted");
}

/// A stop its daemon never answered says nothing of the next recording,
/// while a second press's error leaves what the first one said.
#[test]
fn a_stop_speaks_for_its_own_recording_only() {
	let _dir = config_dir();
	let asked = services();
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	let (client, _sent) = connect(&mut app);
	hear_recording(&mut app, &client, id);
	assert!(signed_in.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), ["/api/clips"], "the one that named it");

	let (mut app, client, id) = window();
	hear_recording(&mut app, &client, id);
	assert!(account::Script::SignedOut.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	assert!(signed_in.run(&mut app).is_ok());
	record::toggle_focused(&mut app);
	let error = Some(String::from("the pane is not recorded"));
	client.hear(Reply::Recorded { pane: native(id), cast: b"".as_slice().into(), error });
	record::poll(&mut app);
	let told = clip_comes_back(&mut app, &client, id);
	assert_eq!(asked.drain().collect::<Vec<_>>(), [""; 0], "posted: {told}");
}
