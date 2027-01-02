//! Input over the view, with no native caret: the selection motion,
//! deletion and pointer selection a browser does natively, computed
//! from the document and the view's geometry.
//!
//! A port of `prosemirror-view`'s `capturekeys.ts` (`selectHorizontally`,
//! `selectVertically`, `moveSelectionBlock`, `stopNativeHorizontalDelete`)
//! and `input.ts` (`selectClickedLeaf`, `defaultTripleClick`), plus the
//! browser behavior those fall back to: caret moves by grapheme and word
//! ([`stencil_textbuf::segment`] over a textblock's text), by visual line
//! (positions compared by their caret rects), vertically with a goal
//! column, and the matching deletions.
//!
//! Inside a textblock, positions and byte offsets of [`block_text`] are
//! one for one: text is its bytes, a hard break a line break, every other
//! inline leaf one [`LEAF`] byte.

use stencil_textbuf::segment;
use stencil_ui::{
	Document, NodeId, ScrollBehavior, ScrollBlock,
	gfx::{Rect, Vec2},
};

use super::DocView;
use crate::edit::{
	commands::{Dir, Layout},
	model::{Node, NodeType, ResolvedPos},
	state::{EditorState, Selection, Transaction, gap_cursor_valid},
	transform::Mappable,
};

/// What an inline leaf other than a hard break reads as in [`block_text`]:
/// one byte (so offsets stay positions) that is neither a word character
/// nor whitespace.
pub const LEAF: char = '\u{1a}';

/// How far a caret motion or deletion goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unit {
	/// One grapheme (or inline leaf).
	Char,
	/// To the next word edge.
	Word,
	/// To the visual line's edge.
	Line,
}

/// The view's layout as [`commands`](crate::edit::commands) read it:
/// [`DocView::end_of_textblock`] over the last committed layout.
pub struct ViewLayout<'a> {
	/// The view.
	view: &'a DocView,
	/// The stencil-ui document it is drawn in.
	doc:  &'a Document,
	/// The side of a soft wrap the caret shows on.
	side: i8,
}

impl<'a> ViewLayout<'a> {
	/// The layout of `view`, drawn in `doc`, its caret on `side` of a soft
	/// wrap (< 0: at the end of the line before).
	pub const fn new(view: &'a DocView, doc: &'a Document, side: i8) -> Self {
		Self { view, doc, side }
	}
}

impl Layout for ViewLayout<'_> {
	fn end_of_textblock(&self, doc: &Node, selection: Selection, dir: Dir) -> bool {
		let pos = selection.head();
		if !doc.ptr_eq(self.view.doc()) {
			// A command's intermediate document is not drawn: positions
			// only.
			let r = doc.resolve(pos);
			if !r.parent().is_textblock() {
				return false;
			}
			return at_block_edge(
				&r,
				if matches!(dir, Dir::Left | Dir::Backward | Dir::Up) {
					-1
				} else {
					1
				},
			);
		}
		self.view.end_of_textblock(self.doc, pos, self.side, dir)
	}
}

/// The text of textblock `block`, one byte per position: its text, `\n`
/// for a hard break, [`LEAF`] for any other inline leaf.
pub fn block_text(block: &Node) -> String {
	let mut s = String::with_capacity(block.content().size());
	for child in block.content().iter() {
		match child.text() {
			Some(t) => s.push_str(t),
			None if child.kind() == NodeType::HardBreak => s.push('\n'),
			None => s.push(LEAF),
		}
	}
	s
}

/// Whether `r` (in inline content) is at its textblock's start (`dir` <
/// 0) or end.
fn at_block_edge(r: &ResolvedPos, dir: i8) -> bool {
	if dir < 0 {
		r.parent_offset() == 0
	} else {
		r.parent_offset() == r.parent().content().size()
	}
}

/// The node next to `r` in direction `dir`, when `r` is between nodes (not
/// inside a text node).
fn side_node(r: &ResolvedPos, dir: i8) -> Option<Node> {
	if r.text_offset() > 0 {
		return None;
	}
	if dir < 0 {
		r.node_before()
	} else {
		r.node_after()
	}
}

