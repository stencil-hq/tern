//! Pane recordings ([`wire::Request::Record`]): a pane's output byte
//! stream, VT and TSP, as an `.ompcast` v2 clip, which live.omp.sh takes and
//! `app/tern-player` plays.
//!
//! The loop only copies what a recorded pane's program wrote (the tee's raw
//! form, [`Daemon::output`]) and stamps it with the recording's [`Clock`]
//! (monotonic, paused time left out). One thread encodes every recording
//! ([`Encoder`]: JSON lines, UTF-8 carried across chunks, gzip) in memory. A
//! recording starts, and resumes, with a keyframe: the screen's snapshot
//! plus the blobs its surfaces name, which the snapshot does not carry.
//!
//! A clip keeps of the environment the shell reports with its native
//! prompt's state (`PATH`, `TERN_PROMPT_ENV`'s variables) only `HOME`, for
//! the `~` its bars draw: the output goes through an [`EnvFilter`],
//! keyframes are [`Screen::save_public`].
//!
//! Past the clip's limits it takes nothing more and its windows hear it is
//! full; it ends when a window stops it (that window gets the clip), discards
//! it, or its pane ends (the window that started it gets the clip).

use std::{
	collections::VecDeque,
	io::{self, Write as _},
	sync::Arc,
	time::{Duration, Instant},
};

use bytes::Bytes;
use flate2::{Compression, write::GzEncoder};
use flume::{Receiver, Sender};
use serde::Serialize;
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_hash::HashMap;
use stencil_term::{RelayedBlob, Screen, prompt_bar::EnvFilter};

use super::{Client, Daemon, KeyState, Note, Notes, Outbox, Pane, Reply, queue};
use crate::daemon::wire::{self, RecordAction, RecordPhase, RecordState};

/// Most compressed bytes a clip grows to (the server takes 32 MiB).
const MAX_GZIP: usize = 30 << 20;
/// Most JSON lines bytes a clip grows to (the server takes 256 MiB).
const MAX_PLAIN: usize = 250 << 20;
/// The longest line, its newline included (the server's limit).
const MAX_LINE: usize = 16 << 20;
/// The longest clip (the server's limit), in milliseconds.
const MAX_MS: u64 = 24 * 60 * 60 * 1000;
/// Compressed bytes the gzip stream may still hold back, which the clip's
/// size counts before they are out.
const GZIP_HELD: usize = 1 << 20;
/// Most output bytes one event holds; a larger chunk is several events.
const OUTPUT_PIECE: usize = 1 << 20;
/// Most base64 bytes one TSP `b` message carries: a larger blob goes in
/// chunks (`c=`), as the terminal asks programs to send them.
const BLOB_CHUNK: usize = 64 << 10;
/// The header's longest title, in characters.
const MAX_TITLE: usize = 120;

/// A recording reached the clip's limits: it takes nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", stencil_i18n::tr!("daemon.server_cast.recording_reached_clip_s_limits"))]
pub(super) struct Full;

/// The clip's limits ([`Encoder`]).
#[derive(Clone, Copy, Debug)]
struct Limits {
	/// Most compressed bytes.
	gzip:  usize,
	/// Most JSON lines bytes.
	plain: usize,
}

/// The limits every recording keeps to.
const LIMITS: Limits = Limits { gzip: MAX_GZIP, plain: MAX_PLAIN };

/// The clip's first line.
#[derive(Serialize)]
struct Header<'a> {
	/// The format's version.
	ompcast:    u8,
	/// The pane's grid when the recording started.
	cols:       u16,
	/// Its rows.
	rows:       u16,
	/// Its title then.
	title:      &'a str,
	/// When, RFC 3339 UTC.
	#[serde(rename = "createdAt")]
	created_at: String,
	/// The recorder.
	term:       String,
}

/// One recording's clip being written: gzipped JSON lines, in memory.
pub(super) struct Encoder {
	/// The clip so far.
	gz:      GzEncoder<Vec<u8>>,
	/// Its JSON lines bytes so far.
	plain:   usize,
	/// The limits it keeps to.
	limits:  Limits,
	/// Takes the shell's environment but `HOME` out of the output.
	filter:  EnvFilter,
	/// The incomplete UTF-8 sequence that ended the last output, which the
	/// next one completes.
	carry:   Vec<u8>,
	/// The time of the latest event, in milliseconds.
	ms:      u64,
	/// The time of the latest event written.
	written: u64,
	/// It reached the limits.
	full:    bool,
	/// Chunked blob messages so far (their `c=` ids).
	chunked: u64,
}

impl Encoder {
	/// A clip of a `cols`×`rows` pane titled `title`, created at `created`.
	pub(super) fn new(cols: u16, rows: u16, title: &str, created: jiff::Timestamp) -> Self {
		Self::with_limits(cols, rows, title, created, LIMITS)
	}

