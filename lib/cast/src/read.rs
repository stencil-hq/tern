//! Reading a recording: JSON lines, a header first, then one event a line.
//!
//! | | `.ompcast` 2 | asciicast 2 | asciicast 3 |
//! |---|---|---|---|
//! | header | `ompcast`, `cols`, `rows` | `version`, `width`, `height` | `version`, `term.cols`, `term.rows` |
//! | an event's time | ms since the start | seconds since the start | seconds since the last event |
//! | `o` | text the program wrote | the same | the same |
//! | `x` | bytes it wrote, base64 | | (its exit status) |
//! | `k` | the whole screen, base64 | | |
//! | `r` | columns, rows | `"COLSxROWS"` | the same |
//! | `m` | | a marker's label | the same |
//!
//! What is typed (`i`) is skipped, as are kinds this does not know. A last
//! line that is cut short is left out: a recorder stopped halfway leaves one.

#[cfg(test)]
pub mod tests;

use std::{borrow::Cow, fmt, ops::Range};

use bytes::Bytes;
use memchr::{memchr, memmem};
use serde::de::{DeserializeSeed, Deserializer, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde_json::Value;
use stencil_archive::{Limits, gzip};
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_term::{Screen, Theme};

/// Spans of time [`Recording::activity`] tells apart.
pub const ACTIVITY: usize = 256;
/// Most columns a recorded terminal has: its scrollback keeps every line that
/// wide.
const MAX_COLS: u16 = 4096;
/// Most cells it has, several times what the largest displays show.
const MAX_CELLS: usize = 1 << 20;
/// Longest header, in bytes.
const MAX_HEADER: usize = 1 << 20;
/// Largest keyframe, in bytes: what a line of 16 MiB holds, the longest a
/// recorder writes.
const MAX_KEYFRAME: usize = 12 << 20;
/// Most markers of either kind kept: one a second for a day.
const MAX_MARKERS: usize = 86_400;
/// Longest marker label, in characters.
const MAX_LABEL: usize = 200;
/// What starts the mark a shell writes as a command starts.
const COMMAND: &[u8] = b"\x1b]133;C";
/// How far a command's mark is looked through for its end.
const MAX_COMMAND: usize = 4096;

/// Why a recording cannot be played.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	/// Its first line is no recording's header.
	#[error("{}", stencil_i18n::tr!("error.not_a_recording"))]
	Header,
	/// Its format is of a version this does not read.
	#[error("{}", stencil_i18n::tr!("error.version", version = *.0))]
	Version(u64),
	/// The terminal's size is missing, or no terminal's.
	#[error("{}", stencil_i18n::tr!("error.size"))]
	Size,
	/// This line (the first is 1) is no event.
	#[error("{}", stencil_i18n::tr!("error.line", line = *.0))]
	Line(usize),
	/// Nothing follows the header.
	#[error("{}", stencil_i18n::tr!("error.no_output"))]
	Empty,
	/// It does not unpack, or is too large to.
	#[error(transparent)]
	Unpack(#[from] stencil_archive::Error),
}

/// What happened at one moment of a recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
	/// The program wrote these bytes, which may end inside a sequence or a
	/// character the next output goes on with.
	Output(&'a [u8]),
	/// The whole screen ([`Screen::save_public`]): nothing before it matters
	/// any more.
	Keyframe(&'a [u8]),
	/// The terminal took this many columns and rows.
	Resize(u16, u16),
}

/// A moment of a recording worth finding: one its author marked, or a shell
/// command starting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
	/// When, in milliseconds from the start.
	pub at:    u32,
	/// The author's words or the command line, on one line; empty when there
	/// are none.
	pub label: String,
}

/// What an [`Entry`] is ([`Event`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
	/// [`Event::Output`].
	Output,
	/// [`Event::Keyframe`].
	Keyframe,
	/// [`Event::Resize`].
	Resize(u16, u16),
}

/// One event: what it holds runs to where the next one's starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
	/// When, in milliseconds from the start.
	at:    u32,
	/// Where in [`Recording::bytes`] what it holds starts.
	start: u32,
	/// What it is.
	kind:  Kind,
}