/// The block drawn as one unit ([`DocView::is_unit`]) that `r` is inside,
/// selected: a figure's source stays text in the document (code or HTML),
/// where no caret shows.
pub fn unit_holding(view: &DocView, r: &ResolvedPos) -> Option<Selection> {
	let d = r.depth();
	(r.parent().kind().is_code() && view.is_unit(r.before(d)))
		.then(|| Selection::Node { from: r.before(d), to: r.after(d) })
}

/// The unit that all of `sel`, a caret or a range, is lost in, selected.
fn lost_in(view: &DocView, doc: &Node, sel: Selection) -> Option<Selection> {
	unit_holding(view, &sel.rfrom(doc)).filter(|unit| sel.to() < unit.to())
}

/// `sel`, or what shows in place of a selection lost in a unit.
///
/// For a caret at the start or end of the unit's source that is the gap
/// cursor on that side, where one may be: typing there adds to the
/// document, where it would replace a selected unit. Else it is the unit,
/// selected.
pub fn beside_unit(view: &DocView, doc: &Node, sel: Selection) -> Selection {
	let Some(unit) = lost_in(view, doc, sel) else {
		return sel;
	};
	[(unit.to() - 1, unit.to()), (unit.from() + 1, unit.from())]
		.into_iter()
		.find(|&(at, gap)| sel.cursor() == Some(at) && gap_cursor_valid(&doc.resolve(gap)))
		.map_or(unit, |(_, gap)| Selection::gap(gap))
}

/// `sel`, or where a caret that an edit left lost in a unit goes.
///
/// That is beside the unit ([`beside_unit`]), or in the text right before it
/// unless the caret is at its end, else in the nearest text or gap cursor
/// after it, else before it. The next key then adds to the document. It would
/// replace the unit if that were selected, as nobody did.
pub fn beside_unit_to_type(view: &DocView, doc: &Node, sel: Selection) -> Selection {
	let shown = beside_unit(view, doc, sel);
	let (from, to) = match shown {
		Selection::Node { from, to } if shown != sel => (from, to),
		_ => return shown,
	};
	let before = Selection::find_from(&doc.resolve(from), -1, false).filter(|&text| {
		sel.cursor() != Some(to - 1) && text.is_text() && lost_in(view, doc, text).is_none()
	});
	let past = |edge, dir| {
		caret_from(view, doc, edge, dir, false)
			.map(Selection::cursor_at)
			.or_else(|| gap_cursor_valid(&doc.resolve(edge)).then(|| Selection::gap(edge)))
	};
	before
		.or_else(|| past(to, 1))
		.or_else(|| past(from, -1))
		.unwrap_or(shown)
}

/// `tr`, a deletion in `state`, or, where it would join the caret's block
/// with a unit beside it, the selection of that unit.
///
/// Joined, the text would be in the unit's source, or the source in the
/// text. The next deletion takes the selected unit.
pub fn spare_unit(view: &DocView, state: &EditorState, tr: Transaction) -> Transaction {
	let doc = &state.doc;
	let Some(caret) = state.selection.cursor().filter(|_| tr.doc_changed()) else {
		return tr;
	};
	let r = doc.resolve(caret);
	let d = r.depth();
	if d == 0 {
		// A range with an end between blocks collapses to there.
		return tr;
	}
	// The caret's own block is the unit where the host put the caret in it.
	let own = unit_holding(view, &r);
	// The unit, when the block beside the caret's is not as it was.
	let joined = |(edge, dir): (usize, i8)| {
		let beside = Selection::find_from(&doc.resolve(edge), dir, true)?;
		let unit = lost_in(view, doc, beside).or(own)?;
		let now = tr.doc().resolve(tr.mapping().map(beside.head(), -dir));
		(now.parent() != beside.rhead(doc).parent()).then_some(unit)
	};
	let Some(unit) = joined((r.before(d), -1)).or_else(|| joined((r.after(d), 1))) else {
		return tr;
	};
	let mut select = state.tr();
	select.set_selection(unit).scroll_into_view();
	select
}

