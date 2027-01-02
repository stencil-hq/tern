//! What agy itself keeps of an Antigravity conversation: when each step
//! happened, what it used, and its full log.
//!
//! `session/load` replays a conversation without times or token counts, but
//! names its replies by step (`step-<n>`) and its calls by id. agy's own store
//! has the rest under the same steps, in a fork's as in the original's, and its
//! log what a replay leaves out: a long chat's oldest calls and thoughts, the
//! pictures that went with a prompt, the results of some tools (`search_web`,
//! `ask_question`), which agy doesn't send live either.

use std::{
	fs::File,
	io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom},
	ops::Range,
	path::{Path, PathBuf},
	thread,
	time::Duration,
};

use flume::Receiver;
use prost::Message;
use rusqlite::{Connection, OpenFlags};
use stencil_acp::acp;
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_thread::{Builder, Qos, Wake};

use super::{
	Picture, REOPENED_PICTURES, Step, directory, log_of, picture, read_picture, tail_until, uuid,
};
use crate::model::Tokens;

/// `steps.step_type` of a prompt the user sent.
const USER_INPUT: i64 = 14;
/// `steps.step_type` of a model reply.
const PLANNER_RESPONSE: i64 = 15;

/// What a step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// A prompt the user sent, steers included.
	Prompt,
	/// What the model said, thought and called in one go.
	Reply,
	/// A tool's run, or a message from the system.
	Other,
}

/// One step of a conversation. Times are wall-clock ms.
#[derive(Clone, Debug)]
pub struct Record {
	/// The `n` of its `step-<n>` message id.
	pub index:   u64,
	/// What it is.
	pub kind:    Kind,
	/// The id of the tool call it ran, empty for other steps.
	pub call:    String,
	/// When it was made: for a prompt, when it was sent.
	pub created: u64,
	/// When the model first sent anything for it.
	pub first:   Option<u64>,
	/// When the model was done with it. A tool may run on after that: agy
	/// doesn't tell when one that it lost track of ended.
	pub ended:   u64,
	/// What it used.
	pub usage:   Tokens,
}

/// `steps.metadata`, as far as Tern reads it.
#[derive(Clone, PartialEq, Message)]
struct Metadata {
	#[prost(message, optional, tag = "1")]
	created_at:             Option<Timestamp>,
	#[prost(message, optional, tag = "4")]
	tool_call:              Option<ToolCall>,
	#[prost(message, optional, tag = "6")]
	viewable_at:            Option<Timestamp>,
	#[prost(message, optional, tag = "7")]
	finished_generating_at: Option<Timestamp>,
	#[prost(message, optional, tag = "9")]
	model_usage:            Option<Usage>,
}

#[derive(Clone, PartialEq, Message)]
struct Timestamp {
	#[prost(int64, tag = "1")]
	seconds: i64,
	#[prost(int32, tag = "2")]
	nanos:   i32,
}

impl Timestamp {
	fn millis(&self) -> Option<u64> {
		let seconds = u64::try_from(self.seconds).ok()?;
		let nanos = u64::try_from(self.nanos).ok()?;
		seconds.checked_mul(1000)?.checked_add(nanos / 1_000_000)
	}
}

#[derive(Clone, PartialEq, Message)]
struct ToolCall {
	#[prost(string, tag = "1")]
	id: String,
}

#[derive(Clone, PartialEq, Message)]
struct Usage {
	#[prost(uint64, tag = "2")]
	input:       u64,
	#[prost(uint64, tag = "3")]
	output:      u64,
	#[prost(uint64, tag = "4")]
	cache_write: u64,
	#[prost(uint64, tag = "5")]
	cache_read:  u64,
}

/// How long the log may take to get the result of a call that agy says is
/// done.
const RESULT: Duration = Duration::from_secs(4);
/// How often it is looked up meanwhile.
const LOOK: Duration = Duration::from_millis(200);
/// The most of a log to build a chat from, several times as much as agy has
/// been seen to write. A longer one only gives the chat its times.
const WHOLE: u64 = 64 << 20;

