//! What commands print while they run. Over ACP Antigravity sends it when a
//! command has ended. One that takes longer goes to the background after some
//! seconds (`WaitMsBeforeAsync`, 10 in most calls), and from then on `agy`
//! writes what it prints to `tasks/task-<step>.log` of the conversation.

use std::{
	collections::HashMap,
	fs::{self, File},
	io::{self, Read as _, Seek as _, SeekFrom},
	path::{Path, PathBuf},
	time::Duration,
};

use flume::{Receiver, Sender};
use stencil_os::watch::{self, Event, FileWatch};
use stencil_thread::{Builder, Qos, Wake};

use super::{directory, history, uuid};

const LATENCY: Duration = Duration::from_millis(50);
/// The most command output kept for display. Older bytes give way first.
pub(crate) const TAIL_BYTES: usize = 256 * 1024;
/// Don't read more of the log than can be shown.
const PIECE: u64 = TAIL_BYTES as u64;

/// Follows the commands of one conversation until it is dropped.
pub(crate) struct Live {
	requests: Sender<Request>,
	reports:  Receiver<Report>,
	calls:    HashMap<String, bool>,
	flushing: usize,
}

enum Request {
	Start(String),
	Finish { call: String, flush: bool },
}

enum Report {
	Output(String, String),
	Flushed,
}

impl Live {
	pub(crate) fn follow(home: &Path, session: &str, wake: Wake) -> Option<Self> {
		if !uuid(session) {
			return None;
		}
		let (requests, rx) = flume::unbounded();
		let (tx, reports) = flume::unbounded();
		let (home, session) = (home.to_owned(), session.to_owned());
		Builder::new("acp-agy-live", Qos::Utility)
			.spawn(move || follow(&home, &session, &rx, &tx, &wake))
			.ok()?;
		Some(Self { requests, reports, calls: HashMap::new(), flushing: 0 })
	}

	/// Watch only the running calls. One without a result gets a final read.
	pub(crate) fn track<'a>(
		&mut self,
		running: impl Iterator<Item = &'a str>,
		flush: impl Fn(&str) -> bool,
	) {
		for call in running {
			if let Some(seen) = self.calls.get_mut(call) {
				*seen = true;
			} else {
				let call = call.to_owned();
				let _ = self.requests.send(Request::Start(call.clone()));
				self.calls.insert(call, true);
			}
		}
		self.calls.retain(|call, seen| {
			if std::mem::take(seen) {
				return true;
			}
			let flush = flush(call);
			if self
				.requests
				.send(Request::Finish { call: call.clone(), flush })
				.is_ok()
				&& flush
			{
				self.flushing += 1;
			}
			false
		});
	}

	/// Pieces ready to display, in the order they were read.
	pub(crate) fn printed(&mut self) -> impl Iterator<Item = (String, String)> + '_ {
		self.reports.try_iter().filter_map(|report| match report {
			Report::Output(call, text) => Some((call, text)),
			Report::Flushed => {
				self.flushing -= 1;
				None
			},
		})
	}

	pub(crate) fn idle(&self) -> bool {
		self.calls.is_empty() && (self.flushing == 0 || self.reports.is_disconnected())
	}
}

/// How far the log of one command is read.
struct Log {
	path: PathBuf,
	read: u64,
}

struct Tail<'a> {
	home:    &'a Path,
	session: &'a str,
	files:   FileWatch,
	db:      PathBuf,
	wal:     PathBuf,
	// `None` while agy hasn't stored the step for a running call.
	logs:    HashMap<String, Option<Log>>,
}

impl<'a> Tail<'a> {
	fn new(home: &'a Path, session: &'a str, changed: Sender<Vec<Event>>) -> io::Result<Self> {
		let files = watch::files(LATENCY, move |events| {
			let _ = changed.send(events);
		})?;
		let db = home
			.join(".gemini/antigravity-cli/conversations")
			.join(format!("{session}.db"));
		let wal = db.with_extension("db-wal");
		Ok(Self { home, session, files, db, wal, logs: HashMap::new() })
	}

