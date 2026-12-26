//! What the controls of a pane being recorded say, in a window signed in to
//! Stencil over a real `tern daemon` on a temporary socket: stopping uploads
//! the clip, which its pane menu, the palette and the recording's own control
//! each say, with Discard recording beside it.
#![cfg(unix)]

use std::{
	path::{Path, PathBuf},
	process::{Child, Command as Process},
	thread,
	time::{Duration, Instant},
};

use stencil_platform::DialogResult;
use tern::{
	daemon::client::{Client, Welcome},
	session::Session,
	settings::Settings,
	view::{Tern, account, commands::Command, menus, record},
};

use crate::{checkout, daemon::clear_socket};

/// A daemon on its own socket, ended when dropped.
struct Daemon {
	child:  Child,
	socket: PathBuf,
}

impl Daemon {
	fn start(name: &str) -> Self {
		let socket =
			std::env::temp_dir().join(format!("tern-record-{name}-{}.sock", std::process::id()));
		clear_socket(&socket);
		let child = Process::new(checkout::tern())
			.args(["daemon", "--socket"])
			.arg(&socket)
			.env("SHELL", "/bin/sh")
			.spawn()
			.expect("the daemon starts");
		Self { child, socket }
	}
}

impl Drop for Daemon {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		clear_socket(&self.socket);
	}
}

/// Connects a window, waiting for the daemon to listen.
fn connect(socket: &Path) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_to(socket) {
			Ok(attached) => return attached,
			Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
		}
		thread::sleep(Duration::from_millis(20));
	}
}

/// A window on `daemon`.
fn window(daemon: &Daemon) -> Tern {
	let (client, welcome) = connect(&daemon.socket);
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut session = Session::new(settings, std::env::temp_dir(), true);
	session.attach(client, welcome);
	session.set_wake(stencil_thread::Wake::Noop);
	let mut app = Tern::new(session);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app
}

/// Answers the one open question with `button`.
fn answer(app: &mut Tern, button: usize) {
	let [question] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one question is open");
	};
	let result = DialogResult::Message { button, checked: false };
	stencil_window::system::answer_dialog(app, question, result);
}

/// What the toasts shown say.
fn toasts(app: &Tern) -> Vec<String> {
	let toasts = app.ui.query_all(".toast").expect("a selector");
	toasts.into_iter().map(|t| app.ui.text_content(t)).collect()
}

/// Polls `app` until `done`.
fn poll_until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
	let deadline = Instant::now() + Duration::from_secs(10);
	while !done(app) {
		assert!(Instant::now() < deadline, "waited for {what}");
		thread::sleep(Duration::from_millis(20));
		app.session.publish();
		app.poll();
	}
	app.render();
}

#[test]
fn stopping_says_it_uploads_wherever_it_is_offered_and_discard_is_beside_it() {
	let daemon = Daemon::start("pane");
	let mut app = window(&daemon);
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut app).is_ok());

	let id = app.session.focus_id().expect("a pane");
	poll_until(&mut app, "the pane's program", |app| {
		app.session.pane(id).is_some_and(|p| p.term.is_some())
	});
	record::toggle(&mut app, id);
	poll_until(&mut app, "the recording", |app| record::recording(&app.session, id).is_some());

	let palette: Vec<String> = Command::ALL
		.into_iter()
		.filter(|c| c.available(&app))
		.map(|c| c.label_in(&app).into_owned())
		.collect();
	let control: Vec<String> = app
		.ui
		.query_all(".tn-rec-btn")
		.expect("a selector")
		.into_iter()
		.filter_map(|b| {
			app.ui
				.attr(b, "aria-label")?
				.text()
				.map(|name| name.into_owned())
		})
		.collect();
	let press = stencil_termview::GridMenu { x: 100.0, y: 100.0, ..Default::default() };
	menus::pane_menu(&mut app, id, press);
	app.ui.update(2000.0);
	let menu: Vec<String> = app
		.ui
		.query_all(".pop .mi")
		.expect("a selector")
		.into_iter()
		.map(|row| app.ui.text_content(row))
		.collect();

	for name in ["Stop recording and upload", "Discard recording"] {
		assert!(menu.iter().any(|n| n.contains(name)), "no {name:?} in the pane menu: {menu:?}");
		assert!(palette.iter().any(|n| n == name), "no {name:?} in the palette: {palette:?}");
		assert!(control.iter().any(|n| n == name), "no {name:?} on the control: {control:?}");
	}
}

/// Two windows show a recorded pane. One stops the recording, so it gets the
/// clip, as the other throws the recording away: that one says that it could
/// not, however the two cross, and says nothing when it did not ask.
#[test]
fn a_window_whose_discard_comes_after_the_clip_went_to_another_says_so() {
	let dir = tempfile::tempdir().expect("tmp");
	// SAFETY: nextest runs each test in a process of its own; nothing else
	// reads the environment here.
	unsafe {
		// The clip goes to no real service, and is saved here.
		std::env::set_var("TERN_LIVE_URL", "http://127.0.0.1:9");
		std::env::set_var(tern::settings::CONFIG_DIR_ENV, dir.path());
	}
	let daemon = Daemon::start("two");
	let mut stops = window(&daemon);
	let signed_in = account::Script::SignedIn { name: None, picture: None };
	assert!(signed_in.run(&mut stops).is_ok());
	let id = stops.session.focus_id().expect("a pane");
	poll_until(&mut stops, "the pane's program", |app| {
		app.session.pane(id).is_some_and(|p| p.term.is_some())
	});
	let records = |app: &Tern| record::recording(&app.session, id).is_some();
	for order in ["ended, then confirmed", "confirmed as it ended", "not asked", "canceled"] {
		let mut discards = window(&daemon);
		record::toggle(&mut stops, id);
		poll_until(&mut stops, "the recording", records);
		poll_until(&mut discards, "the recording", records);
		if order != "not asked" {
			record::discard(&mut discards, id);
		}
		record::toggle(&mut stops, id);
		poll_until(&mut stops, "its end", |app| !records(app));
		if order == "confirmed as it ended" {
			// The news may be here, but the window has not taken it.
			answer(&mut discards, 0);
		}
		poll_until(&mut discards, "its end", |app| !records(app));
		match order {
			"ended, then confirmed" => answer(&mut discards, 0),
			"canceled" => answer(&mut discards, 1),
			_ => {},
		}
		if order == "not asked" || order == "canceled" {
			discards.session.publish();
			discards.poll();
			discards.render();
			assert_eq!(toasts(&discards), [""; 0], "{order}");
		} else {
			poll_until(&mut discards, "the message", |app| !toasts(app).is_empty());
			let said = toasts(&discards);
			assert!(
				matches!(&said[..], [one] if one.contains("Couldn't discard the recording")
					&& one.contains("went to another window")),
				"{order}: {said:?}"
			);
		}
	}
}