	/// [`Encoder::new`] keeping to `limits`.
	fn with_limits(
		cols: u16,
		rows: u16,
		title: &str,
		created: jiff::Timestamp,
		limits: Limits,
	) -> Self {
		let title: String = title
			.chars()
			.filter(|c| !c.is_control())
			.take(MAX_TITLE)
			.collect();
		let created = jiff::Timestamp::from_second(created.as_second()).unwrap_or(created);
		let header = Header {
			ompcast: 2,
			cols,
			rows,
			title: &title,
			created_at: created.to_string(),
			term: format!("tern {}", crate::VERSION),
		};
		let mut encoder = Self {
			gz: GzEncoder::new(Vec::new(), Compression::default()),
			plain: 0,
			limits,
			filter: EnvFilter::default(),
			carry: Vec::new(),
			ms: 0,
			written: 0,
			full: false,
			chunked: 0,
		};
		// The header is far below any limit.
		let _ = encoder.append(&[json_line(&header)]);
		encoder
	}

	/// Whether it reached the limits and takes nothing more.
	pub(super) const fn full(&self) -> bool {
		self.full
	}

	/// The time of the latest event written, in milliseconds: the clip's
	/// length.
	pub(super) const fn written(&self) -> u64 {
		self.written
	}

	/// A keyframe at `ms`: `snapshot` ([`Screen::save`]) replaces the
	/// screen, then one `o` event (several, past [`OUTPUT_PIECE`]) gives the
	/// `blobs` its surfaces name as TSP `b` messages. Output carried or held
	/// back from before is dropped: the snapshot holds what it did.
	///
	/// # Errors
	/// [`Full`] when it does not fit the limits (nothing of it is written).
	pub(super) fn keyframe(
		&mut self,
		ms: u64,
		snapshot: &[u8],
		blobs: &[RelayedBlob],
	) -> Result<(), Full> {
		self.at(ms);
		self.carry.clear();
		self.filter = EnvFilter::default();
		let ms = self.ms;
		let mut lines = vec![json_line(&(ms, "k", STANDARD.encode(snapshot)))];
		let mut text = String::new();
		for blob in blobs {
			for message in self.blob_messages(blob) {
				if !text.is_empty() && text.len() + message.len() > OUTPUT_PIECE {
					lines.push(json_line(&(ms, "o", &text)));
					text.clear();
				}
				text.push_str(&message);
			}
		}
		if !text.is_empty() {
			lines.push(json_line(&(ms, "o", &text)));
		}
		self.append(&lines)
	}

	/// Output the program wrote at `ms`, the shell's environment cut to
	/// `HOME`: `o` events of its UTF-8 text, an incomplete sequence at its
	/// end carried into the next output, and `x` events of a piece that is
	/// not UTF-8 even so.
	///
	/// # Errors
	/// [`Full`] when it does not fit the limits (nothing of it is written).
	pub(super) fn output(&mut self, ms: u64, bytes: &[u8]) -> Result<(), Full> {
		let mut filtered = Vec::with_capacity(bytes.len());
		self.filter.filter(bytes, &mut filtered);
		self.output_filtered(ms, &filtered)
	}

	/// [`Encoder::output`] of `bytes` already filtered.
	fn output_filtered(&mut self, ms: u64, bytes: &[u8]) -> Result<(), Full> {
		self.at(ms);
		let mut lines = Vec::new();
		for piece in bytes.chunks(OUTPUT_PIECE) {
			let carried = std::mem::take(&mut self.carry);
			let joined;
			let chunk = if carried.is_empty() {
				piece
			} else {
				joined = [carried.as_slice(), piece].concat();
				joined.as_slice()
			};
			let (head, tail) = chunk.split_at(complete(chunk));
			lines.extend(self.output_line(head));
			self.carry = tail.to_vec();
		}
		self.append(&lines)
	}

	/// The pane was resized to `cols`×`rows` at `ms`.
	///
	/// # Errors
	/// [`Full`] when it does not fit the limits.
	pub(super) fn resize(&mut self, ms: u64, cols: u16, rows: u16) -> Result<(), Full> {
		self.at(ms);
		let line = json_line(&(self.ms, "r", cols, rows));
		self.append(&[line])
	}

	/// The clip: what the filter held back goes in, what is left of an
	/// incomplete sequence as an `x` event, then the gzip stream ends.
	///
	/// # Errors
	/// When the stream cannot be finished.
	pub(super) fn finish(mut self) -> io::Result<Vec<u8>> {
		let mut held = Vec::new();
		self.filter.finish(&mut held);
		let _ = self.output_filtered(self.ms, &held);
		if !self.carry.is_empty() {
			let tail = std::mem::take(&mut self.carry);
			let line = json_line(&(self.ms, "x", STANDARD.encode(&tail)));
			let _ = self.append(&[line]);
		}
		self.gz.finish()
	}

	/// Moves the clock to `ms`, never back.
	fn at(&mut self, ms: u64) {
		self.ms = self.ms.max(ms);
	}

