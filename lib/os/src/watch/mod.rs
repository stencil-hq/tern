//! File system watching off the UI thread: directory-granularity watches of
//! a tree (the Files pane re-lists the directories they name) and per-file
//! watches (an editor's open files).
//!
//! - macOS: recursive `FSEvents` streams for trees (directory events, no
//!   per-file events), kqueue `EVFILT_VNODE` for files.
//! - Linux: inotify, one shallow watch per directory the caller lists.
//! - Windows: `ReadDirectoryChangesW`, recursive on the root for trees and on
//!   each file's folder for files.
//!
//! Each watch owns a delivery thread that hands the sink batches at most
//! every `latency`, with duplicates merged and a file's last state winning
//! ([`Event::File`] or [`Event::Removed`]). Files the OS cannot watch are
//! polled once a second. Dropping a watch stops it: its threads exit and the
//! sink is never called again once the drop returns (unless the drop runs
//! inside the sink, which then returns for the last time).

mod files;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as imp;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as imp;
#[cfg(test)]
mod tests;

use std::{
	collections::HashMap,
	io, mem,
	path::{self, Path, PathBuf},
	sync::Arc,
	thread::{self, JoinHandle},
	time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex, MutexGuard};
use stencil_thread::{Builder, Qos};

/// One change a watch reports.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Event {
	/// Entries directly inside this directory were added, removed, renamed
	/// or changed (tree watches; directory granularity).
	Dir(PathBuf),
	/// This watched file's content or metadata changed (file watches).
	File(PathBuf),
	/// This watched file was removed or renamed away (file watches).
	Removed(PathBuf),
	/// Events were lost under this path (queue overflow, `MustScanSubDirs`,
	/// a root replaced); re-read it recursively.
	Rescan(PathBuf),
}

/// A directory-granularity watch of a tree; dropping it stops watching.
pub struct TreeWatch {
	/// The OS watch (stopped first on drop).
	inner: imp::Tree,
	/// The delivery thread (stopped after the OS watch).
	_pump: Pump,
}

/// Watches the directory tree at `root`.
///
/// Recursive `FSEvents` on macOS (latency passed to the stream; a moved or
/// removed root reports `Rescan(root)`), recursive `ReadDirectoryChangesW`
/// on Windows, shallow inotify on Linux (the root only until
/// [`TreeWatch::add`]). Reported paths are absolute and start
/// with `root` as given (made absolute; on macOS `/private/var` is reported
/// as `/var` when that is how `root` was spelled).
///
/// # Errors
/// When `root` cannot be watched (missing, not a directory, no watch left)
/// or the delivery thread cannot start.
pub fn tree(
	root: &Path,
	latency: Duration,
	sink: impl FnMut(Vec<Event>) + Send + 'static,
) -> io::Result<TreeWatch> {
	// Absolute, without a trailing separator.
	let root: PathBuf = path::absolute(root)?.components().collect();
	let (pump, feed) = Pump::start(latency, sink)?;
	let inner = match imp::Tree::new(&root, latency, feed) {
		Ok(inner) => inner,
		Err(error) => {
			tracing::warn!(root = %root.display(), error = %error, "cannot watch the tree");
			return Err(error);
		},
	};
	tracing::debug!(root = %root.display(), "tree watch started");
	Ok(TreeWatch { inner, _pump: pump })
}

impl TreeWatch {
	/// Whether one watch covers the whole tree (macOS, Windows); when false
	/// the caller `add`s each directory it has listed.
	#[must_use]
	pub const fn recursive(&self) -> bool {
		imp::Tree::RECURSIVE
	}

	/// Also watch directory `dir` (no-op when recursive).
	pub fn add(&self, dir: &Path) {
		self.inner.add(dir);
	}

	/// Stop watching `dir` (no-op when recursive).
	pub fn remove(&self, dir: &Path) {
		self.inner.remove(dir);
	}

	/// Whether the watch sees every change: false on volumes whose changes
	/// the OS does not report (network file systems), once an `add` failed
	/// for lack of watches, or while the OS watch is dead (a removed root on
	/// Windows, re-armed once it is back). The caller then polls.
	#[must_use]
	pub fn live(&self) -> bool {
		self.inner.live()
	}
}

/// Per-file watches (the editor's open files); dropping it stops them.
pub struct FileWatch {
	/// The OS watch (stopped first on drop).
	inner: imp::Files,
	/// The delivery thread (stopped after the OS watch).
	pump:  Pump,
}