/// A conversation, or what was new in it.
#[derive(Debug, Default)]
pub struct Past {
	/// Its steps in agy's store, in order.
	pub records: Vec<Record>,
	/// Its log, in order; empty when that can't be read. Its pictures are those
	/// found in the conversation's folder.
	pub log:     Vec<Step>,
	/// Where the log ended: what a later read starts from.
	pub end:     u64,
	/// agy was writing one more line there.
	pub partial: bool,
}

/// A logged prompt's image, with a preview only if Tern can draw it.
#[derive(Debug)]
pub struct PromptPicture {
	pub file:    acp::ImageContent,
	pub preview: Option<Picture>,
}

impl Past {
	/// The step that call `id` ran as.
	fn step_of(&self, id: &str) -> Option<u64> {
		let record = self.records.iter().find(|record| record.call == id)?;
		Some(record.index)
	}

	/// Whether the log has the results of `calls`.
	fn answers(&self, calls: &[String]) -> bool {
		calls.iter().all(|id| {
			self.step_of(id).is_some_and(|step| {
				self
					.log
					.iter()
					.any(|s| matches!(s, Step::Generic { step_index, .. } if *step_index == step))
			})
		})
	}
}

/// Reads conversation `session` as agy just replayed it: what is logged from
/// here on is no part of that.
pub fn replayed(home: &Path, session: &str, wake: Wake) -> Option<Receiver<Past>> {
	if !uuid(session) {
		return None;
	}
	let logged = directory(home.to_owned(), &[".gemini", "antigravity-cli"])
		.and_then(|root| log_of(&root, session)?.metadata())
		.map_or(0, |meta| meta.len());
	read(home, session, 0..logged, Vec::new(), wake)
}

/// Reads what agy has added to conversation `session` since its log was `from`
/// long. It waits a while for the results of `calls`, which agy logs just after
/// it says that they are done, and for a line that agy is writing.
pub fn since(
	home: &Path,
	session: &str,
	from: u64,
	calls: Vec<String>,
	wake: Wake,
) -> Option<Receiver<Past>> {
	if !uuid(session) {
		return None;
	}
	read(home, session, from..u64::MAX, calls, wake)
}

/// Reads on a thread of its own, then wakes the chat. Nothing arrives when
/// agy's store can't be read: the chat stays as agy sent it.
fn read(
	home: &Path,
	session: &str,
	span: Range<u64>,
	calls: Vec<String>,
	wake: Wake,
) -> Option<Receiver<Past>> {
	let (home, session) = (home.to_owned(), session.to_owned());
	let (tx, past) = flume::bounded(1);
	Builder::new("acp-agy-past", Qos::User)
		.spawn(move || {
			let mut waited = Duration::ZERO;
			let past = loop {
				match past_of(&home, &session, &span) {
					Ok(past)
						if span.end != u64::MAX
							|| waited >= RESULT
							|| !past.partial && past.answers(&calls) =>
					{
						break past;
					},
					Ok(_) => {},
					Err(error) => {
						tracing::debug!(%error, "no records of the Antigravity chat");
						return;
					},
				}
				thread::sleep(LOOK);
				waited += LOOK;
			};
			let _ = tx.send(past);
			wake.wake();
		})
		.ok()?;
	Some(past)
}

fn past_of(home: &Path, session: &str, span: &Range<u64>) -> io::Result<Past> {
	let root = directory(home.to_owned(), &[".gemini", "antigravity-cli"])?;
	let size = log_of(&root, session)
		.and_then(|log| log.metadata())
		.map_or(0, |meta| meta.len());
	// A log that got shorter is another one.
	let from = if span.start > size { 0 } else { span.start };
	let until = size.min(span.end);
	let mut past = Past { end: from, ..Past::default() };
	if until - from > WHOLE {
		past.end = last_line_end(&log_of(&root, session)?, from, until)?;
	} else {
		log(&root, session, until, &mut past);
	}
	// Steps that ran side by side are logged as they end.
	let first = if from == 0 {
		0
	} else {
		past
			.log
			.iter()
			.filter_map(Step::index)
			.min()
			.unwrap_or(u64::MAX)
	};
	past.records = steps(home, session, first)?;
	if span.end != u64::MAX {
		load_pictures(&root, session, &mut past.log);
	}
	Ok(past)
}

