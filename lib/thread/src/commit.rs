//! Serializing a worker's multi-request present with a UI thread's commits.

use std::{fmt, mem};

use parking_lot::{Condvar, Mutex};

/// A single presentation target shared by the window thread and its driver.
///
/// The driver must issue its requests as one transaction, but can stall in
/// the middle of it. The mutex only protects the handoff, **not** the driver
/// call. A UI commit that finds it busy is coalesced and sent by the driver
/// thread on the way out. A successful buffer commit also carries frame
/// requests queued before the driver took ownership. State that belongs to a
/// buffer of one size waits for a buffer: after a present that failed with it
/// queued, no other commit goes out before the next buffer's.
/// Only suspending the target (unmap, teardown) waits out that transaction.
pub struct CommitGate {
	state:    Mutex<State>,
	idle:     Condvar,
	sized:    Box<dyn Fn([u32; 2]) -> bool + Send + Sync>,
	deferred: Box<dyn Fn() + Send + Sync>,
}

#[derive(Debug, Default)]
struct State {
	generation: u64,
	enabled:    bool,
	presenting: bool,
	pending:    bool,
	/// State already queued on the target, to commit by the end of the frame.
	frame:      bool,
	/// A buffer transaction took responsibility for that frame's commit.
	carrying:   bool,
	/// State queued for a buffer is on the target and no buffer was
	/// committed since: a commit without one would apply it to the old buffer.
	unbuffered: bool,
}

impl State {
	fn commit(&mut self, send: impl FnOnce()) {
		self.frame = false;
		if self.presenting || self.unbuffered {
			self.pending = true;
		} else {
			send();
		}
	}
}

impl fmt::Debug for CommitGate {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("CommitGate")
			.field("state", &self.state)
			.finish_non_exhaustive()
	}
}

impl CommitGate {
	/// Starts suspended. `deferred` sends a commit from the worker, including
	/// any flush normally done at the end of the UI loop's turn.
	pub fn new(deferred: impl Fn() + Send + Sync + 'static) -> Self {
		Self {
			state:    Mutex::default(),
			idle:     Condvar::new(),
			sized:    Box::new(|_| false),
			deferred: Box::new(deferred),
		}
	}

	/// Queues with `sized` the state that must reach the target in the same
	/// commit as a buffer of the size (pixels) it is given
	/// ([`Self::commit_buffer`]). It returns whether it queued any.
	#[must_use]
	pub fn with_sized(mut self, sized: impl Fn([u32; 2]) -> bool + Send + Sync + 'static) -> Self {
		self.sized = Box::new(sized);
		self
	}

	/// Runs `send`, the driver's call that commits a buffer of `size` pixels
	/// unless it fails, after queuing the state that goes with that size.
	/// Call it inside the present, whose ownership keeps UI commits from
	/// taking that state before the buffer does. When `send` fails, they
	/// wait on until a buffer is committed or the target is suspended.
	pub fn commit_buffer<T, E>(
		&self,
		size: [u32; 2],
		send: impl FnOnce() -> Result<T, E>,
	) -> Result<T, E> {
		if (self.sized)(size) {
			self.state.lock().unbuffered = true;
		}
		let result = send();
		if result.is_ok() {
			self.state.lock().unbuffered = false;
		}
		result
	}

	/// The mapping a newly configured target belongs to, even before it
	/// starts accepting frames.
	pub fn generation(&self) -> u64 {
		self.state.lock().generation
	}

	/// The mapping a frame acquired now belongs to, if ready to draw.
	pub fn acquire(&self) -> Option<u64> {
		let state = self.state.lock();
		state.enabled.then_some(state.generation)
	}

	/// The UI thread has finished setting up this mapping.
	pub fn resume(&self) {
		self.state.lock().enabled = true;
	}

	/// Invalidate queued frames before waiting for one already in the
	/// driver. Until [`Self::resume`] the UI owns the target exclusively.
	pub fn suspend(&self) {
		let mut state = self.state.lock();
		state.enabled = false;
		state.frame = false;
		state.generation = state.generation.wrapping_add(1);
		self.idle.wait_while(&mut state, |s| s.presenting);
		// What waited for a buffer goes with the UI's own commits now.
		state.unbuffered = false;
		state.pending = false;
	}

