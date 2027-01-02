//! Command lenses: the host-provided readers of a shell command's output.
//!
//! At `OSC 133;C` the screen asks [`Lenses::open`] for a [`Lens`] for the
//! reported command line; with one, the command's output is diverted into a
//! terminal-originated block surface (`SurfaceMode::Block`) that keeps the
//! raw bytes and shows the lens's native view. The screen machinery lives
//! in `screen/lens.rs`.

use std::{ops::Range, path::Path, time::Duration};

/// Wire JSON value returned by [`Lens::view`].
pub use serde_json::Value as LensValue;

use crate::{Screen, cell::Pen, surface::SurfaceId};

/// The grid a command wrote to, including size changes between writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockLayout {
	/// Columns and rows at command start.
	pub(crate) initial: (u16, u16),
	/// Byte offset in `raw`, new columns and rows.
	pub(crate) resizes: Vec<(usize, u16, u16)>,
}

impl Default for BlockLayout {
	fn default() -> Self {
		Self { initial: (80, 24), resizes: Vec::new() }
	}
}

impl BlockLayout {
	/// A line-only reader has no replaceable tail. Preserve its short
	/// commit window both live and when a plugin reopens a finished block.
	#[must_use]
	pub fn for_lines(mut self) -> Self {
		self.initial.1 = self.initial.1.min(LINE_ROWS);
		for (_, _, rows) in &mut self.resizes {
			*rows = (*rows).min(LINE_ROWS);
		}
		self
	}

	/// An empty replay grid at this block's initial PTY geometry.
	#[must_use]
	pub fn screen(&self, history: usize) -> Screen {
		Screen::scratch(self.initial, history)
	}

	/// Continue a block after `from` bytes and `applied` resizes, tracking
	/// selected `cells` through each geometry change. Return the new resize
	/// count: several resizes can share one byte offset.
	pub fn feed_more(
		&self,
		screen: &mut Screen,
		raw: &str,
		mut from: usize,
		applied: usize,
		cells: &mut [(usize, usize)],
	) -> usize {
		for drag in self.resizes[applied..].chunk_by(|a, b| a.0 == b.0) {
			let at = drag[0].0;
			screen.feed_tracking(&raw.as_bytes()[from..at], cells);
			// A split drag can cross many widths without new PTY output.
			// Every intermediate grid matters, but like the live pane, only
			// reflow cold history once. Explicit selection points can lie in
			// that history and require the tracking path instead.
			if drag.len() > 1 && cells.is_empty() {
				for &(_, cols, rows) in drag {
					screen.resize_interactive(cols, rows);
				}
				screen.settle_reflow();
			} else {
				for &(_, cols, rows) in drag {
					screen.resize_tracking(cols, rows, cells);
				}
			}
			from = at;
		}
		screen.feed_tracking(&raw.as_bytes()[from..], cells);
		self.resizes.len()
	}
}

/// Line-only lenses commit after this many rows rather than a pane of output.
pub(crate) const LINE_ROWS: u16 = 8;

/// A block's `raw` output replayed as the lines a capture hands [`Lens::line`].
pub fn output_lines(raw: &str, layout: &BlockLayout) -> Vec<OutputLine> {
	Screen::output_lines(raw, layout)
}

/// Least time between two [`Lens::view`] calls while the command runs; output
/// arriving within it shows at the next tick
/// ([`crate::Terminal::sync_deadline`]).
pub const LENS_TICK: Duration = Duration::from_millis(250);

/// Most bytes one block captures; beyond it the capture aborts into the grid.
pub const LENS_CAP: usize = 16 << 20;

/// Recognizes command lines; hosts install one in `Config::lenses`.
pub trait Lenses: Send + Sync {
	/// A lens for the command about to run, or `None` to leave its output in the
	/// grid.
	fn open(&self, run: &Invocation<'_>) -> Option<Box<dyn Lens>>;
}

/// The command a shell reported at OSC 133;C.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invocation<'a> {
	/// The line to recognize: alias-expanded when the shell sent
	/// `cmdline_expanded`, else as typed.
	pub line:  &'a str,
	/// The line as typed.
	pub typed: &'a str,
	/// The shell's working directory (OSC 7), when known.
	pub cwd:   Option<&'a Path>,
}

/// One command's reading of its output.
pub trait Lens: Send {
	/// Stable id, `family.name` (`git.log`); the block's role is `lens.<id>`.
	fn id(&self) -> &str;
	/// Whether the block stays (done, raw kept) when `view` is `None` at
	/// finish, instead of unwinding into the grid.
	fn keeps(&self) -> bool {
		false
	}
	/// Whether this lens produces views while the command is still running;
	/// non-live lenses return `false` so the screen skips extracting the scratch
	/// tail, invoking [`Lens::view`], and scheduling [`LENS_TICK`] wakeups until
	/// [`Lens::finish`].
	fn live(&self) -> bool {
		true
	}
	/// Live readers without a replaceable [`Lens::tail`] need a short
	/// commit window so they can show results before the whole pane fills.
	fn line_only(&self) -> bool {
		false
	}
	/// Whether the lens's output may have changed since the last [`Lens::view`]
	/// call; returning `false` lets the screen skip rebuilding and patching the
	/// native view when nothing changed.
	fn dirty(&self) -> bool {
		true
	}
	/// The block surface was allocated (or resumed after a snapshot restore).
	fn opened(&mut self, block: SurfaceId) {
		let _ = block;
	}
	/// A finished logical output line: wrapped rows joined, `\r` overwrites and
	/// cursor moves resolved.
	fn line(&mut self, line: &OutputLine);
	/// While the command runs, before each `view`: the output after the
	/// delivered lines, as lines (the last one may be unterminated, a prompt
	/// waiting for input), replacing the previous tail. Not yet delivered:
	/// `line` may bring the same text later, and `finish` drops it.
	fn tail(&mut self, lines: Vec<OutputLine>) {
		let _ = lines;
	}
	/// The command exited with `status`; every line has been delivered.
	fn finish(&mut self, status: i32);
	/// The native view as a TSP wire node (`{"k", "p", "c"}`; ids optional, the
	/// screen assigns missing ones), or `None` while there is nothing to show /
	/// when the output isn't recognized. Called only after output or `finish`
	/// since the last call, at most every `LENS_TICK` while running (and once
	/// output pauses, at the next tick).
	fn view(&mut self) -> Option<serde_json::Value>;
}

/// A finished output line with its styling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputLine {
	/// Plain text (no escapes, trailing blanks trimmed).
	pub text:   String,
	/// Styled byte ranges of `text` whose pen isn't the default.
	pub styles: Vec<(Range<usize>, Pen)>,
	/// OSC 8 hyperlinks by byte range.
	pub links:  Vec<(Range<usize>, String)>,
}