	/// The event for output `bytes` at the current time, if any: `o` when it
	/// is UTF-8, else `x`.
	fn output_line(&self, bytes: &[u8]) -> Option<Vec<u8>> {
		if bytes.is_empty() {
			return None;
		}
		Some(match std::str::from_utf8(bytes) {
			Ok(text) => json_line(&(self.ms, "o", text)),
			Err(_) => json_line(&(self.ms, "x", STANDARD.encode(bytes))),
		})
	}

	/// `blob` as TSP `b` messages: one, or the chunks of one past
	/// [`BLOB_CHUNK`] (the parameters on the first).
	fn blob_messages(&mut self, blob: &RelayedBlob) -> Vec<String> {
		let body = STANDARD.encode(&blob.bytes);
		// A MIME type that is no parameter value stays out.
		let mime =
			if !blob.mime.is_empty() && blob.mime.bytes().all(|b| b.is_ascii_graphic() && b != b';') {
				format!("mime={};", blob.mime)
			} else {
				String::new()
			};
		if body.len() <= BLOB_CHUNK {
			return vec![format!("\x1b_tsp;b;{mime}{body}\x1b\\")];
		}
		self.chunked += 1;
		let id = self.chunked;
		// Base64 is ASCII: any cut is a character boundary, and no piece
		// leads with a parameter (it has no `;`).
		let pieces = body.len().div_ceil(BLOB_CHUNK);
		(0..pieces)
			.map(|i| {
				let piece = &body[i * BLOB_CHUNK..body.len().min((i + 1) * BLOB_CHUNK)];
				let more = if i + 1 < pieces { "m=1;" } else { "" };
				let params = if i == 0 { mime.as_str() } else { "" };
				format!("\x1b_tsp;b;c=k{id};{more}{params}{piece}\x1b\\")
			})
			.collect()
	}

	/// Appends `lines` whole, or past the limits none, after which it takes
	/// nothing more.
	fn append(&mut self, lines: &[Vec<u8>]) -> Result<(), Full> {
		if self.full {
			return Err(Full);
		}
		let len: usize = lines.iter().map(Vec::len).sum();
		let fits = self.ms <= MAX_MS
			&& lines.iter().all(|line| line.len() <= MAX_LINE)
			&& self.plain + len <= self.limits.plain
			&& self.gz.get_ref().len() + len + GZIP_HELD.min(self.limits.gzip / 2) <= self.limits.gzip;
		if !fits {
			self.full = true;
			return Err(Full);
		}
		for line in lines {
			if let Err(error) = self.gz.write_all(line) {
				tracing::warn!(%error, "cannot compress a recording");
				self.full = true;
				return Err(Full);
			}
		}
		self.plain += len;
		self.written = self.ms;
		Ok(())
	}
}

/// `value` as a JSON line.
fn json_line(value: &impl Serialize) -> Vec<u8> {
	let mut line = serde_json::to_vec(value).expect("plain values serialize");
	line.push(b'\n');
	line
}

/// Where the incomplete UTF-8 sequence that ends `bytes` starts (its length
/// when none does).
fn complete(bytes: &[u8]) -> usize {
	let len = bytes.len();
	for back in 1..=len.min(3) {
		let at = len - back;
		let need = match bytes[at] {
			0x80..=0xbf => continue,
			0xc0..=0xdf => 2,
			0xe0..=0xef => 3,
			0xf0..=0xf7 => 4,
			_ => 1,
		};
		return if back < need { at } else { len };
	}
	len
}

/// A recording's clock: monotonic time recorded, paused time left out.
#[derive(Clone, Copy, Debug)]
pub(super) struct Clock {
	/// Time recorded before the last resume.
	before: Duration,
	/// When it last started or resumed; `None` while it stands.
	since:  Option<Instant>,
}

impl Clock {
	/// A clock that started at `now`.
	pub(super) const fn started(now: Instant) -> Self {
		Self { before: Duration::ZERO, since: Some(now) }
	}

	/// Milliseconds recorded at `now`.
	pub(super) fn ms(&self, now: Instant) -> u64 {
		let running = self
			.since
			.map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
		u64::try_from((self.before + running).as_millis()).unwrap_or(u64::MAX)
	}

	/// Stops it at `now`.
	pub(super) fn pause(&mut self, now: Instant) {
		if let Some(since) = self.since.take() {
			self.before += now.saturating_duration_since(since);
		}
	}

	/// Starts it again at `now`.
	pub(super) const fn resume(&mut self, now: Instant) {
		if self.since.is_none() {
			self.since = Some(now);
		}
	}

	/// Stops it for good at `ms` recorded.
	const fn stop_at(&mut self, ms: u64) {
		self.since = None;
		self.before = Duration::from_millis(ms);
	}
}

/// What the loop keeps of one pane's recording.
struct Cast {
	/// The recording, for the thread.
	id:      u64,
	/// The client that started it, which gets the clip when the pane ends.
	starter: u64,
	/// Its clock.
	clock:   Clock,
	/// Where it is.
	phase:   RecordPhase,
	/// The grid it last recorded.
	size:    (u16, u16),
}

