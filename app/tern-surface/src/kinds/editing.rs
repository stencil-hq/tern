//! Native editing of a program-owned `editor`/`input` (native editing,
//! `docs/src/protocol/input.md`): the selection a GUI text field has, kept
//! by the terminal over text the program owns.
//!
//! The program keeps the text and its caret; keys still reach it as pty
//! input. The terminal adds what a terminal program cannot see: a selection
//! made with ⇧ and the arrows (or the mouse), select all, copy and cut, and
//! the moves that depend on where the text wraps (↑/↓ between drawn lines,
//! ⌘←/⌘→ to a drawn line's ends): the program wraps its draft at its own
//! cell width, not where the terminal draws it.
//! [`plan`] decides what an editing operation does to it. Moving the
//! selection is local (the view redraws); a change to the text or caret goes
//! back to the program as one `edit` event ([`Plan::Replace`],
//! [`Plan::Caret`]), after which the program's next frame shows the result.
//!
//! Offsets are UTF-16 code units, as on the wire.
//!
//! Input the program has not echoed yet ([`Predict`]): typing and ⌫ sent to
//! it at its caret, and each `edit` event, leave an expected text and
//! caret. Until its frames catch up, [`plan`] runs on the newest
//! expectation, so an event's offsets (and its `len`) fit the text the
//! program will hold once it reads the input queued ahead of the event.

use std::collections::VecDeque;

use stencil_textbuf::segment;
use stencil_ui::EditCommand;

use super::editor::utf16_to_byte;

/// The terminal's selection: `anchor` stays, `head` moves (UTF-16 offsets
/// into the program's text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sel {
	/// Where the selection started.
	pub anchor: usize,
	/// The moving end, where the caret draws.
	pub head:   usize,
}

impl Sel {
	/// The selected range, start first.
	pub const fn range(self) -> (usize, usize) {
		if self.anchor <= self.head {
			(self.anchor, self.head)
		} else {
			(self.head, self.anchor)
		}
	}

	/// Whether nothing is selected.
	pub const fn is_empty(self) -> bool {
		self.anchor == self.head
	}
}

/// What an editing operation asks of the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op<'a> {
	/// A text-editing command (a key the host maps, a keybind, a menu).
	Command(EditCommand),
	/// Text typed, committed by an IME or pasted.
	Insert(&'a str),
}

/// A caret motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
	/// One grapheme left.
	Left,
	/// One grapheme right.
	Right,
	/// To the start of the word before.
	WordLeft,
	/// To the end of the word after.
	WordRight,
	/// To the start of the line.
	LineStart,
	/// To the end of the line.
	LineEnd,
	/// One (visual) line up.
	Up,
	/// One (visual) line down.
	Down,
	/// To the start of the text.
	DocStart,
	/// To the end of the text.
	DocEnd,
	/// One grapheme back, then to the start of that paragraph (logical
	/// line), as AppKit's ⌥↑: from a paragraph's start, the one before's.
	ParagraphBackward,
	/// One grapheme on, then to the end of that paragraph, as AppKit's ⌥↓:
	/// from a paragraph's end, the one after's.
	ParagraphForward,
}

impl Motion {
	/// The motion of a move command and whether it extends the selection.
	pub const fn of(cmd: EditCommand) -> Option<(Self, bool)> {
		Some(match cmd {
			EditCommand::MoveLeft { extend } => (Self::Left, extend),
			EditCommand::MoveRight { extend } => (Self::Right, extend),
			EditCommand::MoveWordLeft { extend } => (Self::WordLeft, extend),
			EditCommand::MoveWordRight { extend } => (Self::WordRight, extend),
			EditCommand::MoveLineStart { extend } => (Self::LineStart, extend),
			EditCommand::MoveLineEnd { extend } => (Self::LineEnd, extend),
			EditCommand::MoveUp { extend } => (Self::Up, extend),
			EditCommand::MoveDown { extend } => (Self::Down, extend),
			EditCommand::MoveDocStart { extend } => (Self::DocStart, extend),
			EditCommand::MoveDocEnd { extend } => (Self::DocEnd, extend),
			EditCommand::MoveParagraphBackward { extend } => (Self::ParagraphBackward, extend),
			EditCommand::MoveParagraphForward { extend } => (Self::ParagraphForward, extend),
			_ => return None,
		})
	}

	/// Whether the motion goes by visual lines (the view resolves it from
	/// layout).
	pub const fn is_vertical(self) -> bool {
		matches!(self, Self::Up | Self::Down)
	}

	/// Whether the motion depends on where the text wraps (the view
	/// resolves it from layout, the program cannot).
	pub const fn is_drawn(self) -> bool {
		matches!(self, Self::Up | Self::Down | Self::LineStart | Self::LineEnd)
	}

	/// Whether the motion heads towards the text's start.
	pub(super) const fn backward(self) -> bool {
		matches!(
			self,
			Self::Left
				| Self::WordLeft
				| Self::LineStart
				| Self::Up
				| Self::DocStart
				| Self::ParagraphBackward
		)
	}
}

/// What an operation does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
	/// The selection becomes this (drawn locally, the program not told).
	Select(Sel),
	/// Tell the program to replace `from..to` with `text` and put its caret
	/// after it; `copy` goes on the clipboard first (cut). The selection
	/// ends.
	Replace {
		/// Start (UTF-16).
		from: usize,
		/// End (UTF-16).
		to:   usize,
		/// The replacement.
		text: String,
		/// Text for the clipboard.
		copy: Option<String>,
	},
	/// Tell the program to move its caret here; the selection ends.
	Caret(usize),
	/// Put this on the clipboard; the selection stays.
	Copy(String),
	/// Tell the program to undo its text's last change (its own history,
	/// where an `edit` is one step); the selection ends.
	Undo,
}

