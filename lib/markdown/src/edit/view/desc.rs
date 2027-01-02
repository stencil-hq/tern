//! View descriptions: the `ViewDesc` tree of `prosemirror-view`
//! (`viewdesc.ts`), the map between document nodes and the stencil-ui nodes
//! drawing them.
//!
//! Every node of the document has a description holding the element (or
//! text node) that draws it and, for nodes with content, the element its
//! children draw into. Marks are descriptions too, wrapping the inline
//! descriptions they cover; a textblock whose last child is not text ends
//! with a zero-width text node (the trailing `<br>` hack of
//! `prosemirror-view`). The position mapping (`posFromDOM`, `domFromPos`,
//! `descAt`) walks this tree.

use std::rc::Rc;

use stencil_color::Rgba8;
use stencil_hash::HashMap;
use stencil_ui::{Document, NodeId, NodeKind};

use crate::edit::model::{Mark, Node};

/// A description's index in [`Tree`].
pub(super) type DescId = u32;

/// How stale a description is (`ViewDesc.dirty` levels).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Dirty {
	/// Current.
	Not,
	/// Its children must be drawn again (a descendant is dirty).
	Content,
	/// It must be drawn again.
	Node,
}

/// What a description stands for.
pub(super) enum Kind {
	/// A node: a block, an inline leaf or (a piece of) text.
	Node {
		/// The node (for highlighted code, the piece of a text node).
		node:   Node,
		/// The host drew it ([`super::NodeViews::render`]).
		custom: bool,
		/// A text piece's decoration (a highlight, a swatch, a pill).
		class:  Option<Rc<Deco>>,
	},
	/// A mark around inline descriptions.
	Mark(Mark),
	/// The zero-width text ending a textblock whose last child is not text.
	Hack,
}

/// What a piece of text draws inside: a `span` with these classes, its
/// text after a leading mark (inline decorations, as `iterDeco` splits
/// text nodes for them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Deco {
	/// Space-separated classes of the wrapping `span` (a highlight's
	/// class, `swatch`, `sev high`).
	pub classes: Rc<str>,
	/// What comes before the text.
	pub lead:    Lead,
}

/// The mark a decorated piece of text starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lead {
	/// Nothing.
	None,
	/// A color chip (`span.chip`, its background the color): a swatch.
	Chip(Rgba8),
	/// A severity pill's dot (`i`).
	Dot,
}

/// One description.
pub(super) struct Desc {
	/// What it stands for.
	pub kind:        Kind,
	/// Its parent (none for the document).
	pub parent:      Option<DescId>,
	/// Its children, in document order.
	pub children:    Vec<DescId>,
	/// The outermost DOM node drawing it.
	pub dom:         NodeId,
	/// Where its children draw (none for leaves and atoms).
	pub content_dom: Option<NodeId>,
	/// The text node of text (inside `dom` when highlighted), else `dom`.
	pub node_dom:    NodeId,
	/// How stale it is.
	pub dirty:       Dirty,
}

/// Where a document position is in the DOM (the `domFromPos`
/// result).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DomPos {
	/// A text node (`offset` in bytes of its text) or an element (`offset`
	/// a child index, counting every child the element has).
	pub node:   NodeId,
	/// The offset in `node`.
	pub offset: usize,
	/// For a position inside a node drawn as one unit (no content element):
	/// how far past that node's start the position is, plus one; `node` is
	/// then the unit's element.
	pub atom:   Option<usize>,
}

/// The description tree and the index from DOM nodes back to it.
pub(super) struct Tree {
	/// The descriptions (`None`: free).
	slots:      Vec<Option<Desc>>,
	/// Free slots.
	free:       Vec<DescId>,
	/// Slots destroyed since the last [`Self::release`].
	dead:       Vec<DescId>,
	/// The description of each DOM node that draws one (outer and text
	/// nodes).
	pub by_dom: HashMap<NodeId, DescId>,
	/// The document's description.
	pub root:   DescId,
	/// Custom views destroyed since the host last heard of them.
	pub gone:   Vec<NodeId>,
}

impl Tree {
	/// A tree of just the document's description.
	pub fn new(doc: Node, dom: NodeId) -> Self {
		let mut tree = Self {
			slots:  Vec::new(),
			free:   Vec::new(),
			dead:   Vec::new(),
			by_dom: HashMap::default(),
			root:   0,
			gone:   Vec::new(),
		};
		tree.root = tree.add(Desc {
			kind: Kind::Node { node: doc, custom: false, class: None },
			parent: None,
			children: Vec::new(),
			dom,
			content_dom: Some(dom),
			node_dom: dom,
			dirty: Dirty::Not,
		});
		tree
	}

