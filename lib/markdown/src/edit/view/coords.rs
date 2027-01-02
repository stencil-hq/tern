//! Screen geometry of document positions: `prosemirror-view` `domcoords.ts`
//! (`coordsAtPos`, `posAtCoords`, `endOfTextblock`) over stencil-ui's
//! layout queries (`caret_rect`, `text_rects`, `text_position_at`,
//! `rect_now`, `hit_test`) in place of DOM ranges and
//! `caretPositionFromPoint`.

use smallvec::SmallVec;
use stencil_ui::{
	Document, NodeId, Tag, TextPos,
	gfx::{Rect, Vec2},
};

use super::desc::{DescId, Kind, Tree, is_inside, text_len};
use crate::edit::{
	commands::Dir,
	model::{Node, NodeType},
};

/// What lies under a screen point ([`super::DocView::pos_at_coords`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PosAtCoords {
	/// The nearest position.
	pub pos:    usize,
	/// The position before the innermost node the point is in, `None` at
	/// the top level.
	pub inside: Option<usize>,
}

/// Whether `node` has a box: no ancestor's `content-visibility` skips it.
fn laid_out(doc: &Document, node: NodeId) -> bool {
	!doc.ancestors(node).any(|a| doc.skips_contents(a))
}

/// A zero-width rect at the left (`left`) or right edge of `r`
/// (`flattenV`).
fn flatten_v(r: Rect, left: bool) -> Rect {
	Rect::new(if left { r.x } else { r.right() }, r.y, 0.0, r.h)
}

/// A zero-height rect at the top (`top`) or bottom edge of `r`
/// (`flattenH`).
fn flatten_h(r: Rect, top: bool) -> Rect {
	Rect::new(r.x, if top { r.y } else { r.bottom() }, r.w, 0.0)
}

/// Whether (`x`, `y`) is in `r`, give or take a pixel (`inRect`).
fn in_rect(x: f32, y: f32, r: Rect) -> bool {
	x >= r.x - 1.0 && x <= r.right() + 1.0 && y >= r.y - 1.0 && y <= r.bottom() + 1.0
}

/// Whether `node` is a hard break's element (whose box is a line ending).
fn is_break(doc: &Document, node: NodeId) -> bool {
	doc.node(node).tag() == Some(Tag::Span) && doc.has_class(node, "br")
}

/// The caret at byte `offset` of text node `node`: on the line before a
/// soft wrap with `side` < 0, else on the line after.
fn text_coords(doc: &Document, node: NodeId, offset: usize, side: i8) -> Option<Rect> {
	let caret = doc.caret_rect(TextPos::new(doc, node, offset))?;
	if side < 0 && offset > 0 {
		let stencil_ui::NodeKind::Text(text) = &doc.node(node).kind else {
			return Some(caret);
		};
		let offset = offset.min(text.len());
		let prev = stencil_textbuf::segment::prev_grapheme(text.as_str(), offset);
		let rects = doc.text_rects(TextPos::new(doc, node, prev), TextPos::new(doc, node, offset));
		if let Some(r) = rects.last()
			&& r.h > 0.0
			&& (r.y - caret.y).abs() > 0.5
		{
			return Some(Rect::new(r.right(), r.y, 0.0, r.h));
		}
	}
	Some(caret)
}

/// A selection head resolved to DOM identity, not to the previous frame's
/// coordinates. This is all an editor needs to keep across layout.
#[derive(Clone, Copy)]
pub(in crate::edit) enum Caret {
	Node(NodeId),
	Text(NodeId, usize, i8),
	Block(NodeId, bool),
	Edge(NodeId, bool),
	Unit(NodeId, bool, Option<NodeId>, Option<NodeId>),
}

impl Caret {
	/// The element (or text node) the caret is measured against.
	pub(in crate::edit) const fn node(self) -> NodeId {
		match self {
			Self::Node(n)
			| Self::Text(n, ..)
			| Self::Block(n, _)
			| Self::Edge(n, _)
			| Self::Unit(n, ..) => n,
		}
	}