/// What `op` does to an editor showing `text`, or `None` to pass the key on.
///
/// The program's caret is at
/// `cursor` and the terminal's selection is `sel`; `None`: nothing here, the
/// key goes on to the program. `drawn(at, m)` resolves a motion that
/// depends on wrapping ([`Motion::is_drawn`]) from `at` through layout:
/// `None` for ↑/↓ past the first or last drawn line.
///
/// With no selection, only the operations that start one apply (extending
/// moves, select all), and the drawn-line moves (↑/↓ while there is a line
/// to reach, a line's start and end), and the moves to the text's or a
/// paragraph's start and end while the caret is elsewhere, and the word and
/// line deletes (⌥⌫/⌥⌦, ⌘⌫/⌘⌦, Ctrl+⌫/Ctrl+Del) while they reach
/// something, a line's to its drawn start or end as ⌘←/⌘→ go; everything
/// else is the program's own editing (⌫ and ⌦ among it), and so is ↑ on the
/// first line and ↓ on the last (omp's history). With one, moves collapse it,
/// and deletes, typing, cut and copy act on it. An empty text has nothing to
/// select: every key stays the program's (omp's ⇧↑ recalls a queued message
/// there). Undo always applies, so a draft cleared by mistake comes back.
pub fn plan(
	text: &str,
	cursor: usize,
	sel: Option<Sel>,
	op: Op<'_>,
	mut drawn: impl FnMut(usize, Motion) -> Option<usize>,
) -> Option<Plan> {
	if op == Op::Command(EditCommand::Undo) {
		return Some(Plan::Undo);
	}
	let len = len16(text);
	if len == 0 {
		return None;
	}
	let sel = sel.filter(|s| !s.is_empty());
	let mut go = |at: usize, m: Motion| {
		if m.is_drawn() {
			// Past the first or last line: the text's start or end.
			drawn(at, m).map_or_else(|| step(text, at, m), |to| to.min(len))
		} else {
			step(text, at, m)
		}
	};
	let cmd = match op {
		Op::Insert(typed) => {
			let (from, to) = sel?.range();
			return Some(Plan::Replace { from, to, text: typed.to_owned(), copy: None });
		},
		Op::Command(cmd) => cmd,
	};
	if let Some((m, extend)) = Motion::of(cmd) {
		return match (extend, sel) {
			(true, _) => {
				let from =
					sel.unwrap_or_else(|| Sel { anchor: cursor.min(len), head: cursor.min(len) });
				Some(Plan::Select(Sel { anchor: from.anchor, head: go(from.head, m) }))
			},
			(false, Some(s)) => {
				let (start, end) = s.range();
				Some(Plan::Caret(match m {
					Motion::Left => start,
					Motion::Right => end,
					// The selection collapses first, as AppKit's: to its own
					// paragraph's start or end.
					Motion::ParagraphBackward => step(text, start, Motion::LineStart),
					Motion::ParagraphForward => step(text, end, Motion::LineEnd),
					_ if m.backward() => go(start, m),
					_ => go(end, m),
				}))
			},
			(false, None) if m.is_drawn() => {
				drawn(cursor.min(len), m).map(|to| Plan::Caret(to.min(len)))
			},
			// ⌘↑/⌘↓ (Ctrl+Home/End): the text's start or end, and ⌥↑/⌥↓ a
			// paragraph's, as a text field's; already there, the key goes
			// on (the app's prompt jumps, omp's dequeue).
			(false, None)
				if matches!(
					m,
					Motion::DocStart
						| Motion::DocEnd
						| Motion::ParagraphBackward
						| Motion::ParagraphForward
				) =>
			{
				let to = step(text, cursor.min(len), m);
				(to != cursor.min(len)).then_some(Plan::Caret(to))
			},
			(false, None) => None,
		};
	}
	let (from, to) = match (cmd, sel) {
		(EditCommand::SelectAll, _) => return Some(Plan::Select(Sel { anchor: 0, head: len })),
		(_, None) => {
			let at = cursor.min(len);
			let (from, to) = match cmd {
				EditCommand::DeleteWordBackward => (go(at, Motion::WordLeft), at),
				EditCommand::DeleteWordForward => (at, go(at, Motion::WordRight)),
				EditCommand::DeleteToLineStart => (go(at, Motion::LineStart), at),
				EditCommand::DeleteToLineEnd => (at, go(at, Motion::LineEnd)),
				_ => return None,
			};
			// Nothing to take (at the line's start): the key goes on.
			return (from < to).then(|| Plan::Replace { from, to, text: String::new(), copy: None });
		},
		(_, Some(s)) => s.range(),
	};
	let selected = || slice16(text, from, to).to_owned();
	match cmd {
		EditCommand::Copy => Some(Plan::Copy(selected())),
		EditCommand::Cut => {
			Some(Plan::Replace { from, to, text: String::new(), copy: Some(selected()) })
		},
		EditCommand::DeleteBackward
		| EditCommand::DeleteForward
		| EditCommand::DeleteWordBackward
		| EditCommand::DeleteWordForward
		| EditCommand::DeleteToLineStart
		| EditCommand::DeleteToLineEnd => {
			Some(Plan::Replace { from, to, text: String::new(), copy: None })
		},
		_ => None,
	}
}

/// What `op` does at the caret (`cursor`, UTF-16) of a hibernated editor.
///
/// Where [`plan`] leaves the key to the program, typing inserts at the
/// caret, the deletes take the
/// grapheme, word or line start they reach, and a move without ⇧ moves the
/// caret by logical lines. `None` for what has no local effect.
pub fn plan_local(text: &str, cursor: usize, op: Op<'_>) -> Option<Plan> {
	let at = cursor.min(len16(text));
	let cmd = match op {
		Op::Insert(typed) => {
			return Some(Plan::Replace { from: at, to: at, text: typed.to_owned(), copy: None });
		},
		Op::Command(cmd) => cmd,
	};
	if let Some((m, false)) = Motion::of(cmd) {
		let to = step(text, at, m);
		return (to != at).then_some(Plan::Caret(to));
	}
	let (from, to) = match cmd {
		EditCommand::DeleteBackward => (step(text, at, Motion::Left), at),
		EditCommand::DeleteForward => (at, step(text, at, Motion::Right)),
		EditCommand::DeleteWordBackward => (step(text, at, Motion::WordLeft), at),
		EditCommand::DeleteWordForward => (at, step(text, at, Motion::WordRight)),
		EditCommand::DeleteToLineStart => (step(text, at, Motion::LineStart), at),
		EditCommand::DeleteToLineEnd => (at, step(text, at, Motion::LineEnd)),
		_ => return None,
	};
	(from < to).then(|| Plan::Replace { from, to, text: String::new(), copy: None })
}

/// Moves `at` by motion `m` in `text` (UTF-16 offsets). `Up`/`Down` go by
/// logical lines here, keeping the column: the fallback when layout cannot
/// tell visual lines.
pub fn step(text: &str, at: usize, m: Motion) -> usize {
	let b = utf16_to_byte(text, at);
	let line_start = |b: usize| text[..b].rfind('\n').map_or_default(|i| i + 1);
	let line_end = |b: usize| text[b..].find('\n').map_or(text.len(), |i| b + i);
	let to = match m {
		Motion::Left => segment::prev_grapheme(text, b),
		Motion::Right => segment::next_grapheme(text, b),
		Motion::WordLeft => segment::word_left(text, b),
		Motion::WordRight => segment::word_right(text, b),
		Motion::LineStart => line_start(b),
		Motion::LineEnd => line_end(b),
		Motion::DocStart => 0,
		Motion::DocEnd => text.len(),
		Motion::ParagraphBackward => line_start(segment::prev_grapheme(text, b)),
		Motion::ParagraphForward => line_end(segment::next_grapheme(text, b)),
		Motion::Up => return line(text, at, false).unwrap_or(0),
		Motion::Down => return line(text, at, true).unwrap_or_else(|| len16(text)),
	};
	byte_to_utf16(text, to)
}

/// The logical line up or down from `at` in `text` at the same column
/// (UTF-16 offsets), `None` from the first or last line: the fallback when
/// layout cannot tell drawn lines.
pub fn line(text: &str, at: usize, down: bool) -> Option<usize> {
	let b = utf16_to_byte(text, at);
	let line_start = |b: usize| text[..b].rfind('\n').map_or_default(|i| i + 1);
	let line_end = |b: usize| text[b..].find('\n').map_or(text.len(), |i| b + i);
	let start = line_start(b);
	let col = text[start..b].chars().count();
	let (from, to) = if down {
		let end = line_end(b);
		if end == text.len() {
			return None;
		}
		(end + 1, line_end(end + 1))
	} else {
		if start == 0 {
			return None;
		}
		let end = start - 1;
		(line_start(end), end)
	};
	let to = text[from..to]
		.char_indices()
		.nth(col)
		.map_or(to, |(i, _)| from + i);
	Some(byte_to_utf16(text, to))
}