	/// Stores `desc` and indexes its DOM nodes.
	pub fn add(&mut self, desc: Desc) -> DescId {
		let (dom, node_dom) = (desc.dom, desc.node_dom);
		let id = if let Some(id) = self.free.pop() {
			self.slots[id as usize] = Some(desc);
			id
		} else {
			self.slots.push(Some(desc));
			DescId::try_from(self.slots.len() - 1).unwrap_or(DescId::MAX)
		};
		self.by_dom.insert(dom, id);
		self.by_dom.insert(node_dom, id);
		id
	}

	/// Description `id`.
	pub fn get(&self, id: DescId) -> &Desc {
		self.slots[id as usize]
			.as_ref()
			.unwrap_or_else(|| panic!("view description {id} was destroyed"))
	}

	/// Description `id`, mutably.
	pub fn get_mut(&mut self, id: DescId) -> &mut Desc {
		self.slots[id as usize]
			.as_mut()
			.unwrap_or_else(|| panic!("view description {id} was destroyed"))
	}

	/// Whether `id` is a live description (not destroyed).
	pub fn alive(&self, id: DescId) -> bool {
		self.slots.get(id as usize).is_some_and(Option::is_some)
	}

	/// Makes the slots of descriptions destroyed so far reusable. Until
	/// then a destroyed id stays dead ([`Self::alive`]), so references an
	/// update still holds (pre-matched descriptions) never see another
	/// description in its place.
	pub fn release(&mut self) {
		self.free.append(&mut self.dead);
	}

	/// Frees `id` and its descendants (their DOM stays until the drawing
	/// pass removes it; a custom view is reported in [`Self::gone`]); their
	/// slots are reused after [`Self::release`].
	pub fn destroy(&mut self, id: DescId) {
		let mut stack = vec![id];
		while let Some(id) = stack.pop() {
			let Some(desc) = self.slots[id as usize].take() else {
				continue;
			};
			for dom in [desc.dom, desc.node_dom] {
				if self.by_dom.get(&dom) == Some(&id) {
					self.by_dom.remove(&dom);
				}
			}
			if let Kind::Node { custom: true, .. } = desc.kind {
				self.gone.push(desc.dom);
			}
			stack.extend(desc.children);
			self.dead.push(id);
		}
	}

	/// The node `id` draws, if it draws one.
	pub fn node(&self, id: DescId) -> Option<&Node> {
		match &self.get(id).kind {
			Kind::Node { node, .. } => Some(node),
			_ => None,
		}
	}

	/// Whether `id` draws text.
	pub fn is_text(&self, id: DescId) -> bool {
		self.node(id).is_some_and(Node::is_text)
	}

	/// Whether `id` is a mark.
	pub fn is_mark(&self, id: DescId) -> bool {
		matches!(self.get(id).kind, Kind::Mark(_))
	}

	/// Whether `id` is the trailing hack.
	pub fn is_hack(&self, id: DescId) -> bool {
		matches!(self.get(id).kind, Kind::Hack)
	}

	/// The positions `id` covers.
	pub fn size(&self, id: DescId) -> usize {
		let desc = self.get(id);
		match &desc.kind {
			Kind::Node { node, .. } => node.node_size(),
			Kind::Mark(_) => desc.children.iter().map(|&c| self.size(c)).sum(),
			Kind::Hack => 0,
		}
	}

	/// The tokens of its start and end (1 for nodes with content).
	pub fn border(&self, id: DescId) -> usize {
		match &self.get(id).kind {
			Kind::Node { node, .. } => usize::from(!node.is_leaf()),
			_ => 0,
		}
	}

	/// Whether the DOM draws it as one unit: positions inside it are its
	/// edges (`domAtom`): atoms, and nodes the host drew without a content
	/// element.
	pub fn dom_atom(&self, id: DescId) -> bool {
		let desc = self.get(id);
		match &desc.kind {
			Kind::Node { node, .. } => {
				!node.is_text() && (node.is_atom() || desc.content_dom.is_none())
			},
			Kind::Mark(_) => false,
			Kind::Hack => true,
		}
	}

