//! Code folding: which lines fold, the fold commands, and the gutter's
//! chevrons and placeholder chips. Block views at the full tier only.
//!
//! **Ranges.** A line ending with an opening bracket whose match (the
//! bracket matcher: strings and comments skipped, at most [`BRACKET_SCAN`]
//! bytes) is at least two lines down folds the lines after it through the
//! closer's line: the header shows `fn x() {⋯}`, its chip followed by the
//! closer line's text. Any other line folds by indentation when the next
//! line that decides is more indented: the lines up to the last one
//! indented deeper. Blank lines decide nothing, and neither does a line
//! that starts inside a string or comment (a multi-line string's or block
//! comment's line, a comment line) unless it is deeper: such a line never
//! ends an indent fold nor heads one. More than [`LOOK`] such lines in a
//! row end a fold at the deeper line before them (trailing ones stay
//! shown).
//!
//! **Cost.** Ranges are found on demand — the chevrons of the rows shown
//! (only while the pointer is over the gutter), the lines a command or a
//! press names — never per keystroke. Bracket folds come from one forward
//! pass matching every kind of bracket with its own stack, reading only
//! while a header still waits for its match (each waits at most
//! [`BRACKET_SCAN`] bytes) and seeking past the rest, so the chevrons of
//! all rows shown cost one pass and an unmatched opener costs no more than
//! its wait. Fold all streams the lines once (indentation through a stack
//! of open indent folds, the line-ending openers) and then matches every
//! opener in one such pass. Strings and comments come from the highlight
//! spans, asked with the line in hand ([`Quoted`]), so no pass looks a line
//! up; without spans nothing is quoted.
//!
//! **Folds** live in the display map ([`super::display::DisplayMap`]):
//! rows, the scrollbar and line numbers skip the hidden lines, edits carry
//! the folds along, and the accessibility text keeps hidden lines as
//! zero-height lines under their header.
//!
//! **Commands**: fold (every range starting on a multi-line selection's
//! lines, else the innermost range around each caret: a closer's line
//! belongs to its opener's fold), unfold (the folds on the selections'
//! lines), toggle (unfold when a fold is on the primary selection's lines,
//! else fold), fold all (every range, nested ones too, so unfolding one
//! keeps the ones inside it folded) and unfold all. A caret a fold hides
//! moves to its header's end; ←/→ step over a fold and ↑/↓ skip it, ↓
//! from a header landing on the line after the closer
//! ([`super::display::DisplayMap::skip_folds`]); selections still take
//! the hidden text along; a caret revealed inside a fold (find, go to
//! line, git changes) unfolds it.
//!
//! **Gutter.** The fold lane (the cell right of the git lane) shows ▸ on
//! folded lines and, while the pointer is over the gutter, ▾ on foldable
//! ones; a press on either toggles it. A folded line ends in a `⋯` chip,
//! a bracket fold's followed by the closer line's text in its token colors
//! (at most [`CLOSER_BYTES`] bytes); a press on either unfolds.

use std::ops::Range;

use stencil_textbuf::{Rope, Selection};

use super::{
	A11Y_MS, Anchor, BRACKET_SCAN, CodeView, Layout,
	cells::{Clusters, advance},
	display::Slot,
	paint, select,
};
use crate::{CodeAction, Document, keys::Chord};

/// Lines an indent fold reads past its last deeper line before it ends
/// (blank lines, and lines in strings or comments no deeper than its
/// header).
const LOOK: usize = 1_000;
/// Characters from a line's end [`opener_in`] looks back over (trailing
/// blanks and a comment).
const TAIL: usize = 512;
/// Indentation (cells) past which [`indent_in`] stops reading a line.
const DEEPEST: u32 = 4096;
/// Bytes to the next header past which the bracket pass seeks instead of
/// reading on, when no header waits for its match.
const SEEK: usize = 4096;
/// Bytes of a closer line a folded header shows after its chip.
const CLOSER_BYTES: usize = 120;

/// Whether a byte sits in a string or comment, asked as `(line, its first
/// byte, byte)`: scans know the line, so the answer needs no line lookup.
pub type Quoted<'a> = &'a dyn Fn(usize, usize, usize) -> bool;

/// What indentation folding reads of a line: its indentation (cells) and
/// whether its first non-blank byte sits in a string or comment; `None`
/// for a blank line.
type Level = Option<(u32, bool)>;

/// A bracket fold's possible header: (line, its first byte, the byte of
/// the opener ending it).
type Head = (usize, usize, usize);

/// The indentation in cells of a line whose chars `chars` yields (`len`
/// bytes, terminator excluded) and the offset of its first non-blank byte
/// (tab stops every `tab`, at most [`DEEPEST`] cells read); `None` for a
/// blank line.
fn indent_in(chars: impl Iterator<Item = char>, len: usize, tab: u32) -> Option<(u32, usize)> {
	let mut col = 0u32;
	// Every char before the first non-blank one is a byte long.
	for (at, c) in chars.enumerate() {
		if at >= len {
			return None;
		}
		if col >= DEEPEST {
			return Some((col, at));
		}
		match c {
			' ' => col += 1,
			'\t' => col += tab - col % tab,
			'\r' | '\n' => return None,
			_ => return Some((col, at)),
		}
	}
	None
}