/// A terminal recording: what a program wrote and when.
///
/// Times are milliseconds from the start. Read once, never changed: players
/// share it.
pub struct Recording {
	/// The terminal's size as it starts.
	size:      (u16, u16),
	/// Its title, empty without one.
	title:     String,
	/// What the events hold, one after the other.
	bytes:     Bytes,
	/// The events in order.
	entries:   Vec<Entry>,
	/// Which events are keyframes.
	keyframes: Vec<usize>,
	/// Its markers in order.
	markers:   Vec<Marker>,
	/// How much was written over its length ([`Recording::activity`]).
	activity:  Vec<f32>,
	/// How long it is.
	duration:  u32,
}

impl fmt::Debug for Recording {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Recording")
			.field("size", &self.size)
			.field("duration", &self.duration)
			.field("events", &self.entries.len())
			.field("bytes", &self.bytes.len())
			.finish_non_exhaustive()
	}
}

impl Recording {
	/// Reads the recording in `file`, gzipped or not, in one go.
	///
	/// Takes time in proportion to its size, up to the 256 MiB it may unpack
	/// to: a thread with other work takes it a stretch at a time ([`Reading`]).
	///
	/// # Errors
	/// When it is no recording, or one that cannot be played ([`Error`]).
	pub fn read(file: impl AsRef<[u8]> + Send + 'static) -> Result<Self, Error> {
		let mut reading = Reading::new(file)?;
		reading.read(|| false)?;
		reading.finish()
	}

	/// Whether this is `old` and what was recorded since, from the moment it
	/// ends at: a player of `old` can go on with this one
	/// ([`Player::extend`](crate::Player::extend)).
	///
	/// Takes time in proportion to what `old` holds.
	pub fn extends(&self, old: &Self) -> bool {
		let (count, held) = (old.count(), old.bytes.len());
		let next = self.entries.get(count);
		let since = next.map_or(self.duration, |next| next.at);
		// Output of the very moment `old` ends at is part of its last event.
		let gains = |last: &Entry| last.kind == Kind::Output && last.at == old.duration;
		let end = self.offset(count);
		self.size == old.size
			&& since >= old.duration
			&& (end == held || (end > held && old.entries.last().is_some_and(gains)))
			&& self.entries.starts_with(&old.entries)
			&& self.bytes.starts_with(&old.bytes)
	}

	/// The terminal's columns and rows as the recording starts.
	pub const fn size(&self) -> (u16, u16) {
		self.size
	}

	/// Its title, empty when it has none.
	pub fn title(&self) -> &str {
		&self.title
	}

	/// How long it is.
	pub const fn duration(&self) -> u32 {
		self.duration
	}

	/// Its events in order, each with its time.
	pub fn events(&self) -> impl ExactSizeIterator<Item = (u32, Event<'_>)> {
		(0..self.entries.len()).map(|index| {
			let entry = self.entries[index];
			let held = &self.bytes[self.range(index)];
			let event = match entry.kind {
				Kind::Output => Event::Output(held),
				Kind::Keyframe => Event::Keyframe(held),
				Kind::Resize(cols, rows) => Event::Resize(cols, rows),
			};
			(entry.at, event)
		})
	}

	/// Its markers in order: the ones its author set and the commands a shell
	/// that marks them ran.
	pub fn markers(&self) -> &[Marker] {
		&self.markers
	}

	/// How much was written in each of [`ACTIVITY`] equal spans of its
	/// length, from 0 (nothing) to 1 (the most in any of them), by magnitude:
	/// typing shows beside a flood of output.
	pub fn activity(&self) -> &[f32] {
		&self.activity
	}

	/// The stretch around `ms` through which nothing changes: from the last
	/// event by then (or the start) to the next (or the end).
	pub fn still(&self, ms: u32) -> Range<u32> {
		let due = self.due(ms);
		let from = due.checked_sub(1).map_or(0, |last| self.time(last));
		let to = self.entries.get(due).map_or(self.duration, |next| next.at);
		from..to
	}

	/// How many events it has.
	pub(crate) const fn count(&self) -> usize {
		self.entries.len()
	}

	/// How many events have happened by `ms`.
	pub(crate) fn due(&self, ms: u32) -> usize {
		self.entries.partition_point(|entry| entry.at <= ms)
	}

