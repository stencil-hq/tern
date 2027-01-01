//! Posting work to Grand Central Dispatch from the Apple backends without
//! letting a panic unwind into the system's frames.

use std::panic::{self, AssertUnwindSafe};

use dispatch2::{DispatchQueue, DispatchTime, QueueAfterError};

/// Runs `work`, called from system frames that cannot unwind (a dispatch
/// queue's, a Carbon event handler's), ending the process when it panics.
/// Unwinding out would abort as "panic in a function that cannot unwind", a
/// second crash report blamed on those frames; the panic hook has reported
/// the panic, and the app can't go on (a callback panicking loses the
/// client it took out), so the process ends as a panic out of `main` does.
pub fn contain<R>(work: impl FnOnce() -> R) -> R {
	panic::catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
		tracing::error!("a system callback panicked; exiting");
		std::process::exit(101)
	})
}

/// Work posted to a dispatch queue, [`contain`]ed: dispatch2 calls it
/// through an `extern "C"` function.
pub trait Post {
	/// [`DispatchQueue::exec_async`] of `work`, contained.
	fn post(&self, work: impl FnOnce() + Send + 'static);

	/// [`DispatchQueue::after`] of `work`, contained.
	#[cfg_attr(
		target_os = "ios",
		expect(dead_code, reason = "the iOS backend still posts with `after`")
	)]
	fn post_after(
		&self,
		when: DispatchTime,
		work: impl FnOnce() + Send + 'static,
	) -> Result<(), QueueAfterError>;
}

impl Post for DispatchQueue {
	fn post(&self, work: impl FnOnce() + Send + 'static) {
		self.exec_async(move || contain(work));
	}

	fn post_after(
		&self,
		when: DispatchTime,
		work: impl FnOnce() + Send + 'static,
	) -> Result<(), QueueAfterError> {
		self.after(when, move || contain(work))
	}
}
