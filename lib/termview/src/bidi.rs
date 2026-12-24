//! Bidirectional rows: a row's runs, read in logical order, moved to the
//! columns they show at (UAX #9). Only what is drawn moves: the screen, its
//! selection and what programs are sent keep logical columns, which
//! [`Bidi::shown`] and [`Bidi::logical`] map to and from drawn ones.
//!
//! Box-drawing and block characters stay in their columns and split the row
//! into pieces ordered on their own, so tables and split panes keep their
//! grid. A piece keeps its place: its text is reordered within the columns it
//! covers, never moved to the row's right edge.

use std::ops::Range;

use icu_properties::{CodePointMapData, props::JoiningType};
use stencil_term::Run;
use stencil_ui::text::{Direction, order_cells, strong};

use crate::{
	look::{cell_starts, char_cols},
	paint::Sprite,
};

/// Joins the letter beside it as a neighbor would (ZERO WIDTH JOINER).
const ZWJ: char = '\u{200d}';

/// Characters that end a prompt or quote an argument: left-to-right text
/// holding one before the first right-to-left letter is a command line, not
/// prose that starts with a foreign word.
const COMMAND: [char; 11] = ['$', '%', '#', '>', '❯', '➜', '›', 'λ', '"', '\'', '='];

/// How a reordered row maps to the one read from the screen.
pub struct Bidi {
	/// The runs in logical order, as read.
	pub runs: Vec<Run>,
	/// Whether each drawn run reads right to left.
	pub rtl:  Vec<bool>,
	/// The drawn column of each logical one; those past the end stay.
	columns:  Vec<u16>,
}

impl Bidi {
	/// The column logical column `col` is drawn at.
	pub fn shown(&self, col: u16) -> u16 {
		// Columns past the last cell stay.
		self.columns.get(usize::from(col)).copied().unwrap_or(col)
	}

	/// The stretches of columns (first, count) the `cols` from logical column
	/// `col` on are drawn at, left to right.
	pub fn spans(&self, col: u16, cols: u16) -> Vec<(u16, u16)> {
		let mut shown: Vec<u16> = (col..col.saturating_add(cols))
			.map(|c| self.shown(c))
			.collect();
		shown.sort_unstable();
		shown
			.chunk_by(|a, b| a + 1 == *b)
			.map(|span| (span[0], span.len() as u16))
			.collect()
	}

	/// Whether column `col` of the `drawn` runs reads right to left.
	pub fn reads_rtl(&self, drawn: &[Run], col: u16) -> bool {
		let at = drawn.partition_point(|run| run.col + run.cols <= col);
		drawn.get(at).is_some_and(|run| run.col <= col) && self.rtl[at]
	}

	/// The logical column drawn at column `col`.
	pub fn logical(&self, col: u16) -> u16 {
		self
			.columns
			.iter()
			.position(|&shown| shown == col)
			.and_then(|at| u16::try_from(at).ok())
			.unwrap_or(col)
	}
}

/// One character cell of a row.
struct Cell<'a> {
	/// The run it belongs to (`None`: a blank between runs).
	run:   Option<usize>,
	text:  &'a str,
	/// Its first logical column, and the one it is drawn at.
	col:   u16,
	shown: u16,
	cols:  u16,
	/// Its embedding level: right to left when odd.
	level: u8,
	/// Stays in its columns and parts the row there.
	fixed: bool,
}

impl Cell<'_> {
	const fn is_rtl(&self) -> bool {
		self.level % 2 == 1
	}
}

/// `runs` moved to the columns they show at, left to right, and how they map
/// to the ones read; a row without a right-to-left letter draws as it is.
pub fn reorder(runs: Vec<Run>) -> (Vec<Run>, Option<Bidi>) {
	if !runs.iter().any(|run| has_rtl(&run.text)) {
		return (runs, None);
	}
	let (drawn, rtl, columns) = place(&runs);
	(drawn, Some(Bidi { runs, rtl, columns }))
}

/// `runs` at the columns they show at, whether each reads right to left, and
/// the drawn column of each logical one.
fn place(runs: &[Run]) -> (Vec<Run>, Vec<bool>, Vec<u16>) {
	let mut cells = cells(runs);
	for piece in cells.chunk_by_mut(|a, b| !a.fixed && !b.fixed) {
		let blank = |cell: &Cell<'_>| cell.text.trim().is_empty();
		let from = piece.iter().position(|cell| !blank(cell)).unwrap_or(0);
		let to = piece
			.iter()
			.rposition(|cell| !blank(cell))
			.map_or(from, |at| at + 1);
		order(&mut piece[from..to]);
	}
	let end = cells.last().map_or(0, |cell| cell.col + cell.cols);
	let mut columns: Vec<u16> = (0..end).collect();
	for cell in &cells {
		for i in 0..cell.cols {
			columns[usize::from(cell.col + i)] = cell.shown + i;
		}
	}
	let mut drawn = Vec::with_capacity(runs.len());
	let mut from = 0;
	for group in cells.chunk_by(|a, b| {
		a.run == b.run
			&& a.level == b.level
			&& if a.is_rtl() {
				b.shown + b.cols == a.shown
			} else {
				a.shown + a.cols == b.shown
			}
	}) {
		let range = from..from + group.len();
		from = range.end;
		if let Some(at) = group[0].run {
			let run = &runs[at];
			// A sized block goes as it is, whatever cells its text has.
			let run = if block(run) {
				run.clone()
			} else {
				piece(run, &cells, range)
			};
			drawn.push((run, group[0].is_rtl()));
		}
	}
	drawn.sort_by_key(|(run, _)| run.col);
	let (drawn, rtl) = drawn.into_iter().unzip();
	(drawn, rtl, columns)
}

