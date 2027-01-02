//! Selections: a text range, a selected node, the whole document, or a gap
//! cursor (`ProseMirror`'s `selection.ts` and `prosemirror-gapcursor`).
//!
//! A selection is plain positions; methods that need more take the
//! document they point into.

use super::transaction::Transaction;
use crate::{
	edit::{
		model::{Fragment, Node, NodeType, ResolvedPos, Slice},
		transform::{Mappable, Step},
	},
	tag::HtmlBlock,
};

/// The editor's selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Selection {
	/// A text range (or a caret when `anchor == head`) whose ends point
	/// into inline content.
	Text {
		/// The end that stays put when the selection is extended.
		anchor: usize,
		/// The end that moves.
		head:   usize,
	},
	/// A selected node: `from` is before it, `to` after it.
	Node {
		/// The position before the node.
		from: usize,
		/// The position after the node.
		to:   usize,
	},
	/// The whole document, `0..size`.
	All {
		/// The document's content size.
		size: usize,
	},
	/// A gap cursor: a caret between blocks where no text position is
	/// (around a leaf block or a table, before or after code or HTML).
	Gap {
		/// The position between the blocks.
		pos: usize,
	},
}

impl Selection {
	/// A text selection from `anchor` to `head` (not checked; both should
	/// point into inline content; [`Self::between`] adjusts them).
	pub const fn text(anchor: usize, head: usize) -> Self {
		Self::Text { anchor, head }
	}

	/// A caret at `pos`.
	pub const fn cursor_at(pos: usize) -> Self {
		Self::Text { anchor: pos, head: pos }
	}

	/// The node after `pos` in `doc`, selected.
	///
	/// # Panics
	///
	/// When no node follows `pos`.
	pub fn node(doc: &Node, pos: usize) -> Self {
		let node = doc
			.resolve(pos)
			.node_after()
			.unwrap_or_else(|| panic!("no node after position {pos}"));
		Self::Node { from: pos, to: pos + node.node_size() }
	}

	/// Everything in `doc`.
	pub fn all(doc: &Node) -> Self {
		Self::All { size: doc.content().size() }
	}

	/// A gap cursor at `pos` (see [`gap_cursor_valid`] for where one may be).
	pub const fn gap(pos: usize) -> Self {
		Self::Gap { pos }
	}

	/// The anchor (the end that stays put).
	pub const fn anchor(&self) -> usize {
		match *self {
			Self::Text { anchor, .. } => anchor,
			Self::Node { from, .. } => from,
			Self::All { .. } => 0,
			Self::Gap { pos } => pos,
		}
	}

	/// The head (the end that moves).
	pub const fn head(&self) -> usize {
		match *self {
			Self::Text { head, .. } => head,
			Self::Node { to, .. } => to,
			Self::All { size } => size,
			Self::Gap { pos } => pos,
		}
	}

	/// The lower end.
	pub const fn from(&self) -> usize {
		let (a, h) = (self.anchor(), self.head());
		if a < h { a } else { h }
	}

	/// The upper end.
	pub const fn to(&self) -> usize {
		let (a, h) = (self.anchor(), self.head());
		if a > h { a } else { h }
	}

	/// Whether it selects nothing.
	pub const fn empty(&self) -> bool {
		self.from() == self.to()
	}

	/// The caret's position when this is an empty text selection
	/// (`ProseMirror`'s `$cursor`).
	pub const fn cursor(&self) -> Option<usize> {
		match *self {
			Self::Text { anchor, head } if anchor == head => Some(head),
			_ => None,
		}
	}

	/// Whether it is a text selection.
	pub const fn is_text(&self) -> bool {
		matches!(self, Self::Text { .. })
	}

	/// Whether it is a node selection.
	pub const fn is_node(&self) -> bool {
		matches!(self, Self::Node { .. })
	}

	/// Whether it is a whole-document selection.
	pub const fn is_all(&self) -> bool {
		matches!(self, Self::All { .. })
	}

	/// Whether it is a gap cursor.
	pub const fn is_gap(&self) -> bool {
		matches!(self, Self::Gap { .. })
	}