/// How many recordings that gave a clip a daemon remembers, for a discard
/// that comes late ([`Casts::given`]).
const GIVEN: usize = 64;

/// The daemon's pane recordings, by pane, and the thread encoding them.
pub(super) struct Casts {
	/// The recordings.
	panes: HashMap<u64, Cast>,
	/// The last recording's id.
	last:  u64,
	/// The latest recordings that gave a clip, oldest first, each with the
	/// client that got it.
	given: VecDeque<(u64, u64)>,
	/// The thread's queue (`None` until the first recording).
	jobs:  Option<Sender<Job>>,
}

impl Casts {
	/// No recordings yet, numbered after `last`: random, so that a window
	/// takes none for one of the daemon that ran before.
	pub(super) fn after(last: u64) -> Self {
		// Room to count up from there.
		let last = last >> 1;
		Self { panes: HashMap::default(), last, given: VecDeque::new(), jobs: None }
	}

	/// Whether pane `pane` is recorded.
	pub(super) fn records(&self, pane: u64) -> bool {
		self.panes.contains_key(&pane)
	}

	/// Whether pane `pane`'s recording takes output now.
	fn takes(&self, pane: u64) -> bool {
		self
			.panes
			.get(&pane)
			.is_some_and(|cast| cast.phase == RecordPhase::Recording)
	}

	/// The thread's queue, starting the thread first.
	fn jobs(&mut self, notes: &Arc<Notes>) -> Option<Sender<Job>> {
		if let Some(jobs) = &self.jobs {
			return Some(jobs.clone());
		}
		let (tx, rx) = flume::unbounded();
		let notes = Arc::clone(notes);
		match stencil_thread::Builder::new("tern-daemon-record", stencil_thread::Qos::Utility)
			.spawn(move || encode(&rx, &notes))
		{
			Ok(_) => {
				self.jobs = Some(tx.clone());
				Some(tx)
			},
			Err(error) => {
				tracing::error!(%error, "cannot start the daemon's recorder thread");
				None
			},
		}
	}

	/// Hands `job` to the thread; false when it is gone (its recordings
	/// with it).
	fn send(&mut self, job: Job) -> bool {
		let sent = self
			.jobs
			.as_ref()
			.is_some_and(|jobs| jobs.send(job).is_ok());
		if !sent {
			self.jobs = None;
		}
		sent
	}
}

/// What a keyframe holds: the screen and the blobs its surfaces name.
struct Keyframe {
	/// [`Screen::save_public`], or [`Screen::save_bare_public`] when that
	/// would not fit a line.
	snapshot: Vec<u8>,
	/// The blobs.
	blobs:    Vec<RelayedBlob>,
}

impl Keyframe {
	/// `screen`'s.
	fn of(screen: &Screen) -> Self {
		let snapshot = screen.save_public();
		// A line holds the snapshot in base64, its time and kind.
		if snapshot.len().div_ceil(3) * 4 + 64 <= MAX_LINE {
			return Self { snapshot, blobs: screen.surface_blobs() };
		}
		tracing::warn!(bytes = snapshot.len(), "a recording keyframe goes without its surfaces");
		Self { snapshot: screen.save_bare_public(), blobs: Vec::new() }
	}
}

/// Work for the recorder thread.
enum Job {
	/// Recording `id` of pane `pane` starts: its header, then `key` at 0.
	Start {
		/// The recording.
		id:      u64,
		/// Its pane.
		pane:    u64,
		/// The pane's grid.
		size:    (u16, u16),
		/// The clip's title.
		title:   String,
		/// When it started.
		created: jiff::Timestamp,
		/// The screen then.
		key:     Keyframe,
	},
	/// A keyframe at `ms` (a resume).
	Keyframe {
		/// The recording.
		id:  u64,
		/// When.
		ms:  u64,
		/// The screen.
		key: Keyframe,
	},
	/// Output at `ms`.
	Output {
		/// The recording.
		id:    u64,
		/// When.
		ms:    u64,
		/// What the program wrote.
		bytes: Vec<u8>,
	},
	/// The pane was resized at `ms`.
	Resize {
		/// The recording.
		id:   u64,
		/// When.
		ms:   u64,
		/// Its new grid.
		size: (u16, u16),
	},
	/// The recording ends: its clip goes to `to` ([`Reply::Recorded`]), or
	/// nowhere.
	End {
		/// The recording.
		id: u64,
		/// Who gets the clip.
		to: Option<Outbox>,
	},
}