	/// The last keyframe among the first `due` events.
	pub(crate) fn keyframe(&self, due: usize) -> Option<usize> {
		let after = self.keyframes.partition_point(|&index| index < due);
		Some(self.keyframes[after.checked_sub(1)?])
	}

	/// Event `index` with its time; output shares the recording's memory.
	pub(crate) fn event(&self, index: usize) -> (u32, Held) {
		let entry = self.entries[index];
		let held = || self.held(self.range(index));
		let event = match entry.kind {
			Kind::Output => Held::Output(held()),
			Kind::Keyframe => Held::Keyframe(held()),
			Kind::Resize(cols, rows) => Held::Resize(cols, rows),
		};
		(entry.at, event)
	}

	/// When event `index` happened.
	pub(crate) fn time(&self, index: usize) -> u32 {
		self.entries[index].at
	}

	/// How many bytes the first `count` events hold.
	pub(crate) fn offset(&self, count: usize) -> usize {
		self
			.entries
			.get(count)
			.map_or(self.bytes.len(), |entry| entry.start as usize)
	}

	/// What the events hold in `range` of their bytes, in the recording's
	/// memory.
	pub(crate) fn held(&self, range: Range<usize>) -> Bytes {
		self.bytes.slice(range)
	}

	/// Where event `index`'s bytes are.
	fn range(&self, index: usize) -> Range<usize> {
		self.offset(index)..self.offset(index + 1)
	}
}

/// An [`Event`] holding its bytes.
pub enum Held {
	/// [`Event::Output`].
	Output(Bytes),
	/// [`Event::Keyframe`].
	Keyframe(Bytes),
	/// [`Event::Resize`].
	Resize(u16, u16),
}

/// A [`Recording`] being read a stretch at a time.
pub struct Reading {
	/// What is left of the file.
	lines:  Lines,
	/// What was read of it.
	reader: Reader,
	/// The terminal's size as the recording starts.
	size:   (u16, u16),
	/// The recording's title.
	title:  String,
}

impl Reading {
	/// Starts on `file`, gzipped or not: unpacks it and reads its header.
	///
	/// # Errors
	/// When it does not unpack, or its header is none of a recording this
	/// reads.
	pub fn new(file: impl AsRef<[u8]> + Send + 'static) -> Result<Self, Error> {
		let file = Bytes::from_owner(file);
		let text = match gzip::inflate_with_limits(&file, Limits::DEFAULT)? {
			Cow::Borrowed(_) => file.clone(),
			Cow::Owned(text) => Bytes::from(text),
		};
		let mut lines = Lines { text, at: 0, number: 0 };
		let header = lines
			.take()
			.filter(|line| line.text.len() <= MAX_HEADER)
			.ok_or(Error::Header)?;
		let header: Value = serde_json::from_slice(header.text).map_err(|_| Error::Header)?;
		let (reader, size) = Reader::new(&header)?;
		let title = header["title"].as_str().map_or_default(label);
		Ok(Self { lines, reader, size, title })
	}

	/// Reads on until `enough` says so, asked after every line; true once
	/// nothing is left.
	///
	/// # Errors
	/// When a line is no event ([`Error::Line`]).
	pub fn read(&mut self, mut enough: impl FnMut() -> bool) -> Result<bool, Error> {
		let _span = tracing::debug_span!("recording_read", at = self.lines.at).entered();
		while let Some(line) = self.lines.take() {
			match self.reader.line(line.text) {
				Ok(()) => {},
				Err(_) if !line.ended => {
					tracing::debug!(line = line.number, "recording cut short");
				},
				Err(error) => {
					tracing::debug!(line = line.number, %error, "recording line not read");
					return Err(Error::Line(line.number));
				},
			}
			if enough() {
				return Ok(false);
			}
		}
		Ok(true)
	}

	/// The recording as far as it was read.
	///
	/// # Errors
	/// When that is nothing ([`Error::Empty`]).
	pub fn finish(self) -> Result<Recording, Error> {
		self.reader.finish(self.size, self.title)
	}
}

/// The lines of a file that say something.
struct Lines {
	/// The file, unpacked.
	text:   Bytes,
	/// Where the next line starts.
	at:     usize,
	/// The number of the last one, from 1.
	number: usize,
}