/// Adds the log of conversation `session` to `past`, from its end until
/// `until`.
fn log(root: &Path, session: &str, until: u64, past: &mut Past) {
	while past.end < until {
		let mut steps = Vec::new();
		let more = tail_until(root, session, &mut past.end, until, &mut steps);
		past.log.append(&mut steps);
		match more {
			Ok(true) => {},
			Ok(false) => break,
			// A line that is broken, or that agy is writing just now.
			Err(_) => match next_line(root, session, until, past) {
				Ok(true) => {},
				Ok(false) => {
					past.partial = true;
					break;
				},
				Err(error) => {
					tracing::debug!(%error, "no more log of the Antigravity chat");
					break;
				},
			},
		}
	}
}

/// Read and probe before handing the snapshot to the transcript.
fn load_pictures(root: &Path, session: &str, steps: &mut [Step]) {
	let (mut looked, mut asked) = (REOPENED_PICTURES, REOPENED_PICTURES);
	let load = |path: PathBuf, room: &mut u64| {
		let copy = picture(root, session, &path)?;
		read_picture(&copy, room)
	};
	for step in steps.iter_mut().rev() {
		match step {
			Step::Generic { pictures, ready, .. } => {
				ready.extend(
					std::mem::take(pictures)
						.into_iter()
						.filter_map(|path| load(path, &mut looked))
						.filter(|image| image.drawn),
				);
			},
			Step::UserInput { pictures, ready, .. } => {
				ready.extend(
					std::mem::take(pictures)
						.into_iter()
						.filter_map(|path| load(path, &mut asked))
						.map(|image| {
							let file = acp::ImageContent::new(STANDARD.encode(&image.bytes), image.mime);
							PromptPicture { file, preview: image.drawn.then_some(image) }
						}),
				);
			},
			_ => {},
		}
	}
}

/// Takes the line of the log that `past` ends at, or passes it when it is
/// broken; false when agy is still writing it.
fn next_line(root: &Path, session: &str, until: u64, past: &mut Past) -> io::Result<bool> {
	let path = log_of(root, session)?;
	if !path.symlink_metadata()?.is_file() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let mut file = File::open(path)?;
	file.seek(SeekFrom::Start(past.end))?;
	let mut line = Vec::new();
	let n =
		BufReader::new(file.take((until - past.end).min(8 << 20))).read_until(b'\n', &mut line)?;
	if n == 0 {
		return Err(io::ErrorKind::UnexpectedEof.into());
	}
	if !line.ends_with(b"\n") {
		return Ok(false);
	}
	match serde_json::from_slice(&line) {
		Ok(step) => past.log.push(step),
		Err(error) => tracing::debug!(%error, "a broken line in the log of an Antigravity chat"),
	}
	past.end += n as u64;
	Ok(true)
}

/// When skipping a large log, still leave the next read at a line boundary.
fn last_line_end(path: &Path, from: u64, mut end: u64) -> io::Result<u64> {
	if !path.symlink_metadata()?.is_file() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let mut file = File::open(path)?;
	let mut buf = [0; 8192];
	while end > from {
		let len = (end - from).min(buf.len() as u64) as usize;
		end -= len as u64;
		file.seek(SeekFrom::Start(end))?;
		file.read_exact(&mut buf[..len])?;
		if let Some(at) = buf[..len].iter().rposition(|&byte| byte == b'\n') {
			return Ok(end + at as u64 + 1);
		}
	}
	Ok(from)
}

/// The steps of conversation `session` from `first` on, in order; those that
/// say no time are left out.
fn steps(home: &Path, session: &str, first: u64) -> io::Result<Vec<Record>> {
	let db = database(home, session)?;
	query(&db, first).map_err(io::Error::other)
}