/// Watches individual files (added with [`FileWatch::add`]), directories
/// included.
///
/// kqueue `EVFILT_VNODE` on macOS, inotify on Linux,
/// `ReadDirectoryChangesW` on the parent folder on Windows; each file's
/// folder is watched too, so atomic saves (a new file renamed over the old)
/// report [`Event::File`] and the watch follows the new file. Files the OS
/// cannot watch are polled every second. Batches come at most every
/// `latency` (the editor uses 50 ms).
///
/// # Errors
/// When the OS watch or its threads cannot start.
pub fn files(
	latency: Duration,
	sink: impl FnMut(Vec<Event>) + Send + 'static,
) -> io::Result<FileWatch> {
	watch_files(latency, sink, false)
}

/// Like [`files`], but only regular files count as present.
///
/// A directory at a watched path is missing: creating one reports nothing,
/// and replacing a file with a directory reports [`Event::Removed`].
///
/// # Errors
/// When the OS watch or its threads cannot start.
pub fn regular_files(
	latency: Duration,
	sink: impl FnMut(Vec<Event>) + Send + 'static,
) -> io::Result<FileWatch> {
	watch_files(latency, sink, true)
}

fn watch_files(
	latency: Duration,
	sink: impl FnMut(Vec<Event>) + Send + 'static,
	regular: bool,
) -> io::Result<FileWatch> {
	let (pump, feed) = Pump::start(latency, sink)?;
	let inner = match imp::Files::new(feed, regular) {
		Ok(inner) => inner,
		Err(error) => {
			tracing::warn!(error = %error, "cannot start the file watch");
			return Err(error);
		},
	};
	tracing::debug!("file watch started");
	Ok(FileWatch { inner, pump })
}

impl FileWatch {
	/// Starts watching `path` (made absolute; events name it as given). A
	/// missing file is watched for its creation.
	pub fn add(&self, path: &Path) {
		if let Ok(path) = path::absolute(path) {
			self.inner.set.lock().add(&path);
		}
	}

	/// Stops watching `path`.
	pub fn remove(&self, path: &Path) {
		if let Ok(path) = path::absolute(path) {
			self.inner.set.lock().remove(&path);
		}
	}

	/// Delivers what is pending now, without waiting out `latency`, and
	/// returns once the sink has handled it, including a batch already in the
	/// sink. Returns at once when called from inside the sink.
	pub fn flush(&self) {
		self.pump.flush();
	}
}

/// What happened to a pending path, as bits of [`Pending::paths`].
#[derive(Clone, Copy)]
enum Kind {
	/// [`Event::Dir`].
	Dir     = 1,
	/// [`Event::File`].
	File    = 2,
	/// [`Event::Removed`].
	Removed = 4,
	/// [`Event::Rescan`].
	Rescan  = 8,
}

/// Events waiting for the next delivery.
#[derive(Default)]
struct Pending {
	/// Each path's [`Kind`] bits.
	paths:     HashMap<PathBuf, u8>,
	/// When the oldest pending event arrived.
	since:     Option<Instant>,
	/// Flush requests made so far.
	requested: u64,
	/// Flush requests whose pending events the sink has handled.
	done:      u64,
	/// The watch was dropped.
	stop:      bool,
}

/// The queue between the OS watch and the delivery thread.
#[derive(Default)]
struct Queue {
	/// The pending events.
	state: Mutex<Pending>,
	/// Signals new events and stop.
	wake:  Condvar,
}

/// The OS side's handle for queueing events.
#[derive(Clone)]
struct Feed(Arc<Queue>);

impl Feed {
	/// Queues one event.
	fn push(&self, path: &Path, kind: Kind) {
		self.batch(|batch| batch.push(path, kind));
	}

	/// Queues events under one lock.
	fn batch<R>(&self, fill: impl FnOnce(&mut Batch<'_>) -> R) -> R {
		let mut state = self.0.state.lock();
		let result = fill(&mut Batch(&mut state));
		if state.since.is_none() && !state.paths.is_empty() {
			state.since = Some(Instant::now());
			self.0.wake.notify_all();
		}
		result
	}
}

/// Events being queued under the queue's lock.
struct Batch<'a>(&'a mut Pending);