/// The [`Level`] of line `line` (bytes `range`), whose chars `chars` yields.
fn level_in(
	chars: impl Iterator<Item = char>,
	line: usize,
	range: Range<usize>,
	tab: u32,
	quoted: Quoted<'_>,
) -> Level {
	let (col, at) = indent_in(chars, range.len(), tab)?;
	Some((col, quoted(line, range.start, range.start + at)))
}

/// The [`Level`] of line `line`.
fn level(text: &Rope, line: usize, tab: u32, quoted: Quoted<'_>) -> Level {
	let range = text.line_range(line);
	level_in(text.chars_at(range.start), line, range, tab, quoted)
}

/// The byte of the opening bracket ending line `line` (bytes `range`, its
/// chars yielded backward from the end by `chars`), trailing blanks and
/// quoted text (a comment) after it skipped.
fn opener_in(
	chars: impl Iterator<Item = char>,
	line: usize,
	range: Range<usize>,
	quoted: Quoted<'_>,
) -> Option<usize> {
	let mut at = range.end;
	for c in chars.take(TAIL) {
		if at <= range.start {
			break;
		}
		at -= c.len_utf8();
		if matches!(c, ' ' | '\t' | '\r') || quoted(line, range.start, at) {
			continue;
		}
		return matches!(c, '(' | '[' | '{').then_some(at);
	}
	None
}

/// Line `line` as a bracket fold's [`Head`], when it ends with an opener.
fn head(text: &Rope, line: usize, quoted: Quoted<'_>) -> Option<Head> {
	let range = text.line_range(line);
	let open = opener_in(text.chars_before(range.end), line, range.clone(), quoted)?;
	Some((line, range.start, open))
}

/// The closer line of the bracket fold each of `heads` (by line) opens:
/// the line of its opener's match (strings and comments skipped, at most
/// [`BRACKET_SCAN`] bytes after it) when that is at least two lines down.
///
/// One forward pass, each kind of bracket on its own stack (as the bracket
/// matcher counts them), reading only while a head waits for its match and
/// seeking to the next head past [`SEEK`] bytes of nothing to wait for;
/// lines are counted along the way.
fn closers(text: &Rope, heads: &[Head], quoted: Quoted<'_>) -> Vec<Option<usize>> {
	let mut out = vec![None; heads.len()];
	let Some(&(mut line, mut start, mut pos)) = heads.first() else {
		return out;
	};
	// Open brackets by kind: (byte, index in `heads`; `usize::MAX` for
	// one that is no head).
	let mut stacks: [Vec<(usize, usize)>; 3] = Default::default();
	// The next head, the heads waiting for their match, and the last byte
	// a waiting head's match may be at.
	let (mut next, mut waiting, mut until) = (0, 0usize, 0);
	// The byte after the last `\r` (a `\n` there ends no other line).
	let mut cr = usize::MAX;
	'seek: loop {
		for chunk in text.chunks_in(pos..text.len()) {
			for &b in chunk.as_bytes() {
				let at = pos;
				pos += 1;
				if waiting > 0 && at > until {
					waiting = 0;
					stacks.iter_mut().for_each(Vec::clear);
				}
				if waiting == 0 {
					let Some(&(l, s, open)) = heads.get(next) else {
						return out;
					};
					if open > at + SEEK {
						(line, start, pos) = (l, s, open);
						continue 'seek;
					}
				}
				let (kind, opens) = match b {
					b'\n' => {
						if cr != at {
							line += 1;
						}
						start = at + 1;
						continue;
					},
					b'\r' => {
						line += 1;
						start = at + 1;
						cr = at + 1;
						continue;
					},
					b'(' => (0, true),
					b'[' => (1, true),
					b'{' => (2, true),
					b')' => (0, false),
					b']' => (1, false),
					b'}' => (2, false),
					_ => continue,
				};
				if heads.get(next).is_some_and(|h| h.2 == at) {
					stacks[kind].push((at, next));
					next += 1;
					waiting += 1;
					until = until.max(at + 1 + BRACKET_SCAN);
				} else if !quoted(line, start, at) {
					if opens {
						stacks[kind].push((at, usize::MAX));
					} else if let Some((open, k)) = stacks[kind].pop()
						&& k != usize::MAX
					{
						waiting -= 1;
						if at - (open + 1) <= BRACKET_SCAN && line > heads[k].0 + 1 {
							out[k] = Some(line);
						}
						if waiting == 0 {
							stacks.iter_mut().for_each(Vec::clear);
						}
					}
				}
			}
		}
		return out;
	}
}

/// The closer line of line `line`'s bracket fold (see [`closers`]).
fn bracketed(text: &Rope, line: usize, quoted: Quoted<'_>) -> Option<usize> {
	let head = head(text, line, quoted)?;
	closers(text, &[head], quoted)[0]
}

