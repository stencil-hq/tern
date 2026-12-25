//! A native window command can synchronously enter *another* window's app.
//! Hold it until every app on the thread returned its client, not just its
//! target.

use std::{
	cell::{Cell, RefCell},
	collections::VecDeque,
};

#[cfg(target_os = "linux")]
use crate::linux::QueuedCommand;
#[cfg(target_os = "macos")]
use crate::mac::QueuedCommand;
#[cfg(windows)]
use crate::win::QueuedCommand;

/// Concrete native commands live inline in the reusable queue.
enum Job {
	#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
	Native(QueuedCommand),
	#[cfg(test)]
	Test(Box<dyn FnOnce()>),
}

impl Job {
	fn run(self) {
		match self {
			#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
			Self::Native(command) => command.apply(),
			#[cfg(test)]
			Self::Test(run) => run(),
		}
	}
}

thread_local! {
	static DEPTH: Cell<usize> = const { Cell::new(0) };
	static DRAINING: Cell<bool> = const { Cell::new(false) };
	static QUEUE: RefCell<VecDeque<Job>> = const { RefCell::new(VecDeque::new()) };
	#[cfg(test)]
	static UNWOUND_NOTIFICATIONS: Cell<usize> = const { Cell::new(0) };
}

/// Notifies observers once the outermost callback and command drain have both
/// unwound (`DEPTH == 0 && !DRAINING`).
fn notify_settled() {
	if DEPTH.get() != 0 || DRAINING.get() || std::thread::panicking() {
		return;
	}
	#[cfg(test)]
	UNWOUND_NOTIFICATIONS.set(UNWOUND_NOTIFICATIONS.get() + 1);
	#[cfg(target_os = "macos")]
	crate::mac::window::on_callbacks_unwound();
}

/// Held until the platform restores the client borrowed by this callback.
pub(crate) struct Callback;

/// Whether any platform callback or deferred command drain is currently
/// active on this thread.
#[cfg(target_os = "macos")]
pub fn is_nested() -> bool {
	DEPTH.get() != 0 || DRAINING.get()
}

impl Callback {
	pub(crate) fn enter() -> Self {
		DEPTH.set(DEPTH.get() + 1);
		Self
	}
}

impl Drop for Callback {
	fn drop(&mut self) {
		DEPTH.set(DEPTH.get() - 1);
		if DEPTH.get() == 0 && !DRAINING.get() {
			if !QUEUE.with_borrow(VecDeque::is_empty) {
				if std::thread::panicking() {
					QUEUE.with_borrow_mut(VecDeque::clear);
				} else {
					drain(|| {});
					return;
				}
			}
			notify_settled();
		}
	}
}

/// Native effects can themselves run app callbacks. Don't let those drain
/// past the command that caused them; if a callback unwinds, discard work
/// issued against a client that did not return.
fn drain(run: impl FnOnce()) {
	struct Draining;
	impl Drop for Draining {
		fn drop(&mut self) {
			DRAINING.set(false);
			if std::thread::panicking() {
				QUEUE.with_borrow_mut(VecDeque::clear);
			} else {
				notify_settled();
			}
		}
	}
	DRAINING.set(true);
	let _guard = Draining;
	run();
	while let Some(job) = QUEUE.with_borrow_mut(VecDeque::pop_front) {
		job.run();
	}
}

fn schedule(job: Job) {
	if DEPTH.get() != 0 || DRAINING.get() {
		QUEUE.with_borrow_mut(|q| q.push_back(job));
	} else if QUEUE.with_borrow(VecDeque::is_empty) {
		drain(|| job.run());
	} else {
		QUEUE.with_borrow_mut(|q| q.push_back(job));
		drain(|| {});
	}
}

/// A system tracking/modal loop starts a new event turn. App callbacks it
/// delivers still release their borrows before their commands run, but do
/// not wait until a drag or modal dialog has closed.
#[cfg(any(test, windows, target_os = "macos"))]
pub(crate) fn native_loop<R>(run: impl FnOnce() -> R) -> R {
	struct Resume(bool);
	impl Drop for Resume {
		fn drop(&mut self) {
			DRAINING.set(self.0);
		}
	}
	let _resume = Resume(DRAINING.replace(false));
	run()
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn submit(command: QueuedCommand) {
	schedule(Job::Native(command));
}

#[cfg(test)]
mod tests {
	use std::{cell::RefCell, rc::Rc};

	use super::*;

	fn submit<T: Clone + 'static>(target: &T, f: impl FnOnce(&T) + 'static) {
		let target = target.clone();
		schedule(Job::Test(Box::new(move || f(&target))));
	}

	#[test]
	fn a_native_tracking_loop_delivers_commands_before_it_returns() {
		let log = Rc::new(RefCell::new(Vec::new()));
		let callback = Callback::enter();
		submit(&log, |log| {
			native_loop(|| {
				let callback = Callback::enter();
				submit(log, |log| log.borrow_mut().push(2));
				drop(callback);
				assert_eq!(*log.borrow(), [1, 2]);
			})
		});
		submit(&log, |log| log.borrow_mut().push(1));
		drop(callback);
	}

	#[test]
	fn nested_window_commands_run_after_callbacks_in_submission_order() {
		let log = Rc::new(RefCell::new(Vec::new()));
		let outer = Callback::enter();
		submit(&log, |log| {
			log.borrow_mut().push(1);
			let _callback = Callback::enter();
			submit(log, |log| log.borrow_mut().push(3));
		});
		{
			let _nested = Callback::enter();
			submit(&log, |log| log.borrow_mut().push(2));
		}
		assert!(log.borrow().is_empty());
		drop(outer);
		assert_eq!(*log.borrow(), [1, 2, 3]);
	}

	#[test]
	fn standalone_command_drain_notifies_once_when_outermost_settles() {
		UNWOUND_NOTIFICATIONS.set(0);
		let nested_seen = Rc::new(RefCell::new(false));
		submit(&nested_seen, |nested_seen| {
			let callback = Callback::enter();
			#[cfg(target_os = "macos")]
			assert!(is_nested());
			*nested_seen.borrow_mut() = true;
			drop(callback);
			// Still inside the standalone drain: must not notify prematurely.
			assert_eq!(UNWOUND_NOTIFICATIONS.get(), 0);
		});
		assert!(*nested_seen.borrow());
		assert_eq!(UNWOUND_NOTIFICATIONS.get(), 1);
	}
}