	/// The position before `child` of `parent`.
	pub fn pos_before_child(&self, parent: DescId, child: DescId) -> usize {
		let mut pos = self.pos_at_start(parent);
		let desc = self.get(parent);
		// Block content maps child for child: the fragment knows offsets.
		if let Kind::Node { node, .. } = &desc.kind
			&& !node.inline_content()
			&& desc.children.len() == node.child_count()
			&& let Some(i) = desc.children.iter().position(|&c| c == child)
		{
			return pos + node.content().offset(i);
		}
		for &c in &desc.children {
			if c == child {
				return pos;
			}
			pos += self.size(c);
		}
		pos
	}

	/// The position before `id`.
	pub fn pos_before(&self, id: DescId) -> usize {
		self
			.get(id)
			.parent
			.map_or_default(|p| self.pos_before_child(p, id))
	}

	/// The position after `id`.
	pub fn pos_after(&self, id: DescId) -> usize {
		self.pos_before(id) + self.size(id)
	}

	/// The position at the start of `id`'s content.
	pub fn pos_at_start(&self, id: DescId) -> usize {
		self
			.get(id)
			.parent
			.map_or_default(|p| self.pos_before_child(p, id) + self.border(id))
	}

	/// The position at the end of `id`'s content.
	pub fn pos_at_end(&self, id: DescId) -> usize {
		self.pos_at_start(id) + self.size(id) - 2 * self.border(id)
	}

	/// The description drawing the node after `pos` (relative to `id`'s
	/// content), if any (`descAt`).
	pub fn desc_at(&self, id: DescId, pos: usize) -> Option<DescId> {
		let desc = self.get(id);
		// Block content maps child for child: the fragment finds the child.
		let (first, mut offset) = match &desc.kind {
			Kind::Node { node, .. }
				if !node.inline_content() && desc.children.len() == node.child_count() =>
			{
				node.content().find_index(pos.min(node.content().size()))
			},
			_ => (0, 0),
		};
		for &child in &desc.children[first..] {
			let end = offset + self.size(child);
			if offset == pos && end != offset {
				let mut child = child;
				while self.border(child) == 0 && !self.get(child).children.is_empty() {
					match self
						.get(child)
						.children
						.iter()
						.copied()
						.find(|&c| self.size(c) > 0)
					{
						Some(inner) => child = inner,
						None => break,
					}
				}
				return Some(child);
			}
			if pos < end {
				return self.desc_at(child, pos - offset - self.border(child));
			}
			offset = end;
		}
		None
	}

	/// Where position `pos` (relative to `id`'s content) is in the DOM:
	/// `side` < 0 prefers the DOM before it, > 0 after (`domFromPos`).
	pub fn dom_from_pos(&self, doc: &Document, id: DescId, pos: usize, side: i8) -> DomPos {
		let desc = self.get(id);
		if self.is_text(id) {
			return DomPos { node: desc.node_dom, offset: pos, atom: None };
		}
		let Some(content) = desc.content_dom else {
			return DomPos { node: desc.dom, offset: 0, atom: Some(pos + 1) };
		};
		let children = &desc.children;
		let (mut i, mut offset, mut cur) = (0, 0, 0);
		while i < children.len() {
			let child = children[i];
			let end = cur + self.size(child);
			if end > pos || self.is_hack(child) {
				offset = pos - cur;
				break;
			}
			cur = end;
			i += 1;
		}
		if offset > 0 {
			let child = children[i];
			return self.dom_from_pos(doc, child, offset - self.border(child), side);
		}
		// Every child draws inside this description's content, so the
		// scan towards a usable DOM node stops at the first neighbour.
		if side <= 0 {
			let prev = i.checked_sub(1).map(|k| children[k]);
			if let Some(prev) = prev {
				if side != 0 && self.border(prev) == 0 && !self.dom_atom(prev) {
					return self.dom_from_pos(doc, prev, self.size(prev), side);
				}
				return after_node(doc, self.get(prev).dom, content);
			}
			match children.get(i) {
				Some(&next) => before_node(doc, self.get(next).dom, content),
				None => DomPos { node: content, offset: 0, atom: None },
			}
		} else {
			let next = children.get(i).copied();
			if let Some(next) = next {
				if self.border(next) == 0 && !self.dom_atom(next) {
					return self.dom_from_pos(doc, next, 0, side);
				}
				return before_node(doc, self.get(next).dom, content);
			}
			match i.checked_sub(1).map(|k| children[k]) {
				Some(prev) => after_node(doc, self.get(prev).dom, content),
				None => DomPos { node: content, offset: doc.children(content).len(), atom: None },
			}
		}
	}