/// `sel` with its ends out of the units' sources they are in: all of the unit
/// is in the range, or none where the range only reaches its near edge.
///
/// Else text typed over a figure and the lines after it goes in the figure's
/// source, and ⌫ leaves the rest of that source. Part of one unit's source,
/// which only the host selects, is as it is.
pub fn whole_units(view: &DocView, doc: &Node, sel: Selection) -> Selection {
	let (from, to) = (sel.from(), sel.to());
	let [first, last] = [sel.rfrom(doc), sel.rto(doc)].map(|r| unit_holding(view, &r));
	// The caret positions at the ends of a unit's source.
	let ends = |unit: Selection| (unit.from() + 1, unit.to() - 1);
	if first == last && first.is_none_or(|unit| from == to || ends(unit) != (from, to)) {
		return sel;
	}
	let from = first.map_or(from, |unit| match ends(unit) {
		(start, end) if start < end && from == end => unit.to(),
		_ => unit.from(),
	});
	let to = last.map_or(to, |unit| match ends(unit) {
		(start, end) if start < end && to == start => unit.from(),
		_ => unit.to(),
	});
	Selection::text(from, to)
}

/// The end of `sel` that stays when a motion in direction `dir` extends it
/// ([`Selection::between`]): a selected node stays selected.
pub const fn anchor(sel: Selection, dir: i8) -> usize {
	match sel {
		Selection::Node { to, .. } if dir < 0 => to,
		_ => sel.anchor(),
	}
}

/// The selection a click at `pos` makes: a caret in inline content, a gap
/// cursor where one may be, else the nearest selection, first in direction
/// `dir`.
pub fn caret_near(doc: &Node, pos: usize, dir: i8) -> Selection {
	let r = doc.resolve(pos);
	if gap_cursor_valid(&r) {
		Selection::gap(pos)
	} else {
		Selection::near(&r, dir)
	}
}

/// The next selection past the selected block or the textblock of the
/// selection's side in direction `dir` (`moveSelectionBlock`).
fn move_selection_block(view: &DocView, doc: &Node, sel: Selection, dir: i8) -> Option<Selection> {
	let side = doc.resolve(if dir > 0 { sel.to() } else { sel.from() });
	let start = if !side.parent().inline_content() {
		side
	} else if side.depth() > 0 {
		let d = side.depth();
		doc.resolve(if dir > 0 {
			side.after(d)
		} else {
			side.before(d)
		})
	} else {
		return None;
	};
	let next = Selection::find_from(&start, dir, false)?;
	Some(lost_in(view, doc, next).unwrap_or(next))
}

/// The caret position nearest `edge` (between blocks) in direction `dir`,
/// past the leaves and units in between.
///
/// Where there is none, the end of a range (`extend`) goes to the far end of
/// the last unit, which it takes in.
pub fn caret_from(
	view: &DocView,
	doc: &Node,
	mut edge: usize,
	dir: i8,
	extend: bool,
) -> Option<usize> {
	let mut last = None;
	while let Some(next) = Selection::find_from(&doc.resolve(edge), dir, true) {
		let Some(unit) = unit_holding(view, &next.rhead(doc)) else {
			return Some(next.head());
		};
		(edge, last) = if dir < 0 {
			(unit.from(), Some(unit.from() + 1))
		} else {
			(unit.to(), Some(unit.to() - 1))
		};
	}
	last.filter(|_| extend)
}

/// The caret position past `r`'s textblock in direction `dir`: the near
/// edge of the next textblock, as a browser's caret crosses blocks.
fn cross_block(
	view: &DocView,
	doc: &Node,
	r: &ResolvedPos,
	dir: i8,
	extend: bool,
) -> Option<usize> {
	let d = r.depth();
	if d == 0 {
		return None;
	}
	caret_from(view, doc, if dir < 0 { r.before(d) } else { r.after(d) }, dir, extend)
}

/// The caret position a grapheme or word from `head` (in inline content)
/// in direction `dir`, crossing into the next textblock at an edge and out
/// of a unit's source, where a range (`extend`) can end.
fn step(
	view: &DocView,
	doc: &Node,
	head: usize,
	dir: i8,
	unit: Unit,
	extend: bool,
) -> Option<usize> {
	let r = doc.resolve(head);
	let start = r.start(r.depth());
	let text = block_text(r.parent());
	let off = head - start;
	let next = match (unit, dir < 0) {
		(Unit::Word, true) => segment::word_left(text.as_str(), off),
		(Unit::Word, false) => segment::word_right(text.as_str(), off),
		(_, true) => segment::prev_grapheme(text.as_str(), off),
		(_, false) => segment::next_grapheme(text.as_str(), off),
	};
	if next == off || unit_holding(view, &r).is_some() {
		cross_block(view, doc, &r, dir, extend)
	} else {
		Some(start + next)
	}
}