fn database(home: &Path, session: &str) -> io::Result<PathBuf> {
	if !uuid(session) {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	let db = directory(home.to_owned(), &[".gemini", "antigravity-cli", "conversations"])?
		.join(format!("{session}.db"));
	if !db.symlink_metadata()?.is_file() {
		return Err(io::ErrorKind::InvalidInput.into());
	}
	Ok(db)
}

/// The step that ran an active call, usually near the end of the conversation.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(super) fn step_for_call(home: &Path, session: &str, call: &str) -> Option<u64> {
	let db = database(home, session).ok()?;
	let conn = connect(&db).ok()?;
	let mut stmt = conn
		.prepare("SELECT idx, metadata FROM steps WHERE instr(metadata, ?1) > 0 ORDER BY idx DESC")
		.ok()?;
	let mut rows = stmt.query([call.as_bytes()]).ok()?;
	while let Some(row) = rows.next().ok()? {
		let meta = row.get_ref(1).ok()?.as_blob().ok()?;
		if Metadata::decode(meta)
			.ok()
			.and_then(|meta| meta.tool_call)
			.is_some_and(|tool| tool.id == call)
		{
			return u64::try_from(row.get::<_, i64>(0).ok()?).ok();
		}
	}
	None
}

fn connect(db: &Path) -> rusqlite::Result<Connection> {
	let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
	conn.busy_timeout(Duration::from_secs(1))?;
	Ok(conn)
}

fn query(db: &Path, first: u64) -> rusqlite::Result<Vec<Record>> {
	let conn = connect(db)?;
	let mut stmt = conn.prepare(
		"SELECT idx, step_type, COALESCE(metadata, X'') FROM steps WHERE idx >= ? ORDER BY idx",
	)?;
	let mut rows = stmt.query([i64::try_from(first).unwrap_or(i64::MAX)])?;
	let mut records = Vec::new();
	// The steps after a prompt without a time would count as the turn before.
	let mut undated = false;
	while let Some(row) = rows.next()? {
		let Ok(index) = u64::try_from(row.get::<_, i64>(0)?) else {
			continue;
		};
		let kind = match row.get(1)? {
			USER_INPUT => Kind::Prompt,
			PLANNER_RESPONSE => Kind::Reply,
			_ => Kind::Other,
		};
		let step = record(index, kind, row.get_ref(2)?.as_blob()?);
		if kind == Kind::Prompt {
			undated = step.is_none();
		}
		if !undated {
			records.extend(step);
		}
	}
	Ok(records)
}

fn record(index: u64, kind: Kind, metadata: &[u8]) -> Option<Record> {
	let step = Metadata::decode(metadata).ok()?;
	let created = step.created_at?.millis()?;
	let first = step.viewable_at.and_then(|at| at.millis());
	let usage = step.model_usage.unwrap_or_default();
	Some(Record {
		index,
		kind,
		call: step.tool_call.map_or_default(|call| call.id),
		created,
		first,
		ended: step
			.finished_generating_at
			.and_then(|at| at.millis())
			.or(first)
			.unwrap_or(created),
		usage: Tokens {
			total:       usage.input + usage.output + usage.cache_read + usage.cache_write,
			input:       usage.input,
			output:      usage.output,
			cache_read:  usage.cache_read,
			cache_write: usage.cache_write,
		},
	})
}

#[cfg(test)]
pub mod tests {
	use super::*;

	/// The conversation [`store`] writes.
	pub const SESSION: &str = "00000000-0000-0000-0000-000000000001";