	/// The description of `dom` (its own; none for DOM no description
	/// owns directly).
	pub fn get_desc(&self, dom: NodeId) -> Option<DescId> {
		self.by_dom.get(&dom).copied()
	}

	/// The nearest description drawing `dom` or an ancestor of it
	/// (`nearestDesc`); `only_nodes` skips marks and the hack.
	pub fn nearest_desc(&self, doc: &Document, dom: NodeId, only_nodes: bool) -> Option<DescId> {
		let mut first = true;
		let mut cur = Some(dom);
		while let Some(n) = cur {
			if let Some(id) = self.get_desc(n)
				&& (!only_nodes || self.node(id).is_some())
			{
				// Outside a node's own DOM (a node view's extra elements) it
				// does not count at the first step.
				let desc = self.get(id);
				if first && !is_inside(doc, dom, desc.node_dom) && !is_inside(doc, dom, desc.dom) {
					first = false;
				} else {
					return Some(id);
				}
			}
			cur = doc.parent(n);
		}
		None
	}

	/// The document position of DOM position (`dom`, `offset`): `bias` < 0
	/// prefers the position before it at boundaries (`posFromDOM`).
	pub fn pos_from_dom(
		&self,
		doc: &Document,
		dom: NodeId,
		offset: usize,
		bias: i8,
	) -> Option<usize> {
		let mut scan = Some(dom);
		while let Some(n) = scan {
			if let Some(id) = self.get_desc(n) {
				return Some(self.local_pos_from_dom(doc, id, dom, offset, bias));
			}
			scan = doc.parent(n);
		}
		None
	}

	/// [`Self::pos_from_dom`] for a DOM position inside `id`
	/// (`localPosFromDOM`).
	fn local_pos_from_dom(
		&self,
		doc: &Document,
		id: DescId,
		dom: NodeId,
		offset: usize,
		bias: i8,
	) -> usize {
		let desc = self.get(id);
		if self.is_text(id) && dom == desc.node_dom {
			return self.pos_at_start(id) + offset.min(self.size(id));
		}
		// In the content: the child description around the position.
		if let Some(content) = desc.content_dom
			&& is_inside(doc, dom, content)
		{
			let (container, index) = self.container_point(doc, id, dom, offset, bias);
			let kids = doc.children(container);
			let before = kids[..index.min(kids.len())]
				.iter()
				.rev()
				.find_map(|&n| self.child_of(id, n));
			let after = kids
				.get(index..)
				.unwrap_or(&[])
				.iter()
				.find_map(|&n| self.child_of(id, n));
			return match (bias < 0, before, after) {
				(true, Some(b), _) | (false, Some(b), None) => self.pos_after(b),
				(_, _, Some(a)) => self.pos_before(a),
				(_, None, None) if bias < 0 => self.pos_at_start(id),
				_ => self.pos_at_end(id),
			};
		}
		// Elsewhere in its DOM (a task box, a code block's head): before or
		// after its content by document order, else by the bias.
		let mut at_end = None;
		if let Some(content) = desc.content_dom {
			if dom == desc.dom {
				let holder = child_under(doc, dom, content);
				at_end = holder.map(|h| offset > index_in(doc, h));
			} else if content != desc.dom {
				at_end = Some(precedes(doc, content, dom));
			}
		} else if !doc.children(desc.dom).is_empty() {
			let leaf_len = text_len(doc, dom).unwrap_or_else(|| doc.children(dom).len());
			if offset == 0 && first_in(doc, dom, desc.dom) {
				at_end = Some(false);
			}
			if at_end.is_none() && offset == leaf_len && last_in(doc, dom, desc.dom) {
				at_end = Some(true);
			}
		}
		if at_end.unwrap_or(bias > 0) {
			self.pos_at_end(id)
		} else {
			self.pos_at_start(id)
		}
	}