/// The selection after a horizontal motion by `unit` (grapheme or word;
/// [`Unit::Line`] is [`line_edge`]) in direction `dir`, extending it with
/// `extend` (`selectHorizontally`, then the browser's own motion).
///
/// A caret next to an atom (or a node drawn as a unit) selects it, a
/// selected inline node collapses to its side, a block selection moves to
/// the next selection; at a textblock's edge a selectable leaf block or
/// unit beyond is selected, else the caret crosses to the next textblock. A
/// caret lost in a unit (the host put it there) selects it. Extended, a
/// selected unit stays selected.
pub fn horizontal(
	view: &DocView,
	doc: &Node,
	sel: Selection,
	dir: i8,
	unit: Unit,
	extend: bool,
) -> Option<Selection> {
	if !extend && let Some(unit) = lost_in(view, doc, sel) {
		return Some(unit);
	}
	match sel {
		Selection::Text { anchor, head } => {
			if extend {
				let r = doc.resolve(head);
				if let Some(node) = side_node(&r, dir).filter(|n| !n.is_text() && n.is_leaf()) {
					let size = node.node_size();
					let head = if dir < 0 { head - size } else { head + size };
					return Some(Selection::text(anchor, head));
				}
				return step(view, doc, head, dir, unit, extend).map(|h| Selection::text(anchor, h));
			}
			if !sel.empty() {
				// The browser collapses a range to its side first (between
				// blocks where it was extended from a selected one).
				let side = if dir < 0 { sel.from() } else { sel.to() };
				return Some(caret_near(doc, side, dir));
			}
			let r = doc.resolve(head);
			if at_block_edge(&r, dir) {
				if let Some(next @ Selection::Node { .. }) = move_selection_block(view, doc, sel, dir) {
					return Some(next);
				}
				return cross_block(view, doc, &r, dir, extend).map(Selection::cursor_at);
			}
			if unit == Unit::Char
				&& let Some(node) = side_node(&r, dir).filter(|n| !n.is_text())
			{
				let size = node.node_size();
				let node_pos = if dir < 0 { head - size } else { head };
				if node.is_atom() || view.is_unit(node_pos) {
					if Selection::is_selectable(&node) {
						return Some(Selection::Node { from: node_pos, to: node_pos + size });
					}
					// Past an unselectable leaf (a hard break) at once.
					return Some(Selection::cursor_at(if dir < 0 { node_pos } else { node_pos + size }));
				}
			}
			step(view, doc, head, dir, unit, extend).map(Selection::cursor_at)
		},
		Selection::Node { from, to } if sel.selected_node(doc).is_some_and(|n| n.is_inline()) => {
			Some(Selection::cursor_at(if dir > 0 { to } else { from }))
		},
		Selection::Node { from, .. }
			if extend
				&& let source = doc.resolve(from + 1)
				&& unit_holding(view, &source).is_some() =>
		{
			let head = cross_block(view, doc, &source, dir, extend)?;
			Some(Selection::between(doc, anchor(sel, dir), head, None))
		},
		_ => move_selection_block(view, doc, sel, dir),
	}
}

/// Whether caret rects `a` and `b` are on the same visual line: their
/// vertical middles are within half the shorter one's height.
fn same_line(a: Rect, b: Rect) -> bool {
	let mid = |r: Rect| r.y + r.h / 2.0;
	(mid(a) - mid(b)).abs() < a.h.min(b.h).max(1.0) / 2.0
}

/// Scrolls the block holding `pos` into view when nothing at `pos` is laid
/// out (its section is away from the viewport), so its geometry exists.
pub fn reveal(view: &DocView, ui: &mut Document, doc: &Node, pos: usize) {
	if let Some(dom) = reveal_target(view, ui, doc, pos) {
		ui.scroll_into_view(dom, ScrollBlock::Nearest);
	}
}