/// How long expectations wait for a frame that matches one (ms of the
/// document clock) before [`Predict`] drops them, counted from the
/// program's first frame after the latest input or match.
///
/// Not from the input: a program that draws nothing has not read it yet
/// (it is starting, or its event loop is busy), however long that takes.
/// Seconds once it draws: a program paced by frame credits holds its echo
/// until the window acknowledges the frames before it, and over a phone's
/// link during a streaming agent turn that takes more than a second.
/// Dropping them sooner turns the slow echo into an outside change to the
/// text the host's keyboard is editing (the typing vanishes; Android's
/// keyboard drops the word it is composing).
pub const EXPECT_MS: f64 = 5000.0;

/// How long a sent message stays drawn (document ms) while the program draws
/// on without telling what became of it.
const SENT_MS: f64 = 60_000.0;

/// How long a sent message stays drawn at most (document ms), whatever the
/// program does.
const SENT_CAP_MS: f64 = 300_000.0;

/// How long after the frames prove that the program read some input it counts
/// as read (document ms): a sent message stays drawn and what a key of
/// unknown effect did stays in doubt until then.
///
/// Another window on the same program returns credits too, so its frames may
/// run ahead of the input on a slow link.
const TAKEN_MS: f64 = 1000.0;

/// How far past the newest frame drawn when input went out a frame proves
/// that the program read that input.
///
/// A program has at most its 2 credits and 2 frames echoing input
/// unacknowledged, and an `ack` follows the input sent before it: a frame
/// this far on needed an `ack` sent after the input.
const READ_FRAMES: u64 = 5;

/// A program's text and caret (UTF-16): one it reported, or one it is
/// expected to report ([`Predict`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Echo {
	/// The text.
	pub text:   String,
	/// The caret (UTF-16).
	pub cursor: usize,
}

impl Echo {
	/// Whether the program reporting `text` with its caret at `cursor` is
	/// this.
	fn is(&self, text: &str, cursor: usize) -> bool {
		self.cursor == cursor && self.text == text
	}

	/// This with `typed` inserted at the caret, the caret after it.
	#[must_use]
	pub fn typed(&self, typed: &str) -> Self {
		let at = utf16_to_byte(&self.text, self.cursor);
		let mut text = String::with_capacity(self.text.len() + typed.len());
		text.push_str(&self.text[..at]);
		text.push_str(typed);
		text.push_str(&self.text[at..]);
		Self { text, cursor: byte_to_utf16(&self.text, at) + len16(typed) }
	}

	/// This after ⌫: the grapheme before the caret deleted (nothing at the
	/// text's start).
	#[must_use]
	pub fn backspace(&self) -> Self {
		let at = utf16_to_byte(&self.text, self.cursor);
		let from = segment::prev_grapheme(&self.text, at);
		let mut text = self.text.clone();
		text.replace_range(from..at, "");
		Self { text, cursor: byte_to_utf16(&self.text, from) }
	}

	/// This after an `edit` event replacing `from..to` (UTF-16) with `with`,
	/// the caret after it ([`Plan::Replace`]).
	#[must_use]
	pub fn replaced(&self, from: usize, to: usize, with: &str) -> Self {
		let (a, b) = (utf16_to_byte(&self.text, from), utf16_to_byte(&self.text, to.max(from)));
		let mut text = self.text.clone();
		text.replace_range(a..b, with);
		Self { text, cursor: byte_to_utf16(&self.text, a) + len16(with) }
	}
}

/// What the terminal sent a program that keeps its own text, at its caret
/// ([`Predict`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent<'a> {
	/// Typed text, written as typed.
	Text(&'a str),
	/// ⌫, unmodified.
	Backspace,
	/// A key that sends the draft (Return): the program empties its text.
	Clear,
	/// A press of the composer's Send button: as [`Sent::Clear`], but it
	/// never acts on a list open at the caret.
	Submit,
	/// Any other key, or a paste: what it does to the text is unknown.
	Other,
}

/// One unacknowledged UTF-16 replacement in the text sent to the program.
#[derive(Clone, Copy, Debug)]
pub(super) struct Splice {
	pub from:     usize,
	pub to:       usize,
	pub inserted: usize,
}

impl Splice {
	/// The same transform from the expected text back to the old text.
	pub const fn inverse(self) -> Self {
		Self {
			from:     self.from,
			to:       self.from + self.inserted,
			inserted: self.to - self.from,
		}
	}

	/// Maps a point through the replacement. `after` associates a point on
	/// the replaced range with the material after it, rather than before it.
	pub const fn point(self, at: usize, after: bool) -> usize {
		if at < self.from || (at == self.from && !after) {
			at
		} else if at > self.to || (at == self.to && after) {
			at - self.to + self.from + self.inserted
		} else if after {
			self.from + self.inserted
		} else {
			self.from
		}
	}

	/// Moves a decoration if untouched, otherwise drops it.
	pub const fn preserve(self, from: usize, to: usize) -> Option<(usize, usize)> {
		if to <= self.from {
			Some((from, to))
		} else if from >= self.to {
			Some((self.point(from, true), self.point(to, true)))
		} else {
			None
		}
	}
}

/// Maps the endpoints of a selection; insertions exactly at its edges don't
/// belong to it, and if all the selected text is replaced, it collapses.
pub(super) fn project_selection(mut sel: Sel, splices: impl Iterator<Item = Splice>) -> Sel {
	for splice in splices {
		let (from, to) = sel.range();
		let left = splice.point(from, true);
		let right = splice.point(to, false).max(left);
		sel = if sel.anchor <= sel.head {
			Sel { anchor: left, head: right }
		} else {
			Sel { anchor: right, head: left }
		};
	}
	sel
}

#[derive(Clone, Debug)]
struct Pending {
	next:   Echo,
	splice: Option<Splice>,
	/// It went as a key at the caret, which the program never drops as it may
	/// an `edit` event.
	typed:  bool,
}

/// The program's text and caret as expected after input it has not echoed
/// yet: one expectation per input, oldest first.
///
/// When the program reports its state ([`Predict::reconcile`]): the newest
/// expectation clears them all; an older one drops those through it; the
/// state the program had when the oldest went out (the base) keeps them
/// waiting; anything else drops them (its state wins). They wait until the
/// program's frames prove that it read the input ([`READ_FRAMES`]) and
/// [`EXPECT_MS`] went by since it first drew after it ([`Predict::heard`]): a
/// frame may have left before the input arrived. A program that draws no
/// more proves nothing, so time alone ends them too ([`SENT_MS`],
/// [`SENT_CAP_MS`]).
///
/// After input of unknown effect they are in doubt ([`Predict::unknown`]):
/// the typing since draws, but no `edit` event replaces any text over it. One
/// measured against the program's own text still may, as its `len` makes the
/// program take it whole or not at all, and so may the next one.
#[derive(Clone, Debug, Default)]
pub struct Predict {
	/// The program's state when the oldest pending expectation went out.
	base:  Echo,
	/// Pending expectations, oldest first.
	queue: VecDeque<Pending>,
	/// When the program first drew after the latest input or match
	/// (document ms), where the wait runs from; `None` while it has drawn
	/// nothing since.
	drew:  Option<f64>,
	/// The newest frame drawn.
	frame: Option<u64>,
	/// The newest frame drawn when the latest input went out.
	after: Option<u64>,
	/// When the wait was first looked at since the latest input or match.
	since: Option<f64>,
	/// Input of unknown effect the program may not have read.
	doubt: Option<Doubt>,
}