/// The last line the indent fold of line `line` hides; or, stopping
/// early, the first line from line `enough` on that it hides.
fn indented(
	text: &Rope,
	line: usize,
	tab: u32,
	quoted: Quoted<'_>,
	enough: usize,
) -> Option<usize> {
	let Some((base, false)) = level(text, line, tab, quoted) else {
		return None;
	};
	let (mut last, mut idle) = (None, 0);
	for (l, (start, s)) in (line + 1..).zip(text.lines_at(line + 1)) {
		match level_in(s.chars(), l, start..start + s.len(), tab, quoted) {
			Some((i, _)) if i > base => {
				last = Some(l);
				if l >= enough {
					break;
				}
				idle = 0;
			},
			Some((_, false)) => break,
			_ => {
				idle += 1;
				if idle > LOOK {
					break;
				}
			},
		}
	}
	last
}

/// The last line folding line `line` hides (see the module docs); `None`
/// when it folds nothing.
pub fn range(text: &Rope, line: usize, tab: u32, quoted: Quoted<'_>) -> Option<usize> {
	bracketed(text, line, quoted).or_else(|| indented(text, line, tab, quoted, usize::MAX))
}

/// Which of `lines` (ascending) fold ([`range`] finds a fold), without
/// walking indent folds to their end: one bracket pass for all of them.
pub fn foldable(text: &Rope, lines: &[usize], tab: u32, quoted: Quoted<'_>) -> Vec<bool> {
	let heads: Vec<Head> = lines
		.iter()
		.filter_map(|&l| head(text, l, quoted))
		.collect();
	let closed = closers(text, &heads, quoted);
	let mut bracket = heads.iter().zip(closed).peekable();
	lines
		.iter()
		.map(|&l| {
			bracket
				.next_if(|(h, _)| h.0 == l)
				.is_some_and(|(_, c)| c.is_some())
				|| indented(text, l, tab, quoted, 0).is_some()
		})
		.collect()
}

/// The fold line `line` closes: when it starts with a closing bracket,
/// the fold of the line holding its opener, if that hides it.
fn closing(text: &Rope, line: usize, tab: u32, quoted: Quoted<'_>) -> Option<(usize, usize)> {
	let bytes = text.line_range(line);
	let (_, at) = indent_in(text.chars_at(bytes.start), bytes.len(), tab)?;
	let first = bytes.start + at;
	let close = text.chars_at(first).next()?;
	let open = select::partner(close)
		.filter(|_| matches!(close, ')' | ']' | '}') && !quoted(line, bytes.start, first))?;
	let by_byte = |p: usize| {
		let l = text.byte_to_line(p);
		quoted(l, text.line_to_byte(l), p)
	};
	let o = select::open_before(text, first, open, close, &by_byte, BRACKET_SCAN)?;
	let header = text.byte_to_line(o);
	let last = range(text, header, tab, quoted).filter(|&last| header < line && line <= last)?;
	Some((header, last))
}

/// The innermost fold around line `line`: its own; the one it closes; else
/// that of the nearest line above whose fold reaches it. Only lines less
/// indented than every line of code between are candidates, so the walk
/// ends at the first unindented one, and an indent fold reaches `line`
/// without a walk down unless blank lines or lines in strings or comments
/// could have ended it.
pub fn around(text: &Rope, line: usize, tab: u32, quoted: Quoted<'_>) -> Option<(usize, usize)> {
	if let Some(last) = range(text, line, tab, quoted) {
		return Some((line, last));
	}
	if let Some(fold) = closing(text, line, tab, quoted) {
		return Some(fold);
	}
	let own = level(text, line, tab, quoted).filter(|&(_, q)| !q);
	let mut below = own.map_or(u32::MAX, |(i, _)| i);
	// The longest run of lines between that may not count as deeper.
	let (mut run, mut gap) = (0, 0);
	for header in (0..line).rev() {
		if below == 0 {
			break;
		}
		let Some((i, false)) = level(text, header, tab, quoted) else {
			run += 1;
			gap = usize::max(gap, run);
			continue;
		};
		run = 0;
		if i >= below {
			continue;
		}
		below = i;
		if let Some(last) = bracketed(text, header, quoted) {
			if last >= line {
				return Some((header, last));
			}
			continue;
		}
		if (own.is_some() && gap <= LOOK)
			|| indented(text, header, tab, quoted, line).is_some_and(|l| l >= line)
		{
			return indented(text, header, tab, quoted, usize::MAX).map(|last| (header, last));
		}
	}
	None
}

/// An indent fold [`all`] has open.
struct Open {
	/// Its header.
	header: usize,
	/// The header's indentation.
	base:   u32,
	/// The last deeper line so far.
	last:   Option<usize>,
}

impl Open {
	/// The last line that kept it open.
	fn seen(&self) -> usize {
		self.last.unwrap_or(self.header)
	}
}

/// Ends the innermost open indent fold: listed when it hides a line, and
/// its lines are deeper lines of the fold around it.
fn close(open: &mut Vec<Open>, out: &mut Vec<(usize, usize)>) {
	let Some(fold) = open.pop() else {
		return;
	};
	if let Some(last) = fold.last {
		out.push((fold.header, last));
	}
	if let Some(outer) = open.last_mut() {
		outer.last = outer.last.max(Some(fold.seen()));
	}
}