/// The block to reveal before measuring a caret in a skipped section.
pub(in crate::edit) fn reveal_target(
	view: &DocView,
	ui: &Document,
	doc: &Node,
	pos: usize,
) -> Option<NodeId> {
	let r = doc.resolve(pos);
	let target = if r.depth() > 0 && r.parent().inline_content() {
		r.before(r.depth())
	} else if r.node_after().is_none()
		&& let Some(last) = r.node_before()
	{
		pos - last.node_size()
	} else {
		pos
	};
	view.node_dom(target).map(|d| {
		if ui.node(d).is_text() {
			ui.parent(d).unwrap_or(d)
		} else {
			d
		}
	})
}

/// The caret rect of `pos` (`side` < 0: on the line before a soft wrap),
/// scrolling its block into view first when it is not laid out.
pub fn caret_coords(
	view: &DocView,
	ui: &mut Document,
	doc: &Node,
	pos: usize,
	side: i8,
) -> Option<Rect> {
	view.flush(ui);
	if let Some(r) = view.coords_at_pos(ui, pos, side) {
		return Some(r);
	}
	reveal(view, ui, doc, pos);
	view.coords_at_pos(ui, pos, side)
}

/// The edge of the visual line holding `head` in direction `dir`.
///
/// `head` is in inline content, drawn with caret side `assoc`. Returns the
/// edge and the caret side that shows it there (the line's end before a
/// soft wrap draws on that line).
pub fn line_edge(
	view: &DocView,
	ui: &mut Document,
	doc: &Node,
	head: usize,
	assoc: i8,
	dir: i8,
) -> Option<(usize, i8)> {
	let r = doc.resolve(head);
	if !r.parent().inline_content() {
		return None;
	}
	let start = r.start(r.depth());
	let text = block_text(r.parent());
	let caret = caret_coords(view, ui, doc, head, assoc)?;
	let mut off = head - start;
	if dir < 0 {
		while off > 0 {
			let prev = segment::prev_grapheme(text.as_str(), off);
			match view.coords_at_pos(ui, start + prev, 1) {
				Some(rect) if same_line(rect, caret) => off = prev,
				_ => break,
			}
		}
		Some((start + off, 1))
	} else {
		while off < text.len() {
			let next = segment::next_grapheme(text.as_str(), off);
			match view.coords_at_pos(ui, start + next, -1) {
				Some(rect) if same_line(rect, caret) => off = next,
				_ => break,
			}
		}
		Some((start + off, -1))
	}
}

/// A vertical motion's result: the selection, and the goal column (viewport
/// x) and caret side later vertical motions keep.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vertical {
	/// The new selection.
	pub selection: Selection,
	/// The goal column.
	pub goal:      Option<f32>,
	/// The side of a soft wrap the caret shows on.
	pub assoc:     i8,
}