	/// Writes to `home` one turn as agy 1.6.7 stored it: a prompt, a reply
	/// calling a tool, the call and the last reply. The fields that Tern
	/// doesn't read are cut off the end.
	pub fn store(home: &Path) {
		let dir = home.join(".gemini/antigravity-cli/conversations");
		std::fs::create_dir_all(&dir).expect("agy's folder");
		Connection::open(dir.join(format!("{SESSION}.db")))
			.expect("a database")
			.execute_batch(
				"CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, metadata blob,
					PRIMARY KEY (idx));
				INSERT INTO steps VALUES
				(2, 14, x'0A0C08E5CBDFD90610F0B1D7AE011804'),
				(3, 15, x'0A0C08E5CBDFD90610DD88F6B6011802320C08E7CBDFD90610C5BB8FB8013A0C08E7CBDFD90610D4C2C7B801420C08E7CBDFD90610D4C2C7B8014A1108BB0B109003185D28BC0530184821503C'),
				(4, 132, x'0A0C08E7CBDFD90610BB99B6B801180222330A2463373138303966312D616535382D346161372D383236622D623838663832376666653830120B72756E5F636F6D6D616E64'),
				(5, 15, x'0A0C08E7CBDFD9061085FCA5BD011802320C08E9CBDFD90610D58FBBD2013A0C08E9CBDFD9061081CADFD201420C08E9CBDFD9061081CADFD2014A1108BB0B109003185D28BC0530184821503C'),
				(6, 14, NULL), (7, 15, x'FF');",
			)
			.expect("the steps");
	}

	#[test]
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn a_non_uuid_session_cannot_resolve_a_tool_call() {
		let id = "c71809f1-ae58-4aa7-826b-b88f827ffe80";
		let home = tempfile::tempdir().expect("home");
		store(home.path());
		assert_eq!(step_for_call(home.path(), SESSION, id), Some(4));
		let dir = home.path().join(".gemini/antigravity-cli/conversations");
		std::fs::rename(dir.join(format!("{SESSION}.db")), dir.join("not-a-uuid.db"))
			.expect("the same database under the invalid name");
		assert_eq!(step_for_call(home.path(), "not-a-uuid", id), None);
	}

	#[test]
	fn a_look_at_the_log_passes_a_broken_line_and_ends_where_it_is_told_or_agy_writes() {
		let home = tempfile::tempdir().expect("home");
		store(home.path());
		let logs = home
			.path()
			.join(format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/logs"));
		std::fs::create_dir_all(&logs).expect("the log's folder");
		let asked = |step: u64| format!("{{\"type\":\"USER_INPUT\",\"step_index\":{step}}}\n");
		// The machine went down in the middle of a line.
		let whole = [asked(2), "{\"type\":\"PLANNER_RES\n".to_owned(), asked(3)].concat();
		let half = "{\"type\":\"CHECK";
		let file = logs.join("transcript_full.jsonl");
		std::fs::write(&file, format!("{whole}{}{half}", asked(4))).expect("the log");
		let look = |span: Range<u64>| {
			let past = past_of(home.path(), SESSION, &span).expect("the conversation");
			let steps: Vec<_> = past.log.iter().filter_map(Step::index).collect();
			(steps, past.end, past.partial)
		};
		let (told, end) = (whole.len() as u64, (whole.len() + asked(4).len()) as u64);
		assert_eq!(look(0..told), (vec![2, 3], told, false));
		assert_eq!(look(told..u64::MAX), (vec![4], end, true));
		// It got shorter: nothing is known of it.
		std::fs::write(&file, asked(5)).expect("the log");
		assert_eq!(look(told..u64::MAX), (vec![5], asked(5).len() as u64, false));
	}

	#[test]
	fn a_snapshot_leaves_a_line_completed_later_for_the_live_reader() {
		use std::io::Write as _;

		let home = tempfile::tempdir().expect("home");
		store(home.path());
		let logs = home
			.path()
			.join(format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/logs"));
		std::fs::create_dir_all(&logs).expect("agy's logs");
		let path = logs.join("transcript_full.jsonl");
		let asked = r#"{"type":"USER_INPUT","step_index":2}"#;
		let next = r#"{"type":"USER_INPUT","step_index":3}"#;
		for fourth in [next, "a broken line", &format!("{next}{}", " ".repeat(9 << 20))] {
			let (prefix, suffix) = fourth.split_at(fourth.len() - 2);
			let mut file = File::create(&path).expect("agy's log");
			writeln!(file, "{asked}").unwrap();
			let end = file.stream_position().unwrap();
			write!(file, "{prefix}").unwrap();
			let fence = file.stream_position().unwrap();
			writeln!(file, "{suffix}\n{next}").unwrap();

			let snapshot = past_of(home.path(), SESSION, &(0..fence)).unwrap();
			assert_eq!(snapshot.end, end);
			assert!(snapshot.partial);
			assert_eq!(
				snapshot
					.log
					.iter()
					.filter_map(Step::index)
					.collect::<Vec<_>>(),
				[2]
			);
			let live = past_of(home.path(), SESSION, &(snapshot.end..u64::MAX)).unwrap();
			let steps: Vec<_> = live.log.iter().filter_map(Step::index).collect();
			assert_eq!(steps, if fourth == next { vec![3, 3] } else { vec![3] });
		}
	}

	#[test]
	fn skipping_a_large_snapshot_keeps_its_last_line_for_the_live_reader() {
		use std::io::Write as _;

		let home = tempfile::tempdir().expect("home");
		store(home.path());
		let logs = home
			.path()
			.join(format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/logs"));
		std::fs::create_dir_all(&logs).expect("agy's logs");
		let mut file = File::create(logs.join("transcript_full.jsonl")).expect("agy's log");
		file.seek(SeekFrom::Start(WHOLE)).unwrap();
		writeln!(file).unwrap();
		let end = file.stream_position().unwrap();
		write!(file, r#"{{"type":"USER_INPUT""#).unwrap();
		let fence = file.stream_position().unwrap();
		writeln!(file, r#","step_index":2}}"#).unwrap();

		let snapshot = past_of(home.path(), SESSION, &(0..fence)).unwrap();
		assert_eq!(snapshot.end, end);
		let live = past_of(home.path(), SESSION, &(snapshot.end..u64::MAX)).unwrap();
		assert_eq!(live.log[0].index(), Some(2));
	}

	#[test]
	fn reads_what_agy_stored_of_each_step() {
		let home = tempfile::tempdir().expect("home");
		assert!(steps(home.path(), SESSION, 0).is_err(), "no store yet");
		store(home.path());
		let steps = steps(home.path(), SESSION, 0).expect("the steps");
		let usage = Tokens {
			total:       1193,
			input:       400,
			output:      93,
			cache_read:  700,
			cache_write: 0,
		};
		let read: Vec<_> = steps
			.iter()
			.map(|s| (s.index, s.kind, &*s.call, s.created, s.first, s.ended, s.usage))
			.collect();
		assert_eq!(read, [
			(2, Kind::Prompt, "", 1_798_825_445_366, None, 1_798_825_445_366, Tokens::default()),
			(3, Kind::Reply, "", 1_798_825_445_383, Some(1_798_825_447_386), 1_798_825_447_387, usage),
			(
				4,
				Kind::Other,
				"c71809f1-ae58-4aa7-826b-b88f827ffe80",
				1_798_825_447_386,
				None,
				1_798_825_447_386,
				Tokens::default()
			),
			(5, Kind::Reply, "", 1_798_825_447_396, Some(1_798_825_449_441), 1_798_825_449_441, usage),
		]);
	}

	#[test]
	fn a_reply_to_a_prompt_without_a_time_counts_for_no_other_turn() {
		let home = tempfile::tempdir().expect("home");
		store(home.path());
		let db = home
			.path()
			.join(".gemini/antigravity-cli/conversations")
			.join(format!("{SESSION}.db"));
		Connection::open(db)
			.expect("the store")
			.execute_batch(
				"INSERT INTO steps SELECT 8, step_type, metadata FROM steps WHERE idx = 5;
				INSERT INTO steps SELECT 9, step_type, metadata FROM steps WHERE idx = 2;
				INSERT INTO steps SELECT 10, step_type, metadata FROM steps WHERE idx = 5;",
			)
			.expect("two more turns");
		let steps = steps(home.path(), SESSION, 0).expect("the steps");
		let read: Vec<_> = steps.iter().map(|s| s.index).collect();
		assert_eq!(read, [2, 3, 4, 5, 9, 10], "8 answers 6, which has no time");
	}
}