/// Input of unknown effect went to the program ([`Predict::unknown`]).
#[derive(Clone, Debug, Default)]
struct Doubt {
	/// The state the program shows before it reads that input, and whether it
	/// showed it: another state after it proves the input read. `None` when
	/// more input followed.
	last:  Option<(Echo, bool)>,
	/// The newest frame drawn when the latest input went out.
	after: Option<u64>,
	/// When the program's frames proved that it read all of that.
	read:  Option<f64>,
	/// Whether typing followed that input: where it went is unknown.
	typed: bool,
	/// Whether the program had shown all input before that one: what it shows
	/// as expected since then proves it read, and not just the input before.
	alone: bool,
}

/// Whether `frame` proves that the program read input that went out after
/// frame `after`.
fn proves(frame: Option<u64>, after: Option<u64>) -> bool {
	frame
		.zip(after)
		.is_some_and(|(frame, after)| frame >= after + READ_FRAMES)
}

/// Whether input the frames proved read at `read` counts as read at `now`
/// ([`TAKEN_MS`]).
fn surely(read: Option<f64>, now: f64) -> bool {
	read.is_some_and(|at| now >= at + TAKEN_MS)
}

impl Predict {
	/// The newest expectation: the state the program will show once it
	/// reads what was sent; `None` without any.
	pub fn newest(&self) -> Option<&Echo> {
		self.queue.back().map(|pending| &pending.next)
	}

	pub(super) fn has_splices(&self) -> bool {
		self.queue.iter().any(|pending| pending.splice.is_some())
	}

	/// Whether the newest expectation holds typing in doubt: no `edit` event
	/// replaces text of it.
	pub(super) fn open(&self) -> bool {
		self.typed_in_doubt() && !self.queue.is_empty()
	}

	/// The input just expected went as a key at the caret.
	pub(super) fn mark_typed(&mut self) {
		if let Some(sent) = self.queue.back_mut() {
			sent.typed = true;
		}
	}

	/// How much of the newest expectation before the caret (UTF-16) went as
	/// keys, one after the other: ⌫ takes that back wherever it landed.
	pub(super) fn run(&self) -> usize {
		self
			.queue
			.iter()
			.fold(0, |run: usize, sent| match sent.splice {
				Some(s) if sent.typed => run.saturating_sub(s.to - s.from) + s.inserted,
				_ => 0,
			})
	}

	/// Whether typing followed input of unknown effect the program may still
	/// have to read.
	fn typed_in_doubt(&self) -> bool {
		self.doubt.as_ref().is_some_and(|doubt| doubt.typed)
	}

	/// Whether the program may have yet to show text typed since the last
	/// input of unknown effect, drawn or not.
	pub(super) fn unshown(&self) -> bool {
		self
			.newest()
			.map_or_else(|| self.typed_in_doubt(), |e| !e.text.trim().is_empty())
	}

	/// More input goes out: in doubt, another state no longer proves all of
	/// it read, and no edit builds on what is expected once it was `typed`.
	pub(super) fn follow(&mut self, typed: bool) {
		if let Some(doubt) = &mut self.doubt {
			doubt.last = None;
			doubt.after = self.frame;
			doubt.read = None;
			doubt.typed |= typed;
		}
	}

	/// Whether the program may still have to read input of unknown effect.
	pub const fn doubtful(&self) -> bool {
		self.doubt.is_some()
	}

	/// Input of unknown effect goes out while `shown` is the state expected:
	/// drops what was expected and doubts what follows until the program read
	/// it.
	pub(super) fn unknown(&mut self, shown: impl FnOnce() -> Echo) {
		let last = match (&self.doubt, self.queue.back()) {
			(Some(_), _) => None,
			(None, Some(newest)) => Some((newest.next.clone(), false)),
			(None, None) => Some((shown(), true)),
		};
		let alone = self.queue.is_empty() && self.doubt.as_ref().is_none_or(|d| d.alone && !d.typed);
		self.queue.clear();
		self.restart();
		self.doubt = Some(Doubt { last, after: self.frame, read: None, typed: false, alone });
	}

	/// Input went out that nothing expected can follow, `typed` when text the
	/// program has yet to show is part of it: drops what was expected and
	/// doubts what follows until the frames prove it read. They did at `read`,
	/// unless more input followed that this waits for.
	pub(super) fn lose(&mut self, typed: bool, read: Option<f64>) {
		let read = read.filter(|_| !self.waits());
		self.queue.clear();
		self.restart();
		self.doubt = Some(Doubt { last: None, after: self.frame, read, typed, alone: false });
	}

	/// The link to the program is back: input it held goes out only now, and
	/// the frames may have gone on meanwhile, so the proof and the wait for
	/// it start over at the next frame.
	pub(super) const fn reconnected(&mut self) {
		self.frame = None;
		self.after = None;
		self.drew = None;
		if let Some(doubt) = &mut self.doubt {
			doubt.after = None;
			doubt.read = None;
		}
	}

	/// Drops everything, doubt too: no program answers any more.
	pub(super) fn forget(&mut self) {
		self.queue.clear();
		self.doubt = None;
	}

	/// The wait of what is expected starts over at the next frame.
	pub(super) const fn restart(&mut self) {
		self.drew = None;
		self.since = None;
		self.after = self.frame;
	}

	/// The texts the program may show until it read the input expected, the
	/// one it shows now first.
	fn texts(&self) -> VecDeque<String> {
		std::iter::once(&self.base)
			.chain(self.queue.iter().map(|pending| &pending.next))
			.map(|echo| echo.text.clone())
			.collect()
	}