	pub(in crate::edit) fn rect(self, doc: &Document) -> Option<Rect> {
		let node = self.node();
		if !doc.contains(node) || !laid_out(doc, node) {
			return None;
		}
		Some(match self {
			Self::Node(n) => doc.rect_now(n).raw(),
			Self::Text(n, offset, side) => return text_coords(doc, n, offset, side),
			Self::Block(n, top) => flatten_h(doc.rect_now(n).raw(), top),
			Self::Edge(n, left) => flatten_v(doc.rect_now(n).raw(), left),
			Self::Unit(n, left, before, after) => unit_rect(doc, n, left, before, after),
		})
	}
}

/// The screen rect of `pos` (`coordsAtPos`): a zero-width caret rect
/// spanning its line in inline content, a zero-height line between
/// blocks. `None` where nothing is laid out.
pub(super) fn coords_at_pos(
	tree: &Tree,
	root: &Node,
	doc: &Document,
	pos: usize,
	side: i8,
) -> Option<Rect> {
	caret(tree, root, doc, pos, side).rect(doc)
}

/// Resolve the head while the view's descriptions are borrowed.
pub(super) fn caret(tree: &Tree, root: &Node, doc: &Document, pos: usize, side: i8) -> Caret {
	let dp = tree.dom_from_pos(doc, tree.root, pos, if side < 0 { -1 } else { 1 });
	if doc.node(dp.node).is_text() {
		return Caret::Text(dp.node, dp.offset, side);
	}
	let kids = doc.children(dp.node);
	let offset = dp.offset;
	let resolved = root.resolve(pos - dp.atom.unwrap_or(0));
	if !resolved.parent().inline_content() {
		if dp.atom.is_none() && offset > 0 && (side < 0 || offset == kids.len()) {
			let before = kids[offset - 1];
			if !doc.node(before).is_text() {
				return Caret::Block(before, false);
			}
		}
		if dp.atom.is_none() && offset < kids.len() {
			let after = kids[offset];
			if !doc.node(after).is_text() {
				return Caret::Block(after, true);
			}
		}
		return Caret::Block(dp.node, side >= 0);
	}
	// Inline, not in a text node: `block` is the textblock's content.
	let block = tree
		.desc_at(tree.root, resolved.before(resolved.depth()))
		.and_then(|d| tree.get(d).content_dom)
		.unwrap_or(dp.node);
	// At the end of the line's content before `offset`, unless that is a
	// break.
	let after_child = || {
		let before = kids[offset - 1];
		if let Some(len) = text_len(doc, before) {
			Some(Caret::Text(before, len, 1))
		} else if tree.get_desc(before).is_some_and(|d| tree.is_mark(d)) {
			// A link's or other mark's box spans every line it wraps over: the
			// caret is at the end of what it holds.
			Some(caret(tree, root, doc, pos, -1))
		} else {
			(!is_break(doc, before)).then(|| unit_caret(tree, doc, block, before, false))
		}
	};
	if dp.atom.is_none()
		&& offset > 0
		&& (side < 0 || offset == kids.len())
		&& let Some(caret) = after_child()
	{
		return caret;
	}
	if dp.atom.is_none() && offset < kids.len() {
		let after = kids[offset];
		if text_len(doc, after).is_some() {
			return Caret::Text(after, 0, 1);
		} else if !is_break(doc, after) {
			return unit_caret(tree, doc, block, after, true);
		} else if offset > 0
			// A break's box is the line ending, not a place on the line: the
			// end of what precedes it.
			&& let Some(caret) = after_child()
		{
			return caret;
		}
	}
	Caret::Edge(dp.node, side >= 0)
}