/// The selection a line up (`dir` < 0) or down from `sel`, extending it
/// with `extend` (`selectVertically`, then the browser's own motion).
///
/// From a block selection or gap cursor, or at a textblock's first or last
/// line with a selectable leaf block or unit beyond, the next selection
/// (with `extend`, only from a gap cursor to the unit beside it); else the
/// caret goes to the position at the goal column (`goal`, else the caret's
/// x) on the next line: in its textblock, or the next textblock's nearest
/// line. Past the first or last line of the document it goes to that line's
/// start or end. A caret lost in a unit selects it, as in [`horizontal`].
pub fn vertical(
	view: &DocView,
	ui: &mut Document,
	doc: &Node,
	sel: Selection,
	(dir, extend): (i8, bool),
	(assoc, goal): (i8, Option<f32>),
) -> Option<Vertical> {
	if !extend && let Some(selection) = lost_in(view, doc, sel) {
		return Some(Vertical { selection, goal, assoc: 1 });
	}
	let ud = if dir < 0 { Dir::Up } else { Dir::Down };
	let rf = sel.rfrom(doc);
	let inline = rf.parent().inline_content();
	if (!sel.is_text() || sel.empty()) && (!extend || sel.is_gap()) {
		if (!inline || view.end_of_textblock(ui, sel.head(), assoc, ud))
			&& let Some(next @ Selection::Node { .. }) = move_selection_block(view, doc, sel, dir)
		{
			return Some(Vertical { selection: next, goal, assoc: 1 });
		}
		if !inline && !extend {
			let side = if dir < 0 { rf } else { sel.rto(doc) };
			let beyond = if sel.is_all() {
				Some(Selection::near(&side, dir))
			} else {
				Selection::find_from(&side, dir, false)
			};
			return beyond.map(|selection| Vertical { selection, goal, assoc: 1 });
		}
	}
	let from = if extend {
		sel.head()
	} else if dir < 0 {
		sel.from()
	} else {
		sel.to()
	};
	let r = doc.resolve(from);
	if !r.parent().inline_content() {
		return None;
	}
	let caret = caret_coords(view, ui, doc, from, assoc)?;
	let x = goal.unwrap_or(caret.x);
	// The position nearest the goal column on the line at `y` of the textblock
	// at `block`, and the caret side that shows it there.
	let on_line = |ui: &Document, block: usize, y: f32| {
		// The column may be beside the block: quotes and lists are indented,
		// and a table's cells share their lines.
		let r = ui.rect_now(view.node_dom(block)?).raw();
		let x = x.min(r.right() - 1.0).max(r.x + 1.0);
		let pos = view.pos_at_coords(ui, x, y)?.pos;
		// The end of a line before a soft wrap is the start of the next, too.
		let next = view.coords_at_pos(ui, pos, 1).is_some_and(|c| c.y > y);
		in_textblock(doc, block, pos).then_some((pos, if next { -1 } else { 1 }))
	};
	let leaves = view.end_of_textblock(ui, from, assoc, ud) || unit_holding(view, &r).is_some();
	let (target, assoc) = if leaves {
		if let Some(p) = cross_block(view, doc, &r, dir, extend) {
			let side = if dir < 0 { -1 } else { 1 };
			let line = caret_coords(view, ui, doc, p, side);
			let rp = doc.resolve(p);
			line
				.and_then(|l| on_line(ui, rp.before(rp.depth()), l.y + l.h / 2.0))
				.unwrap_or((p, 1))
		} else {
			// The first or last line of the document: its start or end.
			let d = r.depth();
			(if dir < 0 { r.start(d) } else { r.end(d) }, 1)
		}
	} else {
		let y = if dir < 0 {
			caret.y - 1.0
		} else {
			caret.bottom() + 1.0
		};
		on_line(ui, r.before(r.depth()), y).unwrap_or((from, assoc))
	};
	let selection = if extend {
		Selection::between(doc, sel.anchor(), target, None)
	} else {
		Selection::between(doc, target, target, Some(dir))
	};
	Some(Vertical { selection, goal: Some(x), assoc })
}

/// Whether `pos` is inside the textblock that starts at `before`.
fn in_textblock(doc: &Node, before: usize, pos: usize) -> bool {
	let r = doc.resolve(pos);
	r.depth() > 0 && r.parent().inline_content() && r.before(r.depth()) == before
}

/// The range a native deletion by `unit` from caret `head` in direction
/// `dir` removes, when no keymap command handled the key.
///
/// `prosemirror-view`'s `stopNativeHorizontalDelete`, then the browser's
/// deletion: nothing at a textblock's edge (joining is the keymap's), a
/// whole inline leaf next to the caret, else a grapheme, the rest of a
/// word or of the visual line.
pub fn delete_range(
	view: &DocView,
	ui: &mut Document,
	doc: &Node,
	(head, assoc): (usize, i8),
	dir: i8,
	unit: Unit,
) -> Option<(usize, usize)> {
	let r = doc.resolve(head);
	if !r.parent().inline_content() || at_block_edge(&r, dir) {
		return None;
	}
	let start = r.start(r.depth());
	let other = match unit {
		Unit::Char => {
			if let Some(node) = side_node(&r, dir).filter(|n| !n.is_text()) {
				let size = node.node_size();
				if dir < 0 { head - size } else { head + size }
			} else {
				let text = block_text(r.parent());
				let off = head - start;
				start
					+ if dir < 0 {
						segment::prev_grapheme(text.as_str(), off)
					} else {
						segment::next_grapheme(text.as_str(), off)
					}
			}
		},
		Unit::Word => {
			let text = block_text(r.parent());
			let off = head - start;
			start
				+ if dir < 0 {
					segment::word_left(text.as_str(), off)
				} else {
					segment::word_right(text.as_str(), off)
				}
		},
		Unit::Line => line_edge(view, ui, doc, head, assoc, dir)?.0,
	};
	(other != head).then(|| (head.min(other), head.max(other)))
}

