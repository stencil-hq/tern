//! The editor's view: a document drawn into stencil-ui, incrementally.
//!
//! A port of `prosemirror-view`'s drawing and coordinate parts: the tree
//! kept in step with the DOM, and the map between document positions and
//! the screen (input arrives through the host).
//!
//! [`DocView::update`] draws a new document by matching it against the
//! last one: subtrees that are the same nodes ([`Node::ptr_eq`]) keep
//! their DOM, so typing in a paragraph redraws that paragraph's text and
//! nothing else. The DOM is the one the read-only renderer builds (so
//! `markdown.css` styles both alike): `h1`–`h4` (`h4.h5`, `h4.h6`), `p`,
//! `ul`/`ol[start]` (`.tasks`), `li` (`.task`, `.done`, with a `span.cb`
//! box) around `span.li-t`, `blockquote`, `div.callout.<kind>` with
//! `span.co-ic` and `div.co-body`, `div.tbl > table > thead + tbody`,
//! `div.code > pre > code`, `hr`, marks as `a`/`strong`/`em`/`del`/`code`,
//! `span.br`, `span.md-img`, `span.math`, `div.math-display`,
//! `div.md-html` (an HTML block, its text) and `span.md-ihtml` (html-marked
//! text), raw HTML's markup in `span.tk-*` pieces. A textblock whose last
//! child is not text ends in a zero-width text node, so an empty block's
//! caret has the block's own line box (an empty heading's caret is
//! heading-sized). Top-level blocks are grouped into `section.mde-chunk`s
//! with `content-visibility: auto`, so only the sections near the viewport
//! lay out.
//!
//! Text the reader decorates keeps its bytes and gains the renderer's
//! elements around it: hex colors as `span.swatch` (a `span.chip` first),
//! a code span that is a color with a chip, a body cell reading `high`,
//! `medium` or `low` as `span.sev.<level>` with its `i` dot.
//!
//! Whatever needs `stencil-kit` (formulas, diagrams, images, highlighting,
//! icons) the host draws through [`NodeViews`]; [`PlainViews`] draws it
//! all as source text.

mod coords;
mod desc;
pub mod input;
mod render;
#[cfg(test)]
mod tests;
mod update;

use stencil_ui::{Document, NodeId, Tag, TextPos, css::Property as P, gfx::Rect};

pub(super) use self::coords::Caret;
pub use self::{
	coords::PosAtCoords,
	desc::DomPos,
	render::{Highlight, NodeView, NodeViews, PlainViews},
};
use self::{
	desc::{Dirty, Tree},
	update::Renderer,
};
use crate::edit::{
	commands::Dir,
	model::{Fragment, MarkSet, Node, NodeType},
};

/// A document drawn into a stencil-ui document.
pub struct DocView {
	/// The descriptions of what is drawn.
	tree:    Tree,
	/// The document drawn.
	doc:     Node,
	/// The root element (`div.md`).
	root:    NodeId,
	/// Textblocks drawn or redrawn so far.
	rebuilt: u64,
}

impl DocView {
	/// A view of an empty document in a new `div.md` appended to `parent`;
	/// [`Self::update`] draws a document into it.
	pub fn mount(ui: &mut Document, parent: NodeId) -> Self {
		let root = ui.create(Tag::Div);
		ui.add_class(root, "md");
		// Every typed space shows and moves the caret (soft breaks draw as
		// spaces).
		ui.style(root).text(P::WhiteSpace, "pre-wrap");
		ui.append(parent, root);
		let doc = NodeType::Doc.create(None, Fragment::empty(), MarkSet::none());
		Self { tree: Tree::new(doc.clone(), root), doc, root, rebuilt: 0 }
	}

	/// The root element.
	pub const fn root(&self) -> NodeId {
		self.root
	}

	/// The document drawn.
	pub const fn doc(&self) -> &Node {
		&self.doc
	}

	/// How many textblocks have been drawn or redrawn: a keystroke in one
	/// paragraph adds one.
	pub const fn rebuilt(&self) -> u64 {
		self.rebuilt
	}

	/// Draws `doc`, keeping the DOM of everything unchanged since the last
	/// one.
	pub fn update(&mut self, ui: &mut Document, doc: &Node, views: &mut dyn NodeViews) {
		let root = self.tree.root;
		if doc.ptr_eq(&self.doc) && self.tree.get(root).dirty == Dirty::Not {
			return;
		}
		let _span = tracing::trace_span!("md_view_update", size = doc.content().size()).entered();
		let mut r = Renderer { tree: &mut self.tree, ui, views, rebuilt: &mut self.rebuilt };
		r.update(root, doc, None);
		for dom in std::mem::take(&mut self.tree.gone) {
			views.destroy(ui, dom);
			if ui.contains(dom) {
				ui.remove(dom);
			}
		}
		self.tree.release();
		self.doc = doc.clone();
	}

	/// Removes the view and its DOM, telling the host of every view it drew
	/// ([`NodeViews::destroy`]).
	pub fn destroy(mut self, ui: &mut Document, views: &mut dyn NodeViews) {
		let root = self.tree.root;
		for child in std::mem::take(&mut self.tree.get_mut(root).children) {
			self.tree.destroy(child);
		}
		for dom in std::mem::take(&mut self.tree.gone) {
			views.destroy(ui, dom);
		}
		ui.remove(self.root);
	}