/// The caret at the left (`left`) or right edge of inline unit `unit` (an
/// image, a formula) in textblock content `block`: at the unit's edge, as
/// tall as the line box it sits on (the caret of the text nearest it on
/// that line: the end of the text before it, else the start of the text
/// after, the trailing hack included), so a caret moving along a line
/// keeps its height beside units of any size. The unit's own edge when no
/// text shares its line.
fn unit_caret(tree: &Tree, doc: &Document, block: NodeId, unit: NodeId, left: bool) -> Caret {
	/// The last text node before `unit` and the first after it, in
	/// document order under `node`: the line's own text, directly in the
	/// block or in marks (not text inside units, which lays out apart).
	fn around(
		tree: &Tree,
		doc: &Document,
		node: NodeId,
		unit: NodeId,
		passed: &mut bool,
		out: &mut (Option<NodeId>, Option<NodeId>),
	) {
		for &child in doc.children(node) {
			if out.1.is_some() {
				return;
			}
			if child == unit {
				*passed = true;
			} else if doc.node(child).is_text() {
				if *passed {
					out.1 = Some(child);
				} else {
					out.0 = Some(child);
				}
			} else if tree.get_desc(child).is_some_and(|d| tree.is_mark(d)) {
				around(tree, doc, child, unit, passed, out);
			}
		}
	}
	let mut near = (None, None);
	around(tree, doc, block, unit, &mut false, &mut near);
	Caret::Unit(unit, left, near.0, near.1)
}

fn unit_rect(
	doc: &Document,
	unit: NodeId,
	left: bool,
	before: Option<NodeId>,
	after: Option<NodeId>,
) -> Rect {
	let rect = doc.rect_now(unit).raw();
	let edge = flatten_v(rect, left);
	let before = before
		.filter(|&t| doc.contains(t))
		.and_then(|t| doc.caret_rect(TextPos::new(doc, t, text_len(doc, t).unwrap_or(0))));
	let after = after
		.filter(|&t| doc.contains(t))
		.and_then(|t| doc.caret_rect(TextPos::new(doc, t, 0)));
	let level = |l: &Rect| l.y < rect.bottom() && l.bottom() > rect.y;
	match before.filter(level).or_else(|| after.filter(level)) {
		Some(l) => Rect::new(edge.x, l.y, 0.0, l.h),
		None => edge,
	}
}

/// The position nearest viewport point (`x`, `y`) and the node it is in
/// (`posAtCoords`); `None` outside the view.
pub(super) fn pos_at_coords(
	tree: &Tree,
	doc: &Document,
	root_dom: NodeId,
	x: f32,
	y: f32,
) -> Option<PosAtCoords> {
	let hit = doc
		.hit_test(x, y)
		.map(|n| {
			if doc.node(n).is_text() {
				doc.parent(n).unwrap_or(n)
			} else {
				n
			}
		})
		.filter(|&n| is_inside(doc, n, root_dom));
	let elt = if let Some(e) = hit {
		e
	} else {
		if !in_rect(x, y, doc.rect_now(root_dom).raw()) {
			return None;
		}
		element_from_point(doc, root_dom, x, y)
	};
	let elt = target_kludge(doc, elt, x);
	// Over a unit (an image, a formula, a figure; within a pixel of its
	// box) the caret is its nearer edge: `caretPositionFromPoint` gives a
	// position beside it, where stencil-ui's text hit gives the nearest
	// text.
	let unit = |n: NodeId| {
		tree.nearest_desc(doc, n, true).is_some_and(|d| {
			d != tree.root
				&& tree.dom_atom(d)
				&& tree
					.node(d)
					.is_some_and(|n| n.kind() != NodeType::HardBreak)
		})
	};
	let inner = element_from_point(doc, elt, x, y);
	let caret = if unit(elt) || unit(inner) {
		let at = if unit(elt) { elt } else { inner };
		Some(TextPos::new(doc, at, 0))
	} else {
		doc.text_position_at(Vec2::new(x, y))
			.filter(|tp| is_inside(doc, tp.node, root_dom))
	};
	let pos = if caret.is_some_and(|tp| unit(tp.node)) {
		None
	} else {
		unit_on_line(tree, doc, elt, x, y)
	};
	let pos = pos
		.or_else(|| caret.and_then(|tp| pos_from_caret(tree, doc, tp.node, tp.offset, x, y)))
		.or_else(|| pos_from_element(tree, doc, elt, x, y))?;
	let inside = tree
		.nearest_desc(doc, elt, true)
		.filter(|&d| d != tree.root)
		.map(|d| tree.pos_before(d));
	Some(PosAtCoords { pos, inside })
}