/// Every fold of the text, (header, last hidden line) by header — each
/// line's [`range`] — from one stream of the lines (indent folds by a stack
/// of the open ones, the line-ending openers) and one bracket pass.
pub fn all(text: &Rope, tab: u32, quoted: Quoted<'_>) -> Vec<(usize, usize)> {
	let mut heads: Vec<Head> = Vec::new();
	let mut indents: Vec<(usize, usize)> = Vec::new();
	let mut open: Vec<Open> = Vec::new();
	for (line, (start, s)) in text.lines_at(0).enumerate() {
		let range = start..start + s.len();
		if let Some(o) = opener_in(s.chars().rev(), line, range.clone(), quoted) {
			heads.push((line, start, o));
		}
		let here = level_in(s.chars(), line, range, tab, quoted);
		while open.last().is_some_and(|o| line - o.seen() - 1 > LOOK) {
			close(&mut open, &mut indents);
		}
		match here {
			None => {},
			Some((i, true)) => {
				// Deeper only for the folds less indented than it.
				let k = open.partition_point(|o| o.base < i);
				if let Some(fold) = k.checked_sub(1).map(|k| &mut open[k]) {
					fold.last = Some(line);
				}
			},
			Some((i, false)) => {
				while open.last().is_some_and(|o| o.base >= i) {
					close(&mut open, &mut indents);
				}
				open.push(Open { header: line, base: i, last: None });
			},
		}
	}
	while !open.is_empty() {
		close(&mut open, &mut indents);
	}
	indents.sort_unstable();
	let closed = closers(text, &heads, quoted);
	let mut out = Vec::with_capacity(indents.len() + heads.len());
	let mut by_indent = indents.into_iter().peekable();
	for (header, last) in heads
		.iter()
		.zip(closed)
		.filter_map(|(h, c)| Some((h.0, c?)))
	{
		while let Some(fold) = by_indent.next_if(|f| f.0 < header) {
			out.push(fold);
		}
		by_indent.next_if(|f| f.0 == header);
		out.push((header, last));
	}
	out.extend(by_indent);
	out
}

/// Display columns `s` takes (tab stops every `tab` from its start).
pub(crate) fn cols(s: &str, tab: u32) -> u32 {
	Clusters::from(s, 0).fold(0, |col, (_, cluster)| col + advance(cluster, col, tab))
}

impl CodeView {
	/// Whether this view folds: a block at the full tier, not compared side
	/// by side (the other side would keep the rows).
	pub(crate) fn folding(&self, doc: &Document) -> bool {
		self.layout == Layout::Block && self.compare.is_none() && doc.meta.tier().folds()
	}

	/// The string-or-comment test folding asks ([`Quoted`]): the
	/// highlighting shown, its line's spans kept between calls.
	fn fold_quoted<'a>(&'a self, doc: &'a Document) -> impl Fn(usize, usize, usize) -> bool + 'a {
		move |line, start, at| {
			self
				.highlight
				.quotes
				.get_on(&doc.text, doc.version, line, start, at, |l| {
					self.spans(doc, l).map(|(runs, _)| runs)
				})
		}
	}

	/// Runs a fold chord: fold, unfold, toggle, fold all, unfold all.
	pub(crate) fn fold_chord(
		&mut self,
		ui: &mut stencil_ui::Document,
		doc: &Document,
		chord: Chord,
	) {
		if !self.folding(doc) {
			return;
		}
		let text = &doc.text;
		let lines = |s: &Selection| (text.byte_to_line(s.start()), text.byte_to_line(s.end()));
		let changed = match chord {
			Chord::Fold => self.fold_selections(doc),
			Chord::Unfold => {
				let spans: Vec<(usize, usize)> = self.sels.iter().map(lines).collect();
				self
					.text
					.map
					.unfold(|header, last| spans.iter().any(|&(a, b)| header <= b && a <= last))
			},
			Chord::ToggleFold => {
				let (a, b) = lines(&self.sels.primary());
				if self
					.text
					.map
					.folds()
					.iter()
					.any(|&(header, last)| header <= b && a <= last)
				{
					return self.fold_chord(ui, doc, Chord::Unfold);
				}
				self.fold_selections(doc)
			},
			Chord::FoldAll => {
				let folds = self.all_folds(doc);
				self.text.map.fold(folds)
			},
			Chord::UnfoldAll => self.text.map.unfold(|_, _| true),
			_ => false,
		};
		if changed {
			self.folds_changed(ui, doc, true);
		}
	}

	/// Every fold range for `doc`: prefers fresh Tree-sitter AST folds when
	/// available, falling back to bracket/indentation folding.
	fn all_folds(&self, doc: &Document) -> Vec<(usize, usize)> {
		let ast = doc.with_ast_folds(|folds| {
			folds
				.filter(|f| !f.is_empty())
				.map(|f| f.iter().map(|r| (r.start_line, r.end_line)).collect())
		});
		ast.unwrap_or_else(|| all(&doc.text, self.text.map.tab(), &self.fold_quoted(doc)))
	}