	fn start(&mut self, call: String, tx: &Sender<Report>) -> bool {
		// Subscribe before looking up the step. The database and its WAL can
		// change independently.
		self.files.add(&self.db);
		self.files.add(&self.wal);
		let mut log = Log::of(self.home, self.session, &call);
		let news = log
			.as_mut()
			.is_some_and(|log| log.watch_and_read(&self.files, self.home, &call, tx));
		self.logs.insert(call, log);
		self.unwatch_database();
		news
	}

	fn finish(&mut self, call: &str, flush: bool, tx: &Sender<Report>) -> bool {
		let Some(log) = self.logs.remove(call) else {
			return false;
		};
		if let Some(log) = &log {
			self.files.remove(&log.path);
		}
		self.unwatch_database();
		if flush {
			// The completion can beat the notification of the last write.
			if let Some(mut log) = log.or_else(|| Log::of(self.home, self.session, call)) {
				log.emit(self.home, call, tx);
			}
			return tx.send(Report::Flushed).is_ok();
		}
		false
	}

	fn changed(&mut self, events: &[Event], tx: &Sender<Report>) -> bool {
		let touched = |path: &Path| {
			events.iter().any(|event| match event {
				Event::File(file) => file == path,
				Event::Rescan(root) => path.starts_with(root),
				_ => false,
			})
		};
		let stored = touched(&self.db) || touched(&self.wal);
		let mut news = false;
		for (call, log) in &mut self.logs {
			if let Some(log) = log {
				if touched(&log.path) {
					news |= log.emit(self.home, call, tx);
				}
			} else if stored && let Some(mut found) = Log::of(self.home, self.session, call) {
				news |= found.watch_and_read(&self.files, self.home, call, tx);
				*log = Some(found);
			}
		}
		if stored {
			self.unwatch_database();
		}
		news
	}

	fn unwatch_database(&self) {
		if self.logs.values().all(Option::is_some) {
			self.files.remove(&self.db);
			self.files.remove(&self.wal);
		}
	}
}

fn follow(
	home: &Path,
	session: &str,
	requests: &Receiver<Request>,
	tx: &Sender<Report>,
	wake: &Wake,
) {
	let (changed, events) = flume::unbounded();
	let Ok(mut tail) = Tail::new(home, session, changed) else {
		return;
	};
	enum In {
		Request(Request),
		Events(Vec<Event>),
	}
	while let Some(input) = flume::Selector::new()
		.recv(requests, |msg| msg.ok().map(In::Request))
		.recv(&events, |msg| msg.ok().map(In::Events))
		.wait()
	{
		let news = match input {
			In::Request(Request::Start(call)) => tail.start(call, tx),
			In::Request(Request::Finish { call, flush }) => tail.finish(&call, flush, tx),
			In::Events(events) => tail.changed(&events, tx),
		};
		if news {
			wake.wake();
		}
	}
}

impl Log {
	fn of(home: &Path, session: &str, call: &str) -> Option<Self> {
		let step = history::step_for_call(home, session, call)?;
		let parts = [".gemini", "antigravity-cli", "brain", session, ".system_generated", "tasks"];
		let tasks = match directory(home.to_owned(), &parts) {
			Ok(tasks) => tasks,
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				let mut tasks = home.to_owned();
				tasks.extend(parts);
				tasks
			},
			Err(_) => return None,
		};
		let path = tasks.join(format!("task-{step}.log"));
		if path.symlink_metadata().is_ok_and(|meta| !meta.is_file()) {
			return None;
		}
		Some(Self { path, read: 0 })
	}

	fn watch_and_read(
		&mut self,
		files: &FileWatch,
		home: &Path,
		call: &str,
		tx: &Sender<Report>,
	) -> bool {
		// The first (or all) of the bytes can be there before registration.
		files.add(&self.path);
		self.emit(home, call, tx)
	}

	fn emit(&mut self, home: &Path, call: &str, tx: &Sender<Report>) -> bool {
		if self
			.path
			.ancestors()
			.skip(1)
			.take_while(|&dir| dir != home)
			.any(|dir| !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()))
		{
			return false;
		}
		match piece(&self.path, &mut self.read) {
			Ok(text) if !text.is_empty() => tx.send(Report::Output(call.to_owned(), text)).is_ok(),
			Ok(_) => false,
			Err(error) if error.kind() == io::ErrorKind::NotFound => false,
			Err(error) => {
				tracing::debug!(%error, "cannot read what a command of Antigravity prints");
				false
			},
		}
	}
}