/// The nearer edge of the inline unit of `elt`'s textblock that (`x`,
/// `y`) is level with: within a pixel of its box across, anywhere in the
/// line box it sits on (the caret's extent beside it, [`unit_caret`])
/// down. A unit shorter than its line takes the clicks above and below it
/// on that line, as the caret drawn beside it spans the line.
fn unit_on_line(tree: &Tree, doc: &Document, elt: NodeId, x: f32, y: f32) -> Option<usize> {
	/// The first unit under `id` (in marks) the point is level with.
	fn find(
		tree: &Tree,
		doc: &Document,
		block: NodeId,
		id: DescId,
		x: f32,
		y: f32,
	) -> Option<usize> {
		for &c in &tree.get(id).children {
			if tree.is_mark(c) {
				if let Some(pos) = find(tree, doc, block, c, x, y) {
					return Some(pos);
				}
				continue;
			}
			let is_unit = tree.dom_atom(c)
				&& tree
					.node(c)
					.is_some_and(|n| n.kind() != NodeType::HardBreak);
			if !is_unit {
				continue;
			}
			let dom = tree.get(c).dom;
			let rect = doc.rect_now(dom).raw();
			let line = unit_caret(tree, doc, block, dom, true).rect(doc)?;
			if in_rect(x, y, Rect::new(rect.x, line.y, rect.w, line.h)) {
				return Some(if x < rect.x + rect.w / 2.0 {
					tree.pos_before(c)
				} else {
					tree.pos_after(c)
				});
			}
		}
		None
	}
	let desc = tree.nearest_desc(doc, elt, true)?;
	if !tree.node(desc).is_some_and(Node::is_textblock) {
		return None;
	}
	let block = tree.get(desc).content_dom?;
	find(tree, doc, block, desc, x, y)
}

/// The innermost element under `element` whose box holds (`x`, `y`)
/// (`elementFromPoint`).
fn element_from_point(doc: &Document, element: NodeId, x: f32, y: f32) -> NodeId {
	for &child in doc.children(element) {
		if doc.node(child).is_text() || !laid_out(doc, child) {
			continue;
		}
		if in_rect(x, y, doc.rect_now(child).raw()) {
			return element_from_point(doc, child, x, y);
		}
	}
	element
}

/// A list item's own element when the point is left of the item's
/// content (over its marker) (`targetKludge`).
fn target_kludge(doc: &Document, dom: NodeId, x: f32) -> NodeId {
	match doc.parent(dom) {
		Some(p) if doc.node(p).tag() == Some(Tag::Li) && x < doc.rect_now(dom).raw().x => p,
		_ => dom,
	}
}