	/// The last line folded by `line` in `doc` (AST first, else bracket/indent).
	fn range_for_doc(&self, doc: &Document, line: usize) -> Option<usize> {
		let ast = doc.with_ast_folds(|folds| {
			folds.filter(|f| !f.is_empty()).map(|f| {
				f.binary_search_by_key(&line, |r| r.start_line)
					.ok()
					.map(|idx| f[idx].end_line)
			})
		});
		if let Some(res) = ast {
			return res;
		}
		range(&doc.text, line, self.text.map.tab(), &self.fold_quoted(doc))
	}

	/// The innermost fold enclosing `line` in `doc` (AST first, else
	/// bracket/indent).
	fn around_for_doc(&self, doc: &Document, line: usize) -> Option<(usize, usize)> {
		let ast = doc.with_ast_folds(|folds| {
			folds.filter(|f| !f.is_empty()).map(|f| {
				f.iter()
					.filter(|r| r.start_line <= line && line <= r.end_line)
					.min_by_key(|r| r.end_line - r.start_line)
					.map(|r| (r.start_line, r.end_line))
			})
		});
		if let Some(res) = ast {
			return res;
		}
		around(&doc.text, line, self.text.map.tab(), &self.fold_quoted(doc))
	}

	/// Which of `lines` (ascending) have a fold header in `doc`.
	fn foldable_for_doc(&self, doc: &Document, lines: &[usize]) -> Vec<bool> {
		let ast = doc.with_ast_folds(|folds| {
			folds.filter(|f| !f.is_empty()).map(|f| {
				lines
					.iter()
					.map(|&l| f.binary_search_by_key(&l, |r| r.start_line).is_ok())
					.collect()
			})
		});
		ast.unwrap_or_else(|| foldable(&doc.text, lines, self.text.map.tab(), &self.fold_quoted(doc)))
	}

	/// Folds every range starting on a multi-line selection's lines, else
	/// the innermost range around each caret; true when a fold is new.
	fn fold_selections(&mut self, doc: &Document) -> bool {
		let text = &doc.text;
		let mut folds = Vec::new();
		for sel in &self.sels {
			let (first, last) = (text.byte_to_line(sel.start()), text.byte_to_line(sel.end()));
			let before = folds.len();
			let mut line = first;
			while first < last && line <= last {
				match self.range_for_doc(doc, line) {
					Some(end) => {
						folds.push((line, end));
						line = end + 1;
					},
					None => line += 1,
				}
			}
			if folds.len() == before {
				folds.extend(self.around_for_doc(doc, first));
			}
		}
		self.text.map.fold(folds)
	}

	/// The folds changed: the scroll anchor and the carets leave hidden
	/// lines (to the header; its end for carets), and the view lays out,
	/// revealing the primary caret when `reveal`.
	fn folds_changed(&mut self, ui: &mut stencil_ui::Document, doc: &Document, reveal: bool) {
		self.clear_wheel();
		if let Some(header) = self.text.map.header_of(self.scroll.anchor.line) {
			self.scroll.anchor = Anchor { line: header, sub: 0, px: 0.0 };
		}
		let text = &doc.text;
		let map = &self.text.map;
		let out = |at: usize| {
			map.header_of(text.byte_to_line(at))
				.map_or(at, |header| text.line_range(header).end)
		};
		self
			.sels
			.transform(|s| Selection { anchor: out(s.anchor), head: out(s.head), ..s });
		self.sync_marks(ui, doc);
		self.work.a11y_due = ui.now + A11Y_MS;
		if reveal {
			let head = self.sels.primary().head;
			self.reveal(ui, doc, head, false);
		} else {
			self.layout(ui, doc);
		}
	}

	/// Unfolds every fold hiding document line `line`; true when any went.
	pub(super) fn unfold_hiding(&mut self, line: usize) -> bool {
		self.text.map.header_of(line).is_some()
			&& self
				.text
				.map
				.unfold(|header, last| header < line && line <= last)
	}

	/// A press `x` px right of the text element's left edge on visual row
	/// `row`: on the fold lane of a line with a chevron, toggles its fold.
	/// True when it did.
	pub(crate) fn fold_press(
		&mut self,
		ui: &mut stencil_ui::Document,
		doc: &Document,
		row: u64,
		x: f32,
	) -> bool {
		let Some(m) = self.font.metrics else {
			return false;
		};
		let gutter = self.gutter_cols(doc);
		if !self.folding(doc) || gutter <= paint::GUTTER_PAD {
			return false;
		}
		let lane = paint::fold_lane_x(gutter, m.w);
		if x < lane || x >= lane + m.w * 1.5 {
			return false;
		}
		let Slot::Text(line, 0) = self.text.map.slot(row) else {
			return false;
		};
		if !self.text.map.unfold(|header, _| header == line) {
			let Some(last) = self.range_for_doc(doc, line) else {
				return false;
			};
			self.text.map.fold([(line, last)]);
		}
		self.pressed_fold(ui, doc);
		true
	}

	/// A press folded or unfolded: the view follows, and the host hears of
	/// the carets a fold moved.
	fn pressed_fold(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		self.folds_changed(ui, doc, false);
		let root = self.nodes.root;
		ui.after_for(root, 0.0, move |doc| {
			doc.emit(root, CodeAction::SelectionChanged);
		});
	}

