use std::{
	fs,
	path::{Path, PathBuf},
	process,
	sync::{
		Arc,
		atomic::{AtomicU32, Ordering},
	},
	thread,
	time::{Duration, Instant},
};

use flume::{Receiver, TryRecvError};
use stencil_thread::{Builder, Qos};

use super::{Event, Kind, Pump, files, regular_files, tree};

/// Latency of the watches under test.
const LATENCY: Duration = Duration::from_millis(50);
/// How long past the latency an event may take: a hang guard, as
/// `FSEvents` and a loaded run delay them.
const SLACK: Duration = Duration::from_secs(10);

/// A fresh directory under the temp dir as the OS spells it (on macOS
/// `/var/…`, a symbolic link to `/private/var/…`), removed on drop.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Self {
		static NEXT: AtomicU32 = AtomicU32::new(0);
		let dir = std::env::temp_dir().join(format!(
			"stencil-watch-{}-{}",
			process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		fs::create_dir_all(&dir).unwrap();
		Self(dir)
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.0);
	}
}

/// The receiving end of the sink's batches, each with when it arrived.
type Batches = Receiver<(Instant, Vec<Event>)>;

/// A sink feeding a channel, with its receiving end.
fn channel() -> (impl FnMut(Vec<Event>) + Send, Batches) {
	let (send, receive) = flume::unbounded();
	(move |events: Vec<Event>| drop(send.send((Instant::now(), events))), receive)
}

/// Waits until `wanted` arrives (in any batch), failing after the latency
/// plus slack.
fn expect(events: &Batches, wanted: &Event) {
	let deadline = Instant::now() + LATENCY + SLACK;
	let mut seen = Vec::new();
	while let Some(left) = deadline.checked_duration_since(Instant::now()) {
		match events.recv_timeout(left) {
			Ok((_, batch)) => {
				if batch.contains(wanted) {
					return;
				}
				seen.extend(batch);
			},
			Err(_) => break,
		}
	}
	panic!("no {wanted:?}; saw {seen:?}");
}

/// Drops pending batches (setup noise).
fn settle(events: &Batches) {
	thread::sleep(LATENCY * 4);
	while events.try_recv().is_ok() {}
}

#[test]
fn file_watch_follows_writes_atomic_saves_and_removal() {
	let scratch = Scratch::new();
	let path = scratch.0.join("doc.txt");
	fs::write(&path, "one").unwrap();
	let (sink, events) = channel();
	let watch = files(LATENCY, sink).unwrap();
	watch.add(&path);
	settle(&events);

	fs::write(&path, "two, longer").unwrap();
	expect(&events, &Event::File(path.clone()));

	// An atomic save: a new file renamed over the watched one.
	let temp = scratch.0.join(".doc.txt.tmp");
	fs::write(&temp, "three").unwrap();
	fs::rename(&temp, &path).unwrap();
	expect(&events, &Event::File(path.clone()));
	settle(&events);
	// The watch follows the new file.
	fs::write(&path, "four, after the save").unwrap();
	expect(&events, &Event::File(path.clone()));

	fs::remove_file(&path).unwrap();
	expect(&events, &Event::Removed(path.clone()));
	fs::write(&path, "back").unwrap();
	expect(&events, &Event::File(path));
}

#[test]
fn tree_watch_reports_a_file_written_in_place() {
	use std::io::Write as _;

	let scratch = Scratch::new();
	let file = scratch.0.join("f.txt");
	fs::write(&file, "x").unwrap();
	let (sink, events) = channel();
	let watch = tree(&scratch.0, LATENCY, sink).unwrap();
	watch.add(&scratch.0);
	settle(&events);
	// Appending keeps every entry: only the content changes.
	fs::OpenOptions::new()
		.append(true)
		.open(&file)
		.unwrap()
		.write_all(b"y")
		.unwrap();
	expect(&events, &Event::Dir(scratch.0.clone()));
}