/// One of them.
struct Line<'a> {
	/// Its number, from 1.
	number: usize,
	/// What it says.
	text:   &'a [u8],
	/// A newline ends it.
	ended:  bool,
}

impl Lines {
	/// The next one, past blank ones and comments (`#`, asciicast 3).
	fn take(&mut self) -> Option<Line<'_>> {
		while self.at < self.text.len() {
			let rest = &self.text[self.at..];
			let newline = memchr(b'\n', rest);
			let line = &rest[..newline.unwrap_or(rest.len())];
			self.at += line.len() + usize::from(newline.is_some());
			self.number += 1;
			let text = line.trim_ascii();
			if !text.is_empty() && !text.starts_with(b"#") {
				return Some(Line { number: self.number, text, ended: newline.is_some() });
			}
		}
		None
	}
}

/// Which format a recording is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
	/// `.ompcast` 2.
	Ompcast,
	/// asciicast 2.
	Cast2,
	/// asciicast 3.
	Cast3,
}

/// A recording being read.
struct Reader {
	/// Its format.
	format:    Format,
	/// Milliseconds in the unit of its times.
	unit:      f64,
	/// The longest time between two events, in its unit; longer ones are cut
	/// to it (`idle_time_limit`).
	idle:      f64,
	/// The latest time of an event, as written.
	last:      f64,
	/// The last event's time from the start, idle time cut, in its unit.
	clock:     f64,
	/// What the events hold so far.
	bytes:     Vec<u8>,
	/// The events so far.
	entries:   Vec<Entry>,
	/// Which of them are keyframes.
	keyframes: Vec<usize>,
	/// The markers its author set so far.
	markers:   Vec<Marker>,
}

impl Reader {
	/// A reader of what follows `header`, and the terminal's size there.
	fn new(header: &Value) -> Result<(Self, (u16, u16)), Error> {
		let version = |key: &str| header[key].as_u64();
		let (format, cols, rows) = match (version("ompcast"), version("version")) {
			(Some(2), _) => (Format::Ompcast, &header["cols"], &header["rows"]),
			(None, Some(2)) => (Format::Cast2, &header["width"], &header["height"]),
			(None, Some(3)) => (Format::Cast3, &header["term"]["cols"], &header["term"]["rows"]),
			(Some(other), _) | (None, Some(other)) => return Err(Error::Version(other)),
			(None, None) => return Err(Error::Header),
		};
		let size = cols
			.as_u64()
			.zip(rows.as_u64())
			.and_then(|(cols, rows)| size(cols, rows))
			.ok_or(Error::Size)?;
		let ompcast = format == Format::Ompcast;
		let idle = header["idle_time_limit"]
			.as_f64()
			.filter(|&limit| limit > 0.0 && !ompcast);
		let reader = Self {
			format,
			unit: if ompcast { 1.0 } else { 1000.0 },
			idle: idle.unwrap_or(f64::INFINITY),
			last: 0.0,
			clock: 0.0,
			bytes: Vec::new(),
			entries: Vec::new(),
			keyframes: Vec::new(),
			markers: Vec::new(),
		};
		Ok((reader, size))
	}

	/// Takes in the event `line` holds; on an error nothing of it stays.
	fn line(&mut self, line: &[u8]) -> Result<(), serde_json::Error> {
		let start = self.bytes.len();
		let mut json = serde_json::Deserializer::from_slice(line);
		let read = EventLine { format: self.format, bytes: &mut self.bytes }
			.deserialize(&mut json)
			.and_then(|read| json.end().map(|()| read));
		let (time, what) = read.inspect_err(|_| self.bytes.truncate(start))?;
		let since = if self.format == Format::Cast3 {
			time
		} else {
			time - self.last
		};
		self.last = self.last.max(time);
		self.clock += since.clamp(0.0, self.idle);
		// Saturating: past 49 days everything is one moment.
		let at = (self.clock * self.unit).round() as u32;
		match what {
			What::Output => self.push(at, start, Kind::Output),
			What::Keyframe => {
				self.keyframes.push(self.entries.len());
				self.push(at, start, Kind::Keyframe);
			},
			What::Resize(cols, rows) => self.push(at, start, Kind::Resize(cols, rows)),
			What::Marker(text) if self.markers.len() < MAX_MARKERS => {
				self.markers.push(Marker { at, label: label(&text) });
			},
			What::Marker(_) | What::Nothing => {},
		}
		Ok(())
	}