	/// The closer folded line `header` shows after its chip: the last line
	/// its fold hides, when that starts with the bracket closing the
	/// header's opener, and that line's bytes from the bracket on (trailing
	/// blanks trimmed, at most [`CLOSER_BYTES`]).
	fn joined_closer(&self, doc: &Document, header: usize) -> Option<(usize, Range<usize>)> {
		let text = &doc.text;
		let last = self.text.map.fold_end(header)?;
		let quoted = self.fold_quoted(doc);
		let (_, _, open) = head(text, header, &quoted)?;
		let close = select::partner(text.chars_at(open).next()?)?;
		let range = text.line_range(last);
		let (_, at) = indent_in(text.chars_at(range.start), range.len(), self.text.map.tab())?;
		let first = range.start + at;
		if text.chars_at(first).next() != Some(close) || quoted(last, range.start, first) {
			return None;
		}
		let end = text.floor_char(range.end.min(first + CLOSER_BYTES));
		let shown = text.text(first..end).trim_end().len();
		Some((last, first..first + shown))
	}

	/// The folded line whose placeholder chip, or the closer after it,
	/// display column `col` (fractional) of visual row `row` is on.
	pub(crate) fn chip_at(&mut self, doc: &Document, row: u64, col: f64) -> Option<usize> {
		let Slot::Text(line, sub) = self.text.map.slot(row) else {
			return None;
		};
		if !self.text.map.is_folded(line) || sub + 1 < self.text.map.line_rows(line) {
			return None;
		}
		let (_, _, end) = self
			.text
			.map
			.point(&doc.text, doc.text.line_range(line).end);
		let past = col - f64::from(end);
		let chip = f64::from(paint::CHIP_GAP + paint::CHIP_COLS) + 0.25;
		let closer = self.joined_closer(doc, line).map_or_default(|(_, r)| {
			f64::from(paint::CLOSER_COL + cols(&doc.text.text(r), self.text.map.tab()))
		});
		(0.25..chip.max(closer)).contains(&past).then_some(line)
	}

	/// A press at display column `col` (fractional) of visual row `row`: on
	/// a folded line's placeholder chip or its closer, unfolds it. True
	/// when it did.
	pub(crate) fn placeholder_press(
		&mut self,
		ui: &mut stencil_ui::Document,
		doc: &Document,
		row: u64,
		col: f64,
	) -> bool {
		let Some(line) = self.chip_at(doc, row, col) else {
			return false;
		};
		self.text.map.unfold(|header, _| header == line);
		self.pressed_fold(ui, doc);
		true
	}

	/// The pointer is over the gutter (`on`) or left it: foldable lines'
	/// chevrons show while it is.
	pub(crate) fn hover_gutter(&mut self, ui: &mut stencil_ui::Document, on: bool) {
		if on != self.input.gutter_hover {
			self.input.gutter_hover = on;
			self.rows.stale = true;
			ui.mark_paint(self.nodes.text);
		}
	}

	/// The fold lane's chevrons and the placeholder chips (with their
	/// closers) of the rows: the chevrons of every unfolded line shown from
	/// one [`foldable`] pass.
	pub(super) fn fold_marks(&self, doc: &Document) {
		let hover =
			self.input.gutter_hover && self.folding(doc) && self.gutter_cols(doc) > paint::GUTTER_PAD;
		let mut frame = self.rows.frame.borrow_mut();
		for row in &mut frame.rows {
			row.fold = 0;
			row.chip = None;
			row.closer.clear();
			row.closer_spans.clear();
		}
		if !hover && !self.text.map.has_folds() {
			return;
		}
		let text = &doc.text;
		let tab = self.text.map.tab();
		let shown = |row: &paint::Row| row.line != usize::MAX && row.ghost.is_none();
		let unfolded: Vec<usize> = if hover {
			let rows = frame.rows.iter().filter(|r| shown(r) && r.sub == 0);
			rows
				.map(|r| r.line)
				.filter(|&l| !self.text.map.is_folded(l))
				.collect()
		} else {
			Vec::new()
		};
		let chevrons = self.foldable_for_doc(doc, &unfolded);
		let mut chevron = unfolded.iter().zip(chevrons).peekable();
		for row in &mut frame.rows {
			if !shown(row) {
				continue;
			}
			let shut = self.text.map.is_folded(row.line);
			if row.sub == 0 {
				let open = chevron
					.next_if(|&(&l, _)| l == row.line)
					.is_some_and(|(_, c)| c);
				row.fold = if shut {
					paint::FOLD_SHUT
				} else if open {
					paint::FOLD_OPEN
				} else {
					0
				};
			}
			if !shut || row.sub + 1 < self.text.map.line_rows(row.line) {
				continue;
			}
			let range = text.line_range(row.line);
			row.chip = Self::col_in_row(row, range.start, range.end, tab);
			let Some((last, closer)) = row.chip.and_then(|_| self.joined_closer(doc, row.line)) else {
				continue;
			};
			row.closer.extend(text.chunks_in(closer.clone()));
			if let Some((runs, _)) = self.spans(doc, last) {
				let base = text.line_to_byte(last);
				let (lo, hi) = ((closer.start - base) as u32, (closer.end - base) as u32);
				for (token, r) in runs {
					let (a, b) = (r.start.max(lo), r.end.min(hi));
					if a < b {
						row.closer_spans
							.push((paint::token_ink(*token), a - lo, b - lo));
					}
				}
			}
		}
	}
}