/// The position of caret (`node`, `offset`) at (`x`, `y`)
/// (`posFromCaret`): before or after a block the point is outside of (the
/// innermost one horizontally, any vertically), the nearer edge of a leaf
/// it is in, else the caret's own position.
fn pos_from_caret(
	tree: &Tree,
	doc: &Document,
	node: NodeId,
	offset: usize,
	x: f32,
	y: f32,
) -> Option<usize> {
	let mut outside = None;
	let mut saw_block = false;
	let mut cur = node;
	loop {
		let desc = tree.nearest_desc(doc, cur, true)?;
		if desc == tree.root {
			break;
		}
		let d = tree.get(desc);
		let n = tree.node(desc)?;
		if !doc.node(d.dom).is_text() && (n.is_block() || d.content_dom.is_none()) {
			let rect = doc.rect_now(d.dom).raw();
			if rect.w > 0.0 || rect.h > 0.0 {
				let tag = doc.node(d.dom).tag();
				if n.is_block() && !matches!(tag, Some(Tag::Tr | Tag::Tbody | Tag::Thead)) {
					if (!saw_block && rect.x > x) || rect.y > y {
						outside = Some(tree.pos_before(desc));
					} else if (!saw_block && rect.right() < x) || rect.bottom() < y {
						outside = Some(tree.pos_after(desc));
					}
					saw_block = true;
				}
				if d.content_dom.is_none() && outside.is_none() && !n.is_text() {
					let before = if n.is_block() {
						y < rect.y + rect.h / 2.0
					} else {
						x < rect.x + rect.w / 2.0
					};
					return Some(if before {
						tree.pos_before(desc)
					} else {
						tree.pos_after(desc)
					});
				}
			}
		}
		cur = doc.parent(d.dom)?;
	}
	outside.or_else(|| tree.pos_from_dom(doc, node, offset, -1))
}

/// The position nearest (`x`, `y`) inside `elt` when no text is near
/// (`posFromElement`).
fn pos_from_element(tree: &Tree, doc: &Document, elt: NodeId, x: f32, y: f32) -> Option<usize> {
	let (node, offset) = find_offset_in_node(doc, elt, x, y);
	let mut bias = -1;
	if !doc.node(node).is_text() && doc.children(node).is_empty() {
		let r = doc.rect_now(node).raw();
		if r.w > 0.0 && x > r.x + r.w / 2.0 {
			bias = 1;
		}
	}
	tree.pos_from_dom(doc, node, offset, bias)
}

/// The boxes of child `child`: its text's line rects, or its border box.
fn child_rects(doc: &Document, child: NodeId) -> SmallVec<[Rect; 4]> {
	match text_len(doc, child) {
		Some(len) => doc.text_rects(TextPos::new(doc, child, 0), TextPos::new(doc, child, len)),
		None => SmallVec::from_elem(doc.rect_now(child).raw(), 1),
	}
}

/// The DOM position nearest (`x`, `y`) among `node`'s children: the
/// closest child on the point's row, else the first below it
/// (`findOffsetInNode`).
fn find_offset_in_node(doc: &Document, node: NodeId, x: f32, y: f32) -> (NodeId, usize) {
	let mut closest: Option<NodeId> = None;
	let mut dx_closest = f32::MAX;
	let mut coords_closest = Vec2::new(x, y);
	let mut offset = 0;
	let (mut row_top, mut row_bot) = (y, y);
	let mut first_below: Option<(NodeId, Vec2)> = None;
	for (child_index, &child) in doc.children(node).iter().enumerate() {
		if doc.node(child).pseudo.is_some() || !laid_out(doc, child) {
			continue;
		}
		let is_text = doc.node(child).is_text();
		for rect in child_rects(doc, child) {
			if rect.y <= row_bot && rect.bottom() >= row_top {
				row_bot = row_bot.max(rect.bottom());
				row_top = row_top.min(rect.y);
				let dx = if rect.x > x {
					rect.x - x
				} else if rect.right() < x {
					x - rect.right()
				} else {
					0.0
				};
				if dx < dx_closest {
					closest = Some(child);
					dx_closest = dx;
					coords_closest = if dx > 0.0 && is_text {
						Vec2::new(
							if rect.right() < x {
								rect.right()
							} else {
								rect.x
							},
							y,
						)
					} else {
						Vec2::new(x, y)
					};
					if !is_text && dx > 0.0 {
						offset = child_index + usize::from(x >= rect.x + rect.w / 2.0);
					}
					continue;
				}
			} else if rect.y > y && first_below.is_none() && rect.x <= x && rect.right() >= x {
				first_below = Some((child, Vec2::new(x.clamp(rect.x, rect.right()), rect.y)));
			}
			if closest.is_none()
				&& ((x >= rect.right() && y >= rect.y) || (x >= rect.x && y >= rect.bottom()))
			{
				offset = child_index + 1;
			}
		}
	}
	if closest.is_none()
		&& let Some((child, coords)) = first_below
	{
		closest = Some(child);
		coords_closest = coords;
		dx_closest = 0.0;
	}
	match closest {
		Some(c) if doc.node(c).is_text() => find_offset_in_text(doc, c, coords_closest),
		Some(c) if dx_closest == 0.0 => {
			find_offset_in_node(doc, c, coords_closest.x, coords_closest.y)
		},
		_ => (node, offset),
	}
}