/// The recorder thread: encodes `jobs` until the daemon goes, and tells the
/// loop when a recording fills ([`Note::CastFull`]).
fn encode(jobs: &Receiver<Job>, notes: &Notes) {
	let mut casts: HashMap<u64, (u64, Encoder)> = HashMap::default();
	while let Ok(job) = jobs.recv() {
		let (id, was_full) = match job {
			Job::Start { id, pane, size: (cols, rows), title, created, key } => {
				let mut encoder = Encoder::new(cols, rows, &title, created);
				let _ = encoder.keyframe(0, &key.snapshot, &key.blobs);
				casts.insert(id, (pane, encoder));
				(id, false)
			},
			Job::End { id, to } => {
				let Some((pane, encoder)) = casts.remove(&id) else {
					continue;
				};
				if let Some(to) = to {
					queue(&to, &match encoder.finish() {
						Ok(cast) => {
							Reply::Recorded { pane, recording: id, cast: Bytes::from(cast), error: None }
						},
						Err(error) => {
							tracing::warn!(%error, pane, "cannot finish a recording");
							failed(pane, id, &error.to_string())
						},
					});
				}
				continue;
			},
			Job::Keyframe { id, ms, key } => {
				let Some((_, encoder)) = casts.get_mut(&id) else {
					continue;
				};
				let was_full = encoder.full();
				let _ = encoder.keyframe(ms, &key.snapshot, &key.blobs);
				(id, was_full)
			},
			Job::Output { id, ms, bytes } => {
				let Some((_, encoder)) = casts.get_mut(&id) else {
					continue;
				};
				let was_full = encoder.full();
				let _ = encoder.output(ms, &bytes);
				(id, was_full)
			},
			Job::Resize { id, ms, size: (cols, rows) } => {
				let Some((_, encoder)) = casts.get_mut(&id) else {
					continue;
				};
				let was_full = encoder.full();
				let _ = encoder.resize(ms, cols, rows);
				(id, was_full)
			},
		};
		// Each fills once: it takes nothing after.
		if let Some((pane, encoder)) = casts.get(&id)
			&& !was_full
			&& encoder.full()
		{
			notes.send(Note::CastFull { pane: *pane, id, ms: encoder.written() });
		}
	}
}

/// A [`Reply::Recorded`] for recording `recording` (0: none) of pane `pane`
/// without a clip, saying `why`.
fn failed(pane: u64, recording: u64, why: &str) -> Reply {
	Reply::Recorded { pane, recording, cast: Bytes::new(), error: Some(why.to_owned()) }
}

/// Whether `client` hears where the recordings of key `window`'s panes are.
fn hears_casts(client: &Client, window: &str) -> bool {
	client.conn.ready
		&& client.conn.kind.is_window()
		&& client.key.sees(window)
		&& client.conn.version >= wire::RECORD_LEVEL
}

/// Where the recordings of the panes a window of `key` sees are, for that
/// window joining ([`Daemon::hello`]).
pub(super) fn states(
	casts: &Casts,
	panes: &std::collections::BTreeMap<u64, Pane>,
	key: &KeyState,
) -> Vec<Reply> {
	let now = Instant::now();
	casts
		.panes
		.iter()
		.filter(|&(pane, _)| panes.get(pane).is_some_and(|p| key.sees(&p.window)))
		.map(|(&pane, cast)| Reply::Recording { pane, state: Some(cast.state(now)), elsewhere: 0 })
		.collect()
}

impl Cast {
	/// Where it is at `now`, as windows hear it.
	fn state(&self, now: Instant) -> RecordState {
		RecordState { recording: self.id, phase: self.phase, elapsed_ms: self.clock.ms(now) }
	}
}

impl Daemon {
	/// Applies client `from`'s [`wire::Request::Record`] for pane `pane`, whose
	/// recording `recording` it means (0: the one that runs).
	pub(super) fn record(&mut self, from: u64, pane: u64, recording: u64, action: RecordAction) {
		let to = self.clients.get(&from).map(|client| client.conn.tx.clone());
		let running = self.casts.panes.get(&pane).map(|cast| cast.id);
		let meant = recording == 0 || running == Some(recording);
		match action {
			RecordAction::Start { title } => {
				if let Err(why) = self.cast_start(from, pane, title)
					&& let Some(to) = &to
				{
					queue(to, &failed(pane, 0, why));
				}
			},
			// The one meant is over, and this connection may not have been
			// there to hear that its clip went to another.
			RecordAction::Discard if !meant => {
				let mut given = self.casts.given.iter();
				if given.any(|&(id, client)| id == recording && client != from)
					&& let Some(to) = &to
				{
					queue(to, &failed(pane, recording, wire::NOT_RECORDED));
				}
			},
			// Another that runs is left alone.
			RecordAction::Pause | RecordAction::Resume if !meant => {},
			RecordAction::Pause => self.cast_pause(pane),
			RecordAction::Resume => self.cast_resume(pane),
			RecordAction::Stop => {
				if !(meant && self.cast_end(pane, Some(from)))
					&& let Some(to) = &to
				{
					queue(to, &failed(pane, recording, wire::NOT_RECORDED));
				}
			},
			RecordAction::Discard => {
				self.cast_end(pane, None);
			},
		}
	}