	/// A UI commit is still waiting on the driver. A callback that commit
	/// should arm cannot yet be relied on as the UI's only clock.
	pub fn pending(&self) -> bool {
		let state = self.state.lock();
		state.pending || state.carrying
	}

	/// Call *after* queuing the frame callback or other double-buffered
	/// state. Only a present starting after this point can safely carry it.
	pub fn request_frame_commit(&self) {
		self.state.lock().frame = true;
	}

	/// A skipped draw still needs a commit. A buffer transaction that took
	/// the request will commit it itself, including on a failed present.
	pub fn end_frame(&self, send: impl FnOnce()) {
		let mut state = self.state.lock();
		if state.frame {
			state.commit(send);
		}
	}

	/// The UI queued state that needs a commit now, even if a present
	/// already took responsibility for this frame's callback.
	pub fn commit(&self, send: impl FnOnce()) {
		self.state.lock().commit(send);
	}

	/// Runs a whole driver transaction unless the frame belongs to an old
	/// mapping. The UI must never hold a driver lock while suspending.
	pub fn present<T>(&self, generation: u64, send: impl FnOnce() -> T) -> Option<T> {
		let _presenting = self.start(generation, false)?;
		Some(send())
	}

	/// Like [`Self::present`], but success guarantees a buffer commit.
	pub fn present_buffer<T, E>(
		&self,
		generation: u64,
		send: impl FnOnce() -> Result<T, E>,
	) -> Option<Result<T, E>> {
		let mut presenting = self.start(generation, true)?;
		let result = send();
		presenting.committed = result.is_ok();
		Some(result)
	}

	fn start(&self, generation: u64, buffer: bool) -> Option<Presenting<'_>> {
		let mut state = self.state.lock();
		self.idle.wait_while(&mut state, |s| s.presenting);
		if !state.enabled || state.generation != generation {
			return None;
		}
		state.presenting = true;
		state.carrying = buffer && mem::take(&mut state.frame);
		Some(Presenting { gate: self, committed: false })
	}
}

/// Also releases the target on an early return or unwind from the driver.
struct Presenting<'a> {
	gate:      &'a CommitGate,
	committed: bool,
}