/// What log `path` got after its first `read` bytes, without a character that
/// is only half there.
fn piece(path: &Path, read: &mut u64) -> io::Result<String> {
	let meta = fs::symlink_metadata(path)?;
	let size = meta.len();
	if !meta.is_file() || size <= *read {
		return Ok(String::new());
	}
	let mut file = File::open(path)?;
	let from = (*read).max(size.saturating_sub(PIECE));
	file.seek(SeekFrom::Start(from))?;
	let mut bytes = Vec::new();
	file.take(size - from).read_to_end(&mut bytes)?;
	if let Err(error) = std::str::from_utf8(&bytes)
		&& error.error_len().is_none()
	{
		bytes.truncate(error.valid_up_to());
	}
	*read = from + bytes.len() as u64;
	Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
	use std::{io::Write as _, time::Instant};

	use super::*;

	const CALL: &str = "c71809f1-ae58-4aa7-826b-b88f827ffe80";

	fn task(home: &Path) -> PathBuf {
		home
			.join(".gemini/antigravity-cli/brain")
			.join(history::tests::SESSION)
			.join(".system_generated/tasks/task-4.log")
	}

	#[test]
	fn a_non_uuid_session_cannot_start_a_live_log_worker() {
		let home = tempfile::tempdir().expect("home");
		let (tx, _) = flume::unbounded();
		assert!(Live::follow(home.path(), "not-a-uuid", Wake::Channel(tx)).is_none());
	}

	#[test]
	fn a_commands_log_is_read_as_it_grows() {
		let home = tempfile::tempdir().expect("home");
		history::tests::store(home.path());
		let (changed, events) = flume::unbounded();
		let mut tail = Tail::new(home.path(), history::tests::SESSION, changed).expect("a watch");
		let (tx, reports) = flume::unbounded();
		tail.start(CALL.to_owned(), &tx);
		let mut next = |expected: &str| {
			let deadline = Instant::now() + Duration::from_secs(4);
			let mut output = String::new();
			while output.len() < expected.len() {
				let batch = events
					.recv_deadline(deadline)
					.expect("a change to the command log");
				tail.changed(&batch, &tx);
				for report in reports.try_iter() {
					let Report::Output(call, text) = report else {
						panic!("the call still runs");
					};
					assert_eq!(call, CALL);
					output.push_str(&text);
				}
			}
			assert_eq!(output, expected);
		};
		let path = task(home.path());
		fs::create_dir_all(path.parent().expect("tasks")).expect("agy's folder");
		let mut log = File::create(path).expect("a log");
		let euro = "€".as_bytes();
		log.write_all(b"one\r\n")
			.and_then(|()| log.write_all(&euro[..1]))
			.expect("a line");
		next("one\r\n");
		log.write_all(&euro[1..])
			.and_then(|()| log.write_all(b"2\r\n"))
			.expect("the rest");
		next("€2\r\n");
	}

	#[test]
	fn a_command_keeps_its_first_and_last_bytes_without_watch_events() {
		let home = tempfile::tempdir().expect("home");
		history::tests::store(home.path());
		let path = task(home.path());
		fs::create_dir_all(path.parent().expect("tasks")).expect("agy's folder");
		fs::write(&path, "first\n").expect("the log");
		let (changed, _events) = flume::unbounded();
		let mut tail = Tail::new(home.path(), history::tests::SESSION, changed).expect("a watch");
		let (tx, reports) = flume::unbounded();
		let expect_output = |expected| {
			let Ok(Report::Output(call, text)) = reports.try_recv() else {
				panic!("missing {expected:?}");
			};
			assert_eq!(call, CALL);
			assert_eq!(text, expected);
		};
		tail.start(CALL.to_owned(), &tx);
		expect_output("first\n");
		File::options()
			.append(true)
			.open(&path)
			.and_then(|mut file| file.write_all(b"last\n"))
			.expect("final output");
		tail.finish(CALL, true, &tx);
		expect_output("last\n");
		assert!(matches!(reports.try_recv(), Ok(Report::Flushed)));
		File::options()
			.append(true)
			.open(&path)
			.and_then(|mut file| file.write_all(b"no longer tracked\n"))
			.expect("another write");
		tail.changed(&[Event::File(path)], &tx);
		assert!(reports.is_empty(), "a finished call no longer follows writes");
	}

	#[test]
	fn a_task_log_is_read_when_agy_stores_its_step_later() {
		let home = tempfile::tempdir().expect("home");
		history::tests::store(home.path());
		let db = home
			.path()
			.join(".gemini/antigravity-cli/conversations")
			.join(format!("{}.db", history::tests::SESSION));
		let aside = db.with_extension("tmp");
		fs::rename(&db, &aside).expect("not stored yet");
		let path = task(home.path());
		fs::create_dir_all(path.parent().expect("tasks")).expect("agy's folder");
		fs::write(path, "already printed").expect("the log");

		let (changed, events) = flume::unbounded();
		let mut tail = Tail::new(home.path(), history::tests::SESSION, changed).expect("a watch");
		let (tx, reports) = flume::unbounded();
		tail.start(CALL.to_owned(), &tx);
		tail.start("another-call".to_owned(), &tx);
		assert!(reports.is_empty());
		fs::rename(&aside, &db).expect("step becomes visible");
		let deadline = Instant::now() + Duration::from_secs(4);
		while reports.is_empty() {
			let batch = events
				.recv_deadline(deadline)
				.expect("the database appeared");
			tail.changed(&batch, &tx);
		}
		let Ok(Report::Output(call, text)) = reports.try_recv() else {
			panic!("missing the running command's output");
		};
		assert_eq!((call.as_str(), text.as_str()), (CALL, "already printed"));
		assert!(reports.is_empty());
	}

	#[test]
	fn a_long_piece_starts_at_its_end() {
		let dir = tempfile::tempdir().expect("a folder");
		let path = dir.path().join("task-1.log");
		fs::write(&path, format!("start{}end", "x".repeat(PIECE as usize))).expect("a log");
		let mut read = 0;
		let text = piece(&path, &mut read).expect("the log");
		assert!(text.len() as u64 == PIECE && text.ends_with("end"));
		assert_eq!(read, PIECE + 8);
		assert_eq!(piece(&path, &mut read).expect("the log"), "");
	}

	#[test]
	fn sustained_output_keeps_a_bounded_tail_of_whole_characters() {
		use crate::view::tools::testkit::{apply, live};

		let dir = tempfile::tempdir().expect("a folder");
		let path = dir.path().join("task-1.log");
		let mut log = File::create(&path).expect("a log");
		let mut read = 0;
		let mut transcript = live();
		apply(&mut transcript, &[serde_json::json!({
			"sessionUpdate": "tool_call", "toolCallId": CALL, "title": "./sweep",
			"kind": "execute", "status": "in_progress",
			"rawInput": {"CommandLine": "./sweep"},
		})]);
		let first = "a".repeat(TAIL_BYTES / 2 - "€".len());
		let second = "β".repeat(TAIL_BYTES / 2 / "β".len());
		let initial = format!("€{first}");
		for text in [&initial, second.as_str(), "!"] {
			log.write_all(text.as_bytes()).expect("another write");
			let text = piece(&path, &mut read).expect("another read");
			assert!(transcript.printed(CALL, &text));
		}
		let tail = transcript
			.tool(CALL)
			.and_then(|tool| tool.streamed_output())
			.expect("the tail");
		// One excess byte falls inside the initial three-byte character.
		assert_eq!(tail.len(), TAIL_BYTES + 1 - "€".len());
		assert_eq!(
			tail
				.strip_prefix(&first)
				.and_then(|rest| rest.strip_prefix(&second)),
			Some("!")
		);
	}
}