/// The offset in text node `node` nearest `coords`, by its characters'
/// boxes (`findOffsetInText`).
fn find_offset_in_text(doc: &Document, node: NodeId, at: Vec2) -> (NodeId, usize) {
	let stencil_ui::NodeKind::Text(text) = &doc.node(node).kind else {
		return (node, 0);
	};
	for (i, c) in text.char_indices() {
		let end = i + c.len_utf8();
		let rects = doc.text_rects(TextPos::new(doc, node, i), TextPos::new(doc, node, end));
		let Some(&r) = rects.last() else {
			continue;
		};
		if r.h <= 0.0 {
			continue;
		}
		if in_rect(at.x, at.y, r) {
			return (node, if at.x >= r.x + r.w / 2.0 { end } else { i });
		}
	}
	(node, 0)
}

/// Whether motion from `pos`, shown on `side` of a soft wrap, in `dir`
/// leaves its textblock (`endOfTextblock`): vertically when no line of the
/// block lies that way (by layout), horizontally at the block's start or
/// end.
pub(super) fn end_of_textblock(
	tree: &Tree,
	root: &Node,
	doc: &Document,
	(pos, side): (usize, i8),
	dir: Dir,
) -> bool {
	let up = match dir {
		Dir::Up => true,
		Dir::Down => false,
		_ => {
			let r = root.resolve(pos);
			let parent = r.parent();
			if !parent.is_textblock() {
				return false;
			}
			let offset = pos - r.start(r.depth());
			return match dir {
				Dir::Left | Dir::Backward => offset == 0,
				_ => offset == parent.content().size(),
			};
		},
	};
	let Some(coords) = coords_at_pos(tree, root, doc, pos, side) else {
		return true;
	};
	let mut dom = tree
		.dom_from_pos(doc, tree.root, pos, if up { -1 } else { 1 })
		.node;
	while let Some(n) = tree.nearest_desc(doc, dom, true) {
		let d = tree.get(n);
		if tree.node(n).is_some_and(Node::is_block) {
			dom = d.content_dom.unwrap_or(d.dom);
			break;
		}
		match doc.parent(d.dom) {
			Some(p) => dom = p,
			None => break,
		}
	}
	let mut boxes = Vec::new();
	line_boxes(tree, doc, dom, &mut boxes);
	!boxes.iter().any(|b| {
		b.bottom() > b.y + 1.0
			&& if up {
				coords.y - b.y > (b.bottom() - coords.y) * 2.0
			} else {
				b.bottom() - coords.bottom() > (coords.bottom() - b.y) * 2.0
			}
	})
}

/// The boxes of `dom`'s children: text line rects, atoms' and blocks'
/// border boxes, inline wrappers by what they hold.
fn line_boxes(tree: &Tree, doc: &Document, dom: NodeId, out: &mut Vec<Rect>) {
	for &child in doc.children(dom) {
		if doc.node(child).pseudo.is_some() {
			continue;
		}
		if doc.node(child).is_text() {
			out.extend(child_rects(doc, child));
			continue;
		}
		let unit = tree
			.get_desc(child)
			.is_some_and(|d| tree.dom_atom(d) || tree.node(d).is_some_and(Node::is_block));
		if unit {
			out.push(doc.rect_now(child).raw());
		} else {
			line_boxes(tree, doc, child, out);
		}
	}
}

