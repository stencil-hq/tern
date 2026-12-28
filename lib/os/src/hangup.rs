//! The terminal or console a program runs in going away, for a program
//! that must quit as its user would rather than die (the `tern acp` chat:
//! restore the terminal, close its session, stop its agent).
//!
//! On Unix that is SIGHUP or SIGTERM ([`crate::signal`]); on Windows the
//! console's close, logoff or shutdown event. Either sets the exit code
//! [`exit_code`] reads (128 plus the signal; 1 for a closed console) and
//! calls the program's wake ([`watch`]), whose loop then quits.
//!
//! Windows ends a process once its handler returns, so the handler holds
//! the process until the program says it is done ([`finished`]) or the
//! `hold` given to [`arm`] passes. Unix has no such deadline: the program
//! simply quits.
//!
//! A library that installs signal handlers of its own (tern-sdk's raw
//! mode) replaces these on Unix and puts its predecessors back when done:
//! [`arm`] before it starts and again after, so these are both what it
//! restores and what runs meanwhile.
//!
//! # Example
//! ```ignore
//! hangup::arm(QUIT_WAIT);
//! let ui = connect()?;
//! hangup::arm(QUIT_WAIT);
//! hangup::watch(ui.waker());
//! loop {
//! 	ui.next()?;
//! 	if let Some(code) = hangup::exit_code() {
//! 		break quit(code);
//! 	}
//! }
//! hangup::finished();
//! ```

use std::{
	sync::atomic::{AtomicI32, Ordering},
	time::Duration,
};

/// The exit code a hangup asks for; 0 while none came.
static EXIT: AtomicI32 = AtomicI32::new(0);

/// The exit code to quit with once the terminal or console went away.
pub fn exit_code() -> Option<i32> {
	match EXIT.load(Ordering::Acquire) {
		0 => None,
		code => Some(code),
	}
}

/// Notes `code` unless a hangup came before.
fn hung_up(code: i32) {
	let _ = EXIT.compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
}

#[cfg(unix)]
mod imp {
	use std::{sync::Once, time::Duration};

	use stencil_thread::{Builder, Qos};

	use crate::signal;

	/// The signals that mean the terminal went away.
	const SIGNALS: [libc::c_int; 2] = [libc::SIGHUP, libc::SIGTERM];

	pub fn arm(_hold: Duration) {
		if let Err(error) = signal::catch(&SIGNALS) {
			tracing::warn!(%error, "cannot outlive a hangup");
		}
	}

	pub fn watch(wake: Box<dyn Fn() + Send + Sync>) {
		static ONCE: Once = Once::new();
		ONCE.call_once(|| {
			let watcher = Builder::new("hangup", Qos::User).spawn(move || {
				loop {
					if let Some(sig) = signal::wait(None).first(&SIGNALS) {
						super::hung_up(128 + sig);
						wake();
					}
				}
			});
			if let Err(error) = watcher {
				tracing::warn!(%error, "no hangup watcher: a hangup waits for the next input");
			}
		});
	}
}

#[cfg(windows)]
mod imp {
	use std::{
		sync::{Once, OnceLock},
		time::{Duration, Instant},
	};

	use parking_lot::{Condvar, Mutex};
	use windows_sys::{
		Win32::System::Console::{
			CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT, SetConsoleCtrlHandler,
		},
		core::BOOL,
	};

	/// The exit code of a closed console.
	const CLOSED: i32 = 1;

	/// How long the handler holds the process ([`arm`]'s `hold`).
	static HOLD: OnceLock<Duration> = OnceLock::new();
	/// Wakes the program's loop.
	static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
	/// Whether the program is done quitting.
	static FINISHED: Mutex<bool> = Mutex::new(false);
	/// Signaled once [`FINISHED`] is set.
	static ENDED: Condvar = Condvar::new();