/// The word around `pos` (double-click): its range in the textblock, or
/// the run of other characters there.
pub fn word_selection(doc: &Node, pos: usize) -> Option<Selection> {
	let r = doc.resolve(pos);
	if !r.parent().inline_content() {
		return None;
	}
	let start = r.start(r.depth());
	let text = block_text(r.parent());
	let (a, b) = segment::word_at(text.as_str(), pos - start);
	Some(Selection::text(start + a, start + b))
}

/// The atom clicked (`inside`: the position before the innermost node the
/// point is in) as a node selection, when it is a selectable atom
/// (`selectClickedLeaf`).
pub fn clicked_leaf(doc: &Node, inside: Option<usize>) -> Option<Selection> {
	let pos = inside?;
	let node = doc.resolve(pos).node_after()?;
	(node.is_atom() && Selection::is_selectable(&node))
		.then(|| Selection::Node { from: pos, to: pos + node.node_size() })
}

/// What a triple click selects: the whole text of a textblock.
///
/// The innermost textblock around `inside` (the position before the
/// innermost node the point is in), as a text selection; where no
/// textblock holds the point, the innermost selectable node.
pub fn textblock_selection(doc: &Node, inside: Option<usize>) -> Option<Selection> {
	let pos = inside?;
	let r = doc.resolve(pos);
	for i in (1..=r.depth() + 1).rev() {
		let node = if i > r.depth() {
			r.node_after()?
		} else {
			r.node(i).clone()
		};
		let node_pos = r.before(i);
		if node.inline_content() {
			return Some(Selection::text(node_pos + 1, node_pos + 1 + node.content().size()));
		}
		if Selection::is_selectable(&node) {
			return Some(Selection::Node { from: node_pos, to: node_pos + node.node_size() });
		}
	}
	None
}

/// The scroll container the user scrolls `node` in: its nearest ancestor
/// with something to scroll vertically.
pub fn scroller(ui: &Document, node: NodeId) -> Option<NodeId> {
	ui.ancestors(node).find(|&a| ui.user_scrollable(a)[1])
}

/// The visible part (viewport px) of scroll container `s`.
fn visible_rect(ui: &Document, s: NodeId) -> Rect {
	let rect = ui.rect_now(s).raw();
	let stencil_ui::gfx::Size { w, h } = ui.client_size(s);
	Rect::new(rect.x, rect.y, w, h)
}

/// Scrolls `s` the least that brings `rect` (viewport px) `margin` px
/// inside its visible part.
pub fn scroll_rect_into_view(ui: &mut Document, s: NodeId, rect: Rect, margin: f32) {
	let view = visible_rect(ui, s);
	let (left, top) = {
		let s = ui.node(s).scroll;
		(s.x, s.y)
	};
	let dy = if rect.y < view.y + margin {
		rect.y - view.y - margin
	} else if rect.bottom() > view.bottom() - margin {
		(rect.bottom() - view.bottom() + margin).min(rect.y - view.y - margin)
	} else {
		0.0
	};
	if dy != 0.0 {
		ui.scroll_to(s, left, top + dy, ScrollBehavior::Instant);
	}
}

/// Scrolls every sideways-scrolling container between `node` and `root`
/// (a code block's or table's overflow) the least that brings `rect`
/// (viewport px) `margin` px inside it, innermost first, so a caret moved
/// past a long line's visible end stays in sight.
pub fn scroll_rect_into_view_x(
	ui: &mut Document,
	node: NodeId,
	root: NodeId,
	rect: Rect,
	margin: f32,
) {
	let boxes: Vec<NodeId> = ui
		.ancestors(node)
		.take_while(|&a| a != root)
		.filter(|&a| ui.user_scrollable(a)[0])
		.collect();
	let mut rect = rect;
	for s in boxes {
		let view = visible_rect(ui, s);
		let margin = margin.min(view.w / 4.0);
		let dx = if rect.x < view.x + margin {
			rect.x - view.x - margin
		} else if rect.right() > view.right() - margin {
			(rect.right() - view.right() + margin).min(rect.x - view.x - margin)
		} else {
			0.0
		};
		if dx != 0.0 {
			let [left, top] = [ui.node(s).scroll.x, ui.node(s).scroll.y];
			ui.scroll_to(s, left + dx, top, ScrollBehavior::Instant);
			let moved = ui.node(s).scroll.x - left;
			rect.x -= moved;
		}
	}
}