	/// Whether the selected range is drawn as a highlighted range (node
	/// selections and gap cursors draw themselves instead).
	pub const fn visible(&self) -> bool {
		matches!(self, Self::Text { .. } | Self::All { .. })
	}

	/// The selected node (node selections only).
	pub fn selected_node(&self, doc: &Node) -> Option<Node> {
		match *self {
			Self::Node { from, .. } => doc.resolve(from).node_after(),
			_ => None,
		}
	}

	/// The anchor resolved in `doc`.
	pub fn ranchor(&self, doc: &Node) -> ResolvedPos {
		doc.resolve(self.anchor())
	}

	/// The head resolved in `doc`.
	pub fn rhead(&self, doc: &Node) -> ResolvedPos {
		doc.resolve(self.head())
	}

	/// The lower end resolved in `doc`.
	pub fn rfrom(&self, doc: &Node) -> ResolvedPos {
		doc.resolve(self.from())
	}

	/// The upper end resolved in `doc`.
	pub fn rto(&self, doc: &Node) -> ResolvedPos {
		doc.resolve(self.to())
	}

	/// This selection after the changes in `mapping`, in `doc` (the
	/// document they produced): text ends re-resolve (a head outside inline
	/// content goes to the nearest valid selection), a node selection
	/// whose node was deleted becomes the nearest selection, a gap cursor
	/// re-validates.
	#[must_use]
	pub fn map<M: Mappable + ?Sized>(&self, doc: &Node, mapping: &M) -> Self {
		match *self {
			Self::Text { anchor, head } => {
				let rh = doc.resolve(mapping.map(head, 1));
				if !rh.parent().inline_content() {
					return Self::near(&rh, 1);
				}
				let ra = doc.resolve(mapping.map(anchor, 1));
				let anchor = if ra.parent().inline_content() {
					ra.pos()
				} else {
					rh.pos()
				};
				Self::Text { anchor, head: rh.pos() }
			},
			Self::Node { from, .. } => {
				let r = mapping.map_result(from, 1);
				let rp = doc.resolve(r.pos);
				if r.deleted() {
					return Self::near(&rp, 1);
				}
				match rp.node_after() {
					Some(n) => Self::Node { from: r.pos, to: r.pos + n.node_size() },
					None => Self::near(&rp, 1),
				}
			},
			Self::All { .. } => Self::all(doc),
			Self::Gap { pos } => {
				let rp = doc.resolve(mapping.map(pos, 1));
				if gap_cursor_valid(&rp) {
					Self::Gap { pos: rp.pos() }
				} else {
					Self::near(&rp, 1)
				}
			},
		}
	}

	/// The selected content as a slice (a node selection's node, nothing
	/// for a gap cursor).
	pub fn content(&self, doc: &Node) -> Slice {
		match self {
			Self::Node { .. } => self
				.selected_node(doc)
				.map_or_else(Slice::empty, |n| Slice::new(Fragment::from_node(n), 0, 0)),
			Self::Gap { .. } => Slice::empty(),
			_ => doc.slice(self.from(), self.to(), true),
		}
	}

	/// Replaces the selection with `content` (an empty slice deletes it)
	/// and puts the caret after the inserted content. A deleted text
	/// selection keeps its marks as stored marks; deleting everything
	/// leaves the caret at the start.
	pub fn replace(&self, tr: &mut Transaction, content: &Slice) {
		let empty =
			content.content.child_count() == 0 && content.open_start == 0 && content.open_end == 0;
		if let Self::All { .. } = self
			&& empty
		{
			let size = tr.doc().content().size();
			if let Err(e) = tr.delete(0, size) {
				tracing::warn!("deleting the whole document failed: {e}");
			}
			let sel = Self::at_start(tr.doc());
			if sel != tr.selection() {
				tr.set_selection(sel);
			}
			return;
		}
		// The selection goes after the inserted content: when that ended in
		// an inline node, search backwards from there, else forwards.
		let mut last = content.content.last_child().cloned();
		let mut last_parent = None;
		for _ in 0..content.open_end {
			last_parent.clone_from(&last);
			last = last.and_then(|n| n.last_child().cloned());
		}
		let map_from = tr.steps().len();
		let (from, to) = (self.from(), self.to());
		let kept_marks = if empty && self.is_text() {
			let doc = tr.doc();
			doc.resolve(from).marks_across(&doc.resolve(to))
		} else {
			None
		};
		if let Err(e) = tr.replace_range(from, to, content) {
			tracing::warn!("replacing the selection failed: {e}");
		}
		let bias = match (&last, &last_parent) {
			(Some(n), _) if n.is_inline() => -1,
			(None, Some(p)) if p.is_textblock() => -1,
			_ => 1,
		};
		selection_to_insertion_end(tr, map_from, bias);
		if let Some(marks) = kept_marks {
			tr.ensure_marks(marks);
		}
	}