	pub fn arm(hold: Duration) {
		static ONCE: Once = Once::new();
		ONCE.call_once(|| {
			let _ = HOLD.set(hold);
			// SAFETY: adds a handler that stays valid for the process's life.
			if unsafe { SetConsoleCtrlHandler(Some(on_event), 1) } == 0 {
				tracing::warn!(
					error = %std::io::Error::last_os_error(),
					"cannot outlive the console closing"
				);
			}
		});
	}

	pub fn watch(wake: Box<dyn Fn() + Send + Sync>) {
		let _ = WAKE.set(wake);
	}

	pub fn finished() {
		*FINISHED.lock() = true;
		ENDED.notify_all();
	}

	/// Holds until `done` or `hold` passes; a hold whose deadline an
	/// `Instant` cannot hold waits for `done` alone.
	fn hold_until(done: &Mutex<bool>, ended: &Condvar, hold: Duration) {
		let deadline = Instant::now().checked_add(hold);
		let mut done = done.lock();
		if let Some(deadline) = deadline {
			while !*done && !ended.wait_until(&mut done, deadline).timed_out() {}
		} else {
			while !*done {
				ended.wait(&mut done);
			}
		}
	}

	/// The console closing, logoff or shutdown (on a thread of its own):
	/// notes it, wakes the loop and holds the process until the program
	/// finished or the hold passed. Other events go to the next handler.
	unsafe extern "system" fn on_event(kind: u32) -> BOOL {
		if !matches!(kind, CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
			return 0;
		}
		super::hung_up(CLOSED);
		if let Some(wake) = WAKE.get() {
			wake();
		}
		hold_until(&FINISHED, &ENDED, HOLD.get().copied().unwrap_or_default());
		1
	}

	#[cfg(test)]
	mod tests {
		use std::sync::Arc;

		use stencil_thread::{Builder, Qos};

		use super::*;

		#[test]
		fn a_hold_beyond_an_instant_waits_for_finished() {
			let state = Arc::new((Mutex::new(false), Condvar::new()));
			let (sent, received) = flume::unbounded();
			let worker = {
				let state = Arc::clone(&state);
				Builder::new("hangup-test", Qos::Utility)
					.spawn(move || {
						let (done, ended) = &*state;
						hold_until(done, ended, Duration::MAX);
						let _ = sent.send(());
					})
					.unwrap()
			};
			assert!(
				received.recv_timeout(Duration::from_millis(20)).is_err(),
				"returned before finished"
			);
			let (done, ended) = &*state;
			*done.lock() = true;
			ended.notify_all();
			received
				.recv_timeout(Duration::from_secs(5))
				.expect("returns once finished");
			worker.join().unwrap();
		}

		#[test]
		fn on_event_accepts_an_unrepresentable_hold() {
			arm(Duration::MAX);
			finished();
			// SAFETY: the console control handler has no caller-owned inputs.
			assert_eq!(unsafe { on_event(CTRL_CLOSE_EVENT) }, 1);
		}

		#[test]
		fn a_short_hold_times_out() {
			let done = Mutex::new(false);
			let ended = Condvar::new();
			let start = Instant::now();
			hold_until(&done, &ended, Duration::from_millis(10));
			assert!(start.elapsed() >= Duration::from_millis(10));
		}
	}
}

/// Installs the handlers, on Unix again each call (see the module docs);
/// `hold` is how long a closing Windows console waits for [`finished`].
pub fn arm(hold: Duration) {
	imp::arm(hold);
}

/// Calls `wake` from a thread of its own on each hangup (a handler may not
/// take the loop's locks); only the first call counts.
pub fn watch(wake: impl Fn() + Send + Sync + 'static) {
	imp::watch(Box::new(wake));
}

/// The program has quit after a hangup: Windows may end the process now.
#[cfg_attr(
	unix,
	expect(clippy::missing_const_for_fn, reason = "the Windows body releases the handler")
)]
pub fn finished() {
	#[cfg(windows)]
	imp::finished();
}