	/// Edits from the last acknowledged text to the newest prediction.
	pub(super) fn splices(&self, now: f64) -> impl DoubleEndedIterator<Item = Splice> + Clone + '_ {
		let current = !self.expired(now);
		self
			.queue
			.iter()
			.take(if current { self.queue.len() } else { 0 })
			.filter_map(|pending| pending.splice)
	}

	/// Expects the program to show `next` after input sent just now, while
	/// its last report is `shown` (the base when nothing was pending); the
	/// wait starts over at its next frame.
	pub(super) fn expect(
		&mut self,
		shown: impl FnOnce() -> Echo,
		next: Echo,
		splice: Option<Splice>,
	) {
		if self.queue.is_empty() {
			self.base = shown();
		}
		self.restart();
		self.follow(false);
		self.queue.push_back(Pending { next, splice, typed: false });
	}

	/// The program's frame `seq` was drawn at `now`: the expectations' wait
	/// starts, unless it already runs.
	pub fn heard(&mut self, now: f64, seq: u64) {
		self.frame = Some(seq);
		// A surface opened anew counts its frames afresh.
		let since = |after: Option<u64>| Some(after.map_or(seq, |after| after.min(seq)));
		self.after = since(self.after);
		if let Some(doubt) = &mut self.doubt {
			doubt.after = since(doubt.after);
			if proves(self.frame, doubt.after) {
				doubt.read.get_or_insert(now);
			}
		}
		self.settle(now);
		if self.waits() && self.drew.is_none() {
			self.drew = Some(now);
		}
	}

	/// Whether anything is expected or in doubt.
	const fn waits(&self) -> bool {
		!self.queue.is_empty() || self.doubtful()
	}

	/// How long from `now` until what is expected and in doubt may be over;
	/// `None` without any.
	pub(super) fn wait(&mut self, now: f64) -> Option<f64> {
		if !self.waits() {
			return None;
		}
		let cap = *self.since.get_or_insert(now) + SENT_CAP_MS;
		let read = self
			.doubt
			.as_ref()
			.filter(|_| self.queue.is_empty())
			.and_then(|doubt| doubt.read);
		self
			.drew
			.into_iter()
			.flat_map(|at| [at + EXPECT_MS, at + SENT_MS])
			.chain(read.map(|at| at + TAKEN_MS))
			.chain([cap])
			.filter(|&at| at >= now)
			.min_by(f64::total_cmp)
			.map(|at| at - now)
	}

	/// Drops every expectation at `now`: the program's state no longer leads
	/// to them.
	pub fn clear(&mut self, now: f64) {
		self.queue.clear();
		self.settle(now);
	}

	/// Ends the doubt once the input counts as read at `now` ([`TAKEN_MS`]).
	/// Not under typing since, which builds on what the program showed before
	/// that input.
	pub(super) fn settle(&mut self, now: f64) {
		if self.queue.is_empty() {
			self.doubt.take_if(|doubt| surely(doubt.read, now));
		}
	}

	/// Whether what is expected and in doubt waited too long at `now` (see
	/// [`Predict`]).
	pub fn expired(&self, now: f64) -> bool {
		let wait = if proves(self.frame, self.after) {
			EXPECT_MS
		} else {
			SENT_MS
		};
		self.waits()
			&& (self.drew.is_some_and(|at| now - at > wait)
				|| self.since.is_some_and(|at| now - at > SENT_CAP_MS))
	}

	/// Drops the expectations and the doubt once [`Predict::expired`], and the
	/// doubt once the input counts as read: input the frames only just proved
	/// read stays in doubt until then.
	pub fn expire(&mut self, now: f64) {
		if self.expired(now) {
			self.queue.clear();
			self
				.doubt
				.take_if(|doubt| doubt.read.is_none() || surely(doubt.read, now));
			return;
		}
		self.settle(now);
		if self.waits() {
			self.since.get_or_insert(now);
		}
	}

	/// The program reported `text` with its caret at `cursor` (UTF-16) at
	/// `now`; see [`Predict`] for what that does to the expectations.
	pub fn reconcile(&mut self, text: &str, cursor: usize, now: f64) {
		self.expire(now);
		if let Some((last, shown)) = self.doubt.as_mut().and_then(|d| d.last.as_mut()) {
			if last.is(text, cursor) {
				*shown = true;
			} else if *shown {
				self.doubt = None;
			}
		}
		let Some(newest) = self.queue.back() else {
			return;
		};
		if newest.next.is(text, cursor) {
			// It read what was typed last, so all before it.
			if self.doubt.as_ref().is_some_and(|doubt| doubt.alone) {
				self.doubt = None;
			}
			self.clear(now);
		} else if let Some(i) = self.queue.iter().position(|e| e.next.is(text, cursor)) {
			self.base = self
				.queue
				.drain(..=i)
				.next_back()
				.expect("matched expectation")
				.next;
			// It read part of the input: the wait for the rest starts over.
			self.restart();
		} else if !self.base.is(text, cursor) {
			self.clear(now);
		}
	}
}

/// Messages sent with Return that the program has not taken yet, kept to draw
/// them whole: nothing sent to the program ever builds on this.
///
/// What is typed since is [`Predict`]'s, from an empty text on.
#[derive(Clone, Debug)]
pub(super) struct Outgoing {
	/// Oldest first, never empty.
	messages: VecDeque<Message>,
	/// When the newest went out (document ms).
	since:    f64,
	/// When the program first drew after that, or after it last read part of
	/// the input.
	drew:     Option<f64>,
}

/// One message of an [`Outgoing`].
#[derive(Clone, Debug)]
struct Message {
	/// The text sent.
	text:  String,
	/// The texts the program may still show before it reads the Return.
	steps: VecDeque<String>,
	/// The newest frame drawn when it went out.
	after: Option<u64>,
	/// When the program's frames proved that it read the Return.
	read:  Option<f64>,
}

impl Outgoing {
	/// `sent` went out at `now`, after the messages of `before`; what `typed`
	/// expected led to it, and starts over from an empty text.
	pub fn add(before: Option<Self>, sent: Echo, typed: &mut Predict, now: f64) -> Self {
		let steps = if typed.queue.is_empty() {
			VecDeque::from([sent.text.clone()])
		} else {
			typed.texts()
		};
		let mut messages = before.map_or_default(|o| o.messages);
		messages.push_back(Message { text: sent.text, steps, after: typed.frame, read: None });
		typed.clear(now);
		Self { messages, since: now, drew: None }
	}

	/// The texts sent, oldest first.
	pub fn texts(&self) -> impl Iterator<Item = &str> {
		self.messages.iter().map(|m| m.text.as_str())
	}

	/// The program shows `text`: whether a message is still on its way. Not
	/// once it took them all, or shows a draft of its own.
	pub fn reconcile(&mut self, text: &str) -> bool {
		let at = self
			.messages
			.iter()
			.enumerate()
			.find_map(|(i, m)| Some((i, m.steps.iter().position(|step| step == text)?)));
		let Some((message, step)) = at else {
			return false;
		};
		if (message, step) != (0, 0) {
			self.messages.drain(..message);
			self.messages[0].steps.drain(..step);
			self.drew = None;
			for message in &mut self.messages {
				message.read = None;
			}
		}
		true
	}

	/// The program's frame `seq` was drawn at `now`.
	pub fn heard(&mut self, now: f64, seq: u64) {
		self.drew.get_or_insert(now);
		for message in &mut self.messages {
			message.after = Some(message.after.map_or(seq, |after| after.min(seq)));
			if proves(Some(seq), message.after) {
				message.read.get_or_insert(now);
			}
		}
	}

	/// When (document ms) it is over if the program shows nothing new, `typed`
	/// saying whether something was typed since.
	pub fn ends(&self, typed: bool) -> f64 {
		// The program shows all of it and goes on: it did not take it.
		let whole = !typed && self.messages.len() == 1 && self.messages[0].steps.len() == 1;
		let wait = if whole { EXPECT_MS } else { SENT_MS };
		(self.since + SENT_CAP_MS)
			.min(self.drew.map_or(f64::INFINITY, |at| at + wait))
			.min(
				self.messages[0]
					.read
					.map_or(f64::INFINITY, |at| at + TAKEN_MS),
			)
	}