	/// Replaces the selection with `node` and puts the selection after it.
	pub fn replace_with(&self, tr: &mut Transaction, node: Node) {
		let map_from = tr.steps().len();
		let inline = node.is_inline();
		if let Err(e) = tr.replace_range_with(self.from(), self.to(), node) {
			tracing::warn!("replacing the selection with a node failed: {e}");
		}
		selection_to_insertion_end(tr, map_from, if inline { -1 } else { 1 });
	}

	/// A text selection between `anchor` and `head`, or, when they are not
	/// in inline content, a text selection near them (searching forward
	/// first, or backward with a negative `bias`); the nearest selection
	/// of any kind when the document has no text position.
	pub fn between(doc: &Node, anchor: usize, head: usize, bias: Option<i8>) -> Self {
		let d_pos = anchor as isize - head as isize;
		let bias = match bias {
			Some(b) if b != 0 && d_pos == 0 => b,
			_ => {
				if d_pos >= 0 {
					1
				} else {
					-1
				}
			},
		};
		let mut rh = doc.resolve(head);
		if !rh.parent().inline_content() {
			let found = Self::find_from(&rh, bias, true).or_else(|| Self::find_from(&rh, -bias, true));
			match found {
				Some(f) => rh = doc.resolve(f.head()),
				None => return Self::near(&rh, bias),
			}
		}
		let mut ra = doc.resolve(anchor);
		if !ra.parent().inline_content() {
			if d_pos == 0 {
				ra = rh.clone();
			} else {
				let found = Self::find_from(&ra, -bias, true)
					.or_else(|| Self::find_from(&ra, bias, true))
					.map_or_else(|| rh.pos(), |f| f.anchor());
				ra = doc.resolve(found);
				if (ra.pos() < rh.pos()) != (d_pos < 0) {
					ra = rh.clone();
				}
			}
		}
		Self::Text { anchor: ra.pos(), head: rh.pos() }
	}

	/// The first valid caret or leaf node selection from `rp`, searching
	/// back when `dir` is negative (text carets only with `text_only`).
	pub fn find_from(rp: &ResolvedPos, dir: i8, text_only: bool) -> Option<Self> {
		if rp.parent().inline_content() {
			return Some(Self::cursor_at(rp.pos()));
		}
		if let Some(s) =
			find_selection_in(rp.parent(), rp.pos(), rp.index(rp.depth()), dir, text_only)
		{
			return Some(s);
		}
		for depth in (0..rp.depth()).rev() {
			let found = if dir < 0 {
				find_selection_in(rp.node(depth), rp.before(depth + 1), rp.index(depth), dir, text_only)
			} else {
				find_selection_in(
					rp.node(depth),
					rp.after(depth + 1),
					rp.index(depth) + 1,
					dir,
					text_only,
				)
			};
			if found.is_some() {
				return found;
			}
		}
		None
	}

	/// The valid selection nearest `rp`, searching forward first (back
	/// first with a negative `bias`); everything when there is none.
	pub fn near(rp: &ResolvedPos, bias: i8) -> Self {
		Self::find_from(rp, bias, false)
			.or_else(|| Self::find_from(rp, -bias, false))
			.unwrap_or_else(|| Self::all(rp.doc()))
	}