#[test]
fn dropped_watches_never_call_the_sink() {
	let scratch = Scratch::new();
	let file = scratch.0.join("f.txt");
	fs::write(&file, "x").unwrap();
	let (tree_sink, tree_events) = channel();
	let (file_sink, file_events) = channel();
	let tree_watch = tree(&scratch.0, LATENCY, tree_sink).unwrap();
	tree_watch.add(&scratch.0);
	let file_watch = files(LATENCY, file_sink).unwrap();
	file_watch.add(&file);
	drop(tree_watch);
	drop(file_watch);
	// What arrived before the drops is setup noise.
	while tree_events.try_recv().is_ok() {}
	while file_events.try_recv().is_ok() {}
	fs::write(&file, "changed").unwrap();
	fs::write(scratch.0.join("new.txt"), "x").unwrap();
	thread::sleep(LATENCY * 6);
	// Nothing arrived, and the sinks are gone (their senders dropped).
	assert!(matches!(tree_events.try_recv(), Err(TryRecvError::Disconnected)));
	assert!(matches!(file_events.try_recv(), Err(TryRecvError::Disconnected)));
}

#[test]
fn pump_dedupes_and_keeps_a_files_last_state() {
	let (sink, events) = channel();
	let (pump, feed) = Pump::start(LATENCY, sink).unwrap();
	let (dir, file) = (Path::new("/w/dir"), Path::new("/w/file"));
	// Under one lock: a stalled test can't split them across batches.
	feed.batch(|batch| {
		for _ in 0..1000 {
			batch.push(dir, Kind::Dir);
		}
		batch.push(file, Kind::File);
		batch.push(file, Kind::Removed);
		batch.push(dir, Kind::Rescan);
	});
	let (_, mut batch) = events.recv_timeout(LATENCY + SLACK).unwrap();
	batch.sort_by_key(|event| format!("{event:?}"));
	assert_eq!(batch, [
		Event::Dir(dir.into()),
		Event::Removed(file.into()),
		Event::Rescan(dir.into())
	]);
	drop(pump);
}

#[test]
fn file_watch_flush_delivers_an_observed_change_without_the_latency() {
	let scratch = Scratch::new();
	let path = scratch.0.join("flush.txt");
	fs::write(&path, "one").unwrap();
	let long = Duration::from_secs(10);
	let (sink, events) = channel();
	let watch = files(long, sink).unwrap();
	watch.add(&path);
	watch.flush();
	while events.try_recv().is_ok() {}
	let started = Instant::now();
	fs::write(&path, "two").unwrap();
	let deadline = started + Duration::from_secs(5);
	loop {
		watch.flush();
		if let Ok((at, batch)) = events.recv_timeout(Duration::from_millis(20)) {
			assert!(
				batch
					.iter()
					.any(|event| matches!(event, Event::File(found) if found == &path)),
				"{batch:?}"
			);
			assert!(at.duration_since(started) < Duration::from_secs(5), "waited out the latency");
			return;
		}
		assert!(Instant::now() < deadline, "flush did not deliver the observed change");
	}
}

#[test]
fn file_watch_flush_with_nothing_pending_returns() {
	let (sink, _events) = channel();
	let watch = files(Duration::from_secs(10), sink).unwrap();
	let started = Instant::now();
	watch.flush();
	assert!(started.elapsed() < Duration::from_secs(1), "flush waited with nothing pending");
}