impl Batch<'_> {
	/// Queues `kind` for `path` (allocating only for a path not pending yet);
	/// `File` and `Removed` replace each other.
	fn push(&mut self, path: &Path, kind: Kind) {
		let merge = |bits: u8| match kind {
			Kind::File => (bits & !(Kind::Removed as u8)) | Kind::File as u8,
			Kind::Removed => (bits & !(Kind::File as u8)) | Kind::Removed as u8,
			Kind::Dir | Kind::Rescan => bits | kind as u8,
		};
		if let Some(bits) = self.0.paths.get_mut(path) {
			*bits = merge(*bits);
		} else {
			self.0.paths.insert(path.to_path_buf(), merge(0));
		}
	}
}

/// The delivery thread: batches the queue to the sink at most every
/// latency.
struct Pump {
	/// The queue it drains.
	queue:  Arc<Queue>,
	/// The thread, joined on drop.
	thread: Option<JoinHandle<()>>,
}

impl Pump {
	/// Starts the delivery thread for `sink`.
	fn start(
		latency: Duration,
		sink: impl FnMut(Vec<Event>) + Send + 'static,
	) -> io::Result<(Self, Feed)> {
		let queue = Arc::new(Queue::default());
		let drained = Arc::clone(&queue);
		tracing::debug!(latency = ?latency, "watch delivery thread starting");
		let thread = Builder::new("stencil-watch", Qos::User)
			.spawn(move || deliver(&drained, latency, sink))?;
		let feed = Feed(Arc::clone(&queue));
		Ok((Self { queue, thread: Some(thread) }, feed))
	}

	/// Delivers pending events now and waits for the sink to handle them.
	/// Returns at once when called from the delivery thread (inside the sink).
	fn flush(&self) {
		if self
			.thread
			.as_ref()
			.is_some_and(|thread| thread.thread().id() == thread::current().id())
		{
			return;
		}
		let mut state = self.queue.state.lock();
		if state.stop {
			return;
		}
		state.requested += 1;
		let requested = state.requested;
		self.queue.wake.notify_all();
		while state.done < requested && !state.stop {
			self.queue.wake.wait(&mut state);
		}
	}
}

impl Drop for Pump {
	fn drop(&mut self) {
		self.queue.state.lock().stop = true;
		self.queue.wake.notify_all();
		if let Some(thread) = self.thread.take()
			&& thread.thread().id() != thread::current().id()
		{
			let _ = thread.join();
		}
	}
}

/// The delivery loop: waits for events, lets them gather for `latency`
/// after the first, then calls the sink with the lock released.
fn deliver(queue: &Queue, latency: Duration, mut sink: impl FnMut(Vec<Event>)) {
	let mut state = queue.state.lock();
	loop {
		if state.stop {
			tracing::debug!("watch delivery thread exiting");
			return;
		}
		if state.done < state.requested {
			if state.paths.is_empty() {
				state.done = state.requested;
				queue.wake.notify_all();
			} else {
				let batch = drain(&mut state.paths);
				state.since = None;
				tracing::trace!(count = batch.len(), "watch batch delivered");
				MutexGuard::unlocked(&mut state, || sink(batch));
			}
			continue;
		}
		let Some(since) = state.since else {
			queue.wake.wait(&mut state);
			continue;
		};
		if let Some(due) = since.checked_add(latency)
			&& Instant::now() < due
		{
			queue.wake.wait_until(&mut state, due);
			continue;
		}
		let batch = drain(&mut state.paths);
		state.since = None;
		tracing::trace!(count = batch.len(), "watch batch delivered");
		MutexGuard::unlocked(&mut state, || sink(batch));
	}
}

/// The pending paths as events (every bit of each), leaving the map empty.
fn drain(paths: &mut HashMap<PathBuf, u8>) -> Vec<Event> {
	let kinds = [
		(Kind::Rescan, Event::Rescan as fn(PathBuf) -> Event),
		(Kind::Dir, Event::Dir),
		(Kind::File, Event::File),
		(Kind::Removed, Event::Removed),
	];
	let mut events = Vec::with_capacity(paths.len());
	for (mut path, bits) in paths.drain() {
		let mut rest = bits;
		for (kind, event) in kinds {
			let bit = kind as u8;
			if rest & bit != 0 {
				rest &= !bit;
				// The last event takes the path itself.
				events.push(event(if rest == 0 {
					mem::take(&mut path)
				} else {
					path.clone()
				}));
			}
		}
	}
	if paths.capacity() > 4096 {
		paths.shrink_to(64);
	}
	events
}