	/// Adds an event whose bytes run from `start`. Output goes on from output
	/// of the same moment, which nobody can tell apart.
	fn push(&mut self, at: u32, start: usize, kind: Kind) {
		let goes_on = kind == Kind::Output
			&& (self.bytes.len() == start
				|| self
					.entries
					.last()
					.is_some_and(|last| last.at == at && last.kind == Kind::Output));
		if !goes_on {
			self.entries.push(Entry { at, start: start as u32, kind });
		}
	}

	/// The recording read.
	fn finish(self, size: (u16, u16), title: String) -> Result<Recording, Error> {
		if self.entries.is_empty() {
			return Err(Error::Empty);
		}
		let mut recording = Recording {
			size,
			title,
			bytes: Bytes::from(self.bytes),
			entries: self.entries,
			keyframes: self.keyframes,
			markers: self.markers,
			activity: Vec::new(),
			duration: (self.clock * self.unit).round() as u32,
		};
		recording.markers.extend(commands(&recording));
		recording.markers.sort_by_key(|marker| marker.at);
		recording.activity = activity(&recording);
		Ok(recording)
	}
}

/// How much `recording` wrote over its length ([`Recording::activity`]).
fn activity(recording: &Recording) -> Vec<f32> {
	let mut written = vec![0usize; ACTIVITY];
	let span = f64::from(recording.duration.max(1)) / ACTIVITY as f64;
	for (index, entry) in recording.entries.iter().enumerate() {
		if entry.kind == Kind::Output {
			let at = (f64::from(entry.at) / span) as usize;
			written[at.min(ACTIVITY - 1)] += recording.range(index).len();
		}
	}
	let magnitude = |bytes: usize| (bytes as f32).ln_1p();
	let most = written
		.iter()
		.copied()
		.max()
		.map_or(0.0, magnitude)
		.max(1.0);
	written
		.into_iter()
		.map(|bytes| magnitude(bytes) / most)
		.collect()
}

/// The commands a shell marked in `recording`'s output as they started
/// (`OSC 133;C`), named by the command line when the mark carries it.
fn commands(recording: &Recording) -> Vec<Marker> {
	let mark = memmem::Finder::new(COMMAND);
	let mut found = Vec::new();
	// A keyframe is no output: what is between two is searched as one.
	let ends = recording.keyframes.iter().copied();
	let mut first = 0;
	for end in ends.chain([recording.entries.len()]) {
		let run = &recording.bytes[recording.offset(first)..recording.offset(end)];
		for at in mark.find_iter(run) {
			let rest = &run[at + COMMAND.len()..];
			let rest = &rest[..rest.len().min(MAX_COMMAND)];
			let Some(len) = memchr::memchr2(0x07, 0x1b, rest) else {
				continue;
			};
			if found.len() == MAX_MARKERS {
				return found;
			}
			let line = match rest[..len].strip_prefix(b";") {
				Some(params) => stencil_term::command_line(params),
				None if len == 0 => String::new(),
				// Another mark that starts the same.
				None => continue,
			};
			let offset = recording.offset(first) + at;
			let after = recording
				.entries
				.partition_point(|entry| entry.start as usize <= offset);
			found.push(Marker { at: recording.entries[after - 1].at, label: label(&line) });
		}
		first = end + 1;
	}
	found
}

/// `text` as a marker's label or a title: its first line that says anything,
/// cut to [`MAX_LABEL`].
fn label(text: &str) -> String {
	let line = text
		.lines()
		.map(str::trim)
		.find(|line| !line.is_empty())
		.unwrap_or_default();
	line
		.chars()
		.filter(|c| !c.is_control())
		.take(MAX_LABEL)
		.collect()
}

/// The size `cols`×`rows` when a terminal may have it.
fn size(cols: u64, rows: u64) -> Option<(u16, u16)> {
	let (cols, rows) = (u16::try_from(cols).ok()?, u16::try_from(rows).ok()?);
	let cells = usize::from(cols) * usize::from(rows);
	(cols <= MAX_COLS && (1..=MAX_CELLS).contains(&cells)).then_some((cols, rows))
}

