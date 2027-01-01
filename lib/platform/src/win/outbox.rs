//! Hands items to a receiver that may stall, on a thread of its own, so the
//! sender never waits for it: UI Automation events, whose delivery blocks for
//! as long as a client is slow to take them (see `a11y`).
//! Platform-independent so it is tested on every host.

use std::{
	io,
	panic::{AssertUnwindSafe, catch_unwind},
};

use flume::{Receiver, Sender, TrySendError};
use stencil_thread::{Builder, Qos};

/// How many items wait for a stalled receiver before the oldest is dropped.
const BACKLOG: usize = 64;

/// A queue delivered in order on its own thread, which ends once the outbox
/// is dropped and the queue is empty.
pub struct Outbox<T> {
	queue:  Sender<T>,
	/// The thread's end of the queue, to make room in a full one.
	oldest: Receiver<T>,
}

impl<T: Send + 'static> Outbox<T> {
	/// Starts the thread, named `name`. It runs `prepare` first, then the
	/// delivery that returned for each item; one that panics loses only its
	/// item (the panic hook has reported it).
	///
	/// # Errors
	///
	/// The OS refused to create the thread.
	pub fn start<D: FnMut(T)>(
		name: &str,
		prepare: impl FnOnce() -> D + Send + 'static,
	) -> io::Result<Self> {
		let (queue, waiting) = flume::bounded(BACKLOG);
		let oldest = waiting.clone();
		Builder::new(name, Qos::User).spawn(move || {
			let mut deliver = prepare();
			for item in waiting {
				if catch_unwind(AssertUnwindSafe(|| deliver(item))).is_err() {
					tracing::error!("a delivery panicked");
				}
			}
		})?;
		Ok(Self { queue, oldest })
	}

	/// Queues `item` without waiting. With [`BACKLOG`] items undelivered, the
	/// oldest makes room: the latest ones tell a receiver that recovers more.
	pub fn send(&self, mut item: T) {
		while let Err(TrySendError::Full(back)) = self.queue.try_send(item) {
			let _ = self.oldest.try_recv();
			item = back;
		}
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;

	/// Longer than any delivery takes, so a wait this long has failed.
	const DEADLINE: Duration = Duration::from_secs(5);

	/// An outbox whose receiver reports each item as it arrives, then stalls
	/// until the returned sender lets it go on.
	fn stalling() -> (Outbox<usize>, Receiver<usize>, Sender<()>) {
		let (arrive, arrived) = flume::unbounded();
		let (resume, resumed) = flume::unbounded::<()>();
		let outbox = Outbox::start("test-outbox", move || {
			move |item| {
				arrive.send(item).expect("the test listens");
				resumed
					.recv_timeout(DEADLINE)
					.expect("the sender went on while the receiver stalled");
			}
		})
		.expect("a thread");
		(outbox, arrived, resume)
	}

	#[test]
	fn a_stalled_receiver_does_not_hold_the_sender() {
		let (outbox, arrived, resume) = stalling();
		for item in 0..3 {
			outbox.send(item);
		}
		assert_eq!(arrived.recv_timeout(DEADLINE), Ok(0));
		assert!(arrived.is_empty(), "one at a time");
		for item in 1..3 {
			resume.send(()).expect("the receiver waits");
			assert_eq!(arrived.recv_timeout(DEADLINE), Ok(item));
		}
		resume.send(()).expect("the receiver waits");
	}

	#[test]
	fn a_long_stall_drops_the_oldest() {
		let (outbox, arrived, resume) = stalling();
		outbox.send(0);
		assert_eq!(arrived.recv_timeout(DEADLINE), Ok(0));
		let last = BACKLOG + 10;
		for item in 1..=last {
			outbox.send(item);
		}
		for item in last - BACKLOG + 1..=last {
			resume.send(()).expect("the receiver waits");
			assert_eq!(arrived.recv_timeout(DEADLINE), Ok(item));
		}
		resume.send(()).expect("the receiver waits");
	}

	#[test]
	fn a_panicking_delivery_loses_only_its_item() {
		let (arrive, arrived) = flume::unbounded();
		let outbox = Outbox::start("test-outbox", move || {
			move |item: usize| {
				assert_ne!(item, 0, "injected");
				arrive.send(item).expect("the test listens");
			}
		})
		.expect("a thread");
		outbox.send(0);
		outbox.send(1);
		assert_eq!(arrived.recv_timeout(DEADLINE), Ok(1));
	}
}