#[cfg(test)]
#[expect(clippy::single_range_in_vec_init, reason = "lists of one quoted range")]
mod tests {
	use std::fmt::Write as _;

	use stencil_textbuf::{Builder, Selections};

	use super::*;
	use crate::{
		display::DisplayMap,
		quote::Quotes,
		select::{Motion, motion},
	};

	fn rope(s: &str) -> Rope {
		let mut b = Builder::new();
		b.push(s);
		b.finish()
	}

	fn plain(_: usize, _: usize, _: usize) -> bool {
		false
	}

	/// [`range`] of every line, unquoted, tab stops of 4.
	fn ranges(s: &str) -> Vec<Option<usize>> {
		let text = rope(s);
		(0..text.len_lines())
			.map(|l| range(&text, l, 4, &plain))
			.collect()
	}

	/// Every line's [`range`], as [`all`] lists them.
	fn each(text: &Rope, quoted: Quoted<'_>) -> Vec<(usize, usize)> {
		(0..text.len_lines())
			.filter_map(|l| range(text, l, 4, quoted).map(|e| (l, e)))
			.collect()
	}

	/// [`all`], [`foldable`] and [`range`] agree on every line of `text`.
	fn agree(text: &Rope, quoted: Quoted<'_>) {
		let expect = each(text, quoted);
		assert_eq!(all(text, 4, quoted), expect);
		let lines: Vec<usize> = (0..text.len_lines()).collect();
		let chevrons = foldable(text, &lines, 4, quoted);
		for (line, shows) in chevrons.into_iter().enumerate() {
			assert_eq!(shows, range(text, line, 4, quoted).is_some(), "line {line}");
		}
	}

	/// A test that bytes `ranges` are quoted.
	fn quoting(ranges: Vec<Range<usize>>) -> impl Fn(usize, usize, usize) -> bool {
		move |_, _, at| ranges.iter().any(|r| r.contains(&at))
	}

	#[test]
	fn indent_folds_reach_the_last_deeper_line_past_blank_lines() {
		let src = "def f():\n    a\n\n    b\n\nx\n";
		assert_eq!(ranges(src), [Some(3), None, None, None, None, None, None]);
		// Tabs count to their stops; a deeper next line after blank ones.
		assert_eq!(ranges("a:\n\n\tb\nc\n"), [Some(2), None, None, None, None]);
		assert_eq!(ranges("a:\n\n\tb\n  c\n")[0], Some(3), "two spaces are still deeper");
	}

	#[test]
	fn more_blank_lines_than_the_look_end_an_indent_fold_and_its_chevron() {
		let gap = |n: usize| format!("a:\n    b\n{}    c\nd\n", "\n".repeat(n));
		let text = rope(&gap(LOOK));
		assert_eq!(range(&text, 0, 4, &plain), Some(LOOK + 2), "past the blank lines");
		agree(&text, &plain);
		let text = rope(&gap(LOOK + 1));
		assert_eq!(range(&text, 0, 4, &plain), Some(1), "ends before them");
		agree(&text, &plain);
		// A body starting past them folds nothing, and shows no chevron.
		let text = rope(&format!("a:\n{}    b\n", "\n".repeat(LOOK + 1)));
		assert_eq!(range(&text, 0, 4, &plain), None);
		agree(&text, &plain);
	}

	#[test]
	fn bracket_folds_hide_the_closer_line_and_win_over_indentation() {
		// Unindented body: the bracket match decides.
		let src = "fn x() {\nlet a = 1;\nlet b = 2;\n}\n";
		assert_eq!(ranges(src)[0], Some(3));
		// An empty body folds nothing; a one-line one hides it and the closer.
		assert_eq!(ranges("f() {\n}\n")[0], None);
		assert_eq!(ranges("f(\n  a,\n)\n")[0], Some(2));
		// A trailing comment after the opener still opens (quoted bytes are
		// skipped), and brackets in quoted text never match.
		let text = rope("f() { // c\n  x\n}\n");
		assert_eq!(range(&text, 0, 4, &quoting(vec![6..10])), Some(2));
		let text = rope("s = \"{\"\n  y\n");
		let string = quoting(vec![4..7]);
		assert_eq!(range(&text, 0, 4, &string), Some(1), "an indent fold, not a bracket one");
	}