	/// It is over at `now` for the oldest message ([`Outgoing::ends`]):
	/// whether the program took that one and newer ones are still on their way.
	pub fn advance(&mut self, now: f64) -> bool {
		let next = self.messages.len() > 1 && self.took_oldest(now);
		if next {
			self.messages.pop_front();
		}
		next
	}

	/// Whether the program took the oldest message by `now`: it read it and
	/// shows no text.
	fn took_oldest(&self, now: f64) -> bool {
		surely(self.messages[0].read, now) && self.messages[0].steps[0].is_empty()
	}

	/// When the frames proved that the program read the newest message, and so
	/// all of them.
	pub fn read(&self) -> Option<f64> {
		self.messages.back().and_then(|message| message.read)
	}

	/// Whether the program read all of them by `now`.
	pub fn all_read(&self, now: f64) -> bool {
		surely(self.read(), now)
	}

	/// Whether the program took what was sent, now that it is over at `now`
	/// ([`Outgoing::ends`]): it read the only message and shows no text.
	pub fn taken(&self, now: f64) -> bool {
		self.messages.len() == 1 && self.took_oldest(now)
	}
}

/// The UTF-16 length of `text`.
pub fn len16(text: &str) -> usize {
	text.encode_utf16().count()
}

/// The UTF-16 offset of byte index `byte` in `text` (clamped; inside a
/// character rounds down to its start).
pub fn byte_to_utf16(text: &str, byte: usize) -> usize {
	let byte = segment::floor_char(text, byte);
	len16(&text[..byte])
}

/// `text[from..to]` for UTF-16 offsets.
fn slice16(text: &str, from: usize, to: usize) -> &str {
	&text[utf16_to_byte(text, from)..utf16_to_byte(text, to)]
}

#[cfg(test)]
mod tests {
	use super::*;

	/// No layout: vertical motions take the logical-line fallback.
	fn run(text: &str, cursor: usize, sel: Option<Sel>, op: Op<'_>) -> Option<Plan> {
		plan(text, cursor, sel, op, |at, m| match m {
			Motion::Up | Motion::Down => line(text, at, m == Motion::Down),
			_ => Some(step(text, at, m)),
		})
	}

	const fn sel(anchor: usize, head: usize) -> Sel {
		Sel { anchor, head }
	}