impl Drop for Presenting<'_> {
	fn drop(&mut self) {
		let mut state = self.gate.state.lock();
		if mem::take(&mut state.carrying) && !self.committed {
			state.pending = true;
		}
		// Test pending and give back ownership under the same lock: a request
		// even during the flush either gets another flush or commits itself.
		// One waiting for a buffer stays pending for the next present.
		while !state.unbuffered && mem::take(&mut state.pending) {
			drop(state);
			(self.gate.deferred)();
			state = self.gate.state.lock();
		}
		state.presenting = false;
		self.gate.idle.notify_all();
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use parking_lot::Mutex;

	use super::CommitGate;

	#[test]
	fn a_buffer_arms_the_callback_without_a_second_commit_even_if_the_ui_finishes_first() {
		let gate = CommitGate::new(|| panic!("bufferless commit after present"));
		gate.resume();
		let frame = gate.acquire().unwrap();
		let end = || gate.end_frame(|| panic!("bufferless UI commit"));
		gate.request_frame_commit();
		assert_eq!(gate.present_buffer(frame, || Ok::<_, ()>(())), Some(Ok(())));
		end();

		gate.request_frame_commit();
		let result = gate.present_buffer(frame, || {
			end();
			assert!(gate.pending(), "use the substitute clock until the buffer commits");
			Ok::<_, ()>(())
		});
		assert_eq!(result, Some(Ok(())));
		assert!(!gate.pending());
	}

	#[test]
	fn a_failed_present_late_callback_or_separate_state_change_still_commits() {
		let wire = Arc::new(Mutex::new(Vec::new()));
		let deferred = Arc::clone(&wire);
		let gate = CommitGate::new(move || deferred.lock().push("deferred"));
		gate.resume();
		let frame = gate.acquire().unwrap();
		let end = || gate.end_frame(|| wire.lock().push("UI"));
		gate.request_frame_commit();
		end(); // No drawable.
		gate.request_frame_commit();
		let result = gate.present_buffer(frame, || {
			end();
			Err::<(), _>("lost")
		});
		assert_eq!(result, Some(Err("lost")));
		assert_eq!(*wire.lock(), ["UI", "deferred"]);

		for late_callback in [true, false] {
			gate.request_frame_commit();
			let result = gate.present_buffer(frame, || {
				wire.lock().push("buffer");
				if late_callback {
					gate.request_frame_commit();
				} else {
					gate.commit(|| panic!("must not split a present"));
				}
				end();
				Ok::<_, ()>(())
			});
			assert_eq!(result, Some(Ok(())));
		}
		assert_eq!(*wire.lock(), ["UI", "deferred", "buffer", "deferred", "buffer", "deferred"]);
	}

	#[test]
	fn a_skipped_draw_commits_and_a_busy_present_drains_even_late_callbacks() {
		let wire = Arc::new(Mutex::new(Vec::new()));
		let deferred = Arc::clone(&wire);
		let gate = CommitGate::new(move || deferred.lock().push("deferred commit"));
		gate.resume();
		let commit = || gate.commit(|| wire.lock().push("UI commit"));
		wire.lock().push("callback");
		commit(); // No present will follow this request.
		let frame = gate.acquire().unwrap();
		gate
			.present(frame, || {
				wire.lock().push("attach");
				commit(); // Must return while the driver is still in the call.
				assert!(gate.pending(), "tick on a timer while the callback isn't armed");
				wire.lock().push("sync points");
				wire.lock().push("driver commit");
				wire.lock().push("late callback");
				commit();
				assert_eq!(gate.acquire(), Some(frame), "the UI can keep ticking");
			})
			.unwrap();
		assert!(!gate.pending(), "resume callback pacing");
		assert_eq!(*wire.lock(), [
			"callback",
			"UI commit",
			"attach",
			"sync points",
			"driver commit",
			"late callback",
			"deferred commit",
		]);
	}

	#[test]
	fn state_for_a_buffer_size_goes_out_with_that_buffer_not_a_ui_commit() {
		let wire = Arc::new(Mutex::new(Vec::new()));
		let (queued, deferred) = (Arc::clone(&wire), Arc::clone(&wire));
		let gate = CommitGate::new(move || deferred.lock().push("deferred commit".to_owned()))
			.with_sized(move |[w, h]| {
				queued.lock().push(format!("geometry {w}x{h}"));
				true
			});
		gate.resume();
		let frame = gate.acquire().unwrap();
		let result = gate.present_buffer(frame, || {
			gate.commit_buffer([1920, 1080], || {
				gate.commit(|| panic!("must not take the geometry from the buffer"));
				wire.lock().push("buffer".to_owned());
				Ok::<_, ()>(())
			})
		});
		assert_eq!(result, Some(Ok(())));
		assert_eq!(*wire.lock(), ["geometry 1920x1080", "buffer", "deferred commit"]);
	}

	/// A gate whose first buffer brings state for its size, and what reached
	/// the target through it.
	fn gate_with_one_resize() -> (CommitGate, Arc<Mutex<Vec<&'static str>>>) {
		let wire = Arc::new(Mutex::new(Vec::new()));
		let (queued, deferred) = (Arc::clone(&wire), Arc::clone(&wire));
		let waiting = Mutex::new(Some("geometry"));
		let gate =
			CommitGate::new(move || deferred.lock().push("deferred commit")).with_sized(move |_| {
				let state = waiting.lock().take();
				queued.lock().extend(state);
				state.is_some()
			});
		gate.resume();
		(gate, wire)
	}

	#[test]
	fn state_for_a_buffer_outlasts_an_out_of_date_present_with_ui_commits_waiting() {
		let (gate, wire) = gate_with_one_resize();
		let frame = gate.acquire().unwrap();
		// A frame callback the present carries, then a commit during it.
		gate.request_frame_commit();
		let result = gate.present_buffer(frame, || {
			gate.commit_buffer([1920, 1080], || {
				gate.commit(|| panic!("must not split a present"));
				Err::<(), _>("out of date")
			})
		});
		assert_eq!(result, Some(Err("out of date")));
		gate.commit(|| panic!("must not apply the geometry to the old buffer"));
		gate.request_frame_commit();
		gate.end_frame(|| panic!("must not apply the geometry to the old buffer"));
		assert!(gate.pending(), "tick on a timer while the callback isn't armed");
		assert_eq!(*wire.lock(), ["geometry"]);

		// The swapchain made anew presents: the buffer takes the geometry.
		let result = gate.present_buffer(frame, || {
			gate.commit_buffer([1920, 1080], || {
				wire.lock().push("buffer");
				Ok::<_, &str>(())
			})
		});
		assert_eq!(result, Some(Ok(())));
		assert!(!gate.pending());
		gate.commit(|| wire.lock().push("UI commit"));
		assert_eq!(*wire.lock(), ["geometry", "buffer", "deferred commit", "UI commit"]);
	}

	#[test]
	fn a_failed_present_without_state_for_its_size_holds_no_commit_back() {
		let (gate, wire) = gate_with_one_resize();
		let frame = gate.acquire().unwrap();
		let present = |result: Result<(), &'static str>| {
			gate.present(frame, || gate.commit_buffer([1920, 1080], || result))
		};
		assert_eq!(present(Ok(())), Some(Ok(())));
		assert_eq!(present(Err("swap failed")), Some(Err("swap failed")));
		gate.commit(|| wire.lock().push("UI commit"));
		assert_eq!(*wire.lock(), ["geometry", "UI commit"]);
	}

	#[test]
	fn a_window_hidden_after_a_failed_present_commits_again_once_shown() {
		let (gate, wire) = gate_with_one_resize();
		let result = gate.present_buffer(gate.acquire().unwrap(), || {
			gate.commit_buffer([1920, 1080], || Err::<(), _>("out of date"))
		});
		assert_eq!(result, Some(Err("out of date")));
		gate.commit(|| panic!("must not apply the geometry to the old buffer"));
		gate.suspend();
		assert!(!gate.pending());
		gate.resume();
		gate.commit(|| wire.lock().push("UI commit"));
		assert_eq!(*wire.lock(), ["geometry", "UI commit"]);
	}

	#[cfg(native)]
	#[test]
	fn a_callback_requested_during_the_handoff_is_not_stranded() {
		use std::sync::atomic::{AtomicUsize, Ordering};

		use crate::{Builder, Qos};

		let (began, busy) = flume::bounded(0);
		let (resume, paused) = flume::bounded(0);
		let flushes = Arc::new(AtomicUsize::new(0));
		let count = Arc::clone(&flushes);
		let gate = CommitGate::new(move || {
			// Stop just after the first commit, before giving back ownership.
			if count.fetch_add(1, Ordering::Relaxed) == 0 {
				began.send(()).unwrap();
				paused.recv().unwrap();
			}
		});
		gate.resume();
		std::thread::scope(|scope| {
			let worker = Builder::new("commit-handoff", Qos::User)
				.spawn_scoped(scope, || {
					gate
						.present(gate.acquire().unwrap(), || {
							gate.commit(|| panic!("must not split the present"));
						})
						.unwrap();
				})
				.unwrap();
			busy.recv().unwrap();
			let other = CommitGate::new(|| panic!("independent window must be free"));
			let mut sent = false;
			other.commit(|| sent = true);
			assert!(sent);
			gate.commit(|| panic!("handoff still in progress"));
			resume.send(()).unwrap();
			worker.join().unwrap();
		});
		assert_eq!(flushes.load(Ordering::Relaxed), 2, "a commit after each callback request");
	}

	#[test]
	fn a_queued_frame_cannot_remap_a_hidden_or_reopened_window() {
		let gate = CommitGate::new(|| panic!("no deferred requests"));
		gate.resume();
		let queued = gate.acquire().unwrap();
		gate.suspend();
		assert_eq!(gate.acquire(), None);
		assert_eq!(gate.present(queued, || "hidden"), None);
		gate.resume();
		gate.request_frame_commit();
		assert_eq!(gate.present_buffer(queued, || Ok::<_, ()>("stale")), None);
		let mut sent = false;
		gate.end_frame(|| sent = true);
		assert!(sent, "the stale present must not take the new mapping's callback");
		assert_eq!(gate.present(gate.acquire().unwrap(), || "new"), Some("new"));
	}
}
