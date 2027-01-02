//! Directory listings on the daemon's machine ([`Client::list_dir`]).

#[cfg(wasm)]
use std::{
	future::poll_fn,
	task::{Poll, Waker},
};

#[cfg(native)]
use parking_lot::Condvar;

use super::*;

/// What a [`Listing`] received so far.
#[derive(Debug, Default)]
pub(super) struct Listed {
	batches:  Mutex<Batches>,
	#[cfg(native)]
	finished: Condvar,
}

#[derive(Debug, Default)]
struct Batches {
	/// Entries not drained yet.
	entries: Vec<Entry>,
	/// The last batch came.
	done:    bool,
	/// The absolute directory the daemon listed.
	root:    Option<String>,
	/// Why it failed.
	error:   Option<String>,
	/// The browser upload awaiting the last batch.
	#[cfg(wasm)]
	waiting: Option<Waker>,
}

impl Listed {
	/// Files a batch the daemon sent.
	pub(super) fn receive(
		&self,
		entries: Vec<Entry>,
		root: String,
		done: bool,
		error: Option<String>,
	) {
		let mut batches = self.batches.lock();
		batches.entries.extend(entries);
		batches.root = Some(root);
		batches.done = done;
		batches.error = error;
		if done {
			self.finish(batches);
		}
	}

	/// Ends the listing with `error` (the connection dropped).
	pub(super) fn fail(&self, error: &str) {
		let mut batches = self.batches.lock();
		batches.done = true;
		batches.error = Some(error.to_owned());
		self.finish(batches);
	}

	/// Wakes a waiter for the complete listing.
	#[cfg(native)]
	fn finish(&self, _batches: parking_lot::MutexGuard<'_, Batches>) {
		self.finished.notify_all();
	}

	#[cfg(wasm)]
	fn finish(&self, mut batches: parking_lot::MutexGuard<'_, Batches>) {
		let waiting = batches.waiting.take();
		drop(batches);
		if let Some(waiting) = waiting {
			waiting.wake();
		}
	}
}

/// A directory listing in progress ([`Client::list_dir`]); dropping it
/// before it is done cancels it.
#[derive(Debug)]
pub struct Listing {
	/// Its id on the connection.
	id:     u64,
	/// What arrived.
	listed: Arc<Listed>,
	/// The connection, to cancel.
	shared: Arc<Shared>,
}

impl Listing {
	/// Takes the entries that arrived since the last call, and whether the
	/// listing is complete (as `browse::Walk::drain`).
	pub fn drain(&self) -> (Vec<Entry>, bool) {
		let mut listed = self.listed.batches.lock();
		(std::mem::take(&mut listed.entries), listed.done)
	}

	/// Waits on a transfer worker for the last batch or a disconnection,
	/// taking all remaining entries. `None` if the timeout elapsed first.
	#[cfg(native)]
	pub(crate) fn wait(&self, timeout: Duration) -> Option<Vec<Entry>> {
		let deadline = Instant::now() + timeout;
		let mut batches = self.listed.batches.lock();
		while !batches.done {
			if self
				.listed
				.finished
				.wait_until(&mut batches, deadline)
				.timed_out()
			{
				break;
			}
		}
		batches.done.then(|| std::mem::take(&mut batches.entries))
	}

	/// The absolute directory listed, once the daemon answered.
	pub fn root(&self) -> Option<String> {
		self.listed.batches.lock().root.clone()
	}

	/// Why the listing failed (not a directory, unreadable, the connection
	/// dropped).
	pub fn error(&self) -> Option<String> {
		self.listed.batches.lock().error.clone()
	}
}

impl Drop for Listing {
	fn drop(&mut self) {
		if self.listed.batches.lock().done {
			return;
		}
		let removed = self.shared.subsystems().listings.remove(self.id).is_some();
		if removed {
			self.shared.send(&Request::CancelList { id: self.id });
		}
	}
}

impl Client {
	/// Lists a browser upload's destination and awaits even its final batch
	/// without blocking the page. A failed or partial listing is not safe
	/// to use for picking names.
	#[cfg(wasm)]
	#[expect(clippy::future_not_send, reason = "the timeout belongs to the page")]
	pub(crate) async fn list_upload_dir(&self, path: &str) -> io::Result<(String, Vec<Entry>)> {
		self.require_web_link()?;
		let listing = self.list_dir(path, Depth::Children { hidden: true }, false);
		let complete = poll_fn(|cx| {
			let mut batches = listing.listed.batches.lock();
			if !batches.done {
				if let Some(waiting) = &mut batches.waiting {
					waiting.clone_from(cx.waker());
				} else {
					batches.waiting = Some(cx.waker().clone());
				}
				return Poll::Pending;
			}
			if let Some(error) = batches.error.take() {
				return Poll::Ready(Err(io::Error::other(error)));
			}
			let root = batches.root.take().ok_or_else(|| {
				io::Error::other(stencil_i18n::tr!("stage.upload.the_host_did_not_answer").into_owned())
			});
			Poll::Ready(root.map(|root| (root, std::mem::take(&mut batches.entries))))
		});
		crate::daemon::websocket::within(Duration::from_secs(10), complete)
			.await
			.ok_or_else(|| {
				io::Error::new(
					io::ErrorKind::TimedOut,
					stencil_i18n::tr!("stage.upload.host_timed_out").into_owned(),
				)
			})?
	}

	/// Starts listing `path` on the daemon's machine (`~` is its user's
	/// home): its children or the tree below it, directories only with
	/// `dirs_only`. Batches arrive in the background and wake the window;
	/// dropping the [`Listing`] cancels it.
	pub fn list_dir(&self, path: &str, depth: Depth, dirs_only: bool) -> Listing {
		let listed = Arc::new(Listed::default());
		let id = self
			.shared
			.subsystems()
			.listings
			.insert(Arc::clone(&listed));
		self
			.shared
			.send(&Request::ListDir { id, path: path.to_owned(), depth, dirs_only });
		Listing { id, listed, shared: Arc::clone(&self.shared) }
	}
}