	#[test]
	fn nested_folds_and_fold_all_agree_with_range() {
		let src = "mod m {\n    fn a() {\n        x\n    }\n    fn b() {\n        y\n    }\n}\n";
		let text = rope(src);
		assert_eq!(each(&text, &plain), [(0, 7), (1, 3), (4, 6)]);
		agree(&text, &plain);
		// The innermost fold around a line, up to the outer one; a closer's
		// line belongs to its opener's fold.
		assert_eq!(around(&text, 2, 4, &plain), Some((1, 3)));
		assert_eq!(around(&text, 3, 4, &plain), Some((1, 3)));
		assert_eq!(around(&text, 7, 4, &plain), Some((0, 7)));
		assert_eq!(around(&text, 8, 4, &plain), None);
		// Indentation alone (Python), nested.
		let text = rope("class A:\n    def f():\n        pass\n\n    x = 1\ny\n");
		assert_eq!(all(&text, 4, &plain), [(0, 4), (1, 2)]);
		agree(&text, &plain);
		assert_eq!(around(&text, 3, 4, &plain), Some((0, 4)), "a blank line in the class");
		assert_eq!(around(&text, 4, 4, &plain), Some((0, 4)));
	}

	#[test]
	fn an_indent_fold_reads_past_strings_and_comments_at_column_zero() {
		// A multi-line string's lines at column 0, then more of the body.
		let src = "def f():\n    s = \"\"\"\nabc\n\"\"\"\n    return s\nx\n";
		let text = rope(src);
		let open = src.find("\"\"\"").unwrap_or(0);
		let close = src.rfind("\"\"\"").unwrap_or(0) + 3;
		let string = quoting(vec![open..close]);
		assert_eq!(range(&text, 0, 4, &string), Some(4));
		assert_eq!(range(&text, 0, 4, &plain), Some(1), "unhighlighted: ends at the string");
		agree(&text, &string);
		assert_eq!(around(&text, 2, 4, &string), Some((0, 4)), "a line in the string");
		// A comment line at column 0 inside a class neither ends it nor
		// folds the lines after it; one after the body stays shown.
		let src = "class A:\n    a = 1\n# note\n    b = 2\n# end\nx\n";
		let text = rope(src);
		let at = |s: &str| src.find(s).unwrap_or(0);
		let comments = quoting(vec![at("# note")..at("# note") + 6, at("# end")..at("# end") + 5]);
		assert_eq!(range(&text, 0, 4, &comments), Some(3));
		assert_eq!(range(&text, 2, 4, &comments), None);
		agree(&text, &comments);
	}

	#[test]
	fn unmatched_openers_fold_by_indentation() {
		// An opener never closed falls back to its indent fold; one whose
		// match is past the scan limit too.
		let src = "call(\n    a\n    b\nx\nf() {\n    y\n}\n";
		let text = rope(src);
		assert_eq!(each(&text, &plain), [(0, 2), (4, 6)]);
		agree(&text, &plain);
		let mut far = String::from("g() {\n");
		while far.len() <= BRACKET_SCAN + 8 {
			far.push_str("    let v = [1, 2, 3];\n");
		}
		far.push_str("}\n");
		let text = rope(&far);
		assert_eq!(range(&text, 0, 4, &plain), Some(text.len_lines() - 3), "by indentation");
		agree(&text, &plain);
		// 20k lines, 2,000 of them ending in an unmatched `(`, and 200k lines
		// of 40k functions: fold all finds every fold.
		let mut src = String::new();
		for i in 0..2_000 {
			src.push_str("call(\n");
			for _ in 0..9 {
				let _ = writeln!(src, "    x{i} + 1;");
			}
		}
		let unmatched = rope(&src);
		let mut src = String::new();
		for i in 0..40_000 {
			let _ = write!(src, "fn f{i}(a: u32) -> u32 {{\n    let b = (a + 1) * 2;\n");
			src.push_str("    if b > 3 { return b; }\n    b\n}\n");
		}
		let functions = rope(&src);
		let quotes = Quotes::default();
		for (text, folds) in [(&unmatched, 2_000), (&functions, 40_000)] {
			let quoted = |line, start, at| quotes.get_on(text, 0, line, start, at, |_| None);
			assert_eq!(all(text, 4, &quoted).len(), folds);
		}
	}

	#[test]
	fn carets_skip_folds_vertically_and_step_over_them_sideways() {
		let text = rope("fn a() {\n    x\n    y\n}\nz\n");
		assert_eq!(range(&text, 0, 4, &plain), Some(3));
		let mut map = DisplayMap::new(0..text.len_lines(), 4);
		assert!(map.fold([(0, 3)]));
		assert_eq!(map.fold_end(0), Some(3));
		let header_end = text.line_range(0).end;
		let after = text.line_to_byte(4);
		// ↓ from the header lands on the line after the closer, ↑ comes back.
		let down = motion(&text, &mut map, &Selections::caret(2), Motion::Down, false);
		assert_eq!(text.byte_to_line(down.primary().head), 4);
		let up = motion(&text, &mut map, &down, Motion::Up, false);
		assert_eq!(up.primary().head, 2);
		// → at the header's end steps past the fold, ← steps back.
		let right = motion(&text, &mut map, &Selections::caret(header_end), Motion::Right, false);
		assert_eq!(right.primary().head, after);
		let left = motion(&text, &mut map, &right, Motion::Left, false);
		assert_eq!(left.primary().head, header_end);
		// ⇧→ selects the hidden lines along, the closer's too.
		let ext = motion(&text, &mut map, &Selections::caret(header_end), Motion::Right, true);
		assert_eq!(ext.primary().range(), header_end..after);
	}
}