	/// The element and child index holding DOM position (`dom`, `offset`)
	/// among the elements `id`'s children draw in: `dom` itself when it is
	/// such an element, else the boundary beside the DOM node under one
	/// that holds `dom` (before it with `bias` < 0, after it otherwise).
	fn container_point(
		&self,
		doc: &Document,
		id: DescId,
		dom: NodeId,
		offset: usize,
		bias: i8,
	) -> (NodeId, usize) {
		if self.is_container(doc, id, dom) {
			return (dom, offset);
		}
		let mut at = dom;
		while let Some(up) = doc.parent(at) {
			if self.is_container(doc, id, up) {
				let i = index_in(doc, at);
				return (up, if bias < 0 { i } else { i + 1 });
			}
			at = up;
		}
		(dom, offset)
	}

	/// Whether `dom` is an element `id`'s children draw in: its content
	/// element, or an element of its own inside that (a document section,
	/// a table's head or body).
	fn is_container(&self, doc: &Document, id: DescId, dom: NodeId) -> bool {
		let desc = self.get(id);
		let Some(content) = desc.content_dom else {
			return false;
		};
		dom == content
			|| (self.get_desc(dom).is_none()
				&& doc.parent(dom) == Some(content)
				&& !doc.node(dom).is_text())
	}

	/// The child description of `id` whose DOM is `dom`.
	fn child_of(&self, id: DescId, dom: NodeId) -> Option<DescId> {
		self
			.get_desc(dom)
			.filter(|&d| self.get(d).parent == Some(id) && self.get(d).dom == dom)
	}
}

/// The DOM position before `dom` (child of an element of `content`'s).
fn before_node(doc: &Document, dom: NodeId, content: NodeId) -> DomPos {
	match doc.parent(dom) {
		Some(p) => DomPos { node: p, offset: index_in(doc, dom), atom: None },
		None => DomPos { node: content, offset: 0, atom: None },
	}
}

/// The DOM position after `dom`.
fn after_node(doc: &Document, dom: NodeId, content: NodeId) -> DomPos {
	match doc.parent(dom) {
		Some(p) => DomPos { node: p, offset: index_in(doc, dom) + 1, atom: None },
		None => DomPos { node: content, offset: 0, atom: None },
	}
}

/// `dom`'s index among its parent's children.
pub(super) fn index_in(doc: &Document, dom: NodeId) -> usize {
	doc.parent(dom)
		.and_then(|p| doc.children(p).iter().position(|&c| c == dom))
		.unwrap_or(0)
}

/// Whether `node` is `ancestor` or inside it.
pub(super) fn is_inside(doc: &Document, node: NodeId, ancestor: NodeId) -> bool {
	doc.inclusive_ancestors(node).any(|n| n == ancestor)
}

/// The child of `parent` that is `node` or holds it.
fn child_under(doc: &Document, parent: NodeId, node: NodeId) -> Option<NodeId> {
	let mut at = node;
	loop {
		let up = doc.parent(at)?;
		if up == parent {
			return Some(at);
		}
		at = up;
	}
}

/// Whether `a` comes before `b` in document order (neither holding the
/// other).
fn precedes(doc: &Document, a: NodeId, b: NodeId) -> bool {
	let path = |n: NodeId| {
		let mut p: Vec<NodeId> = doc.inclusive_ancestors(n).collect();
		p.reverse();
		p
	};
	let (pa, pb) = (path(a), path(b));
	let shared = pa.iter().zip(&pb).take_while(|(x, y)| x == y).count();
	match (pa.get(shared), pb.get(shared)) {
		(Some(&x), Some(&y)) => index_in(doc, x) < index_in(doc, y),
		_ => false,
	}
}

/// Whether nothing precedes `dom` inside `top` (it and its ancestors up to
/// `top` are first children).
fn first_in(doc: &Document, dom: NodeId, top: NodeId) -> bool {
	let mut at = dom;
	while at != top {
		if index_in(doc, at) > 0 {
			return false;
		}
		let Some(up) = doc.parent(at) else {
			return false;
		};
		at = up;
	}
	true
}

/// Whether nothing follows `dom` inside `top`.
fn last_in(doc: &Document, dom: NodeId, top: NodeId) -> bool {
	let mut at = dom;
	while at != top {
		let Some(up) = doc.parent(at) else {
			return false;
		};
		if index_in(doc, at) + 1 < doc.children(up).len() {
			return false;
		}
		at = up;
	}
	true
}

/// The byte length of text node `dom`.
pub(super) fn text_len(doc: &Document, dom: NodeId) -> Option<usize> {
	match &doc.node(dom).kind {
		NodeKind::Text(t) => Some(t.len()),
		NodeKind::Element(_) => None,
	}
}