/// The rects covering `from..to` (viewport px) in the laid-out sections:
/// per textblock its text's line rects, units (atoms, figures) whole, an
/// empty textblock a narrow mark at its start.
pub(super) fn selection_rects(
	tree: &Tree,
	root: &Node,
	doc: &Document,
	from: usize,
	to: usize,
	out: &mut Vec<Rect>,
) {
	if from >= to {
		return;
	}
	let top = tree.get(tree.root);
	let (start, _) = root.content().find_index(from.min(root.content().size()));
	let mut pos = root.content().offset(start);
	for &child in top.children.iter().skip(start) {
		if pos >= to {
			break;
		}
		let size = tree.size(child);
		let dom = tree.get(child).dom;
		if laid_out(doc, dom) {
			block_rects(tree, doc, child, pos, from, to, out);
		}
		pos += size;
	}
}

/// [`selection_rects`] inside description `id`, which starts at `pos`.
fn block_rects(
	tree: &Tree,
	doc: &Document,
	id: DescId,
	pos: usize,
	from: usize,
	to: usize,
	out: &mut Vec<Rect>,
) {
	let end = pos + tree.size(id);
	if end <= from || pos >= to {
		return;
	}
	let d = tree.get(id);
	let Some(node) = tree.node(id) else {
		return;
	};
	if tree.dom_atom(id) {
		if from <= pos && end <= to {
			out.push(doc.rect_now(d.dom).raw());
		}
		return;
	}
	if node.is_textblock() {
		let start = pos + 1;
		if node.content().size() == 0 {
			if from <= start
				&& start < to
				&& let Some(&hack) = d.children.first()
				&& let Some(r) = doc.caret_rect(TextPos::new(doc, tree.get(hack).dom, 0))
			{
				out.push(Rect::new(r.x, r.y, 6.0, r.h));
			}
			return;
		}
		let mut run: Option<(TextPos, TextPos)> = None;
		inline_rects(tree, doc, &d.children, start, from, to, &mut run, out);
		if let Some((a, b)) = run {
			out.extend(doc.text_rects(a, b));
		}
		return;
	}
	let mut at = pos + tree.border(id);
	for &c in &d.children {
		block_rects(tree, doc, c, at, from, to, out);
		at += tree.size(c);
	}
}

/// The inline descriptions `children` (starting at `pos`) of a textblock:
/// covered text extends `run`, covered atoms end it and add their boxes.
#[allow(clippy::too_many_arguments, reason = "one walk's state")]
fn inline_rects(
	tree: &Tree,
	doc: &Document,
	children: &[DescId],
	mut pos: usize,
	from: usize,
	to: usize,
	run: &mut Option<(TextPos, TextPos)>,
	out: &mut Vec<Rect>,
) {
	for &c in children {
		let size = tree.size(c);
		let end = pos + size;
		let d = tree.get(c);
		match &d.kind {
			Kind::Mark(_) => inline_rects(tree, doc, &d.children, pos, from, to, run, out),
			Kind::Node { node, .. } if node.is_text() => {
				if end > from && pos < to {
					let a = TextPos::new(doc, d.node_dom, from.max(pos) - pos);
					let b = TextPos::new(doc, d.node_dom, to.min(end) - pos);
					match run {
						Some((_, last)) => *last = b,
						None => *run = Some((a, b)),
					}
				}
			},
			Kind::Node { .. } => {
				if from <= pos && end <= to && size > 0 {
					if let Some((a, b)) = run.take() {
						out.extend(doc.text_rects(a, b));
					}
					if !is_break(doc, d.dom) {
						out.push(doc.rect_now(d.dom).raw());
					}
				}
			},
			Kind::Hack => {},
		}
		pos = end;
	}
}