/// Whether `text` holds a right-to-left letter.
fn has_rtl(text: &str) -> bool {
	// All are U+0590 or above: UTF-8 lead byte 0xD6 or more.
	text.bytes().any(|b| b >= 0xd6) && text.chars().any(is_rtl)
}

fn is_rtl(c: char) -> bool {
	strong(c) == Some(Direction::Rtl)
}

/// Whether `run` is a block of its own size (OSC 66), whose text has no cells
/// to move.
fn block(run: &Run) -> bool {
	run.multicell.is_some() || char_cols(run).is_none()
}

/// The cells of `runs`, blanks between them included.
fn cells(runs: &[Run]) -> Vec<Cell<'_>> {
	let mut cells = Vec::new();
	let mut starts = Vec::new();
	let mut end = 0;
	for (at, run) in runs.iter().enumerate() {
		cells.extend((end..run.col).map(|col| Cell {
			run: None,
			text: " ",
			col,
			shown: col,
			cols: 1,
			level: 0,
			fixed: false,
		}));
		end = run.col + run.cols;
		let Some(cols) = char_cols(run).filter(|_| !block(run)) else {
			cells.push(Cell {
				run:   Some(at),
				text:  &run.text,
				col:   run.col,
				shown: run.col,
				cols:  run.cols,
				level: 0,
				fixed: true,
			});
			continue;
		};
		cell_starts(run, &mut starts);
		starts.push(run.text.len());
		let mut col = run.col;
		for span in starts.windows(2) {
			let text = &run.text[span[0]..span[1]];
			let fixed = text.chars().next().and_then(Sprite::of).is_some();
			cells.push(Cell { run: Some(at), text, col, shown: col, cols, level: 0, fixed });
			col += cols;
		}
	}
	cells
}