	/// Draws the node after `pos` again (with [`NodeViews::highlights`]
	/// that arrived since, say).
	pub fn redraw(&mut self, ui: &mut Document, pos: usize, views: &mut dyn NodeViews) {
		let Some(id) = self.tree.desc_at(self.tree.root, pos) else {
			return;
		};
		self.tree.get_mut(id).dirty = Dirty::Node;
		let mut at = self.tree.get(id).parent;
		while let Some(p) = at {
			let desc = self.tree.get_mut(p);
			if desc.dirty == Dirty::Not {
				desc.dirty = Dirty::Content;
			}
			at = desc.parent;
		}
		let doc = self.doc.clone();
		self.update(ui, &doc, views);
	}

	/// Where `pos` is in the DOM (`domFromPos`): `side` < 0 prefers the
	/// node before it, > 0 the one after.
	pub fn dom_from_pos(&self, doc: &Document, pos: usize, side: i8) -> DomPos {
		self.tree.dom_from_pos(doc, self.tree.root, pos, side)
	}

	/// The position of DOM position (`dom`, `offset`) (`posFromDOM`): a
	/// text node and byte offset, or an element and child index; `bias` < 0
	/// prefers the position before at boundaries. `None` outside the view.
	pub fn pos_from_dom(
		&self,
		doc: &Document,
		dom: NodeId,
		offset: usize,
		bias: i8,
	) -> Option<usize> {
		self.tree.pos_from_dom(doc, dom, offset, bias)
	}

	/// The position of text position `at`.
	pub fn pos_from_text(&self, doc: &Document, at: TextPos) -> Option<usize> {
		self.tree.pos_from_dom(doc, at.node, at.offset, -1)
	}

	/// The DOM node drawing the node after `pos` (`nodeDOM`): an element,
	/// or a text node for text.
	pub fn node_dom(&self, pos: usize) -> Option<NodeId> {
		self
			.tree
			.desc_at(self.tree.root, pos)
			.map(|d| self.tree.get(d).node_dom)
	}

	/// The position before the innermost node drawn by `dom` or an
	/// ancestor of it (a task box's item, a figure's block); `None` outside
	/// the document's nodes.
	pub fn node_from_dom(&self, doc: &Document, dom: NodeId) -> Option<usize> {
		self
			.tree
			.nearest_desc(doc, dom, true)
			.filter(|&d| d != self.tree.root)
			.map(|d| self.tree.pos_before(d))
	}

	/// Whether the node after `pos` is drawn as one unit (an atom, or a
	/// node the host drew without a content element): the caret stops at
	/// its edges only.
	pub fn is_unit(&self, pos: usize) -> bool {
		self
			.tree
			.desc_at(self.tree.root, pos)
			.is_some_and(|d| self.tree.node(d).is_some() && self.tree.dom_atom(d))
	}

	/// The screen rect (viewport px) of `pos` (`coordsAtPos`): a
	/// zero-width caret rect as tall as its line in inline content (on the
	/// line before a soft wrap with `side` < 0), a zero-height line
	/// between blocks; `None` when it is not laid out (a section away from
	/// the viewport).
	pub fn coords_at_pos(&self, doc: &Document, pos: usize, side: i8) -> Option<Rect> {
		coords::coords_at_pos(&self.tree, &self.doc, doc, pos, side)
	}

	/// Lays out what changed since the last frame, so the geometry reads
	/// that follow in the same handler ([`Self::coords_at_pos`],
	/// [`Self::pos_at_coords`], [`input::ViewLayout`]) measure this edit,
	/// not the last frame ([`Document::rect`] lays out pending changes
	/// first; a no-op when nothing is pending).
	pub fn flush(&self, doc: &mut Document) {
		let _ = doc.rect(self.root);
	}

	/// Resolves `pos` to an anchor that can be measured after layout.
	pub(super) fn caret(&self, doc: &Document, pos: usize, side: i8) -> Caret {
		coords::caret(&self.tree, &self.doc, doc, pos, side)
	}

	/// The position nearest viewport point (`x`, `y`) and the node it is in
	/// (`posAtCoords`); `None` outside the view. Between blocks it is the
	/// position between them.
	pub fn pos_at_coords(&self, doc: &Document, x: f32, y: f32) -> Option<PosAtCoords> {
		coords::pos_at_coords(&self.tree, doc, self.root, x, y)
	}

	/// Appends the rects (viewport px) covering `from..to` in the laid-out
	/// sections to `out`: text by lines, units whole, empty textblocks as a
	/// narrow mark.
	pub fn selection_rects(&self, doc: &Document, from: usize, to: usize, out: &mut Vec<Rect>) {
		coords::selection_rects(&self.tree, &self.doc, doc, from, to, out);
	}

	/// Whether motion from `pos` in `dir` leaves its textblock
	/// (`endOfTextblock`): up and down by the laid-out lines (from the line
	/// before a soft wrap with `side` < 0), the others at the block's start
	/// or end.
	pub fn end_of_textblock(&self, doc: &Document, pos: usize, side: i8, dir: Dir) -> bool {
		coords::end_of_textblock(&self.tree, &self.doc, doc, (pos, side), dir)
	}
}
