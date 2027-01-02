//! Move to Applications: the question a downloaded bundle asks at launch.
//!
//! A bundle started from a disk image, App Translocation or Downloads
//! ([`crate::firstrun::Relocation`]) asks ([`ask`]) unless "Don't ask
//! again" turned
//! [`Settings::ask_to_move`](crate::settings::Settings::ask_to_move) off.
//!
//! Boot holds the session daemon back while the question is open
//! ([`Session::defer_daemon`]): Move copies the bundle into Applications,
//! starts the copy and quits, so no daemon ever runs from the disk image
//! (it would keep the image busy and run the copy that is going away).
//! Not Now, a failed move or a dismissed dialog attach to the daemon
//! as a launch always does ([`Session::resume_daemon`]).
//!
//! Copying a bundle and starting it take as long as the disk and Launch
//! Services do, so each runs on a worker ([`offload`]) while the window
//! stays live. Quitting meanwhile finishes the copy first, and leaves the
//! moved Tern closed.
//!
//! [`Session::defer_daemon`]: crate::session::Session::defer_daemon
//! [`Session::resume_daemon`]: crate::session::Session::resume_daemon

use std::path::{Path, PathBuf};

use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_window::system::DialogResult;
#[cfg(target_os = "macos")]
use stencil_window::system::{MessageBox, MessageKind};

use super::Tern;
#[cfg(target_os = "macos")]
use crate::firstrun::{self, Relocation};

/// Asks whether to move `from` to Applications (boot, the daemon deferred).
#[cfg(target_os = "macos")]
pub fn ask(app: &mut Tern, from: Relocation) {
	let question = MessageBox {
		kind:     MessageKind::Question,
		title:    None,
		message:  tr!("stage.relocate.move_tern_to_applications").into_owned(),
		detail:   Some(tr!("stage.relocate.tern_keeps_itself_up_to_date_from").into_owned()),
		buttons:  vec![
			tr!("stage.relocate.move_to_applications").into_owned(),
			tr!("stage.relocate.not_now").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: Some((tr!("stage.ask.don_t_ask_again").into_owned(), false)),
	};
	crate::view::ask::message_box_then(app, question, move |app: &mut Tern, result| {
		answer(app, &result, move || from.run(), firstrun::open);
	});
}

/// The question [`ask`] asked was answered `result`: Move runs `copy`, which
/// puts the bundle in Applications and names it there, then `open` on that.
fn answer(
	app: &mut Tern,
	result: &DialogResult,
	copy: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
	open: impl FnOnce(&Path) -> Result<(), String> + Send + 'static,
) {
	let (button, checked) = match result {
		DialogResult::Message { button, checked } => (Some(*button), *checked),
		_ => (None, false),
	};
	if checked {
		app.session.settings.ask_to_move = false;
		app.session.save_settings();
	}
	if button != Some(0) {
		app.session.resume_daemon();
		app.render();
		return;
	}
	offload(app, copy, move |app, copied| match copied {
		Ok(dest) => offload(
			app,
			move || open(&dest),
			|app, opened| match opened {
				Ok(()) => {
					tracing::info!("application relocated");
					app.quit = true;
					app.render();
				},
				Err(message) => failed(app, &message),
			},
		),
		Err(message) => failed(app, &message),
	});
}

/// The move failed: says why, and goes on as a launch from here does.
fn failed(app: &mut Tern, message: &str) {
	tracing::warn!(error = %message, "cannot relocate application");
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Error,
		&tr!("stage.relocate.couldn_t_move_tern_to_applications"),
		message,
	);
	app.session.resume_daemon();
	app.render();
}