#[test]
fn flush_waits_for_a_running_sink() {
	let (started, started_rx) = flume::bounded(1);
	let (release, release_rx) = flume::bounded(1);
	let (pump, feed) = Pump::start(Duration::from_secs(10), move |_| {
		started.send(()).unwrap();
		release_rx.recv().unwrap();
	})
	.unwrap();
	let pump = Arc::new(pump);
	feed.push(Path::new("/w/file"), Kind::File);
	let (first_done, first_rx) = flume::bounded(1);
	let (second_done, second_rx) = flume::bounded(1);
	let first_pump = Arc::clone(&pump);
	let first = Builder::new("flush-test-first", Qos::User)
		.spawn(move || {
			first_pump.flush();
			first_done.send(()).unwrap();
		})
		.unwrap();
	started_rx.recv_timeout(SLACK).unwrap();
	// A second flush waits for the batch already in the sink too.
	let second_pump = Arc::clone(&pump);
	let second = Builder::new("flush-test-second", Qos::User)
		.spawn(move || {
			second_pump.flush();
			second_done.send(()).unwrap();
		})
		.unwrap();
	assert!(
		first_rx.recv_timeout(Duration::from_millis(100)).is_err(),
		"flush returned during the sink"
	);
	assert!(
		second_rx.recv_timeout(Duration::from_millis(100)).is_err(),
		"flush returned during the sink"
	);
	release.send(()).unwrap();
	first_rx.recv_timeout(SLACK).unwrap();
	second_rx.recv_timeout(SLACK).unwrap();
	first.join().unwrap();
	second.join().unwrap();
	drop(pump);
}

/// Waits until `wanted` arrives, returning every event seen up to it.
fn collect_until(events: &Batches, wanted: &Event) -> Vec<Event> {
	let deadline = Instant::now() + LATENCY + SLACK;
	let mut seen = Vec::new();
	while let Some(left) = deadline.checked_duration_since(Instant::now()) {
		match events.recv_timeout(left) {
			Ok((_, batch)) => {
				let done = batch.contains(wanted);
				seen.extend(batch);
				if done {
					return seen;
				}
			},
			Err(_) => break,
		}
	}
	panic!("no {wanted:?}; saw {seen:?}");
}

#[test]
fn regular_file_watch_ignores_a_directory_until_it_is_a_file() {
	let scratch = Scratch::new();
	let path = scratch.0.join("becomes");
	let sentinel = scratch.0.join("sentinel.txt");
	fs::write(&sentinel, "a").unwrap();
	let (sink, events) = channel();
	let watch = regular_files(LATENCY, sink).unwrap();
	watch.add(&path);
	watch.add(&sentinel);
	settle(&events);

	// A missing path becoming a directory is no event.
	fs::create_dir(&path).unwrap();
	fs::write(&sentinel, "b").unwrap();
	let seen = collect_until(&events, &Event::File(sentinel));
	assert!(
		seen
			.iter()
			.all(|event| !matches!(event, Event::File(p) | Event::Removed(p) if *p == path)),
		"directory reported: {seen:?}"
	);

	// A directory replaced by a file is a File event.
	fs::remove_dir(&path).unwrap();
	fs::write(&path, "x").unwrap();
	expect(&events, &Event::File(path));
}

#[test]
fn regular_file_watch_reports_a_file_replaced_by_a_directory_as_removed() {
	let scratch = Scratch::new();
	let path = scratch.0.join("gone.txt");
	let sentinel = scratch.0.join("sentinel.txt");
	fs::write(&path, "x").unwrap();
	fs::write(&sentinel, "a").unwrap();
	let (sink, events) = channel();
	let watch = regular_files(LATENCY, sink).unwrap();
	watch.add(&path);
	watch.add(&sentinel);
	settle(&events);

	fs::remove_file(&path).unwrap();
	fs::create_dir(&path).unwrap();
	fs::write(&sentinel, "b").unwrap();
	let seen = collect_until(&events, &Event::File(sentinel));
	assert!(seen.contains(&Event::Removed(path.clone())), "no removal: {seen:?}");
	assert!(
		seen
			.iter()
			.all(|event| !matches!(event, Event::File(p) if *p == path)),
		"directory reported as a file: {seen:?}"
	);
}

#[test]
fn files_watch_reports_a_created_directory() {
	let scratch = Scratch::new();
	let path = scratch.0.join("themes");
	let (sink, events) = channel();
	let watch = files(LATENCY, sink).unwrap();
	watch.add(&path);
	settle(&events);
	fs::create_dir(&path).unwrap();
	expect(&events, &Event::File(path));
}