	/// The first caret or selectable leaf in `doc`.
	pub fn at_start(doc: &Node) -> Self {
		find_selection_in(doc, 0, 0, 1, false).unwrap_or_else(|| Self::all(doc))
	}

	/// The last caret or selectable leaf in `doc`.
	pub fn at_end(doc: &Node) -> Self {
		find_selection_in(doc, doc.content().size(), doc.child_count(), -1, false)
			.unwrap_or_else(|| Self::all(doc))
	}

	/// Whether `node` can be selected as a node.
	pub fn is_selectable(node: &Node) -> bool {
		!node.is_text() && node.kind().spec().selectable
	}
}

/// The first selection inside `node` (whose content starts at `pos`, or
/// ends there when searching back) from child `index` on, in direction
/// `dir`.
fn find_selection_in(
	node: &Node,
	mut pos: usize,
	index: usize,
	dir: i8,
	text_only: bool,
) -> Option<Selection> {
	if node.inline_content() {
		return Some(Selection::cursor_at(pos));
	}
	let mut i = if dir > 0 {
		index as isize
	} else {
		index as isize - 1
	};
	while i >= 0 && (i as usize) < node.child_count() {
		let child = node.child(i as usize);
		if !child.is_atom() {
			let inner_pos = if dir > 0 { pos + 1 } else { pos - 1 };
			let inner_index = if dir < 0 { child.child_count() } else { 0 };
			if let Some(s) = find_selection_in(child, inner_pos, inner_index, dir, text_only) {
				return Some(s);
			}
		} else if !text_only && Selection::is_selectable(child) {
			let from = if dir < 0 {
				pos - child.node_size()
			} else {
				pos
			};
			return Some(Selection::Node { from, to: from + child.node_size() });
		}
		if dir > 0 {
			pos += child.node_size();
		} else {
			pos -= child.node_size();
		}
		i += isize::from(dir);
	}
	None
}

/// Puts the selection near the end of what the last step (from step
/// `start_len` on) inserted.
pub fn selection_to_insertion_end(tr: &mut Transaction, start_len: usize, bias: i8) {
	let Some(last) = tr.steps().len().checked_sub(1) else {
		return;
	};
	if last < start_len {
		return;
	}
	if !matches!(tr.steps()[last], Step::Replace(_) | Step::ReplaceAround(_)) {
		return;
	}
	let mut end = None;
	tr.mapping().maps()[last].for_each(|_, _, _, new_to| {
		if end.is_none() {
			end = Some(new_to);
		}
	});
	let Some(end) = end else {
		return;
	};
	let sel = Selection::near(&tr.doc().resolve(end), bias);
	tr.set_selection(sel);
}

/// Whether a gap cursor may sit at `rp`.
///
/// That is between blocks, with something that cannot hold a caret (a
/// leaf, an atom, an isolating node, or the edge of an isolating parent or
/// of the document) on both sides, or beside a code or HTML block at its
/// parent's edge (after one ending it, but for HTML left open, before one
/// starting it: no caret gets past it otherwise, and arrowing out of it
/// must not write a paragraph into the file), in a parent whose default
/// content is a textblock.
pub fn gap_cursor_valid(rp: &ResolvedPos) -> bool {
	let parent = rp.parent();
	if parent.inline_content() || !(code_at_edge(rp) || (closed_before(rp) && closed_after(rp))) {
		return false;
	}
	// The node spec's `allowGapCursor` override: GFM table cells hold inline
	// content directly, so a row's default content is a textblock; gap
	// cursors between rows or cells make no sense.
	if matches!(parent.kind(), NodeType::Table | NodeType::TableRow) {
		return false;
	}
	parent
		.content_match_at(rp.index(rp.depth()))
		.default_type()
		.is_some_and(|t| t.is_textblock())
}