	/// Starts recording pane `pane` for client `from`; why it cannot.
	fn cast_start(&mut self, from: u64, pane: u64, title: String) -> Result<(), &'static str> {
		let Some(p) = self.panes.get(&pane) else {
			return Err("there is no such pane");
		};
		if self.casts.records(pane) {
			return Err("the pane is recorded already");
		}
		let Some(jobs) = self.casts.jobs(&self.notes) else {
			return Err("the daemon's recorder could not start");
		};
		let screen = p.term.screen();
		let size = (screen.cols(), screen.rows());
		self.casts.last += 1;
		let id = self.casts.last;
		let key = Keyframe::of(screen);
		let created = jiff::Timestamp::now();
		if jobs
			.send(Job::Start { id, pane, size, title, created, key })
			.is_err()
		{
			self.casts.jobs = None;
			return Err("the daemon's recorder stopped");
		}
		let clock = Clock::started(Instant::now());
		let phase = RecordPhase::Recording;
		self
			.casts
			.panes
			.insert(pane, Cast { id, starter: from, clock, phase, size });
		tracing::info!(pane, id, "pane recording started");
		self.tell_cast(pane, None);
		self.update_sleep_state(pane);
		Ok(())
	}

	/// Pauses pane `pane`'s recording: neither output nor time goes in.
	fn cast_pause(&mut self, pane: u64) {
		let Some(cast) = self.casts.panes.get_mut(&pane) else {
			return;
		};
		if cast.phase != RecordPhase::Recording {
			return;
		}
		cast.clock.pause(Instant::now());
		cast.phase = RecordPhase::Paused;
		self.tell_cast(pane, None);
	}

	/// Resumes pane `pane`'s paused recording from a keyframe of its screen,
	/// so what it missed meanwhile does not matter.
	fn cast_resume(&mut self, pane: u64) {
		let (Some(cast), Some(p)) = (self.casts.panes.get_mut(&pane), self.panes.get(&pane)) else {
			return;
		};
		if cast.phase != RecordPhase::Paused {
			return;
		}
		let now = Instant::now();
		cast.clock.resume(now);
		cast.phase = RecordPhase::Recording;
		let screen = p.term.screen();
		cast.size = (screen.cols(), screen.rows());
		let job = Job::Keyframe { id: cast.id, ms: cast.clock.ms(now), key: Keyframe::of(screen) };
		self.casts.send(job);
		self.tell_cast(pane, None);
	}

	/// Ends pane `pane`'s recording, its clip going to `to`; false when it
	/// was not recorded.
	fn cast_end(&mut self, pane: u64, to: Option<u64>) -> bool {
		let Some(cast) = self.casts.panes.remove(&pane) else {
			return false;
		};
		let to = to.and_then(|id| Some((id, self.clients.get(&id)?.conn.tx.clone())));
		tracing::info!(pane, id = cast.id, kept = to.is_some(), "pane recording ended");
		let given = to.as_ref().map(|&(client, _)| (cast.id, client));
		if let Some(given) = given {
			if self.casts.given.len() == GIVEN {
				self.casts.given.pop_front();
			}
			self.casts.given.push_back(given);
		}
		// Before its clip can come from the recorder thread.
		self.tell_cast(pane, given);
		let to = to.map(|(_, tx)| tx);
		if !self.casts.send(Job::End { id: cast.id, to: to.clone() })
			&& let Some(to) = &to
		{
			queue(to, &failed(pane, cast.id, "the daemon's recorder stopped"));
		}
		self.update_sleep_state(pane);
		true
	}

	/// Pane `pane` ended (its program exited, or it goes): its recording
	/// ends, the clip going to the window that started it while it is still
	/// here.
	pub(super) fn cast_ended(&mut self, pane: u64) {
		let Some(starter) = self.casts.panes.get(&pane).map(|cast| cast.starter) else {
			return;
		};
		self.cast_end(pane, Some(starter));
	}

	/// Pane `pane`'s recording `id` filled at `ms` recorded
	/// ([`Note::CastFull`]).
	pub(super) fn cast_full(&mut self, pane: u64, id: u64, ms: u64) {
		let Some(cast) = self.casts.panes.get_mut(&pane).filter(|cast| cast.id == id) else {
			return;
		};
		tracing::info!(pane, id, ms, "pane recording full");
		cast.clock.stop_at(ms);
		cast.phase = RecordPhase::Full;
		self.tell_cast(pane, None);
	}

	/// Whether pane `pane`'s output goes into a recording now: the tee's
	/// raw form is made for it ([`Daemon::output`]).
	pub(super) fn cast_takes(&self, pane: u64) -> bool {
		self.casts.takes(pane)
	}

	/// What pane `pane`'s program wrote (as it wrote it), for its recording.
	pub(super) fn cast_output(&mut self, pane: u64, bytes: Vec<u8>) {
		let now = Instant::now();
		self.cast_size(pane, now);
		let Some(cast) = self.casts.panes.get(&pane) else {
			return;
		};
		if cast.phase == RecordPhase::Recording {
			let job = Job::Output { id: cast.id, ms: cast.clock.ms(now), bytes };
			self.casts.send(job);
		}
	}

	/// Pane `pane` may have been resized: its recording records the new grid.
	pub(super) fn cast_resized(&mut self, pane: u64) {
		self.cast_size(pane, Instant::now());
	}

	/// Records pane `pane`'s grid at `now` when it changed since the last.
	fn cast_size(&mut self, pane: u64, now: Instant) {
		let (Some(cast), Some(p)) = (self.casts.panes.get_mut(&pane), self.panes.get(&pane)) else {
			return;
		};
		let size = (p.term.screen().cols(), p.term.screen().rows());
		if cast.phase != RecordPhase::Recording || size == cast.size {
			return;
		}
		cast.size = size;
		let job = Job::Resize { id: cast.id, ms: cast.clock.ms(now), size };
		self.casts.send(job);
	}

	/// Tells pane `pane`'s windows where its recording is; as it ends,
	/// `given` is the recording and the client its clip goes to, if any.
	fn tell_cast(&self, pane: u64, given: Option<(u64, u64)>) {
		let Some(p) = self.panes.get(&pane) else {
			return;
		};
		let state = self
			.casts
			.panes
			.get(&pane)
			.map(|cast| cast.state(Instant::now()));
		for (&id, client) in &self.clients {
			if hears_casts(client, &p.window) {
				let elsewhere = given
					.filter(|&(_, to)| to != id)
					.map_or(0, |(recording, _)| recording);
				client.send(&Reply::Recording { pane, state, elsewhere });
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use std::io::Read as _;

	use serde_json::{Value, json};
	use stencil_term::{Config, SurfaceEnv};

	use super::*;

	/// The JSON lines of gzipped clip `cast`.
	fn lines(cast: &[u8]) -> Vec<Value> {
		let mut text = String::new();
		flate2::read::GzDecoder::new(cast)
			.read_to_string(&mut text)
			.expect("a gzipped UTF-8 clip");
		text
			.lines()
			.map(|line| serde_json::from_str(line).expect("a JSON line"))
			.collect()
	}

	/// A clip of an 80×24 pane.
	fn encoder() -> Encoder {
		Encoder::new(80, 24, "cargo\u{7} build", jiff::Timestamp::UNIX_EPOCH)
	}

	/// The events of `encoder`'s clip, after its header.
	fn events(encoder: Encoder) -> Vec<Value> {
		let mut lines = lines(&encoder.finish().expect("finishes"));
		lines.remove(0);
		lines
	}

	#[test]
	fn the_header_says_v2_and_the_first_event_is_a_keyframe_at_zero() {
		let mut encoder = encoder();
		let screen = Screen::new(80, 24);
		encoder.keyframe(0, &screen.save(), &[]).expect("fits");
		let lines = lines(&encoder.finish().expect("finishes"));
		let header = &lines[0];
		assert_eq!(header["ompcast"], 2);
		assert_eq!((header["cols"].as_u64(), header["rows"].as_u64()), (Some(80), Some(24)));
		assert_eq!(header["title"], "cargo build", "control characters stripped");
		assert_eq!(header["createdAt"], "1970-01-01T00:00:00Z");
		assert_eq!(header["term"], format!("tern {}", crate::VERSION));
		assert_eq!(lines[1][0], 0);
		assert_eq!(lines[1][1], "k");
		let snapshot = STANDARD
			.decode(lines[1][2].as_str().expect("base64"))
			.expect("standard base64");
		assert!(Screen::restore(&snapshot, Config::default()).is_ok());
	}

	#[test]
	fn a_keyframe_brings_the_blobs_its_surfaces_name() {
		let config = Config { surfaces: true, ..Config::default() };
		let mut screen = Screen::with_config(20, 4, config.clone());
		screen.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
		// Past one TSP message: it goes in chunks.
		let png: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
		let body = STANDARD.encode(&png);
		let apc = |verb: &str, rest: &str| format!("\x1b_tsp;{verb};{rest}\x1b\\").into_bytes();
		screen.feed(&apc("o", &json!({"id": "s1"}).to_string()));
		for (i, piece) in body.as_bytes().chunks(4096).enumerate() {
			let more = if (i + 1) * 4096 < body.len() {
				"m=1;"
			} else {
				""
			};
			let piece = std::str::from_utf8(piece).expect("ascii");
			screen.feed(&apc("b", &format!("c=p;{more}mime=image/png;{piece}")));
		}
		let blobs = screen.surface_blobs();
		assert!(blobs.is_empty(), "no node names it yet");
		let id = {
			use std::fmt::Write as _;

			use sha2::Digest as _;
			sha2::Sha256::digest(&png)
				.iter()
				.fold(String::new(), |mut id, byte| {
					_ = write!(id, "{byte:02x}");
					id
				})
		};
		let frame = json!({"sf": "s1", "s": 1, "ops": [
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
			["add", "png", "main", null, {"id": "png", "k": "image", "p": {"blob": id}}],
		]});
		screen.feed(&apc("f", &frame.to_string()));
		let blobs = screen.surface_blobs();
		assert_eq!(blobs.len(), 1);

		let mut encoder = encoder();
		encoder.keyframe(0, &screen.save(), &blobs).expect("fits");
		let events = events(encoder);
		assert_eq!(events[1][0], 0, "at the keyframe's time");
		assert_eq!(events[1][1], "o");
		let snapshot = STANDARD
			.decode(events[0][2].as_str().expect("base64"))
			.expect("decodes");
		let mut replayed = Screen::restore(&snapshot, config).expect("restores");
		replayed.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
		assert!(replayed.surfaces().blob(&id).is_none(), "a snapshot carries no blobs");
		replayed.feed(events[1][2].as_str().expect("text").as_bytes());
		let blob = replayed.surfaces().blob(&id).expect("the replay has it");
		assert_eq!((blob.mime(), blob.bytes()), ("image/png", png.as_slice()));
	}

	#[test]
	fn utf8_split_across_outputs_is_carried_and_invalid_bytes_go_as_x() {
		let mut encoder = encoder();
		encoder.keyframe(0, &[], &[]).expect("fits");
		encoder.output(5, b"caf\xc3").expect("fits");
		encoder.output(6, b"\xa9!").expect("fits");
		encoder.output(7, b"a\xffb").expect("fits");
		encoder.output(8, b"\xe2\x82").expect("fits");
		let events = events(encoder);
		assert_eq!(events[1], json!([5, "o", "caf"]));
		assert_eq!(events[2], json!([6, "o", "é!"]));
		assert_eq!(events[3], json!([7, "x", STANDARD.encode(b"a\xffb")]));
		// What never completed goes in at the end.
		assert_eq!(events[4], json!([8, "x", STANDARD.encode(b"\xe2\x82")]));
		assert_eq!(events.len(), 5);
	}

	#[test]
	fn the_shells_environment_but_home_stays_out_of_the_clip() {
		let mut encoder = encoder();
		encoder.keyframe(0, &[], &[]).expect("fits");
		encoder
			.output(1, b"$ \x1b_npp;s;{\"status\":3,\"env\":{\"HOME\":\"/u\",\"TOKEN\":\"s3")
			.expect("fits");
		encoder.output(2, b"cret\"}}\x1b\\ls\r\n").expect("fits");
		// Unfinished when the recording ends: never taken by the terminal.
		encoder
			.output(3, b"\x1b_npp;m;{\"env\":{\"TOKEN\":\"s3cret\"")
			.expect("fits");
		let events = events(encoder);
		assert_eq!(events[1], json!([1, "o", "$ "]));
		assert_eq!(
			events[2],
			json!([2, "o", "\x1b_npp;s;{\"status\":3,\"env\":{\"HOME\":\"/u\"}}\x1b\\ls\r\n"])
		);
		assert_eq!(events.len(), 3);
	}

	#[test]
	fn time_never_goes_back_and_resizes_are_events() {
		let mut encoder = encoder();
		encoder.keyframe(0, &[], &[]).expect("fits");
		encoder.output(9, b"x").expect("fits");
		encoder.resize(4, 100, 30).expect("fits");
		let events = events(encoder);
		assert_eq!(events[2], json!([9, "r", 100, 30]));
	}

	#[test]
	fn paused_time_is_left_out() {
		let start = Instant::now();
		let at = |ms: u64| start + Duration::from_millis(ms);
		let mut clock = Clock::started(start);
		assert_eq!(clock.ms(at(1_000)), 1_000);
		clock.pause(at(1_000));
		assert_eq!(clock.ms(at(5_000)), 1_000, "it stands while paused");
		clock.resume(at(5_000));
		assert_eq!(clock.ms(at(6_500)), 2_500);
	}

	#[test]
	fn past_the_limits_nothing_more_goes_in() {
		let limits = Limits { gzip: 1 << 20, plain: 4096 };
		let mut encoder = Encoder::with_limits(80, 24, "", jiff::Timestamp::UNIX_EPOCH, limits);
		encoder.keyframe(0, &[], &[]).expect("fits");
		let mut ms = 0;
		while encoder.output(ms, b"0123456789abcdef").is_ok() {
			ms += 1;
		}
		assert!(encoder.full());
		assert_eq!(encoder.output(ms + 1, b"z"), Err(Full), "it stays full");
		assert_eq!(encoder.resize(ms + 2, 10, 10), Err(Full));
		let last = encoder.written();
		assert_eq!(last, ms - 1, "the last event that fit");
		let cast = encoder.finish().expect("finishes");
		let mut plain = String::new();
		flate2::read::GzDecoder::new(cast.as_slice())
			.read_to_string(&mut plain)
			.expect("a whole gzip stream");
		assert!(plain.len() <= 4096);
		let lines = lines(&cast);
		assert_eq!(lines.last().expect("events")[0], last);
	}
}