/// Runs `job` on a worker and `then` with its result in the window, unless
/// that closed first. The process exits only once `job` is done, never with
/// a bundle half replaced.
fn offload<T: Send + 'static>(
	app: &mut Tern,
	job: impl FnOnce() -> Result<T, String> + Send + 'static,
	then: impl FnOnce(&mut Tern, Result<T, String>) + 'static,
) {
	let (done, outcome) = flume::bounded(1);
	let wake = app.ui.work_wake();
	let spawned =
		stencil_thread::Builder::new("tern-relocate", stencil_thread::Qos::User).spawn(move || {
			if done.send(job()).is_ok() {
				wake.wake();
			}
		});
	match spawned {
		Ok(worker) => {
			stencil_platform::before_exit(move || {
				let _ = worker.join();
			});
			let mut then = Some(then);
			let _ = app.ui.receive(app.ui.root(), outcome, move |doc, result| {
				if let Some(then) = then.take() {
					super::defer(doc, move |app| then(app, result));
				}
			});
		},
		Err(error) => then(app, Err(error.to_string())),
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, Instant};

	use stencil_thread::Wake;

	use super::*;
	use crate::{session::Session, settings::Settings};

	const LIMIT: Duration = Duration::from_secs(5);
	const MOVE: DialogResult = DialogResult::Message { button: 0, checked: false };

	fn window() -> (Tern, flume::Receiver<()>) {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let (tx, rx) = flume::unbounded();
		app.ui.set_work_wake(Wake::Channel(tx));
		(app, rx)
	}

	/// Serves the window's wakes until `done`.
	fn until(app: &mut Tern, wakes: &flume::Receiver<()>, done: impl Fn(&Tern) -> bool) {
		let deadline = Instant::now() + LIMIT;
		while !done(app) {
			wakes.recv_deadline(deadline).expect("the worker finished");
			app.ui.drain_work();
			app.drain_deferred();
		}
	}

	fn failure_shown(app: &Tern) -> bool {
		app.ui
			.children(app.ui.body())
			.iter()
			.any(|&node| app.ui.has_class(node, "toast"))
	}

	/// A slow disk or Launch Services holds neither the answer nor the
	/// window, which quits only once the moved copy started.
	#[test]
	fn moving_leaves_the_window_live_until_the_copy_started() {
		let (mut app, wakes) = window();
		let (copied, copying) = flume::bounded::<()>(1);
		let (started, starting) = flume::bounded::<()>(1);
		let (opens, opened) = flume::bounded(1);
		let wake = app.ui.work_wake();
		answer(
			&mut app,
			&MOVE,
			move || {
				copying
					.recv_timeout(LIMIT)
					.map_err(|_| String::from("the window waited for the copy"))?;
				Ok(PathBuf::from("/Applications/Tern.app"))
			},
			move |dest| {
				opens.send(dest.to_path_buf()).expect("test listens");
				wake.wake();
				starting
					.recv_timeout(LIMIT)
					.map_err(|_| String::from("the window waited for the launch"))
			},
		);
		assert!(!failure_shown(&app), "the window waited for the copy");
		assert!(!app.quit && opened.is_empty(), "still copying");

		copied.send(()).expect("the copy still runs");
		until(&mut app, &wakes, |_| !opened.is_empty());
		assert_eq!(opened.recv(), Ok(PathBuf::from("/Applications/Tern.app")));
		assert!(!app.quit, "still starting");

		started.send(()).expect("the launch still runs");
		until(&mut app, &wakes, |app| app.quit);
		assert!(!failure_shown(&app));
	}

	/// A copy or a launch that failed says so and keeps the window; a failed
	/// copy starts nothing.
	#[test]
	fn a_failed_move_keeps_the_window() {
		let (mut app, wakes) = window();
		answer(
			&mut app,
			&MOVE,
			|| Err(String::from("No space left on device")),
			|_| panic!("nothing was copied"),
		);
		until(&mut app, &wakes, failure_shown);
		assert!(!app.quit);

		let (mut app, wakes) = window();
		answer(
			&mut app,
			&MOVE,
			|| Ok(PathBuf::from("/Applications/Tern.app")),
			|_| Err(String::from("exit status: 1")),
		);
		until(&mut app, &wakes, failure_shown);
		assert!(!app.quit);
	}
}