	fn cmd(c: EditCommand) -> Op<'static> {
		Op::Command(c)
	}

	#[test]
	fn without_a_selection_only_selecting_applies() {
		let t = "hello world";
		assert_eq!(
			run(t, 5, None, cmd(EditCommand::MoveLeft { extend: true })),
			Some(Plan::Select(Sel { anchor: 5, head: 4 }))
		);
		assert_eq!(
			run(t, 5, None, cmd(EditCommand::SelectAll)),
			Some(Plan::Select(Sel { anchor: 0, head: 11 }))
		);
		// ↑/↓ reach the drawn line past, where there is one; the program
		// keeps them on the first and last (its history).
		let t2 = "one two\nthree";
		assert_eq!(
			run(t2, 10, None, cmd(EditCommand::MoveUp { extend: false })),
			Some(Plan::Caret(2))
		);
		assert_eq!(
			run(t2, 2, None, cmd(EditCommand::MoveDown { extend: false })),
			Some(Plan::Caret(10))
		);
		assert_eq!(run(t2, 2, None, cmd(EditCommand::MoveUp { extend: false })), None);
		assert_eq!(run(t2, 10, None, cmd(EditCommand::MoveDown { extend: false })), None);
		// ⌘↑/⌘↓ reach the text's start and end; already there, they pass on.
		assert_eq!(
			run(t2, 10, None, cmd(EditCommand::MoveDocStart { extend: false })),
			Some(Plan::Caret(0))
		);
		assert_eq!(
			run(t2, 2, None, cmd(EditCommand::MoveDocEnd { extend: false })),
			Some(Plan::Caret(13))
		);
		assert_eq!(run(t2, 0, None, cmd(EditCommand::MoveDocStart { extend: false })), None);
		assert_eq!(run(t2, 13, None, cmd(EditCommand::MoveDocEnd { extend: false })), None);
		assert_eq!(run("", 0, None, cmd(EditCommand::MoveDocStart { extend: false })), None);
		// ⌥↑/⌥↓ reach the paragraph's start or end, then the one before's or
		// after's; at the text's start or end, they pass on (omp's dequeue).
		let t3 = "one two\nthree four\nfive";
		let back =
			|at, sel| run(t3, at, sel, cmd(EditCommand::MoveParagraphBackward { extend: false }));
		let on = |at, sel| run(t3, at, sel, cmd(EditCommand::MoveParagraphForward { extend: false }));
		assert_eq!(on(10, None), Some(Plan::Caret(18)));
		assert_eq!(on(18, None), Some(Plan::Caret(23)));
		assert_eq!(on(23, None), None);
		assert_eq!(back(10, None), Some(Plan::Caret(8)));
		assert_eq!(back(8, None), Some(Plan::Caret(0)));
		assert_eq!(back(0, None), None);
		// A selection collapses to its own paragraph's start or end first.
		assert_eq!(back(12, Some(sel(8, 12))), Some(Plan::Caret(8)));
		assert_eq!(on(12, Some(sel(12, 18))), Some(Plan::Caret(18)));
		// ⇧⌥↓ extends a paragraph at a time.
		assert_eq!(
			run(t3, 8, None, cmd(EditCommand::MoveParagraphForward { extend: true })),
			Some(Plan::Select(sel(8, 18)))
		);
		assert_eq!(
			run(t3, 18, Some(sel(8, 18)), cmd(EditCommand::MoveParagraphForward { extend: true })),
			Some(Plan::Select(sel(8, 23)))
		);
		// The program keeps its own editing.
		for c in [
			EditCommand::MoveLeft { extend: false },
			EditCommand::DeleteBackward,
			EditCommand::DeleteForward,
			EditCommand::Copy,
			EditCommand::Cut,
			EditCommand::InsertNewline,
		] {
			assert_eq!(run(t, 5, None, cmd(c)), None, "{c:?}");
		}
		assert_eq!(run(t, 5, None, Op::Insert("x")), None);
		// An empty text keeps every key the program's.
		assert_eq!(run("", 0, None, cmd(EditCommand::MoveUp { extend: true })), None);
		assert_eq!(run("", 0, None, cmd(EditCommand::SelectAll)), None);
		// An empty selection is none.
		assert_eq!(run(t, 5, Some(sel(3, 3)), cmd(EditCommand::DeleteBackward)), None);
	}

	/// ⌥⌫/⌥⌦ and ⌘⌫/⌘⌦ act at the caret without a selection, as a text
	/// field's: one `edit` taking the word, or the drawn line's part before
	/// or after the caret; with nothing to take the key goes on.
	#[test]
	fn word_and_line_deletes_act_at_the_caret() {
		let t = "say hello world";
		let del = |at, c| run(t, at, None, cmd(c));
		let gone = |from, to| Some(Plan::Replace { from, to, text: String::new(), copy: None });
		assert_eq!(del(9, EditCommand::DeleteWordBackward), gone(4, 9));
		assert_eq!(del(4, EditCommand::DeleteWordForward), gone(4, 9));
		assert_eq!(del(9, EditCommand::DeleteToLineStart), gone(0, 9));
		assert_eq!(del(9, EditCommand::DeleteToLineEnd), gone(9, 15));
		assert_eq!(del(0, EditCommand::DeleteToLineStart), None);
		assert_eq!(del(15, EditCommand::DeleteToLineEnd), None);
		// The line is the drawn one: wrapped after "say ", ⌘⌫ stops there.
		let wrapped = plan(t, 9, None, cmd(EditCommand::DeleteToLineStart), |at, m| match m {
			Motion::LineStart => Some(4),
			_ => Some(step(t, at, m)),
		});
		assert_eq!(wrapped, gone(4, 9));
		// A selection is what they take.
		assert_eq!(run(t, 0, Some(sel(4, 9)), cmd(EditCommand::DeleteToLineEnd)), gone(4, 9));
	}

	#[test]
	fn extending_keeps_the_anchor() {
		let t = "one two\nthree";
		let s = run(t, 4, Some(sel(4, 7)), cmd(EditCommand::MoveWordLeft { extend: true }));
		assert_eq!(s, Some(Plan::Select(Sel { anchor: 4, head: 4 })));
		let s = run(t, 0, Some(sel(2, 5)), cmd(EditCommand::MoveDown { extend: true }));
		assert_eq!(s, Some(Plan::Select(Sel { anchor: 2, head: 13 })));
		let s = run(t, 0, Some(sel(2, 10)), cmd(EditCommand::MoveUp { extend: true }));
		assert_eq!(s, Some(Plan::Select(Sel { anchor: 2, head: 2 })));
		// With none, the program's caret anchors it.
		let s = run(t, 9, None, cmd(EditCommand::MoveDocStart { extend: true }));
		assert_eq!(s, Some(Plan::Select(Sel { anchor: 9, head: 0 })));
	}

	#[test]
	fn plain_moves_collapse_to_the_edge_they_head_for() {
		let t = "one two three";
		let backward = Some(sel(8, 4));
		assert_eq!(
			run(t, 0, backward, cmd(EditCommand::MoveLeft { extend: false })),
			Some(Plan::Caret(4))
		);
		assert_eq!(
			run(t, 0, backward, cmd(EditCommand::MoveRight { extend: false })),
			Some(Plan::Caret(8))
		);
		// Other motions move on from that edge.
		assert_eq!(
			run(t, 0, backward, cmd(EditCommand::MoveWordRight { extend: false })),
			Some(Plan::Caret(13))
		);
		assert_eq!(
			run(t, 0, backward, cmd(EditCommand::MoveLineStart { extend: false })),
			Some(Plan::Caret(0))
		);
	}

	#[test]
	fn edits_replace_the_selection() {
		let t = "say hello";
		assert_eq!(
			run(t, 0, Some(sel(9, 4)), cmd(EditCommand::Cut)),
			Some(Plan::Replace { from: 4, to: 9, text: String::new(), copy: Some("hello".into()) })
		);
		assert_eq!(
			run(t, 0, Some(sel(4, 9)), cmd(EditCommand::Copy)),
			Some(Plan::Copy("hello".into()))
		);
		assert_eq!(
			run(t, 0, Some(sel(4, 9)), cmd(EditCommand::DeleteWordBackward)),
			Some(Plan::Replace { from: 4, to: 9, text: String::new(), copy: None })
		);
		assert_eq!(
			run(t, 0, Some(sel(0, 3)), Op::Insert("shout")),
			Some(Plan::Replace { from: 0, to: 3, text: "shout".into(), copy: None })
		);
		// Enter, Tab, Escape stay the program's.
		assert_eq!(run(t, 0, Some(sel(0, 3)), cmd(EditCommand::InsertNewline)), None);
	}

	#[test]
	fn offsets_are_utf16_and_graphemes_move_whole() {
		// "a😀b": the emoji is two units; 👍🏽 (thumb + skin tone) is one grapheme
		// of four.
		let t = "a😀b👍🏽";
		assert_eq!(len16(t), 8);
		assert_eq!(step(t, 1, Motion::Right), 3);
		assert_eq!(step(t, 3, Motion::Left), 1);
		assert_eq!(step(t, 4, Motion::Right), 8);
		assert_eq!(run(t, 0, Some(sel(1, 3)), cmd(EditCommand::Copy)), Some(Plan::Copy("😀".into())));
		assert_eq!(byte_to_utf16(t, 3), 1);
	}

	fn echo(text: &str, cursor: usize) -> Echo {
		Echo { text: text.to_owned(), cursor }
	}

	/// Expectations `a`, `ab`, `abc` typed from an empty text.
	fn typed_abc() -> Predict {
		let mut p = Predict::default();
		let mut at = echo("", 0);
		for c in ["a", "b", "c"] {
			let next = at.typed(c);
			p.expect(
				|| echo("", 0),
				next.clone(),
				Some(Splice { from: at.cursor, to: at.cursor, inserted: 1 }),
			);
			at = next;
		}
		p
	}

	#[test]
	fn the_newest_expectation_clears_the_queue() {
		let mut p = typed_abc();
		assert_eq!(p.newest(), Some(&echo("abc", 3)));
		p.reconcile("abc", 3, 10.0);
		assert_eq!(p.newest(), None);
	}

	#[test]
	fn an_older_expectation_drops_those_through_it() {
		let mut p = typed_abc();
		p.heard(10.0, 1);
		p.reconcile("ab", 2, 10.0);
		assert_eq!(p.newest(), Some(&echo("abc", 3)));
		// The matched state is the new base: reporting it again waits on.
		p.reconcile("ab", 2, 20.0);
		assert_eq!(p.newest(), Some(&echo("abc", 3)));
		// Its match restarted the wait, from the program's next frame.
		assert!(!p.expired(20.0 + EXPECT_MS));
		p.heard(20.0, 6);
		assert!(p.expired(21.0 + EXPECT_MS));
	}

	#[test]
	fn the_base_keeps_waiting_and_anything_else_wins() {
		let mut p = typed_abc();
		p.reconcile("", 0, 10.0);
		assert_eq!(p.newest(), Some(&echo("abc", 3)), "the program has not read it yet");
		// Same text, another caret: not an expected state.
		p.reconcile("ab", 0, 20.0);
		assert_eq!(p.newest(), None);
	}

	#[test]
	fn expectations_wait_until_the_frames_prove_the_input_read() {
		let mut p = typed_abc();
		// Drawing nothing, the program has not read the input, however long.
		let at = 10.0 * EXPECT_MS;
		assert!(!p.expired(at));
		p.heard(at, 7);
		assert!(!p.expired(at + 10.0 * EXPECT_MS), "that frame may have left before");
		p.heard(at + 1.0, 7 + READ_FRAMES);
		assert!(!p.expired(at + EXPECT_MS));
		assert!(p.expired(at + EXPECT_MS + 1.0));
		// Typing on starts the wait over.
		p.expect(|| echo("", 0), echo("abcd", 4), None);
		assert!(!p.expired(at + 10.0 * EXPECT_MS));
		p.reconcile("", 0, at + 10.0 * EXPECT_MS);
		assert_eq!(p.newest(), Some(&echo("abcd", 4)), "the program has not read it yet");
		p.heard(at, 7 + 2 * READ_FRAMES);
		p.reconcile("", 0, at + EXPECT_MS + 1.0);
		assert_eq!(p.newest(), None);
		// A new queue takes its base and wait afresh.
		p.expect(|| echo("x", 1), echo("xy", 2), None);
		p.reconcile("x", 1, at + 60.0 * EXPECT_MS);
		assert_eq!(p.newest(), Some(&echo("xy", 2)));
	}

	#[test]
	fn doubt_ends_when_the_program_shows_or_its_frames_prove_the_key_read() {
		let doubted = || {
			let mut p = typed_abc();
			p.heard(0.0, 3);
			p.unknown(|| echo("", 0));
			assert!(p.doubtful() && p.newest().is_none());
			p
		};
		// The typing before the key, then what the key did.
		let mut p = doubted();
		p.reconcile("ab", 2, 1.0);
		assert!(p.doubtful());
		p.reconcile("abc", 3, 1.0);
		assert!(p.doubtful(), "it has yet to read the key");
		p.reconcile("abc", 0, 1.0);
		assert!(!p.doubtful());
		// Nothing shows: the frames tell.
		let mut p = doubted();
		p.heard(1.0, 2 + READ_FRAMES);
		assert!(p.doubtful());
		p.heard(1.0, 3 + READ_FRAMES);
		p.expire(TAKEN_MS);
		assert!(p.doubtful(), "another window's credits let frames run ahead of the key");
		assert_eq!(p.wait(TAKEN_MS), Some(1.0), "no frame may follow");
		p.expire(1.0 + TAKEN_MS);
		assert!(!p.doubtful());
		// Slow frames prove it only once the wait is over: the same grace.
		let mut p = doubted();
		p.heard(1.0, 4);
		let late = 1.0 + 2.0 * EXPECT_MS;
		p.heard(late, 3 + READ_FRAMES);
		p.expire(late);
		assert!(p.doubtful());
		assert_eq!(p.wait(late), Some(TAKEN_MS));
		p.expire(late + TAKEN_MS);
		assert!(!p.doubtful());
		// More input after the proof has yet to be read itself.
		let mut p = doubted();
		p.heard(1.0, 3 + READ_FRAMES);
		p.follow(false);
		p.expire(1.0 + TAKEN_MS);
		assert!(p.doubtful());
		// Held through a lost link, the key goes out once that is back: the
		// frames drawn meanwhile prove nothing.
		let mut p = doubted();
		p.reconnected();
		for (seq, read) in [(60, false), (59 + READ_FRAMES, false), (60 + READ_FRAMES, true)] {
			p.heard(1.0, seq);
			p.expire(1.0 + TAKEN_MS);
			assert_eq!(!p.doubtful(), read, "frame {seq}");
		}
		// An edit builds on the one before it. What is typed meanwhile draws,
		// but no edit builds on it.
		let mut p = doubted();
		p.expect(|| echo("ab", 2), echo("", 0), None);
		assert!(!p.open());
		p.follow(true);
		p.expect(|| echo("", 0), echo("x", 1), None);
		assert!(p.open());
		p.reconcile("x", 1, 1.0);
		assert!(p.doubtful() && !p.open(), "that may be typing before the key");
		let mut p = Predict::default();
		p.unknown(|| echo("", 0));
		p.follow(true);
		p.expect(|| echo("", 0), echo("x", 1), None);
		p.reconcile("x", 1, 1.0);
		assert!(!p.doubtful());
		// A program that draws no more: time tells.
		for (drew, wait) in [(true, SENT_MS), (false, SENT_CAP_MS)] {
			let mut p = doubted();
			if drew {
				p.heard(0.0, 4);
			}
			p.expire(0.0);
			p.expire(wait);
			assert!(p.doubtful());
			p.expire(wait + 1.0);
			assert!(!p.doubtful());
		}
	}

	#[test]
	fn sent_messages_go_one_by_one_as_the_program_shows_them_taken() {
		let mut p = typed_abc();
		let out = Outgoing::add(None, echo("abc", 3), &mut p, 0.0);
		assert_eq!(p.newest(), None);
		p.expect(Echo::default, echo("d", 1), None);
		let mut out = Outgoing::add(Some(out), echo("d", 1), &mut p, 0.0);
		for (shown, left) in [("", 2), ("ab", 2), ("abc", 2), ("", 1), ("d", 1)] {
			assert!(out.reconcile(shown), "{shown:?}");
			assert_eq!(out.texts().count(), left, "after {shown:?}");
		}
		assert!(!out.reconcile(""), "it took the last one");
	}

	#[test]
	fn a_sent_message_ends_by_time_whatever_the_program_does() {
		let message = |shows: &str| {
			let mut p = Predict::default();
			p.heard(0.0, 1);
			if shows != "abc" {
				p.expect(|| echo(shows, 0), echo("abc", 3), None);
			}
			Outgoing::add(None, echo("abc", 3), &mut p, 0.0)
		};
		assert_eq!(message("").ends(false), SENT_CAP_MS, "it drew nothing");
		let mut part = message("a");
		part.heard(10.0, 2);
		assert_eq!(part.ends(false), 10.0 + SENT_MS);
		let mut whole = message("abc");
		whole.heard(10.0, 2);
		assert_eq!(whole.ends(false), 10.0 + EXPECT_MS);
		assert_eq!(whole.ends(true), 10.0 + SENT_MS, "typing since keeps it");
		let mut read = message("");
		read.heard(10.0, 1 + READ_FRAMES);
		assert_eq!(read.ends(false), 10.0 + TAKEN_MS);
		assert!(!read.taken(TAKEN_MS) && read.taken(10.0 + TAKEN_MS));
	}

	#[test]
	fn echoes_follow_typing_deleting_and_edits_in_utf16() {
		let e = echo("héllo 👋", 8);
		assert_eq!(e.typed("!"), echo("héllo 👋!", 9));
		assert_eq!(e.backspace(), echo("héllo ", 6), "the emoji goes whole");
		assert_eq!(echo("", 0).backspace(), echo("", 0));
		assert_eq!(e.replaced(1, 5, "ola"), echo("hola 👋", 4));
	}

	#[test]
	fn edits_planned_on_a_prediction_fit_the_text_it_will_have() {
		// "ab" went out typed after "x": the program will hold "xab".
		let next = echo("x", 1).typed("ab");
		assert_eq!(
			run(&next.text, next.cursor, Some(sel(1, 3)), Op::Insert("cd")),
			Some(Plan::Replace { from: 1, to: 3, text: "cd".into(), copy: None })
		);
		let start = cmd(EditCommand::MoveDocStart { extend: false });
		assert_eq!(run(&next.text, next.cursor, None, start), Some(Plan::Caret(0)));
	}
	#[test]
	fn logical_lines_keep_the_column_and_stop_at_the_ends() {
		let t = "abcdef\nxy\nlonger";
		assert_eq!(step(t, 5, Motion::Down), 9);
		assert_eq!(step(t, 9, Motion::Down), 12);
		assert_eq!(step(t, 12, Motion::Up), 9);
		assert_eq!(step(t, 3, Motion::Up), 0);
		assert_eq!(step(t, 12, Motion::Down), len16(t));
	}
}