/// Orders `cells`, one paragraph, within the columns they cover.
fn order(cells: &mut [Cell<'_>]) {
	let mut text = String::new();
	let mut starts = vec![0];
	for cell in &*cells {
		text.push_str(cell.text);
		starts.push(u32::try_from(text.len()).unwrap_or(u32::MAX));
	}
	let Some(first) = text.find(is_rtl) else {
		return;
	};
	let order = order_cells(&text, &starts, reads_rtl(&text, first));
	for (cell, level) in cells.iter_mut().zip(order.levels) {
		cell.level = level;
	}
	let mut col = cells[0].col;
	for at in order.visual {
		let cell = &mut cells[at as usize];
		cell.shown = col;
		col += cell.cols;
	}
}

/// Whether `text`, whose first right-to-left letter is at byte `first`, reads
/// right to left as a whole: when no other letter comes before that one, or
/// when prose that only starts with foreign words is mostly right to left (a
/// wrapped line starts with any word of its paragraph).
fn reads_rtl(text: &str, first: usize) -> bool {
	let ltr = |c: char| strong(c) == Some(Direction::Ltr);
	let lead = &text[..first];
	!lead.contains(ltr)
		|| !lead.contains(COMMAND)
			&& text.chars().filter(|&c| is_rtl(c)).count() > text.chars().filter(|&c| ltr(c)).count()
}

/// The part of `run` that `cells[range]` hold, at the columns they show at.
/// Right-to-left text cut from the letters it joins (at a change of color, a
/// selection's edge) keeps its joined forms.
fn piece(run: &Run, cells: &[Cell<'_>], range: Range<usize>) -> Run {
	let part = &cells[range.clone()];
	let mut text = String::new();
	let mut clusters = Vec::with_capacity(part.len());
	let joined = |a: usize| {
		let (Some(a), Some(b)) = (cells.get(a), cells.get(a + 1)) else {
			return false;
		};
		a.is_rtl() && a.level == b.level && joins(a.text, b.text)
	};
	for (i, cell) in part.iter().enumerate() {
		clusters.push(u32::try_from(text.len()).unwrap_or(u32::MAX));
		if i == 0 && range.start > 0 && joined(range.start - 1) {
			text.push(ZWJ);
		}
		text.push_str(cell.text);
		// Lam and alef keep a cell each: a joiner between them stops the
		// ligature that would leave one of the two blank.
		let alef = |cell: &Cell<'_>| cell.text.starts_with(['ا', 'آ', 'أ', 'إ']);
		if cell.text.starts_with('ل') && part.get(i + 1).is_some_and(alef) {
			text.push(ZWJ);
		}
	}
	if joined(range.end - 1) {
		text.push(ZWJ);
	}
	Run {
		text,
		clusters,
		col: part.iter().map(|cell| cell.shown).min().unwrap_or(run.col),
		cols: part.iter().map(|cell| cell.cols).sum(),
		..run.clone()
	}
}

/// Whether cell `a` joins cell `b` after it in a cursive script (Unicode's
/// `Joining_Type`): `a`'s last letter forward and `b`'s first one back.
fn joins(a: &str, b: &str) -> bool {
	use JoiningType as J;
	let types = CodePointMapData::<J>::new();
	// Marks lie on their letter; ZWNJ is no mark and parts the two.
	let letter = |c: &J| *c != J::Transparent;
	let before = a.chars().rev().map(|c| types.get(c)).find(letter);
	let after = b.chars().map(|c| types.get(c)).find(letter);
	matches!(before, Some(J::DualJoining | J::LeftJoining | J::JoinCausing))
		&& matches!(after, Some(J::DualJoining | J::RightJoining | J::JoinCausing))
}

#[cfg(test)]
mod tests {
	use stencil_term::Screen;

	use super::*;

	/// What a row printed as `input` shows, column by column.
	fn drawn(input: &str) -> String {
		let mut screen = Screen::new(40, 1);
		screen.feed(input.as_bytes());
		let (runs, Some(bidi)) = reorder(screen.runs(0)) else {
			return screen.runs(0).iter().map(|run| run.text.as_str()).collect();
		};
		let mut row = vec![String::from(" "); 40];
		for (run, rtl) in runs.iter().zip(&bidi.rtl) {
			let mut starts = Vec::new();
			cell_starts(run, &mut starts);
			starts.push(run.text.len());
			for (i, span) in starts.windows(2).enumerate() {
				let at = if *rtl {
					usize::from(run.cols) - 1 - i
				} else {
					i
				};
				row[usize::from(run.col) + at] = run.text[span[0]..span[1]].to_owned();
			}
		}
		row.concat().trim_end().to_owned()
	}

	#[test]
	fn rows_read_by_their_own_direction() {
		for (input, shown) in [
			("plain text", "plain text"),
			// First strong letter right to left: the row runs from its right end.
			("אב x (1.2).", ".x (1.2) בא"),
			// Mostly right-to-left prose starting with a Latin word.
			("API אבגדה", "הדגבא API"),
			// A command line keeps its place; only the argument reorders.
			("~ % ls אבגדה", "~ % ls הדגבא"),
			("git -m \"אבגדהוזחט\"", "git -m \"טחזוהדגבא\""),
			// Borders stay, each cell of a table ordered alone.
			("│ אב │ x │ גד. │", "│ בא │ x │ .דג │"),
			("  אב x", "  x בא"),
			// A block of its own size (three columns) stays; the rest reorders.
			("אב\x1b]66;w=3;ab\x07גד", "באab  דג"),
		] {
			assert_eq!(drawn(input), shown, "{input}");
		}
	}

	#[test]
	fn letters_stay_joined_across_colors() {
		// Meem after lam-alef's alef does not join it; seen and lam do join.
		assert_eq!(drawn("س\x1b[31mل"), "\u{200d}لس\u{200d}");
		assert_eq!(drawn("ا\x1b[31mم"), "ما");
		assert_eq!(drawn("ی\u{200c}\x1b[31mم"), "می\u{200c}");
		// Punctuation of the script joins nothing.
		assert_eq!(drawn("ب\x1b[31m؟"), "؟ب");
		assert_eq!(drawn("ب\x1b[31m،"), "،ب");
	}

	#[test]
	fn columns_map_both_ways() {
		let mut screen = Screen::new(20, 1);
		screen.feed("  אב xy".as_bytes());
		let bidi = reorder(screen.runs(0)).1.expect("right to left");
		assert_eq!([2, 3, 4, 5, 6].map(|c| bidi.shown(c)), [6, 5, 4, 2, 3]);
		for col in 0..12 {
			assert_eq!(bidi.logical(bidi.shown(col)), col);
		}
	}

	#[test]
	fn a_match_across_directions_shows_in_pieces() {
		let mut screen = Screen::new(20, 1);
		screen.feed("אבגד xy".as_bytes());
		let bidi = reorder(screen.runs(0)).1.expect("right to left");
		// Drawn `xy דגבא`: `גד x` leaves out the `y` between its parts.
		assert_eq!(bidi.spans(2, 4), [(0, 1), (2, 3)]);
		assert_eq!(bidi.spans(0, 7), [(0, 7)]);
	}
}