/// The nearest valid gap cursor position from `rp` in direction `dir`
/// (`rp` itself unless `must_move`).
pub fn find_gap_cursor_from(rp: &ResolvedPos, dir: i8, mut must_move: bool) -> Option<usize> {
	let doc = rp.doc().clone();
	let mut rp = rp.clone();
	'search: loop {
		if !must_move && gap_cursor_valid(&rp) {
			return Some(rp.pos());
		}
		let mut pos = rp.pos();
		let mut next;
		// Scan up from this position.
		let mut d = rp.depth();
		loop {
			let parent = rp.node(d);
			let has_next = if dir > 0 {
				rp.index_after(d) < parent.child_count()
			} else {
				rp.index(d) > 0
			};
			if has_next {
				next = parent
					.child(if dir > 0 {
						rp.index_after(d)
					} else {
						rp.index(d) - 1
					})
					.clone();
				break;
			}
			if d == 0 {
				return None;
			}
			pos = step(pos, dir);
			let cur = doc.resolve(pos);
			if gap_cursor_valid(&cur) {
				return Some(cur.pos());
			}
			d -= 1;
		}
		// Then down into the next node.
		loop {
			let inside = if dir > 0 {
				next.first_child().cloned()
			} else {
				next.last_child().cloned()
			};
			let Some(inside) = inside else {
				if next.is_atom() && !next.is_text() && !Selection::is_selectable(&next) {
					let size = next.node_size();
					rp = doc.resolve(if dir > 0 { pos + size } else { pos - size });
					must_move = false;
					continue 'search;
				}
				break;
			};
			next = inside;
			pos = step(pos, dir);
			let cur = doc.resolve(pos);
			if gap_cursor_valid(&cur) {
				return Some(cur.pos());
			}
		}
		return None;
	}
}

/// `pos` moved one token in direction `dir`.
const fn step(pos: usize, dir: i8) -> usize {
	if dir > 0 { pos + 1 } else { pos - 1 }
}

/// Whether `rp` is between a code or HTML block and its parent's edge:
/// after the parent's last child, such a block, or before its first. HTML
/// left open has nothing after it: text there would read back as its own.
fn code_at_edge(rp: &ResolvedPos) -> bool {
	let parent = rp.parent();
	let before = rp.index(rp.depth()) == 0;
	let edge = if before {
		parent.first_child()
	} else {
		parent
			.last_child()
			.filter(|_| rp.index(rp.depth()) == parent.child_count())
	};
	edge.is_some_and(|block| match block.kind() {
		NodeType::CodeBlock => true,
		NodeType::HtmlBlock => {
			before || HtmlBlock::is_closed(block.first_child().map_or("", Node::text_str))
		},
		_ => false,
	})
}

/// Whether a node of this kind needs a gap cursor beside it.
fn needs_gap(node: &Node) -> bool {
	node.is_atom() || node.kind().spec().isolating
}

/// Whether nothing caret-holding comes right before `rp`.
fn closed_before(rp: &ResolvedPos) -> bool {
	for d in (0..=rp.depth()).rev() {
		let index = rp.index(d);
		let parent = rp.node(d);
		if index == 0 {
			if parent.kind().spec().isolating {
				return true;
			}
			continue;
		}
		let mut before = parent.child(index - 1).clone();
		loop {
			if (before.child_count() == 0 && !before.inline_content()) || needs_gap(&before) {
				return true;
			}
			if before.inline_content() {
				return false;
			}
			let Some(last) = before.last_child().cloned() else {
				return true;
			};
			before = last;
		}
	}
	true
}

/// Whether nothing caret-holding comes right after `rp`.
fn closed_after(rp: &ResolvedPos) -> bool {
	for d in (0..=rp.depth()).rev() {
		let index = rp.index_after(d);
		let parent = rp.node(d);
		if index == parent.child_count() {
			if parent.kind().spec().isolating {
				return true;
			}
			continue;
		}
		let mut after = parent.child(index).clone();
		loop {
			if (after.child_count() == 0 && !after.inline_content()) || needs_gap(&after) {
				return true;
			}
			if after.inline_content() {
				return false;
			}
			let Some(first) = after.first_child().cloned() else {
				return true;
			};
			after = first;
		}
	}
	true
}