/// What an event line holds.
enum What {
	/// Output, in the bytes.
	Output,
	/// A keyframe, in the bytes.
	Keyframe,
	/// A new size.
	Resize(u16, u16),
	/// A marker's text.
	Marker(String),
	/// Nothing a player shows.
	Nothing,
}

/// Reads an event line: an array of its time, its kind's letter and what that
/// kind holds, output and keyframes straight into `bytes`.
struct EventLine<'a> {
	/// The recording's format.
	format: Format,
	/// Takes what the event holds.
	bytes:  &'a mut Vec<u8>,
}

impl<'de> DeserializeSeed<'de> for EventLine<'_> {
	type Value = (f64, What);

	fn deserialize<D: Deserializer<'de>>(self, json: D) -> Result<Self::Value, D::Error> {
		json.deserialize_seq(self)
	}
}

impl<'de> Visitor<'de> for EventLine<'_> {
	type Value = (f64, What);

	fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("a recording event")
	}

	fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
		let short = |len| A::Error::invalid_length(len, &"a recording event");
		let time: f64 = items.next_element()?.ok_or_else(|| short(0))?;
		let kind: Cow<'de, str> = items.next_element()?.ok_or_else(|| short(1))?;
		let what = match (self.format, &*kind) {
			(_, "o") => {
				items
					.next_element_seed(Text { bytes: self.bytes, base64: false })?
					.ok_or_else(|| short(2))?;
				What::Output
			},
			(Format::Ompcast, "x" | "k") => {
				let start = self.bytes.len();
				items
					.next_element_seed(Text { bytes: self.bytes, base64: true })?
					.ok_or_else(|| short(2))?;
				if kind == "x" {
					What::Output
				} else {
					let keyframe = &self.bytes[start..];
					if keyframe.len() > MAX_KEYFRAME {
						return Err(A::Error::custom("too large a screen"));
					}
					// Checked here, so that playing never meets a broken one.
					let screen = Screen::restore_public(keyframe, crate::config(&Theme::default()))
						.map_err(A::Error::custom)?;
					size(screen.cols().into(), screen.rows().into())
						.ok_or_else(|| A::Error::custom("no terminal's size"))?;
					What::Keyframe
				}
			},
			(_, "r") => {
				let (cols, rows) = if self.format == Format::Ompcast {
					let cols = items.next_element()?.ok_or_else(|| short(2))?;
					(cols, items.next_element()?.ok_or_else(|| short(3))?)
				} else {
					let text: Cow<'de, str> = items.next_element()?.ok_or_else(|| short(2))?;
					let side = |text: &str| text.parse().map_err(A::Error::custom);
					let (cols, rows) = text
						.split_once('x')
						.ok_or_else(|| A::Error::custom("no size"))?;
					(side(cols)?, side(rows)?)
				};
				let (cols, rows) =
					size(cols, rows).ok_or_else(|| A::Error::custom("no terminal's size"))?;
				What::Resize(cols, rows)
			},
			(Format::Cast2 | Format::Cast3, "m") => {
				What::Marker(items.next_element()?.unwrap_or_default())
			},
			_ => What::Nothing,
		};
		while items.next_element::<IgnoredAny>()?.is_some() {}
		Ok((time, what))
	}
}

/// Reads a JSON string onto the end of `bytes`, decoded when it is `base64`.
///
/// Taken as bytes: a program may write what is no UTF-8, and its terminal
/// shows that as it shows any.
struct Text<'a> {
	/// Takes the string.
	bytes:  &'a mut Vec<u8>,
	/// The string is base64.
	base64: bool,
}

impl<'de> DeserializeSeed<'de> for Text<'_> {
	type Value = ();

	fn deserialize<D: Deserializer<'de>>(self, json: D) -> Result<(), D::Error> {
		json.deserialize_bytes(self)
	}
}

impl Visitor<'_> for Text<'_> {
	type Value = ();

	fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("a string")
	}

	fn visit_bytes<E: serde::de::Error>(self, text: &[u8]) -> Result<(), E> {
		if self.base64 {
			STANDARD.decode_vec(text, self.bytes).map_err(E::custom)
		} else {
			self.bytes.extend_from_slice(text);
			Ok(())
		}
	}
}