/// Scrolls `s` by `dy` px at once; returns how far it moved.
pub fn scroll_by(ui: &mut Document, s: NodeId, dy: f32) -> f32 {
	let (left, top) = {
		let s = ui.node(s).scroll;
		(s.x, s.y)
	};
	ui.scroll_to(s, left, top + dy, ScrollBehavior::Instant);
	ui.node(s).scroll[1] - top
}

/// While a drag selects past `s`'s visible part, scrolls it toward the
/// pointer (by the distance beyond the edge) and returns the point
/// clamped into the visible part, where the selection's head goes.
pub fn autoscroll(ui: &mut Document, s: NodeId, x: f32, y: f32) -> Vec2 {
	let view = visible_rect(ui, s);
	let dy = if y < view.y {
		y - view.y
	} else if y > view.bottom() {
		y - view.bottom()
	} else {
		0.0
	};
	if dy != 0.0 {
		scroll_by(ui, s, dy);
	}
	Vec2::new(x.clamp(view.x, view.right() - 1.0), y.clamp(view.y, view.bottom() - 1.0))
}

/// The selection a page up (`dir` < 0) or down from `sel` (drawn with caret
/// side `assoc`) gives, extending it with `extend`, and the goal column.
///
/// The scroll container `s` scrolls by its visible height and the caret
/// goes where it was on screen, at the goal column; at the scroll's end,
/// to the document's start or end. Where a unit is, it goes to the nearest
/// caret on the page instead, first in direction `dir`; a unit that leaves
/// room for none is selected, and the next page goes on from there.
/// Extending goes on past the unit.
pub fn page(
	view: &DocView,
	ui: &mut Document,
	doc: &Node,
	s: Option<NodeId>,
	(sel, assoc): (Selection, i8),
	(dir, extend): (i8, bool),
	goal: Option<f32>,
) -> Option<(Selection, Option<f32>)> {
	let to = |pos: usize| {
		let anchor = if extend { anchor(sel, dir) } else { pos };
		Selection::between(doc, anchor, pos, Some(dir))
	};
	let edge = || {
		to(if dir < 0 {
			Selection::at_start(doc).from()
		} else {
			Selection::at_end(doc).to()
		})
	};
	let Some(s) = s else {
		return Some((edge(), goal));
	};
	let node = sel.is_node();
	let caret = caret_coords(view, ui, doc, sel.head(), if node { -1 } else { assoc })?;
	let x = goal.unwrap_or(caret.x);
	let page = visible_rect(ui, s);
	let mut y = caret.y + caret.h / 2.0;
	if node || caret.h > page.h {
		// Its end or middle may be past the page.
		y = y.clamp(page.y, page.bottom() - 1.0);
	}
	let moved = scroll_by(ui, s, f32::from(dir) * page.h);
	// The last line or two count as the end: showing the caret's line could
	// scroll back over them, and every further page do the same. An image
	// makes its line as tall as a page.
	let hit = if moved.abs() < (2.0 * caret.h).min(page.h / 2.0).max(1.0) {
		None
	} else {
		view.pos_at_coords(ui, x, y)
	};
	let Some(hit) = hit else {
		return Some((edge(), Some(x)));
	};
	let next = to(hit.pos);
	let unit = hit
		.inside
		.and_then(|at| unit_holding(view, &doc.resolve(at + 1)))
		.or_else(|| unit_holding(view, &next.rhead(doc)));
	let Some(unit) = unit else {
		return Some((next, Some(x)));
	};
	let past = |dir: i8| {
		let edge = if dir < 0 { unit.from() } else { unit.to() };
		caret_from(view, doc, edge, dir, extend)
	};
	let on_page = |&pos: &usize| {
		view
			.coords_at_pos(ui, pos, 1)
			.is_some_and(|c| c.y >= page.y && c.bottom() <= page.bottom())
	};
	let next = if extend {
		// All of the unit, never part of its source.
		past(dir).map_or_else(edge, to)
	} else {
		let beside = past(dir)
			.filter(on_page)
			.or_else(|| past(-dir).filter(on_page));
		beside.map_or(unit, to)
	};
	Some((next, Some(x)))
}
