//! The tree walk: document order from the root, exposing, ignoring (content
//! kept) or pruning (subtree dropped) each node, and filling each exposed
//! element's name, description, bounds, states and actions.
//!
//! The walk is incremental. [`Cache`] keeps what it made of every node it
//! visited (an [`Entry`], until the update after the node is freed) and
//! which of those nodes the platform holds.
//! [`Cache::invalidate`] marks what recorded changes affect: a changed node
//! goes stale with the ancestors whose names come from their content (the
//! others only gather their children again) and the elements naming or
//! describing themselves after it (by `id` or `<label>`); a moved node
//! refreshes its subtree's bounds (layout records a scroll container whose
//! range its content changed, so its ancestors only descend to it).
//! A visit rebuilds a stale entry or one built in another context, refreshes
//! the bounds of a moved one, descends through one with invalidated
//! descendants and reuses the rest as is. The update carries the nodes whose
//! value changed and every node that became reachable.
//!
//! Geometry is relative. Exposed scroll containers (any element clipping
//! its content) and [`layer`]s are space roots ([`Walk::root`]): their
//! content lays out in their unscrolled content space, which their AccessKit
//! `transform` maps to their parent's (position, scale and scroll offset),
//! and the bounds below them are in that space. Scrolling or moving one
//! changes its transform and bounds, not its content's, so a scroll sends
//! the container alone, and the walk stops below content whose frame in its
//! space stands: an element that only grew or shrank leaves its boxes alone
//! (layout records the boxes it moves) and refreshes its inline content.
//! Boxes whose place in their space follows what the walk does not descend
//! for (sticky boxes, fixed boxes in a space root's content space, boxes
//! placed outside their space root) are [`Cache::dependents`], refreshed
//! whenever a node above them changes or moves. Painted text keeps its
//! serialized runs by content generation and only remaps their bounds when
//! they move.

use std::{
	borrow::Cow,
	rc::{Rc, Weak},
};

use accesskit::{
	Action, Affine, AriaCurrent, HasPopup, Live, Node, NodeId as AkId, Orientation, Rect, Role,
	TextDirection, Toggled, TreeId, TreeInfo, TreeUpdate,
};
use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};
use stencil_math::{Mat4, Vec4};

use super::{
	Content, Listeners, Names, Update, WINDOW, key, names,
	names::attr_text,
	node_id,
	roles::{self, Explicit},
	text,
};
use crate::{
	AccessibleText, Atom, AttrValue, ComputedStyle, Document, Node as DomNode, NodeId, NodeKind,
	Tag,
	css::{Keyword, Property},
	gfx,
	input::{self, edit::EditState},
	layout,
	node_map::NodeMap,
	paint, style,
	text::Direction,
};

/// A recorded change bit: the node changed (see [`super::Change::Node`]).
pub(super) const CHANGED: u8 = 1;
/// A recorded change bit: the node moved (see [`super::Change::Geometry`]).
pub(super) const MOVED: u8 = 1 << 1;

/// Changes recorded since the last update.
#[derive(Default)]
pub(super) struct Record {
	/// Changed nodes ([`CHANGED`] / [`MOVED`] bits).
	pub(super) nodes:    HashMap<NodeId, u8>,
	/// The nodes of `nodes` with [`CHANGED`], in the order they changed
	/// (for incremental scans, see [`super::A11yState::scanned`]).
	pub(super) changed:  Vec<NodeId>,
	/// Roots of the subtrees attached or detached.
	pub(super) subtrees: Vec<NodeId>,
}

impl Record {
	/// Whether nothing was recorded.
	pub(super) fn is_empty(&self) -> bool {
		self.nodes.is_empty() && self.subtrees.is_empty()
	}

	/// Forgets everything recorded, keeping a working set for the next update.
	pub(super) fn clear(&mut self) {
		self.nodes.trim_keeping(SCRATCH_RESERVE);
		self.nodes.clear();
		self.changed.clear();
		self.subtrees.clear();
	}
}

/// Walk-up marks of one invalidation pass ([`Entry::marks`]): the entry
/// and its ancestors were marked for a changed node below or at it.
const MARK_NODE: u8 = 1;
/// … for a moved node.
const MARK_GEOMETRY: u8 = 1 << 1;
/// … for a renamed node.
const MARK_NAME: u8 = 1 << 2;

/// `r` as an AccessKit rect.
pub(super) fn ak_rect(r: gfx::Rect) -> Rect {
	Rect {
		x0: f64::from(r.x),
		y0: f64::from(r.y),
		x1: f64::from(r.x + r.w),
		y1: f64::from(r.y + r.h),
	}
}

/// A space root's matrix ([`Walk::root`]): a translation and axis-aligned
/// scale in the plane.
#[derive(Clone, Copy)]
struct Planar {
	scale:  gfx::Vec2,
	origin: gfx::Vec2,
}

impl Planar {
	const fn matrix(self) -> Mat4 {
		Mat4::from_cols(
			Vec4::new(self.scale.x, 0.0, 0.0, 0.0),
			Vec4::new(0.0, self.scale.y, 0.0, 0.0),
			Vec4::Z,
			Vec4::new(self.origin.x, self.origin.y, 0.0, 1.0),
		)
	}

	/// The same as an AccessKit transform.
	fn affine(self) -> Affine {
		Affine::new([
			f64::from(self.scale.x),
			0.0,
			0.0,
			f64::from(self.scale.y),
			f64::from(self.origin.x),
			f64::from(self.origin.y),
		])
	}
}

/// Whether an ARIA boolean attribute is `true` (a present flag counts).
pub(super) fn is_true(value: Option<&AttrValue>) -> bool {
	match value {
		Some(AttrValue::Bool(on)) => *on,
		Some(AttrValue::Str(s)) => s.trim().eq_ignore_ascii_case("true"),
		_ => false,
	}
}

/// An ARIA tristate (`true` / `false` / `mixed`); `None` when absent or
/// invalid.
fn tristate(value: Option<&AttrValue>) -> Option<Toggled> {
	match value? {
		AttrValue::Bool(on) => Some(Toggled::from(*on)),
		AttrValue::Str(s) => match s.trim() {
			t if t.eq_ignore_ascii_case("true") => Some(Toggled::True),
			t if t.eq_ignore_ascii_case("false") => Some(Toggled::False),
			t if t.eq_ignore_ascii_case("mixed") => Some(Toggled::Mixed),
			_ => None,
		},
		AttrValue::Num(_) => None,
	}
}

/// An ARIA `true` / `false` value; `None` when absent or undefined.
fn boolean(value: Option<&AttrValue>) -> Option<bool> {
	match tristate(value)? {
		Toggled::True => Some(true),
		Toggled::False => Some(false),
		Toggled::Mixed => None,
	}
}

/// A numeric attribute value.
fn number(value: Option<&AttrValue>) -> Option<f64> {
	match value? {
		AttrValue::Num(n) => Some(*n),
		AttrValue::Str(s) => s.trim().parse().ok().filter(|n: &f64| n.is_finite()),
		AttrValue::Bool(_) => None,
	}
}

/// A keyword attribute value, trimmed and lowercased.
fn keyword(value: Option<&AttrValue>) -> Option<String> {
	match value? {
		AttrValue::Str(s) => Some(s.trim().to_ascii_lowercase()),
		AttrValue::Bool(true) => Some("true".to_owned()),
		_ => None,
	}
}

/// Whether element `n` scrolls its content on user input (`overflow: auto`
/// or `scroll`): its scroll range and role follow its content's geometry.
fn scrolls(n: &DomNode) -> bool {
	let style = &n.style.computed;
	!n.is_text()
		&& [Property::OverflowX, Property::OverflowY]
			.into_iter()
			.any(|p| matches!(style.keyword(p), Some(Keyword::Auto | Keyword::Scroll)))
}

/// Whether computed style `style` makes its element a layer apps move as a
/// whole: out of flow (`position: absolute` or `fixed`) or transformed.
pub(super) fn layer(style: &ComputedStyle) -> bool {
	matches!(style.keyword(Property::Position), Some(Keyword::Absolute | Keyword::Fixed))
		|| paint::has_transform(style)
}

/// Whether exposed element `n` (a `tag`, with painted text
/// ([`crate::Painted::accessible_text`])
/// when `content`) may be a space root: it clips its content (as scroll
/// containers do) or is a [`layer`], and has no text runs of its own.
fn spaced(n: &DomNode, tag: Tag, content: bool) -> bool {
	let style = &n.style.computed;
	([Property::OverflowX, Property::OverflowY]
		.into_iter()
		.any(|p| !matches!(style.keyword(p), None | Some(Keyword::Visible)))
		|| layer(style))
		&& !tag.is_text_field()
		&& n.input.edit.is_none()
		&& !content
}

/// Whether element `n` sets a `perspective`: it places its transformed
/// children by its size, so its own move or resize moves them.
fn perspective(n: &DomNode) -> bool {
	n.style
		.computed
		.px_opt(Property::Perspective, 0.0)
		.is_some()
}

/// What a text node shows of its parent element's style ([`Walk::text`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shown {
	/// `visibility: hidden` or `collapse`: the text is not exposed.
	hidden:   bool,
	/// Whitespace is preserved rather than collapsed.
	preserve: bool,
}

impl Shown {
	/// What the text children of an element with computed style `style`
	/// show of it.
	fn of(style: &ComputedStyle) -> Self {
		Self {
			hidden:   matches!(
				style.keyword(Property::Visibility),
				Some(Keyword::Hidden | Keyword::Collapse)
			),
			preserve: matches!(
				style.keyword(Property::WhiteSpace),
				Some(Keyword::Pre | Keyword::PreWrap | Keyword::PreLine | Keyword::BreakSpaces)
			),
		}
	}
}

/// Whether exposed node `node` says nothing of its own to an assistive
/// technology: no name, description, live region or busy state.
fn silent(node: &Node) -> bool {
	node.label().is_none()
		&& node.description().is_none()
		&& node.live().is_none()
		&& !node.is_busy()
}

/// Which children of a visited element refresh their bounds.
#[derive(Clone, Copy, Debug)]
struct Moved {
	/// Children with a box: placed in the element's frame.
	boxes:  bool,
	/// Inline content (text, boxless elements): placed by the inline layout
	/// of the element or its holder.
	inline: bool,
}

impl Moved {
	/// All children or none.
	const fn all(moved: bool) -> Self {
		Self { boxes: moved, inline: moved }
	}

	/// The children of an element with a box: its boxes when its frame
	/// `shifted` (or, with a `perspective`, it moved itself: `own`), its
	/// inline content also when it moved itself (layout records reflowed
	/// inline content on its owner). A resize alone leaves its boxes in
	/// place: layout records the boxes it moves.
	const fn of(shifted: bool, own: bool, perspective: bool) -> Self {
		let boxes = shifted || (own && perspective);
		Self { boxes, inline: boxes || own }
	}

	/// Whether child `c` refreshes.
	const fn child(self, c: &DomNode) -> bool {
		if c.layout.has_box {
			self.boxes
		} else {
			self.inline
		}
	}
}

/// Whether AccessKit id `id` is an element's or a text node's (not the
/// window's or a text run's).
const fn is_node(id: AkId) -> bool {
	id.0 & super::ELEMENT_BIT != 0
}

/// The language and base direction inherited through DOM elements, including
/// elements that are left out of the accessibility tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Locality {
	language:  Option<Atom>,
	direction: Option<Direction>,
}

impl Locality {
	fn at(self, node: &DomNode, names: &Names) -> Self {
		let language = node.attr(names.lang).and_then(AttrValue::text);
		Self {
			language:  language.as_deref().map_or(self.language, |language| {
				Some(Atom::new(if language.is_empty() { "und" } else { language }))
			}),
			direction: style::direction_attr(node.attr(names.dir)).or(self.direction),
		}
	}

	fn apply(self, node: &mut Node, parent: Self) {
		if self.language != parent.language
			&& let Some(language) = self.language
		{
			node.set_language(&*language.text());
		}
		if let Some(direction) = self.direction
			&& (self.direction != parent.direction || direction == Direction::Auto)
		{
			let text = node.value().or_else(|| node.label()).unwrap_or_default();
			let direction = if direction.resolves_rtl(text) {
				TextDirection::RightToLeft
			} else {
				TextDirection::LeftToRight
			};
			node.set_text_direction(direction);
		}
	}
}

/// State inherited down the walk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Ctx {
	/// The element or an ancestor has a `PointerDown` handler (secondary
	/// presses may open a context menu).
	menu:           bool,
	/// Inside `article`, `aside`, `main`, `nav` or `section`.
	sectioned:      bool,
	/// A child of a virtual container ([`crate::items`]): an item the engine
	/// mounts and unmounts at either end of its window.
	item:           bool,
	/// What the DOM ancestors declare.
	locale:         Locality,
	/// What the nearest exposed AccessKit ancestor already declares.
	exposed_locale: Locality,
}

impl Ctx {
	/// The root's locale is carried by the synthetic Window node.
	const fn root(locale: Locality) -> Self {
		Self { menu: false, sectioned: false, item: false, locale, exposed_locale: locale }
	}

	/// `self` after the element carrying `locale` is exposed.
	const fn exposed(self) -> Self {
		Self { exposed_locale: self.locale, ..self }
	}
}

/// What a node's children's geometry derives from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
	/// Border box → its space ([`Walk::matrix`]); the identity for a space
	/// root, whose children are placed in its own content space.
	m:       Mat4,
	/// Scroll offset (inline content is placed by it); zero for a space
	/// root, whose scroll moves none of its content in that space (see
	/// [`Walk::frame`]).
	scroll:  gfx::Vec2,
	/// Painted scroll offset (child boxes are placed by it); zero for a
	/// space root.
	painted: gfx::Vec2,
}

impl Frame {
	/// A space root's.
	const ROOT: Self =
		Self { m: Mat4::IDENTITY, scroll: gfx::Vec2::ZERO, painted: gfx::Vec2::ZERO };
}

/// A node's [`Frame`] (none without a box) and, while it is a space root,
/// its matrix, as an [`Entry`] holds them: most boxes only translate, and a
/// space root's frame is always [`Frame::ROOT`].
#[derive(Default)]
enum Place {
	#[default]
	Unboxed,
	Root(Planar),
	/// A frame whose matrix only translates in the plane.
	Shift {
		origin:  gfx::Vec2,
		scroll:  gfx::Vec2,
		painted: gfx::Vec2,
	},
	Framed(Box<Frame>),
}

impl Place {
	fn new(frame: Option<Frame>, space: Option<Planar>) -> Self {
		if let Some(space) = space {
			debug_assert_eq!(frame, Some(Frame::ROOT), "a space root has a box");
			return Self::Root(space);
		}
		let Some(frame) = frame else {
			return Self::Unboxed;
		};
		let m = frame.m;
		if m.x_axis == Vec4::X
			&& m.y_axis == Vec4::Y
			&& m.z_axis == Vec4::Z
			&& m.w_axis.z == 0.0
			&& m.w_axis.w == 1.0
		{
			Self::Shift {
				origin:  gfx::Vec2::new(m.w_axis.x, m.w_axis.y),
				scroll:  frame.scroll,
				painted: frame.painted,
			}
		} else {
			Self::Framed(Box::new(frame))
		}
	}

	fn frame(&self) -> Option<Frame> {
		match self {
			Self::Unboxed => None,
			Self::Root(_) => Some(Frame::ROOT),
			&Self::Shift { origin, scroll, painted } => {
				Some(Frame { m: Mat4::from_translation(origin.extend(0.0)), scroll, painted })
			},
			Self::Framed(frame) => Some(**frame),
		}
	}

	const fn space(&self) -> Option<Planar> {
		match *self {
			Self::Root(space) => Some(space),
			_ => None,
		}
	}
}

/// What the walk made of a node.
#[derive(Default)]
enum Out {
	/// Pruned, or an element with nothing to say: contributes nothing.
	#[default]
	Nothing,
	/// Ignored (not exposed itself): contributes its content's nodes.
	Ignored(Vec<AkId>),
	/// Exposed: contributes itself. Shared with the platform that keeps it
	/// ([`Update`]); changing it copies it then.
	Exposed(Rc<Node>),
}

impl Out {
	/// Exposes `node` in a copy sized to its properties: a built node has
	/// room to grow.
	fn exposed(node: &Node) -> Self {
		Self::Exposed(Rc::new(node.clone()))
	}

	/// The exposed node.
	const fn node(&self) -> Option<&Rc<Node>> {
		match self {
			Self::Exposed(node) => Some(node),
			_ => None,
		}
	}

	/// Pushes what node `id` contributes to its nearest exposed ancestor's
	/// children to `kids`.
	fn contribute(&self, id: NodeId, kids: &mut Vec<AkId>) {
		match self {
			Self::Nothing => {},
			Self::Ignored(ids) => kids.extend_from_slice(ids),
			Self::Exposed(_) => kids.push(node_id(id)),
		}
	}
}

/// What the walk made of one node, and what changed since.
#[derive(Default)]
struct Entry {
	/// DOM parent it was built under (a move re-derives its subtree: names
	/// and context follow ancestry).
	parent: Option<NodeId>,
	/// Context it was built in.
	ctx:    Ctx,
	/// Its output is out of date: rebuild it.
	stale:  bool,
	/// Bulk invalidation epoch at the last build, including for hidden entries.
	epoch:  u64,
	/// Its geometry changed: refresh its bounds and its subtree's.
	moved:  bool,
	/// A descendant is stale or moved: descend.
	below:  bool,
	/// Invalidation pass of `marks`.
	pass:   u64,
	/// Walk-ups through it in `pass` ([`MARK_NODE`], …).
	marks:  u8,
	/// Its children were walked (exposed with content, or ignored).
	walked: bool,
	/// Its frame and space root matrix when built or refreshed.
	place:  Place,
	/// It may be a space root ([`spaced`], exposed or an empty generic).
	spaced: bool,
	/// A text node's: what it showed of its parent's style when built.
	shown:  Option<Shown>,
	/// The platform holds it (reachable from the window in the last update).
	live:   bool,
	/// Its output.
	out:    Out,
	/// The text of a text field, edit context or painter.
	text:   Option<Box<TextRuns>>,
}

/// What an [`Entry`] with text of its own keeps of it.
struct TextRuns {
	/// Its text runs (its node's children).
	runs:    Vec<(AkId, Node)>,
	/// Local geometry and segmentation for runs supplied by a painter.
	painted: Option<PaintedRuns>,
}

/// Local box inputs to a painter's line rectangles, independent of where
/// the box is placed.
#[derive(PartialEq)]
struct TextBox {
	size:    gfx::Size,
	border:  gfx::Insets,
	padding: gfx::Insets,
	boxed:   bool,
}

impl TextBox {
	fn of(n: &DomNode) -> Self {
		let l = &n.layout;
		Self {
			size:    gfx::Size::new(l.width, l.height),
			border:  l.border,
			padding: l.padding,
			boxed:   l.has_box,
		}
	}

	const fn rect(&self) -> gfx::Rect {
		gfx::Rect::from_origin_size(gfx::Vec2::ZERO, self.size)
	}
}

/// The painted window's local geometry and run segmentation. Its strings,
/// character lengths, word starts and selection stay in the AccessKit nodes.
struct PaintedRuns {
	source:     Weak<crate::painted::Slot>,
	generation: u64,
	segments:   Vec<text::Run>,
	line_rects: Vec<gfx::Rect>,
	local:      TextBox,
	matrix:     Mat4,
}

impl PaintedRuns {
	/// Replacing a painter can reuse generation numbers, but not its slot.
	fn holds(&self, content: &Content) -> bool {
		content.seen == Some(self.generation)
			&& std::ptr::eq(self.source.as_ptr(), Rc::as_ptr(&content.slot))
	}

	/// The new local geometry, if any. Resizing or changing box edges can
	/// change the painter's reported line rects without changing its text.
	fn place(&mut self, doc: &Document, id: NodeId, content: &Content, matrix: Mat4) -> bool {
		let local = TextBox::of(doc.node(id));
		if local != self.local {
			self.line_rects = content.text(doc, id).line_rects;
			self.local = local;
		} else if self.matrix == matrix {
			return false;
		}
		self.matrix = matrix;
		true
	}

	/// Only change a run's bounds, leaving its id and text properties alone.
	fn remap(&self, runs: &mut [(AkId, Node)], mut changed: impl FnMut(AkId, &Node)) {
		let element = self.local.rect();
		for (segment, (id, run)) in self.segments.iter().zip(runs) {
			let local = segment
				.line
				.and_then(|line| self.line_rects.get(line))
				.unwrap_or(&element);
			let bounds = ak_rect(paint::map_rect(&self.matrix, local));
			if run.bounds() != Some(bounds) {
				run.set_bounds(bounds);
				changed(*id, run);
			}
		}
	}
}

impl Entry {
	/// Whether a walk-up of pass `pass` marked it with one of `marks`.
	const fn marked(&self, pass: u64, marks: u8) -> bool {
		self.pass == pass && self.marks & marks != 0
	}

	/// Its text runs.
	fn runs(&self) -> &[(AkId, Node)] {
		self.text.as_deref().map_or(&[], |text| &text.runs)
	}

	/// Its painted window.
	fn painted(&self) -> Option<&PaintedRuns> {
		self.text.as_deref()?.painted.as_ref()
	}

	/// Marks it for walk-up `mark` of pass `pass`.
	const fn mark(&mut self, pass: u64, mark: u8) {
		if self.pass != pass {
			self.pass = pass;
			self.marks = 0;
		}
		self.marks |= mark;
	}
}

/// What one walk memoized of a node's place: one map entry rather than two
/// maps kept in step. A matrix implies a space except while no space root is
/// on the path ([`Walk::space`] memoizes nothing then), so each is optional.
#[derive(Clone, Copy, Default)]
struct Placed {
	/// Its space ([`Walk::space`]); meaningful only once `spaced`.
	space:  Option<NodeId>,
	/// Whether `space` was memoized (`None` there is the viewport).
	spaced: bool,
	/// Its border box → space matrix ([`Walk::matrix`]), once asked.
	matrix: Option<Mat4>,
}

/// Buffers reused across updates.
#[derive(Default)]
struct Scratch {
	/// Spaces and border box → space matrices of the nodes visited so far
	/// ([`Walk::space`], [`Walk::matrix`]).
	placed:                NodeMap<Placed>,
	/// The space roots on the walk's path with their content space → space
	/// matrix ([`Walk::root`]).
	roots:                 HashMap<NodeId, Planar>,
	/// Child ids of the nodes being built (a stack of sibling lists).
	kids:                  Vec<AkId>,
	/// A text field's runs.
	runs:                  Vec<text::Run>,
	/// Walk-up marks of the invalidation pass on nodes without an entry
	/// ([`Cache::bare`]).
	bare:                  HashMap<NodeId, u8>,
	/// Whether a node is or is below a recorded node, memoized for the
	/// invalidation pass ([`Cache::under`]).
	under:                 HashMap<NodeId, bool>,
	/// The `<label>` elements of the last invalidation pass
	/// ([`Cache::invalidate`]).
	labels:                Vec<NodeId>,
	/// The nodes the last invalidation pass renames ([`Cache::invalidate`]).
	renamed:               Vec<NodeId>,
	/// The nodes of a subtree walk ([`Cache::holds_within`]).
	stack:                 Vec<NodeId>,
	/// The live roots of a subtree walk ([`Cache::holds_within`]).
	seen:                  HashSet<NodeId>,
	/// The roots whose subtree a subtree walk covered
	/// ([`Cache::holds_within`]).
	walked:                HashSet<NodeId>,
	/// The nodes the last update built or refreshed, in walk order.
	#[cfg(test)]
	visited:               Vec<NodeId>,
	/// Painted windows segmented, including when their bytes fit old runs.
	#[cfg(test)]
	painted_segmentations: usize,
	/// Nodes [`Cache::holds_within`] visited or climbed through.
	#[cfg(test)]
	holds_steps:           usize,
}

/// What the incremental walk keeps between updates.
#[derive(Default)]
pub(super) struct Cache {
	/// Bumped when changes cannot be tracked individually.
	epoch:         u64,
	/// What the walk made of each node it visited.
	entries:       NodeMap<Entry>,
	/// Synthetic run IDs carry the owner's slot but not its DOM generation.
	/// Resolve their references through the current owner, never a freed slot.
	run_owners:    HashMap<u32, NodeId>,
	/// The window node the platform holds (`None` before the first update).
	window:        Option<Rc<Node>>,
	/// Inherited locale used to build the window.
	window_locale: Locality,
	/// The focus the platform holds.
	focus:         Option<AkId>,
	/// Invalidation pass counter.
	pass:          u64,
	/// Winners at the last update, for invalidating names on target changes.
	refs:          Refs,
	/// Elements with an `id` and `<label for>`s, with their `id` and `for`
	/// (what `refs` is collected from).
	holders:       HashMap<NodeId, Held>,
	/// Elements with `aria-labelledby` or `aria-describedby`.
	referrers:     HashSet<NodeId>,
	/// Boxes whose place in their space follows the scroll or position of a
	/// space root without their ancestors' frames changing: sticky boxes,
	/// fixed boxes in a space root's content space and boxes placed outside
	/// their space root. A change or move of one of their ancestors (all
	/// their place derives from) refreshes them.
	dependents:    HashSet<NodeId>,
	/// Nodes freed since the last update, which forgets them
	/// ([`Cache::sweep`]).
	freed:         Vec<NodeId>,
	/// More nodes were freed than `freed` may hold (no update ran for a
	/// while): the next update checks every node it knows instead.
	swamped:       bool,
	/// Reused buffers.
	scratch:       Scratch,
}

/// A reference holder's `id` and `<label for>` values.
type Held = (Option<Box<str>>, Option<Box<str>>);

/// The incremental walk compares snapshots; the walk itself always reads
/// the document indexes directly, so duplicates resolve in tree order in
/// focused, complete and incremental trees alike.
#[derive(Default)]
struct Refs {
	ids:    HashMap<Box<str>, NodeId>,
	labels: HashMap<Box<str>, NodeId>,
}

impl Refs {
	fn snapshot(doc: &Document, cache: &Cache) -> Self {
		let mut refs = Self::default();
		// With no ARIA ID lists, only labels can rename another element.
		// In particular, do not order duplicate IDs in unrelated SVGs.
		let track_ids = !cache.referrers.is_empty();
		for (id, label_for) in cache.holders.values() {
			if track_ids
				&& let Some(id) = id
				&& !refs.ids.contains_key(id)
				&& let Some(node) = doc.get_element_by_id(id)
			{
				refs.ids.insert(id.clone(), node);
			}
			if let Some(target) = label_for
				&& !refs.labels.contains_key(target)
				&& let Some(label) = doc.label_for(target)
			{
				refs.labels.insert(target.clone(), label);
			}
		}
		refs
	}
}

/// Element `n`'s `id` and `<label for>` values; `None` for neither.
fn held(n: &DomNode, names: &Names) -> Option<Held> {
	let id = names::id_of(n, names);
	let label_for = names::label_for(n, names);
	(id.is_some() || label_for.is_some()).then(|| (id.map(Into::into), label_for.map(Into::into)))
}

impl Cache {
	/// Whether it holds a tree the platform has.
	pub(super) const fn built(&self) -> bool {
		self.window.is_some()
	}

	/// Node `node` is freed: the next update forgets it. Nothing is kept of
	/// any node before the first tree is built.
	pub(super) fn freed(&mut self, node: NodeId) {
		if self.swamped || self.entries.is_empty() {
			return;
		}
		// Each update empties the list: one longer than everything known
		// means updates stopped, and must not grow with the document's churn.
		if self.freed.len() > self.entries.len() {
			self.freed = Vec::new();
			self.swamped = true;
		} else {
			self.freed.push(node);
		}
	}

	/// Forgets the nodes freed since the last update, once the walk settled
	/// which of them the platform dropped (releasing a dropped subtree reads
	/// their entries).
	fn sweep(&mut self, doc: &Document) {
		if std::mem::take(&mut self.swamped) {
			self.entries.retain(|node| doc.contains(node));
			self.holders.retain(|&node, _| doc.contains(node));
			self.run_owners.retain(|_, owner| doc.contains(*owner));
			self.referrers.retain(|&node| doc.contains(node));
			self.dependents.retain(|&node| doc.contains(node));
			return;
		}
		for node in self.freed.drain(..) {
			let slot = node_id(node).0 as u32;
			if self.run_owners.get(&slot) == Some(&node) {
				self.run_owners.remove(&slot);
			}
			self.entries.remove(node);
			self.holders.remove(&node);
			self.referrers.remove(&node);
			self.dependents.remove(&node);
		}
	}

	/// Whether the platform holds node `id`.
	fn live(&self, id: AkId) -> bool {
		if id == WINDOW {
			return self.window.is_some();
		}
		key(id)
			.and_then(|node| self.entries.get(node))
			.is_some_and(|e| e.live)
	}

	/// Collects the references of all of `doc` (for a rebuild of every
	/// node).
	pub(super) fn scan(&mut self, doc: &Document) {
		let names = Names::new();
		self.holders.clear();
		self.referrers.clear();
		for (id, n) in doc.nodes.iter() {
			if let Some(held) = held(n, &names) {
				self.holders.insert(id, held);
			}
			if names::refers(n, &names) {
				self.referrers.insert(id);
			}
		}
		self.refs = Refs::snapshot(doc, self);
	}

	/// Marks every entry stale, for a rebuild of every node after changes
	/// went unrecorded ([`super::Changes::All`]): the walk rebuilds the nodes
	/// it visits, and the ones it does not reach (hidden, detached, or below
	/// content it does not walk) are rebuilt when a later walk reaches them.
	/// Trusted as they were, their outputs could list nodes freed or moved
	/// meanwhile.
	pub(super) fn invalidate_all(&mut self) {
		self.epoch = self.epoch.wrapping_add(1);
	}

	/// The children incremental `update`'s nodes list that are neither sent
	/// with it nor held by the platform already: empty for an update the
	/// platform can apply (its adapter panics on any of them).
	pub(super) fn dangling(&self, doc: &Document, update: &Update) -> Vec<AkId> {
		let mut missing = Vec::new();
		let mut sent = None;
		for (parent, node) in &update.nodes {
			let owner = if is_node(*parent) {
				super::element(doc, *parent)
			} else {
				self
					.run_owners
					.get(&(parent.0 as u32))
					.copied()
					.filter(|n| doc.contains(*n))
			};
			if is_node(*parent) && owner.is_none() {
				missing.push(*parent);
				continue;
			}
			let runs = owner.and_then(|owner| {
				let runs = self.entries.get(owner)?.runs();
				let base = text::run_index(owner, runs.first()?.0)?;
				Some((owner, base, runs))
			});
			let run = |child| {
				let (owner, base, runs) = runs?;
				let index = text::run_index(owner, child)?.checked_sub(base)?;
				runs
					.get(index)
					.filter(|(id, _)| *id == child)
					.map(|(_, run)| run)
			};
			if *parent != WINDOW && !is_node(*parent) {
				if run(*parent).is_none() {
					missing.push(*parent);
				}
				for id in [node.previous_on_line(), node.next_on_line()]
					.into_iter()
					.flatten()
				{
					if run(id).is_none() {
						missing.push(id);
					}
				}
			}
			for &child in node.children() {
				let valid = if is_node(child) {
					super::element(doc, child).is_some()
						&& (self.live(child)
							|| sent
								.get_or_insert_with(|| {
									update
										.nodes
										.iter()
										.map(|(id, _)| *id)
										.collect::<HashSet<_>>()
								})
								.contains(&child))
				} else {
					run(child).is_some()
				};
				if !valid {
					missing.push(child);
				}
			}
			if let Some(selection) = node.text_selection() {
				for pos in [selection.anchor, selection.focus] {
					if !run(pos.node).is_some_and(|r| pos.character_index <= r.character_lengths().len())
					{
						missing.push(pos.node);
					}
				}
			}
		}
		if update.focus != WINDOW && super::element(doc, update.focus).is_none() {
			missing.push(update.focus);
		}
		missing
	}

	/// Marks what the `record`ed changes affect.
	pub(super) fn invalidate(&mut self, doc: &Document, record: &Record) {
		if record.is_empty() {
			return;
		}
		let names = Names::new();
		self.pass += 1;
		self.scratch.bare.clear();
		let changes = &record.nodes;
		let mut refs_dirty = false;
		let tracked_ids = !self.referrers.is_empty();
		let mut ids = HashSet::default();
		let mut labels = std::mem::take(&mut self.scratch.labels);
		labels.clear();
		for (&id, &bits) in changes {
			let Some(n) = doc.nodes.get(id) else {
				continue;
			};
			if bits & CHANGED != 0 {
				if n.attrs.is_empty() {
					if !self.holders.is_empty() && self.holders.remove(&id).is_some() {
						refs_dirty = true;
					}
					if !self.referrers.is_empty() {
						self.referrers.remove(&id);
					}
				} else {
					let (id_attr, for_attr, refers) = names::scan_node_refs(n, &names);
					if id_attr.is_some() || for_attr.is_some() {
						let held = self.holders.get(&id).is_some_and(|(h_id, h_for)| {
							h_id.as_deref() == id_attr.as_deref() && h_for.as_deref() == for_attr
						});
						if !held {
							self
								.holders
								.insert(id, (id_attr.map(Into::into), for_attr.map(Into::into)));
							refs_dirty = true;
						}
					} else if !self.holders.is_empty() && self.holders.remove(&id).is_some() {
						refs_dirty = true;
					}
					if refers {
						self.referrers.insert(id);
					} else if !self.referrers.is_empty() {
						self.referrers.remove(&id);
					}
				}
			}
			if n.pseudo.is_some() {
				continue;
			}
			if bits & CHANGED != 0 {
				self.touch_node(doc, &names, id, &mut ids, &mut labels);
			}
			if bits & MOVED != 0 {
				if bits & CHANGED != 0 {
					if let Some(e) = self.entries.get_mut(id) {
						e.moved = true;
					}
				} else {
					self.touch_geometry(doc, id);
				}
			}
		}
		// The first ID list needs an initial snapshot even if no target moved.
		refs_dirty = refs_dirty
			|| (!tracked_ids && !self.referrers.is_empty())
			|| self.holds_within(doc, &record.subtrees);
		// Ids whose target changed, `<label for>` values whose label did.
		let new_refs = if refs_dirty {
			self.holders.retain(|&h, _| doc.contains(h));
			Some(Refs::snapshot(doc, self))
		} else {
			None
		};
		if !self.dependents.is_empty() && !changes.is_empty() {
			// Their place derives from their ancestors' boxes, scroll offsets
			// and styles (the sticky scroller, the containing block, the
			// space roots): what changed elsewhere leaves them be.
			let dependents = std::mem::take(&mut self.dependents);
			self.scratch.under.clear();
			for &id in &dependents {
				if doc.contains(id) && self.under(doc, changes, id) {
					self.touch_geometry(doc, id);
				}
			}
			self.dependents = dependents;
		}
		let mut renamed = std::mem::take(&mut self.scratch.renamed);
		renamed.clear();
		{
			let mut keys: HashSet<&str> = HashSet::default();
			let mut label_keys: HashSet<&str> = HashSet::default();
			let old_refs = new_refs.map(|refs| std::mem::replace(&mut self.refs, refs));
			if let Some(prev) = &old_refs {
				changed_keys(&prev.ids, &self.refs.ids, |k| {
					keys.insert(k);
				});
				changed_keys(&prev.labels, &self.refs.labels, |k| {
					label_keys.insert(k);
				});
			}
			for &label in &labels {
				if let Some(target) = names::label_for(doc.node(label), &names) {
					label_keys.insert(target);
				}
				fields_in(doc, label, &mut renamed);
			}
			if !label_keys.is_empty() {
				for (&h, (h_id, _)) in &self.holders {
					if let Some(id) = h_id.as_deref()
						&& label_keys.contains(id)
						&& doc
							.nodes
							.get(h)
							.is_some_and(|n| n.tag().is_some_and(Tag::is_text_field))
					{
						renamed.push(h);
					}
				}
			}
			if !ids.is_empty() || !keys.is_empty() {
				renamed.extend(self.referrers.iter().copied().filter(|&r| {
					doc.nodes.get(r).is_some_and(|n| {
						names::refers_to(n, &names, |id| ids.contains(id) || keys.contains(id))
					})
				}));
			}
		}
		#[expect(
			clippy::iter_with_drain,
			reason = "the drained buffer is put back afterwards to keep its capacity"
		)]
		for id in renamed.drain(..) {
			self.touch_name(doc, id);
		}
		self.scratch.labels = labels;
		self.scratch.renamed = renamed;
	}

	/// Whether a reference holder is inside one of subtrees `roots` (which
	/// were attached or detached), or left with a freed one.
	fn holds_within(&mut self, doc: &Document, roots: &[NodeId]) -> bool {
		if roots.is_empty() || self.holders.is_empty() {
			return false;
		}
		let holders = &self.holders;
		let scratch = &mut self.scratch;
		let mut freed = false;
		scratch.seen.clear();
		for &root in roots {
			if doc.contains(root) {
				scratch.seen.insert(root);
			} else {
				freed = true;
			}
		}
		if freed && self.freed_holder(doc) {
			return true;
		}
		let scratch = &mut self.scratch;
		if scratch.seen.is_empty() {
			return false;
		}
		// Down the roots' subtrees or up the holders' ancestries, a node at a
		// time each, until either answers: the cost stays within twice the
		// cheaper one (a mounted subtree is often far larger than the
		// holders' ancestries, and appends nest roots).
		scratch.walked.clear();
		scratch.under.clear();
		let mut down = Down {
			roots: roots.iter(),
			stack: std::mem::take(&mut scratch.stack),
			live: &scratch.seen,
			walked: &mut scratch.walked,
			holders,
		};
		down.stack.clear();
		let mut up = Up {
			holders: holders.keys(),
			at:      None,
			path:    SmallVec::new(),
			live:    &scratch.seen,
			memo:    &mut scratch.under,
		};
		#[cfg(test)]
		let mut steps = 0;
		let held = loop {
			#[cfg(test)]
			{
				steps += 2;
			}
			if let Some(held) = down.step(doc) {
				break held;
			}
			if let Some(held) = up.step(doc) {
				break held;
			}
		};
		scratch.stack = down.stack;
		#[cfg(test)]
		{
			scratch.holds_steps += steps;
		}
		held
	}

	/// Whether a reference holder was freed since the last update (checking
	/// the shorter of the freed nodes and the holders).
	fn freed_holder(&self, doc: &Document) -> bool {
		if self.swamped || self.holders.len() <= self.freed.len() {
			self.holders.keys().any(|&h| !doc.contains(h))
		} else {
			self.freed.iter().any(|h| self.holders.contains_key(h))
		}
	}

	/// Whether node `id` or one of its ancestors is among the recorded
	/// `changes` (memoized for the pass in [`Scratch::under`]).
	fn under(&mut self, doc: &Document, changes: &HashMap<NodeId, u8>, id: NodeId) -> bool {
		let under = &mut self.scratch.under;
		let mut path: SmallVec<[NodeId; 32]> = SmallVec::new();
		let mut at = Some(id);
		let hit = loop {
			let Some(node) = at else {
				break false;
			};
			if let Some(&known) = under.get(&node) {
				break known;
			}
			path.push(node);
			if changes.contains_key(&node) {
				break true;
			}
			at = doc.node(node).parent;
		};
		for node in path {
			under.insert(node, hit);
		}
		hit
	}

	fn touch_node<'d>(
		&mut self,
		doc: &'d Document,
		names: &Names,
		id: NodeId,
		ids: &mut HashSet<Cow<'d, str>>,
		labels: &mut Vec<NodeId>,
	) {
		let pass = self.pass;
		let check_ids = !self.referrers.is_empty();
		let mut at = Some(id);
		while let Some(node) = at {
			let n = doc.node(node);
			let done = if let Some(e) = self.entries.get_mut(node) {
				let done = e.marked(pass, MARK_NODE);
				// Nothing else of an ancestor's node reads its content: its
				// role, states and other names are its own (or follow ids and
				// `<label>`s, renamed below).
				e.stale |= node == id
					|| e
						.out
						.node()
						.is_some_and(|ak| roles::from_content(ak.role()));
				e.below |= node != id;
				e.mark(pass, MARK_NODE);
				done
			} else {
				self.bare(node, MARK_NODE, MARK_NODE)
			};
			// The walk-up that marked it first collected it and everything
			// above it.
			if done {
				break;
			}
			if check_ids
				&& !n.attrs.is_empty()
				&& let Some(key) = names::id_of(n, names)
			{
				ids.insert(key);
			}
			if n.tag() == Some(Tag::Label) {
				labels.push(node);
			}
			at = n.parent;
		}
	}

	/// Marks node `node`, which has no entry, for walk-up `mark` of this
	/// invalidation pass; returns whether a walk-up with one of `marks`
	/// passed it before, having marked everything above it. Without it, the
	/// walk-ups from the nodes of an inserted subtree would each climb it
	/// to an entry.
	fn bare(&mut self, node: NodeId, mark: u8, marks: u8) -> bool {
		let bits = self.scratch.bare.entry(node).or_default();
		let done = *bits & marks != 0;
		*bits |= mark;
		done
	}

	/// Node `id` moved: it refreshes its subtree's bounds; its ancestors
	/// descend to it. A scroll container whose range its content changed is
	/// recorded itself (layout records a box whose scroll extent changed).
	fn touch_geometry(&mut self, doc: &Document, id: NodeId) {
		let pass = self.pass;
		if let Some(e) = self.entries.get_mut(id) {
			e.moved = true;
		}
		let mut at = doc.node(id).parent;
		while let Some(node) = at {
			if let Some(e) = self.entries.get_mut(node) {
				let done = e.marked(pass, MARK_NODE | MARK_GEOMETRY);
				e.below = true;
				e.mark(pass, MARK_GEOMETRY);
				if done {
					break;
				}
			} else if self.bare(node, MARK_GEOMETRY, MARK_NODE | MARK_GEOMETRY) {
				break;
			}
			at = doc.node(node).parent;
		}
	}

	/// Element `id`'s name or description may have changed: it goes stale,
	/// its ancestors descend to it.
	fn touch_name(&mut self, doc: &Document, id: NodeId) {
		let pass = self.pass;
		if let Some(e) = self.entries.get_mut(id) {
			e.stale = true;
		}
		let mut at = doc.node(id).parent;
		while let Some(node) = at {
			if let Some(e) = self.entries.get_mut(node) {
				let done = e.marked(pass, MARK_NODE | MARK_GEOMETRY | MARK_NAME);
				e.below = true;
				e.mark(pass, MARK_NAME);
				if done {
					break;
				}
			} else if self.bare(node, MARK_NAME, MARK_NODE | MARK_GEOMETRY | MARK_NAME) {
				break;
			}
			at = doc.node(node).parent;
		}
	}
}

/// [`Cache::holds_within`]'s walk down the recorded roots' subtrees.
struct Down<'a, 'b> {
	/// The recorded roots left to start from.
	roots:   std::slice::Iter<'a, NodeId>,
	/// The nodes left to visit.
	stack:   Vec<NodeId>,
	/// The roots still in the document.
	live:    &'b HashSet<NodeId>,
	/// The roots whose subtree the walk covered.
	walked:  &'b mut HashSet<NodeId>,
	/// The reference holders.
	holders: &'b HashMap<NodeId, Held>,
}

impl Down<'_, '_> {
	/// Visits one node; `Some` once that answers whether a holder is inside.
	fn step(&mut self, doc: &Document) -> Option<bool> {
		let node = match self.stack.pop() {
			Some(node) => node,
			None => match self.roots.next() {
				Some(&root) if self.live.contains(&root) => root,
				Some(_) => return None,
				None => return Some(false),
			},
		};
		// Each root's subtree is walked once, recorded again or nested in
		// another's (appending builds nest every node's).
		if self.live.contains(&node) && !self.walked.insert(node) {
			return None;
		}
		if self.holders.contains_key(&node) {
			return Some(true);
		}
		self.stack.extend_from_slice(&doc.node(node).children);
		None
	}
}

/// [`Cache::holds_within`]'s climb from each live reference holder towards
/// a recorded root.
struct Up<'b> {
	/// The holders left to climb from.
	holders: std::collections::hash_map::Keys<'b, NodeId, Held>,
	/// The next node of the current climb.
	at:      Option<NodeId>,
	/// The nodes the current climb passed.
	path:    SmallVec<[NodeId; 32]>,
	/// The roots still in the document.
	live:    &'b HashSet<NodeId>,
	/// Nodes known to lie outside every root (an earlier climb passed them).
	memo:    &'b mut HashMap<NodeId, bool>,
}

impl Up<'_> {
	/// Climbs one node; `Some` once that answers whether a holder is inside.
	fn step(&mut self, doc: &Document) -> Option<bool> {
		let node = match self.at.take() {
			Some(node) => node,
			None => match self.holders.next() {
				// Freed holders are [`Cache::freed_holder`]'s.
				Some(&holder) if doc.contains(holder) => holder,
				Some(_) => return None,
				None => return Some(false),
			},
		};
		if self.live.contains(&node) {
			return Some(true);
		}
		if self.memo.contains_key(&node) {
			self.outside();
			return None;
		}
		self.path.push(node);
		match doc.node(node).parent {
			Some(parent) => self.at = Some(parent),
			None => self.outside(),
		}
		None
	}

	/// The current climb ended outside every root.
	fn outside(&mut self) {
		for node in self.path.drain(..) {
			self.memo.insert(node, false);
		}
	}
}

fn changed_keys<'a>(
	old: &'a HashMap<Box<str>, NodeId>,
	new: &'a HashMap<Box<str>, NodeId>,
	mut f: impl FnMut(&'a str),
) {
	for (k, v) in new {
		if old.get(k) != Some(v) {
			f(k);
		}
	}
	for k in old.keys() {
		if !new.contains_key(k) {
			f(k);
		}
	}
}

/// Pushes the text fields inside `node` to `out`.
fn fields_in(doc: &Document, node: NodeId, out: &mut Vec<NodeId>) {
	for &child in &doc.node(node).children {
		let c = doc.node(child);
		if c.tag().is_some_and(Tag::is_text_field) {
			out.push(child);
		}
		fields_in(doc, child, out);
	}
}

/// What one update sends.
#[derive(Default)]
struct Sink {
	/// The update's nodes.
	nodes:    Vec<(AkId, Rc<Node>)>,
	/// Ids that joined the children of a node the platform holds.
	added:    Vec<AkId>,
	/// Ids that left the children of a node the platform holds.
	dropped:  Vec<AkId>,
	/// The children the platform holds of nodes whose children changed or
	/// that stopped being exposed.
	old_kids: HashMap<AkId, Vec<AkId>>,
}

impl Sink {
	/// Records node `id`'s children changing from `old` to `new`.
	fn diff(&mut self, id: AkId, old: &[AkId], new: &[AkId]) {
		if old == new {
			return;
		}
		self.old_kids.insert(id, old.to_vec());
		// A child list holds each id once, so the ids of a common head and
		// tail are in both lists: only the middles differ (content streaming
		// in appends, leaving the old middle empty).
		let head = old.iter().zip(new).take_while(|(o, n)| o == n).count();
		let (old, new) = (&old[head..], &new[head..]);
		let tail = old
			.iter()
			.rev()
			.zip(new.iter().rev())
			.take_while(|(o, n)| o == n)
			.count();
		let (old, new) = (&old[..old.len() - tail], &new[..new.len() - tail]);
		if old.is_empty() || new.is_empty() {
			self.added.extend_from_slice(new);
			self.dropped.extend_from_slice(old);
			return;
		}
		let old_set: HashSet<AkId> = old.iter().copied().collect();
		let new_set: HashSet<AkId> = new.iter().copied().collect();
		self
			.added
			.extend(new.iter().copied().filter(|k| !old_set.contains(k)));
		self
			.dropped
			.extend(old.iter().copied().filter(|k| !new_set.contains(k)));
	}
}

/// Updates the tree of `doc` for a window titled `title` from `cache` (see
/// the module docs): `force` rebuilds every node; `full` sends the
/// complete tree (for a fresh platform tree). `None` when nothing the
/// platform holds changed.
pub(super) fn update(
	doc: &Document,
	title: Option<&str>,
	cache: &mut Cache,
	force: bool,
	full: bool,
) -> Option<Update> {
	if full {
		cache.entries.clear();
		cache.run_owners.clear();
		cache.window = None;
		cache.focus = None;
	}
	cache.scratch.placed.clear();
	cache.scratch.roots.clear();
	cache.scratch.kids.clear();
	#[cfg(test)]
	cache.scratch.visited.clear();
	let names = Names::new();
	let locale = Locality::default().at(doc.node(doc.root()), &names);
	let mut w = Walk {
		doc,
		names,
		cache,
		sink: Sink::default(),
		focused: doc.focused(),
		items: true,
		chain: None,
	};
	let walked = w.visit_root(Ctx::root(locale), force);
	let bounds = window_bounds(doc);
	let title = title.filter(|t| !t.is_empty());
	let mut claimed = HashSet::default();
	if w.cache.window.as_ref().is_none_or(|old| {
		old.bounds() != Some(bounds)
			|| old.label() != title
			|| w.cache.window_locale != locale
			|| (walked && old.children() != w.cache.scratch.kids.as_slice())
	}) {
		let kids = if walked {
			w.cache.scratch.kids.clone()
		} else {
			w.cache.window.as_ref().expect("window").children().to_vec()
		};
		let window = window(bounds, title, kids, locale);
		match w.cache.window.replace(Rc::new(window)) {
			Some(old) => {
				let window = w.cache.window.as_ref().expect("window");
				if old != *window {
					w.sink.diff(WINDOW, old.children(), window.children());
					w.sink.nodes.push((WINDOW, window.clone()));
				}
			},
			None => w.reach(WINDOW, &mut claimed),
		}
	}
	w.cache.window_locale = locale;
	w.settle(claimed);
	let Walk { cache, sink, focused, .. } = w;
	let focus = focused
		.map(node_id)
		.filter(|&id| cache.live(id))
		.unwrap_or(WINDOW);
	let refocused = cache.focus.replace(focus) != Some(focus);
	cache.sweep(doc);
	cache.trim();
	if !full && sink.nodes.is_empty() && !refocused {
		return None;
	}
	Some(Update { nodes: sink.nodes, tree: full.then(info), focus })
}

/// Capacity below which a per-node map is never shrunk.
const TRIM_FLOOR: usize = 1024;

/// Scratch lookups alternate between small diffs and subtree-sized walks.
/// Keep their high-water allocation up to twice this many slots per table;
/// after an exceptional peak, leave room for another ordinary walk. Maps
/// that retain live tree entries instead track their live size.
pub(super) const SCRATCH_RESERVE: usize = 4096;

/// A hash table whose capacity can be cut back to its length.
pub(super) trait Trim {
	/// Shrinks to twice the length once capacity exceeds four times it
	/// (and [`TRIM_FLOOR`]), so a steady size never reallocates.
	fn trim(&mut self) {
		self.trim_keeping(0);
	}

	/// Like [`Self::trim`], but retain a working set of at least `keep`
	/// entries when shrinking, and leave up to twice that capacity alone.
	fn trim_keeping(&mut self, keep: usize);
}

impl<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher> Trim
	for std::collections::HashMap<K, V, S>
{
	fn trim_keeping(&mut self, keep: usize) {
		let target = keep.max(2 * self.len());
		if self.capacity() > TRIM_FLOOR.max(2 * target) {
			self.shrink_to(target);
		}
	}
}

impl<T> Trim for NodeMap<T> {
	fn trim_keeping(&mut self, keep: usize) {
		let target = keep.max(2 * self.len());
		if self.capacity() > TRIM_FLOOR.max(2 * target) {
			self.shrink_to(target);
		}
	}
}

impl<K: Eq + std::hash::Hash, S: std::hash::BuildHasher> Trim for std::collections::HashSet<K, S> {
	fn trim_keeping(&mut self, keep: usize) {
		let target = keep.max(2 * self.len());
		if self.capacity() > TRIM_FLOOR.max(2 * target) {
			self.shrink_to(target);
		}
	}
}

impl Cache {
	/// Gives back the capacity a past peak left in the per-node maps.
	fn trim(&mut self) {
		self.entries.trim();
		self.run_owners.trim();
		self.holders.trim();
		self.referrers.trim();
		self.dependents.trim();
		let s = &mut self.scratch;
		s.placed.trim_keeping(SCRATCH_RESERVE);
		s.roots.trim_keeping(SCRATCH_RESERVE);
		s.bare.trim_keeping(SCRATCH_RESERVE);
		s.under.trim_keeping(SCRATCH_RESERVE);
		s.seen.trim_keeping(SCRATCH_RESERVE);
		s.walked.trim_keeping(SCRATCH_RESERVE);
	}
}

/// Which tree a complete build ([`tree`]) makes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
	/// The platform's, as [`update`]s leave it: a virtual container's
	/// unnamed items are nodes of their own.
	Platform,
	/// What a client reads off it: unnamed items leave their content to
	/// their container, as the adapters filter them.
	Inspection,
}

/// The complete tree of `doc` for a window titled `title` in `shape`, built
/// from scratch without keeping anything.
pub(super) fn tree(doc: &Document, title: Option<&str>, shape: Shape) -> TreeUpdate {
	let _span = tracing::trace_span!("a11y_tree").entered();
	let names = Names::new();
	let mut cache = Cache::default();
	let locale = Locality::default().at(doc.node(doc.root()), &names);
	let mut w = Walk {
		doc,
		names,
		cache: &mut cache,
		sink: Sink::default(),
		focused: doc.focused(),
		items: shape == Shape::Platform,
		chain: None,
	};
	w.visit_root(Ctx::root(locale), true);
	let window = window(window_bounds(doc), title, std::mem::take(&mut cache.scratch.kids), locale);
	// Everything a fresh walk exposes is reachable.
	let mut nodes = Vec::with_capacity(cache.entries.len() + 1);
	nodes.push((WINDOW, window));
	let mut focus = WINDOW;
	for (id, e) in cache.entries.into_entries() {
		if let Out::Exposed(node) = e.out {
			if doc.focused() == Some(id) {
				focus = node_id(id);
			}
			nodes.push((node_id(id), Rc::unwrap_or_clone(node)));
			nodes.extend(e.text.into_iter().flat_map(|text| text.runs));
		}
	}
	TreeUpdate { nodes, tree: Some(info()), tree_id: TreeId::ROOT, focus }
}

/// A shallow tree of `doc` for a window titled `title` covering only the
/// ancestor chain to the focused element (and that element's own subtree).
pub(super) fn focused(doc: &Document, title: Option<&str>) -> TreeUpdate {
	let _span = tracing::trace_span!("a11y_focused").entered();
	let names = Names::new();
	let locale = Locality::default().at(doc.node(doc.root()), &names);
	let Some(target) = doc.focused().filter(|&id| doc.contains(id)) else {
		let window = window(window_bounds(doc), title, Vec::new(), locale);
		return TreeUpdate {
			nodes:   vec![(WINDOW, window)],
			tree:    Some(info()),
			tree_id: TreeId::ROOT,
			focus:   WINDOW,
		};
	};
	let mut chain = HashMap::default();
	let mut cur = target;
	while let Some(parent) = doc.node(cur).parent {
		chain.insert(parent, cur);
		cur = parent;
	}
	if cur != doc.root() {
		let window = window(window_bounds(doc), title, Vec::new(), locale);
		return TreeUpdate {
			nodes:   vec![(WINDOW, window)],
			tree:    Some(info()),
			tree_id: TreeId::ROOT,
			focus:   WINDOW,
		};
	}
	let mut cache = Cache::default();
	let mut w = Walk {
		doc,
		names,
		cache: &mut cache,
		sink: Sink::default(),
		focused: Some(target),
		items: true,
		chain: Some(&chain),
	};
	w.visit_root(Ctx::root(locale), true);
	let window = window(window_bounds(doc), title, std::mem::take(&mut cache.scratch.kids), locale);
	let mut nodes = Vec::with_capacity(cache.entries.len() + 1);
	nodes.push((WINDOW, window));
	let mut focus = WINDOW;
	for (id, e) in cache.entries.into_entries() {
		if let Out::Exposed(node) = e.out {
			if id == target {
				focus = node_id(id);
			}
			nodes.push((node_id(id), Rc::unwrap_or_clone(node)));
			nodes.extend(e.text.into_iter().flat_map(|text| text.runs));
		}
	}
	TreeUpdate { nodes, tree: Some(info()), tree_id: TreeId::ROOT, focus }
}

/// Bounds of the synthetic window in viewport coordinates.
fn window_bounds(doc: &Document) -> Rect {
	ak_rect(gfx::Rect::from_origin_size(gfx::Vec2::ZERO, doc.viewport))
}

/// The root `Window` node titled `title` with children `kids`.
fn window(bounds: Rect, title: Option<&str>, kids: Vec<AkId>, locale: Locality) -> Node {
	let mut window = Node::new(Role::Window);
	if let Some(title) = title.filter(|t| !t.is_empty()) {
		window.set_label(title);
	}
	window.set_bounds(bounds);
	window.set_children(kids);
	locale.apply(&mut window, Locality::default());
	window
}

/// The tree's information.
fn info() -> TreeInfo {
	TreeInfo {
		root:            WINDOW,
		toolkit_name:    Some("Stencil".to_owned()),
		toolkit_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
	}
}

/// What `refresh` needs of an entry, read in one lookup.
#[derive(Clone, Copy)]
struct Refresh {
	/// Its geometry changed: refresh its bounds and its subtree's.
	own:         bool,
	/// A descendant is stale or moved: descend.
	below:       bool,
	/// Its children were walked (exposed with content, or ignored).
	walked:      bool,
	/// Its frame when built or refreshed (`None` without a box).
	frame:       Option<Frame>,
	/// It may be a space root ([`spaced`], exposed or an empty generic).
	spaced:      bool,
	/// Its content space → its space matrix while it is a space root.
	space:       Option<Planar>,
	/// Its output is exposed.
	exposed:     bool,
	/// It has a painted window to remap.
	has_painted: bool,
	/// It has runs of its own.
	has_runs:    bool,
}

/// One update's walk.
struct Walk<'a> {
	/// The document.
	doc:     &'a Document,
	/// Interned attribute names.
	names:   Names,
	/// What the walk keeps.
	cache:   &'a mut Cache,
	/// What the update sends.
	sink:    Sink,
	/// The focused element.
	focused: Option<NodeId>,
	/// A virtual container's unnamed items stay nodes of their own
	/// ([`Shape`]).
	items:   bool,
	/// When present, each ancestor on the path to [`Self::focused`] maps to
	/// the single child to descend into so siblings stay unwalked.
	chain:   Option<&'a HashMap<NodeId, NodeId>>,
}

impl<'a> Walk<'a> {
	/// Visits the root, returning false if the window's cached children stand.
	fn visit_root(&mut self, ctx: Ctx, force: bool) -> bool {
		let id = self.doc.root();
		let n = self.doc.node(id);
		if !force
			&& n.pseudo.is_none()
			&& self.cache.window.is_some()
			&& self.cache.entries.get(id).is_some_and(|e| {
				e.epoch == self.cache.epoch
					&& !e.stale
					&& !e.moved
					&& !e.below
					&& e.ctx == ctx
					&& e.parent == n.parent
			}) {
			return false;
		}
		self.visit_node(id, n, ctx, false, force);
		true
	}

	/// Visits node `id` (`n`) and its subtree in context `ctx`.
	fn visit_node(&mut self, id: NodeId, n: &'a DomNode, ctx: Ctx, moved: bool, force: bool) {
		if n.pseudo.is_some() {
			return;
		}
		let Some(e) = self.cache.entries.get(id) else {
			return self.build(id, ctx, moved, force);
		};
		if force || e.epoch != self.cache.epoch || e.stale || e.ctx != ctx || e.parent != n.parent {
			self.build(id, ctx, moved, force);
		} else if moved || e.moved || e.below {
			let info = Refresh {
				own:         e.moved,
				below:       e.below,
				walked:      e.walked,
				frame:       e.place.frame(),
				spaced:      e.spaced,
				space:       e.place.space(),
				exposed:     matches!(e.out, Out::Exposed(_)),
				has_painted: e.painted().is_some(),
				has_runs:    !e.runs().is_empty(),
			};
			self.refresh(id, n, ctx, moved, info);
		} else {
			e.out.contribute(id, &mut self.cache.scratch.kids);
		}
	}

	/// Builds `id` anew (its subtree is visited).
	fn build(&mut self, id: NodeId, ctx: Ctx, moved: bool, force: bool) {
		#[cfg(test)]
		self.cache.scratch.visited.push(id);
		let doc = self.doc;
		match &doc.node(id).kind {
			NodeKind::Text(text) => {
				let node = doc
					.layer_allows(id)
					.then(|| self.text(id, text, ctx))
					.flatten();
				let out = node.map_or(Out::Nothing, |node| Out::exposed(&node));
				self.commit(id, ctx, out, None, false, None, false);
			},
			NodeKind::Element(tag) => self.element(id, *tag, ctx, moved, force),
		}
	}

	/// Visits the children of an element being built (its text children
	/// are rebuilt when what they show of its style changed), refreshing
	/// the bounds of those `moved` says.
	fn children(&mut self, id: NodeId, ctx: Ctx, moved: Moved, force: bool) {
		let doc = self.doc;
		let n = doc.node(id);
		let shown = Shown::of(&n.style.computed);
		if let Some(only) = self.chain.and_then(|chain| chain.get(&id).copied()) {
			let c = doc.node(only);
			self.visit_node(only, c, ctx, moved.child(c), force);
			return;
		}
		for &child in &n.children {
			let c = doc.node(child);
			if c.is_text()
				&& c.pseudo.is_none()
				&& self
					.cache
					.entries
					.get(child)
					.is_none_or(|e| e.shown != Some(shown))
			{
				self.build(child, ctx, moved.inline, force);
			} else {
				self.visit_node(child, c, ctx, moved.child(c), force);
			}
		}
	}

	/// Stores what the walk made of `id` (`spaced`: it may be a space root;
	/// the walk registered it while it is one), pushes its contribution and
	/// sends what changed of a node the platform holds.
	fn commit(
		&mut self,
		id: NodeId,
		ctx: Ctx,
		out: Out,
		text: Option<TextRuns>,
		walked: bool,
		frame: Option<Frame>,
		spaced: bool,
	) {
		let space = self.cache.scratch.roots.get(&id).copied();
		let ak = node_id(id);
		out.contribute(id, &mut self.cache.scratch.kids);
		let n = self.doc.node(id);
		let parent = n.parent;
		let shown = parent
			.filter(|_| n.is_text())
			.map(|p| Shown::of(&self.doc.node(p).style.computed));
		if self.cache.entries.get(id).is_none()
			&& let Some((freed, old)) = self.cache.entries.insert(id, Entry::default())
			&& old.live
		{
			// A node freed since the last update left this one its slot: keep
			// what the platform holds of it for [`Self::release`].
			let kids = old
				.out
				.node()
				.map_or_default(|node| node.children().to_vec());
			self.sink.old_kids.insert(node_id(freed), kids);
		}
		let e = self.cache.entries.get_mut(id).expect("recorded above");
		let runs = text.as_ref().map_or_default(|text| text.runs.as_slice());
		if e.live {
			match (&e.out, &out) {
				(Out::Exposed(old), Out::Exposed(new)) => {
					self.sink.diff(ak, old.children(), new.children());
					if old != new {
						self.sink.nodes.push((ak, new.clone()));
					}
					// Run ids grow with their place ([`text::run_id`]): a window
					// that scrolled shifts them all alike, one that grew adds
					// ids the held runs lack. Sorted, they are searched rather
					// than scanned for each run (a miss only resends a run).
					let mut shift = 0;
					let old = e.runs();
					for (i, (run, node)) in runs.iter().enumerate() {
						let held = match old.get(i.wrapping_add(shift)) {
							Some(held) if held.0 == *run => Some(held),
							_ => old.binary_search_by_key(run, |(id, _)| *id).ok().map(|at| {
								shift = at.wrapping_sub(i);
								&old[at]
							}),
						};
						if held.is_none_or(|(_, held)| held != node) {
							self.sink.nodes.push((*run, Rc::new(node.clone())));
						}
					}
				},
				(Out::Exposed(old), _) => {
					self.sink.old_kids.insert(ak, old.children().to_vec());
				},
				_ => {},
			}
		}
		e.parent = parent;
		e.ctx = ctx;
		e.stale = false;
		e.epoch = self.cache.epoch;
		e.moved = false;
		e.below = false;
		e.walked = walked;
		e.place = Place::new(frame, space);
		e.spaced = spaced;
		e.shown = shown;
		e.out = out;
		let slot = ak.0 as u32;
		if !runs.is_empty() {
			self.cache.run_owners.insert(slot, id);
		} else if !e.runs().is_empty() {
			self.cache.run_owners.remove(&slot);
		}
		match (&mut e.text, text) {
			(Some(held), Some(text)) => **held = text,
			(held, text) => *held = text.map(Box::new),
		}
	}

	/// Revisits valid entry `id` whose frame or subtree changed: refreshes
	/// its bounds (`moved`: an ancestor's frame moved) and its children.
	fn refresh(&mut self, id: NodeId, n: &'a DomNode, ctx: Ctx, moved: bool, info: Refresh) {
		#[cfg(test)]
		self.cache.scratch.visited.push(id);
		let doc = self.doc;
		let (own, below, walked, old_frame) = (info.own, info.below, info.walked, info.frame);
		let (spaced, old_space) = (info.spaced, info.space);
		let exposed = info.exposed;
		let any = moved || own;
		// Editable runs follow their own layout, and scroll roles and actions
		// follow the scroll range. Both are rebuilt rather than moved.
		if any && ((!info.has_painted && info.has_runs) || (own && scrolls(n))) {
			return self.build(id, ctx, moved, false);
		}
		let painted = if any
			&& info.has_painted
			&& let Some(painted) = self.cache.entries.get(id).and_then(Entry::painted)
		{
			let Some(content) = doc.a11y.content(id).filter(|c| painted.holds(c)) else {
				return self.build(id, ctx, moved, false);
			};
			Some(content)
		} else {
			None
		};
		let space = if any && spaced {
			self.root(id, n)
		} else {
			old_space
		};
		// Becoming or ceasing to be a space root moves the whole subtree
		// between spaces.
		if space.is_some() != old_space.is_some() {
			return self.build(id, ctx, moved, false);
		}
		if let Some(space) = space {
			self.cache.scratch.roots.insert(id, space);
		}
		let bounds = (any && exposed).then(|| match &n.kind {
			NodeKind::Text(_) => self.inline_bounds(id),
			NodeKind::Element(_) => self.bounds(id, n),
		});
		let transform = (any && exposed).then(|| space.map(Planar::affine));
		let frame = if any {
			(n.layout.has_box && !n.is_text()).then(|| self.frame(id, n))
		} else {
			old_frame
		};
		let start = self.cache.scratch.kids.len();
		let shifted = any && frame != old_frame;
		// With no walked children, their frame and context are immaterial.
		let walked_kids = walked && (below || own || shifted || (any && frame.is_none()));
		if walked_kids {
			// The children's frame is this one, or (without a box) the holder's.
			let children = match frame {
				Some(_) => Moved::of(shifted, own, own && perspective(n)),
				None => Moved::all(any),
			};
			let inner = match &n.kind {
				NodeKind::Element(tag) => self.inner(id, *tag, ctx),
				NodeKind::Text(_) => ctx,
			};
			let inner = if exposed { inner.exposed() } else { inner };
			for &child in &n.children {
				let c = doc.node(child);
				self.visit_node(child, c, inner, children.child(c), false);
			}
		}
		let painted = painted.map(|content| (content, self.matrix(id)));
		let e = self.cache.entries.get_mut(id).expect("refreshed entry");
		let kids = &self.cache.scratch.kids[start..];
		// Exposure follows the children of generic elements.
		let regroup = walked_kids
			&& match &e.out {
				Out::Nothing => !kids.is_empty(),
				Out::Exposed(node) => {
					kids.is_empty() && node.role() == Role::GenericContainer && node.label().is_none()
				},
				Out::Ignored(_) => false,
			};
		if regroup {
			self.cache.scratch.kids.truncate(start);
			return self.build(id, ctx, moved, false);
		}
		let ak = node_id(id);
		let mut changed = false;
		match &mut e.out {
			Out::Exposed(node) => {
				if walked_kids && node.children() != kids {
					if e.live {
						self.sink.diff(ak, node.children(), kids);
					}
					Rc::make_mut(node).set_children(kids.to_vec());
					changed = true;
				}
				if let Some(bounds) = bounds.map(|b| b.map(ak_rect))
					&& node.bounds() != bounds
				{
					let node = Rc::make_mut(node);
					match bounds {
						Some(bounds) => node.set_bounds(bounds),
						None => node.clear_bounds(),
					}
					changed = true;
				}
				if let Some(transform) = transform
					&& node.transform().copied() != transform
				{
					let node = Rc::make_mut(node);
					match transform {
						Some(transform) => node.set_transform(transform),
						None => node.clear_transform(),
					}
					changed = true;
				}
				if changed && e.live {
					self.sink.nodes.push((ak, node.clone()));
				}
			},
			Out::Ignored(ids) => {
				if walked_kids && ids.as_slice() != kids {
					ids.clear();
					ids.extend_from_slice(kids);
				}
			},
			Out::Nothing => {},
		}
		self.cache.scratch.kids.truncate(start);
		if let Some((content, matrix)) = painted
			&& let Some(TextRuns { runs, painted: Some(painted) }) = e.text.as_deref_mut()
			&& painted.place(doc, id, content, matrix)
		{
			let live = e.live;
			painted.remap(runs, |id, run| {
				if live {
					self.sink.nodes.push((id, Rc::new(run.clone())));
				}
			});
		}
		if any {
			e.place = Place::new(frame, space);
		}
		e.moved = false;
		e.below = false;
		e.out.contribute(id, &mut self.cache.scratch.kids);
	}

	/// Element `id`'s context for its children.
	fn inner(&self, id: NodeId, tag: Tag, ctx: Ctx) -> Ctx {
		Ctx {
			menu:           ctx.menu || self.doc.a11y.listeners(id).pointer_down(),
			sectioned:      ctx.sectioned
				|| matches!(tag, Tag::Article | Tag::Aside | Tag::Main | Tag::Nav | Tag::Section),
			item:           self.items && self.doc.virtuals.contains_key(&id),
			locale:         ctx.locale.at(self.doc.node(id), &self.names),
			exposed_locale: ctx.exposed_locale,
		}
	}

	/// Sends node `start` and everything below it the platform does not hold
	/// yet, marking it held; its children are `claimed` (they stay held).
	fn reach(&mut self, start: AkId, claimed: &mut HashSet<AkId>) {
		let mut stack = vec![start];
		while let Some(id) = stack.pop() {
			let node = if id == WINDOW {
				self.cache.window.as_ref()
			} else {
				let Some(e) = key(id).and_then(|node| self.cache.entries.get_mut(node)) else {
					continue;
				};
				if e.live || !matches!(e.out, Out::Exposed(_)) {
					continue;
				}
				e.live = true;
				let runs = e.runs().iter();
				self
					.sink
					.nodes
					.extend(runs.map(|(id, run)| (*id, Rc::new(run.clone()))));
				e.out.node()
			};
			let Some(node) = node else {
				continue;
			};
			self.sink.nodes.push((id, node.clone()));
			for &child in node.children() {
				if is_node(child) {
					claimed.insert(child);
					stack.push(child);
				}
			}
		}
	}

	/// Forgets that the platform holds node `start` and the nodes below it
	/// not `claimed` by another parent.
	fn release(&mut self, start: AkId, claimed: &HashSet<AkId>) {
		let mut stack = vec![start];
		while let Some(id) = stack.pop() {
			let Some(node) = key(id) else {
				continue;
			};
			let kids = if let Some(e) = self.cache.entries.get_mut(node) {
				if !e.live {
					continue;
				}
				e.live = false;
				match self.sink.old_kids.get(&id) {
					Some(kids) => kids.as_slice(),
					None => e.out.node().map_or(&[][..], |node| node.children()),
				}
			} else {
				// A freed node whose slot another took ([`Self::commit`]).
				self.sink.old_kids.get(&id).map_or_default(Vec::as_slice)
			};
			stack.extend(
				kids
					.iter()
					.copied()
					.filter(|&k| is_node(k) && !claimed.contains(&k)),
			);
		}
	}

	/// Settles which nodes the platform holds after the children of held
	/// nodes changed: sends the subtrees that joined, releases those that
	/// left without joining another parent.
	fn settle(&mut self, mut claimed: HashSet<AkId>) {
		let added = std::mem::take(&mut self.sink.added);
		let dropped = std::mem::take(&mut self.sink.dropped);
		claimed.extend(added.iter().copied());
		for &id in &added {
			if is_node(id) {
				self.reach(id, &mut claimed);
			}
		}
		for id in dropped {
			if is_node(id) && !claimed.contains(&id) {
				self.release(id, &claimed);
			}
		}
	}

	/// A text node: a `Label` whose value is its text; `None` when it shows
	/// nothing.
	fn text(&mut self, id: NodeId, text: &str, ctx: Ctx) -> Option<Node> {
		let doc = self.doc;
		let parent = doc.node(id).parent?;
		let shown = Shown::of(&doc.node(parent).style.computed);
		if shown.hidden {
			return None;
		}
		let value = if shown.preserve {
			text.trim_matches('\n').to_owned()
		} else {
			names::collapse(text)
		};
		if value.trim().is_empty() {
			return None;
		}
		let mut node = Node::new(Role::Label);
		node.set_value(value);
		ctx.locale.apply(&mut node, ctx.exposed_locale);
		if let Some(bounds) = self.inline_bounds(id) {
			node.set_bounds(ak_rect(bounds));
		}
		Some(node)
	}

	/// The role element `n` is exposed with; `None` when it is ignored (its
	/// content still is).
	fn role(
		&self,
		id: NodeId,
		n: &DomNode,
		tag: Tag,
		listeners: Listeners,
		focusable: bool,
		ctx: Ctx,
	) -> Option<Role> {
		let names = &self.names;
		let explicit = n
			.attr(names.role)
			.and_then(AttrValue::text)
			.and_then(|value| roles::explicit(&value));
		let role = match explicit {
			Some(Explicit::Role(role)) => role,
			// Focusable elements ignore `presentation` (ARIA conflict
			// resolution).
			Some(Explicit::Presentation) if !focusable => return None,
			_ => {
				let named = names::author_named(n, names)
					|| tag == Tag::Svg
						&& [crate::SvgElement::Title, crate::SvgElement::Desc]
							.into_iter()
							.any(|element| names::svg_metadata(self.doc, id, element).is_some());
				roles::native(n, tag, names, ctx.sectioned, named)?
			},
		};
		if role != Role::GenericContainer {
			Some(role)
		} else if listeners.click() || focusable {
			// Adapters flatten generic containers: keep actionable ones as
			// groups (Chromium's "clickable" generics).
			Some(Role::Group)
		} else if input::scroll_range(self.doc, id).is_some() {
			Some(Role::ScrollView)
		} else {
			Some(role)
		}
	}

	/// Builds element `id`: pruned, ignored or exposed with its subtree.
	fn element(&mut self, id: NodeId, tag: Tag, ctx: Ctx, moved: bool, force: bool) {
		let doc = self.doc;
		let names = self.names;
		let n = doc.node(id);
		let old = self.cache.entries.get(id);
		// A moved subtree re-derives what follows ancestry (names, context).
		let force = force || old.is_some_and(|e| e.parent != n.parent);
		let held = old.map(|e| (e.walked, e.moved, e.place.frame()));
		self.cache.scratch.roots.remove(&id);
		let style = &n.style.computed;
		if !doc.layer_exposes_branch(id)
			|| doc.is_svg_content(id)
			|| style.is(Property::Display, Keyword::None)
			|| n.attr(names.inert).is_some()
			|| is_true(n.attr(names.aria_hidden))
		{
			self.commit(id, ctx, Out::Nothing, None, false, None, false);
			return;
		}
		let listeners = doc.a11y.listeners(id);
		let inner = self.inner(id, tag, ctx);
		let invisible = !doc.layer_allows(id)
			|| matches!(
				style.keyword(Property::Visibility),
				Some(Keyword::Hidden | Keyword::Collapse)
			);
		let focusable = input::focusable(doc, id);
		let edit = n.input.edit.as_deref();
		let content = if edit.is_none() && !tag.is_text_field() {
			doc.a11y.content(id)
		} else {
			None
		};
		let role = if invisible || matches!(tag, Tag::Html | Tag::Body) {
			None
		} else if let Some(edit) = edit
			&& n.attr(names.role).is_none()
		{
			// An edit context is a text box unless the author says otherwise.
			Some(if edit.context.multiline {
				Role::MultilineTextInput
			} else {
				Role::TextInput
			})
		} else if content.is_some() && n.attr(names.role).is_none() {
			// Painted text reads as a read-only text area, as a terminal's does.
			Some(Role::MultilineTextInput)
		} else {
			self.role(id, n, tag, listeners, focusable, inner)
		};
		// Registered before its frame, bounds and content are placed.
		let rootable = role.is_some() && spaced(n, tag, content.is_some());
		if rootable && let Some(space) = self.root(id, n) {
			self.cache.scratch.roots.insert(id, space);
		}
		let frame = n.layout.has_box.then(|| self.frame(id, n));
		// What `content-visibility` skips is not exposed (its contents keep
		// their last styles and have no boxes).
		let skipped = n.layout.skipped();
		// The children refresh their bounds unless the frame they were
		// placed in stands (an element without a box passes its holder's
		// on).
		let moved = match held {
			Some((true, own, held)) => match frame {
				Some(_) => Moved::of(frame != held, own, perspective(n)),
				None => Moved::all(moved || own || held.is_some()),
			},
			_ => Moved::all(true),
		};
		let start = self.cache.scratch.kids.len();
		let Some(role) = role else {
			if !skipped {
				self.children(id, inner, moved, force);
			}
			let kids = self.cache.scratch.kids.split_off(start);
			// Skipped content stays unwalked: a refresh does not expose it.
			self.commit(id, ctx, Out::Ignored(kids), None, !skipped, frame, false);
			return;
		};
		let on_chain = self.chain.is_some_and(|chain| chain.contains_key(&id));
		let mut node = Node::new(role);
		// Resolve explicit ancestor names, but never walk their other
		// children for a name from content on a focused-only probe.
		self.describe(&mut node, id, n, !on_chain && roles::from_content(role));
		let generic = role == Role::GenericContainer;
		let anonymous = generic && !rootable && !ctx.item && silent(&node);
		let child_ctx = if anonymous { inner } else { inner.exposed() };
		// A flattened wrapper contributes only its children: don't compute
		// its inline fragment bounds, scroll properties, states or actions.
		// Text providers may still expose the node through their own runs.
		if !anonymous || tag.is_text_field() || edit.is_some() || content.is_some() {
			self.fill(&mut node, id, n, tag, role, listeners, focusable, inner);
		}
		let mut runs = Vec::new();
		let mut painted = None;
		let mut walked = false;
		if on_chain {
			if !skipped {
				self.children(id, child_ctx, moved, force);
				walked = true;
			}
		} else if tag.is_text_field() {
			self.field(&mut node, id, n, &mut runs);
		} else if let Some(edit) = edit {
			walked = self.edit(&mut node, id, edit, child_ctx, moved, force, &mut runs);
		} else if let Some(content) = content {
			node.set_read_only();
			painted = Some(self.painted_window(&mut node, id, content, &mut runs));
		} else if !skipped && !roles::leaf(role) && !matches!(tag, Tag::Img | Tag::Svg | Tag::Hr) {
			self.children(id, child_ctx, moved, force);
			walked = true;
		}
		let kids = self.cache.scratch.kids.split_off(start);
		let out = if anonymous && runs.is_empty() {
			// Adapters skip generic containers: one that neither places its
			// content (a space root) nor says anything is left out, its
			// content joining its nearest exposed ancestor's, which keeps
			// the platform's tree shallow and a growing container's bounds
			// out of updates. A virtual container's item stays while it has
			// content (the adapters still skip it): its window moving then
			// re-indexes the platform's items, where its content joining one
			// long list would re-index every node after the change, and a
			// change inside it sends it rather than that list.
			Out::Ignored(kids)
		} else if generic && kids.is_empty() && node.label().is_none() {
			// Nothing to say (spacers, decorative painter icons).
			Out::Nothing
		} else {
			inner.locale.apply(&mut node, ctx.exposed_locale);
			node.set_children(kids);
			Out::exposed(&node)
		};
		let painted = painted.filter(|_| matches!(out, Out::Exposed(_)));
		let text = (!runs.is_empty() || painted.is_some()).then(|| TextRuns { runs, painted });
		self.commit(id, ctx, out, text, walked, frame, rootable);
	}

	/// The properties that decide whether a generic wrapper is silent.
	fn describe(&self, node: &mut Node, id: NodeId, n: &DomNode, from_content: bool) {
		let names = &self.names;
		let name = names::name(self.doc, names, id, from_content);
		if let Some(description) = names::description(self.doc, names, id, name.as_deref()) {
			node.set_description(description);
		}
		if let Some(name) = name {
			node.set_label(name);
		}
		let live = match keyword(n.attr(names.aria_live)).as_deref() {
			Some("polite") => Some(Live::Polite),
			Some("assertive") => Some(Live::Assertive),
			Some("off") => Some(Live::Off),
			_ => match node.role() {
				Role::Alert => Some(Live::Assertive),
				Role::Status | Role::Log => Some(Live::Polite),
				_ => None,
			},
		};
		if let Some(live) = live {
			node.set_live(live);
		}
		if is_true(n.attr(names.aria_busy)) {
			node.set_busy();
		}
	}

	/// Fills the remaining properties of a potentially exposed element.
	#[expect(
		clippy::too_many_arguments,
		reason = "one element's facts, computed once by the caller"
	)]
	fn fill(
		&mut self,
		node: &mut Node,
		id: NodeId,
		n: &DomNode,
		tag: Tag,
		role: Role,
		listeners: Listeners,
		focusable: bool,
		ctx: Ctx,
	) {
		let names = self.names;
		if let Some(AttrValue::Str(author)) = n.attr(names.id) {
			node.set_author_id(author.as_ref());
		}
		if let Some(bounds) = self.bounds(id, n) {
			node.set_bounds(ak_rect(bounds));
		}
		if let Some(space) = self.cache.scratch.roots.get(&id) {
			node.set_transform(space.affine());
		}
		let control = matches!(tag, Tag::Button | Tag::Input | Tag::Textarea);
		let disabled =
			(control && n.attr(names.disabled).is_some()) || is_true(n.attr(names.aria_disabled));
		if disabled {
			node.set_disabled();
		}
		if focusable {
			node.add_action(Action::Focus);
		}
		if self.focused == Some(id) {
			node.add_action(Action::Blur);
		}
		if !disabled && (roles::clickable(role) || listeners.click()) {
			node.add_action(Action::Click);
		}
		if ctx.menu {
			node.add_action(Action::ShowContextMenu);
		}
		node.add_action(Action::ScrollIntoView);
		self.states(node, n, tag, role, disabled);
		self.scrolling(node, id, n);
	}

	/// ARIA states and properties.
	fn states(&self, node: &mut Node, n: &DomNode, tag: Tag, role: Role, disabled: bool) {
		let names = &self.names;
		let level = number(n.attr(names.aria_level))
			.filter(|level| *level >= 1.0)
			.map(|level| level as usize)
			.or(match tag {
				Tag::H1 => Some(1),
				Tag::H2 => Some(2),
				Tag::H3 => Some(3),
				Tag::H4 => Some(4),
				_ => None,
			})
			.or_else(|| (role == Role::Heading).then_some(2));
		if let Some(level) = level {
			node.set_level(level);
		}
		// ARIA's one-based position is AccessKit's zero-based one; AccessKit
		// reads the set size from the item before its container.
		if let Some(size) = number(n.attr(names.aria_setsize)).filter(|size| *size >= 1.0) {
			node.set_size_of_set(size as usize);
		}
		if let Some(pos) = number(n.attr(names.aria_posinset)).filter(|pos| *pos >= 1.0) {
			node.set_position_in_set(pos as usize - 1);
		}
		let checked = tristate(n.attr(names.aria_checked));
		if roles::checkable(role) {
			node.set_toggled(checked.unwrap_or(Toggled::False));
		} else if let Some(checked) = checked {
			node.set_toggled(checked);
		}
		if role == Role::Button
			&& let Some(pressed) = tristate(n.attr(names.aria_pressed))
		{
			node.set_toggled(pressed);
		}
		if let Some(expanded) = boolean(n.attr(names.aria_expanded)) {
			node.set_expanded(expanded);
			if !disabled {
				node.add_action(if expanded {
					Action::Collapse
				} else {
					Action::Expand
				});
			}
		}
		match boolean(n.attr(names.aria_selected)) {
			Some(selected) => node.set_selected(selected),
			None if matches!(role, Role::Tab | Role::ListBoxOption) => node.set_selected(false),
			None => {},
		}
		let current = match keyword(n.attr(names.aria_current)).as_deref() {
			None | Some("false" | "") => None,
			Some("page") => Some(AriaCurrent::Page),
			Some("step") => Some(AriaCurrent::Step),
			Some("location") => Some(AriaCurrent::Location),
			Some("date") => Some(AriaCurrent::Date),
			Some("time") => Some(AriaCurrent::Time),
			Some(_) => Some(AriaCurrent::True),
		};
		if let Some(current) = current {
			node.set_aria_current(current);
		}
		let popup = match keyword(n.attr(names.aria_haspopup)).as_deref() {
			Some("true" | "menu") => Some(HasPopup::Menu),
			Some("listbox") => Some(HasPopup::Listbox),
			Some("tree") => Some(HasPopup::Tree),
			Some("grid") => Some(HasPopup::Grid),
			Some("dialog") => Some(HasPopup::Dialog),
			_ => None,
		};
		if let Some(popup) = popup {
			node.set_has_popup(popup);
		}
		let read_only = is_true(n.attr(names.aria_readonly))
			|| (tag.is_text_field() && n.attr(names.readonly).is_some());
		if read_only {
			node.set_read_only();
		}
		if roles::ranged(role) {
			if let Some(now) = number(n.attr(names.aria_valuenow)) {
				node.set_numeric_value(now);
			}
			if let Some(min) = number(n.attr(names.aria_valuemin)) {
				node.set_min_numeric_value(min);
			}
			if let Some(max) = number(n.attr(names.aria_valuemax)) {
				node.set_max_numeric_value(max);
			}
			if let Some(text) = attr_text(n, names.aria_valuetext) {
				node.set_value(text.trim());
			}
			if roles::adjustable(role) && !disabled && !read_only {
				node.add_action(Action::Increment);
				node.add_action(Action::Decrement);
			}
		}
		if is_true(n.attr(names.aria_modal)) {
			node.set_modal();
		}
		let atomic =
			boolean(n.attr(names.aria_atomic)).unwrap_or(matches!(role, Role::Alert | Role::Status));
		if atomic {
			node.set_live_atomic();
		}
		if is_true(n.attr(names.aria_required))
			|| (tag.is_text_field() && n.attr(names.required).is_some())
		{
			node.set_required();
		}
		if is_true(n.attr(names.aria_multiselectable)) {
			node.set_multiselectable();
		}
		match keyword(n.attr(names.aria_orientation)).as_deref() {
			Some("horizontal") => node.set_orientation(Orientation::Horizontal),
			Some("vertical") => node.set_orientation(Orientation::Vertical),
			_ => {},
		}
		if let Some(description) = attr_text(n, names.aria_roledescription) {
			node.set_role_description(description.trim());
		}
		if let Some(keys) = attr_text(n, names.aria_keyshortcuts) {
			node.set_keyboard_shortcut(keys.trim());
		}
		if role == Role::Link
			&& let Some(href) = n.attr(names.href).and_then(AttrValue::text)
		{
			node.set_url(href.as_ref());
		}
	}

	/// Scroll container properties: clipping, scroll position and range,
	/// scroll actions.
	fn scrolling(&self, node: &mut Node, id: NodeId, n: &DomNode) {
		let style = &n.style.computed;
		let clips = [Property::OverflowX, Property::OverflowY]
			.into_iter()
			.any(|p| !matches!(style.keyword(p), None | Some(Keyword::Visible)));
		if clips {
			node.set_clips_children();
		}
		let Some((max, user)) = input::scroll_range(self.doc, id) else {
			return;
		};
		let scroll = n.scroll;
		if user[0] && max[0] > 0.0 {
			node.set_scroll_x(f64::from(scroll[0]));
			node.set_scroll_x_min(0.0);
			node.set_scroll_x_max(f64::from(max[0]));
			node.add_action(Action::ScrollLeft);
			node.add_action(Action::ScrollRight);
		}
		if user[1] && max[1] > 0.0 {
			node.set_scroll_y(f64::from(scroll[1]));
			node.set_scroll_y_min(0.0);
			node.set_scroll_y_max(f64::from(max[1]));
			node.add_action(Action::ScrollUp);
			node.add_action(Action::ScrollDown);
		}
		node.add_action(Action::SetScrollOffset);
	}

	/// A text field's value (masked when it holds a secret), placeholder,
	/// selection, editing actions and text runs (into `out`).
	fn field(&mut self, node: &mut Node, id: NodeId, n: &DomNode, out: &mut Vec<(AkId, Node)>) {
		let names = self.names;
		let input = n.input.field();
		let masked = self.doc.is_secret(id);
		let mut runs = std::mem::take(&mut self.cache.scratch.runs);
		text::runs(self.doc, id, &mut runs);
		if masked {
			let chars = runs.iter().fold(0, |count, run| {
				let mut at = run.start;
				let mut count = count;
				while at < run.end {
					at = text::next_char(&input.value, at);
					count += 1;
				}
				count
			});
			node.set_value(std::iter::repeat_n('•', chars).collect::<String>());
		} else {
			node.set_value(input.value.as_str());
		}
		if let Some(placeholder) =
			attr_text(n, names.placeholder).or_else(|| attr_text(n, names.aria_placeholder))
		{
			node.set_placeholder(placeholder.trim());
		}
		node.set_text_selection(text::selection(
			&input.value,
			id,
			&runs,
			0,
			(input.anchor, input.caret),
		));
		if !node.is_disabled() {
			node.add_action(Action::SetTextSelection);
			if !node.is_read_only() {
				node.add_action(Action::SetValue);
				node.add_action(Action::ReplaceSelectedText);
			}
		}
		let m = self.matrix(id);
		text::push_runs(self.doc, id, &runs, &m, masked, out, &mut self.cache.scratch.kids);
		self.cache.scratch.runs = runs;
	}

	/// An edit context's read-only state and, once its app reported a text
	/// window, that window as value, selection and text runs (into `out`,
	/// in place of the element's DOM content); before that, its DOM content.
	/// Returns whether the DOM content was walked.
	#[expect(
		clippy::too_many_arguments,
		reason = "the element's facts and the walk's flags, computed once by the caller"
	)]
	fn edit(
		&mut self,
		node: &mut Node,
		id: NodeId,
		edit: &EditState,
		ctx: Ctx,
		moved: Moved,
		force: bool,
		out: &mut Vec<(AkId, Node)>,
	) -> bool {
		let read_only = edit.context.read_only || node.is_read_only();
		if read_only {
			node.set_read_only();
		}
		let Some(window) = &edit.text else {
			self.children(id, ctx, moved, force);
			return true;
		};
		if !node.is_disabled() {
			node.add_action(Action::SetTextSelection);
			if !read_only {
				node.add_action(Action::ReplaceSelectedText);
			}
		}
		self.window(node, id, window, out);
		false
	}

	/// Uses an existing painter's segmentation and serialized runs even on
	/// a rebuild (e.g. the scroll range or an ARIA name also changed).
	fn painted_window(
		&mut self,
		node: &mut Node,
		id: NodeId,
		content: &Content,
		out: &mut Vec<(AkId, Node)>,
	) -> PaintedRuns {
		let doc = self.doc;
		let matrix = self.matrix(id);
		if let Some(e) = self.cache.entries.get_mut(id)
			&& let Some(old) = e.out.node()
			&& let Some(text) = e.text.as_deref_mut()
			&& let Some(mut painted) = text.painted.take_if(|painted| painted.holds(content))
		{
			if let Some(value) = old.value() {
				node.set_value(value);
			}
			if let Some(selection) = old.text_selection() {
				node.set_text_selection(*selection);
			}
			out.clone_from(&text.runs);
			if painted.place(doc, id, content, matrix) {
				painted.remap(out, |_, _| {});
			}
			self
				.cache
				.scratch
				.kids
				.extend(out.iter().map(|(id, _)| *id));
			return painted;
		}
		let mut window = content.text(doc, id);
		window.clamp_selection();
		let mut segments = self
			.cache
			.entries
			.get_mut(id)
			.and_then(|e| e.text.as_mut()?.painted.take())
			.map_or_else(Vec::new, |old| old.segments);
		#[cfg(test)]
		{
			self.cache.scratch.painted_segmentations += 1;
		}
		text::edit_runs(&window, &mut segments);
		self.push_window(node, id, &window, &segments, out);
		PaintedRuns {
			source: Rc::downgrade(&content.slot),
			generation: content.seen.expect("painter exposes text"),
			segments,
			line_rects: window.line_rects,
			local: TextBox::of(doc.node(id)),
			matrix,
		}
	}

	/// An edit context's text window as `node`'s value, selection and runs.
	fn window(
		&mut self,
		node: &mut Node,
		id: NodeId,
		window: &AccessibleText,
		out: &mut Vec<(AkId, Node)>,
	) {
		let mut runs = std::mem::take(&mut self.cache.scratch.runs);
		text::edit_runs(window, &mut runs);
		self.push_window(node, id, window, &runs, out);
		self.cache.scratch.runs = runs;
	}

	/// Serializes a text window from its segmentation.
	fn push_window(
		&mut self,
		node: &mut Node,
		id: NodeId,
		window: &AccessibleText,
		runs: &[text::Run],
		out: &mut Vec<(AkId, Node)>,
	) {
		node.set_value(window.text.as_str());
		let base = text::edit_base(window);
		node.set_text_selection(text::selection(&window.text, id, runs, base, window.selection));
		let m = self.matrix(id);
		text::push_edit_runs(self.doc, id, window, runs, &m, out, &mut self.cache.scratch.kids);
	}

	/// Element `id`'s frame (it has a box). A space root's leaves its scroll
	/// out: its boxes stay put in its content space as it scrolls (the
	/// fixed ones that do not are [`Cache::dependents`]), and its inline
	/// content, placed by its overscroll, refreshes when it scrolls itself
	/// ([`Moved::of`]).
	fn frame(&mut self, id: NodeId, n: &DomNode) -> Frame {
		if self.cache.scratch.roots.contains_key(&id) {
			return Frame::ROOT;
		}
		Frame {
			m:       self.matrix(id),
			scroll:  n.scroll,
			painted: n.painted_scroll(self.doc.scale),
		}
	}

	/// The content space → space matrix of element `id` (with a box, exposed
	/// and [`spaced`]) as a space root: its position and scroll offset. `None`
	/// when its matrix is more than a translation and axis-aligned scale in
	/// the plane, which the platform's 2D transforms could not compose with
	/// its content's bounds exactly (its content then stays in its space).
	fn root(&mut self, id: NodeId, n: &DomNode) -> Option<Planar> {
		if !n.layout.has_box {
			return None;
		}
		let m = self.matrix(id);
		let planar = m.x_axis.x != 0.0
			&& m.y_axis.y != 0.0
			&& m.x_axis.y == 0.0
			&& m.x_axis.z == 0.0
			&& m.x_axis.w == 0.0
			&& m.y_axis.x == 0.0
			&& m.y_axis.z == 0.0
			&& m.y_axis.w == 0.0
			&& m.z_axis == Vec4::Z
			&& m.w_axis.z == 0.0
			&& m.w_axis.w == 1.0;
		let scroll = n.painted_scroll(self.doc.scale);
		planar.then(|| {
			let m = m * Mat4::from_translation(-scroll.extend(0.0));
			Planar {
				scale:  gfx::Vec2::new(m.x_axis.x, m.y_axis.y),
				origin: gfx::Vec2::new(m.w_axis.x, m.w_axis.y),
			}
		})
	}

	/// The space of node `id` (memoized): its nearest ancestor that is a
	/// space root, `None` for the viewport. Its bounds are in that root's
	/// content space.
	fn space(&mut self, id: NodeId) -> Option<NodeId> {
		if self.cache.scratch.roots.is_empty() {
			return None;
		}
		if let Some(p) = self.cache.scratch.placed.get(id).filter(|p| p.spaced) {
			return p.space;
		}
		let space = match self.doc.node(id).parent {
			Some(p) if self.cache.scratch.roots.contains_key(&p) => Some(p),
			Some(p) => self.space(p),
			None => None,
		};
		let p = self.cache.scratch.placed.get_or_default(id);
		p.space = space;
		p.spaced = true;
		space
	}

	/// Matrix from space `space` to viewport CSS px.
	fn viewport_of(&mut self, mut space: Option<NodeId>) -> Mat4 {
		let mut m = Mat4::IDENTITY;
		while let Some(root) = space {
			m = self.cache.scratch.roots[&root].matrix() * m;
			space = self.space(root);
		}
		m
	}

	/// `m`, a matrix into space `from`, as one into the space of `id`: the
	/// same unless `id` is placed outside its space root (its layout parent
	/// is above it). Records whether `id` (`follows`: its place in its space
	/// follows a scroll offset, see [`Self::matrix`]) is one of the
	/// [`Cache::dependents`].
	fn in_space(&mut self, id: NodeId, from: Option<NodeId>, m: Mat4, follows: bool) -> Mat4 {
		let space = self.space(id);
		let escaped = from != space;
		let dependents = &mut self.cache.dependents;
		if space.is_some() && (escaped || follows) {
			dependents.insert(id);
		} else if !dependents.is_empty() {
			dependents.remove(&id);
		}
		if escaped {
			self.viewport_of(space).inverse() * self.viewport_of(from) * m
		} else {
			m
		}
	}

	/// Matrix from `id`'s border box to its space ([`Self::space`];
	/// memoized).
	fn matrix(&mut self, id: NodeId) -> Mat4 {
		if let Some(m) = self.cache.scratch.placed.get(id).and_then(|p| p.matrix) {
			return m;
		}
		let doc = self.doc;
		let (from, m, content) = match layout::layout_parent(doc, id) {
			// Placed in a space root's content space: its scroll is left out.
			Some(p) if self.cache.scratch.roots.contains_key(&p) => {
				(Some(p), paint::to_parent_content(doc, id).1, true)
			},
			Some(p) => {
				let m = self.matrix(p);
				(self.space(p), m * paint::to_parent(doc, id).1, false)
			},
			None => (None, paint::to_parent(doc, id).1, false),
		};
		// A sticky box follows its scroller's scroll, a fixed one in a space
		// root's content space the root's (its frame leaves it out).
		let follows = match doc.node(id).style.computed.keyword(Property::Position) {
			Some(Keyword::Sticky) => true,
			Some(Keyword::Fixed) => content,
			_ => false,
		};
		let m = self.in_space(id, from, m, follows);
		self.cache.scratch.placed.get_or_default(id).matrix = Some(m);
		m
	}

	/// Element `id`'s border box in its space (inline elements: the union of
	/// their fragments); a space root's in its own content space, at its
	/// scroll offset.
	fn bounds(&mut self, id: NodeId, n: &DomNode) -> Option<gfx::Rect> {
		if !n.layout.has_box {
			return self.inline_bounds(id);
		}
		let local = gfx::Rect::new(0.0, 0.0, n.layout.width, n.layout.height);
		if self.cache.scratch.roots.contains_key(&id) {
			let scroll = n.painted_scroll(self.doc.scale);
			return Some(local.translate(scroll.x, scroll.y));
		}
		let m = self.matrix(id);
		Some(paint::map_rect(&m, &local))
	}

	/// The union of inline content `id`'s fragments in its space.
	fn inline_bounds(&mut self, id: NodeId) -> Option<gfx::Rect> {
		let (holder, inline) = layout::inline_layout(self.doc, id)?;
		let h = self.doc.node(holder);
		// A space root holds its content unscrolled in its content space,
		// where its painted scroll offset leaves the overscroll.
		let root = self.cache.scratch.roots.contains_key(&holder);
		let shift = if root { h.input.overscroll } else { -h.scroll };
		let union = inline
			.span_rects(id)
			.map(|r| r + shift)
			.reduce(|u, r| u.union(&r))?;
		let (from, m) = if root {
			(Some(holder), Mat4::IDENTITY)
		} else {
			(self.space(holder), self.matrix(holder))
		};
		let m = self.in_space(id, from, m, false);
		Some(paint::map_rect(&m, &union))
	}
}

#[cfg(test)]
mod trim_tests {
	use super::*;

	#[test]
	fn trim_shrinks_after_peak_but_not_steady() {
		let mut m: HashMap<u32, u64> = (0..100_000).map(|i| (i, 0)).collect();
		m.retain(|&k, _| k < 10_000);
		m.trim();
		assert!(m.capacity() <= 4 * m.len(), "{} for {}", m.capacity(), m.len());
		let cap = m.capacity();
		m.trim();
		assert_eq!(m.capacity(), cap);
		let mut small: HashMap<u32, u64> = (0..500).map(|i| (i, 0)).collect();
		small.clear();
		let cap = small.capacity();
		small.trim();
		assert_eq!(small.capacity(), cap);
	}

	#[test]
	fn small_walk_reuses_scratch_but_releases_an_exceptional_peak() {
		let mut cache = Cache::default();
		cache.scratch.roots.reserve(SCRATCH_RESERVE);
		cache.holders.reserve(SCRATCH_RESERVE);
		let ordinary = cache.scratch.roots.capacity();
		cache.trim();
		assert_eq!(cache.scratch.roots.capacity(), ordinary);
		assert!(cache.holders.capacity() < ordinary);

		cache.scratch.roots.reserve(4 * SCRATCH_RESERVE);
		cache.trim();
		assert!((SCRATCH_RESERVE..=2 * SCRATCH_RESERVE).contains(&cache.scratch.roots.capacity()));
	}
}

#[cfg(test)]
mod update_tests {
	use std::collections::BTreeMap;

	use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};

	use super::*;
	use crate::{
		Document,
		a11y::{Changes, Pending},
	};

	struct App {
		ui: Document,
	}

	/// Takes an applied update's changes without a word.
	struct Quiet;

	impl TreeChangeHandler for Quiet {
		fn node_added(&mut self, _: &NodeRef) {}

		fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}

		fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}

		fn node_removed(&mut self, _: &NodeRef) {}
	}

	/// Appends a paragraph reading `text` to `parent`; returns it and its
	/// text node.
	fn row(ui: &mut Document, parent: NodeId, text: &str) -> (NodeId, NodeId) {
		let p = ui.create(Tag::P);
		ui.append(parent, p);
		(p, ui.append_text(p, text))
	}

	/// An app whose `main` holds `rows` paragraphs ([`row`]).
	fn app(rows: usize) -> (App, NodeId, Vec<(NodeId, NodeId)>) {
		let mut ui = Document::new();
		let body = ui.body();
		let main = ui.create(Tag::Main);
		ui.append(body, main);
		let rows = (0..rows)
			.map(|at| row(&mut ui, main, &format!("row {at}")))
			.collect();
		(App { ui }, main, rows)
	}

	/// The nodes of `update` by id.
	fn by_id(update: TreeUpdate) -> BTreeMap<AkId, Node> {
		update.nodes.into_iter().collect()
	}

	/// The complete tree a fresh walk builds, as the platform holds it.
	fn fresh(app: &App) -> BTreeMap<AkId, Node> {
		by_id(tree(&app.ui, Some("T"), Shape::Platform))
	}

	#[test]
	fn focused_resolves_outside_references_for_descendants_and_ancestors() {
		let (mut app, main, _) = app(0);
		let ui = &mut app.ui;
		let (caption, _) = row(ui, main, "Caption");
		let (help, _) = row(ui, main, "Help");
		ui.set_attr(caption, "id", "cap");
		ui.set_attr(help, "id", "hint");
		let target = ui.create(Tag::Div);
		ui.set_attr(target, "tabindex", "0");
		ui.append(main, target);
		let button = ui.create(Tag::Button);
		ui.set_attr(button, "aria-labelledby", "missing cap hint");
		ui.set_attr(button, "aria-describedby", "hint");
		ui.append(target, button);
		ui.focus(target);
		ui.flush();

		// No ancestor or target has an ID or a reference.
		let probe = ui.accessibility_focused(None);
		assert_eq!(probe.focus, node_id(target));
		let nodes = by_id(probe);
		assert_eq!(nodes[&node_id(button)].label(), Some("Caption Help"));
		assert_eq!(nodes[&node_id(button)].description(), Some("Help"));
		assert!(!nodes.contains_key(&node_id(caption)));

		ui.set_attr(main, "aria-labelledby", "cap");
		ui.set_attr(main, "aria-describedby", "hint");
		ui.focus(button);
		ui.flush();
		let nodes = by_id(ui.accessibility_focused(None));
		assert_eq!(nodes[&node_id(main)].label(), Some("Caption"));
		assert_eq!(nodes[&node_id(main)].description(), Some("Help"));
		assert_eq!(nodes[&node_id(button)].label(), Some("Caption Help"));
	}

	#[test]
	fn focused_field_labels_follow_attachment_and_retargeting() {
		let (mut app, main, _) = app(0);
		let ui = &mut app.ui;
		let target = ui.create(Tag::Div);
		ui.set_attr(target, "tabindex", "0");
		ui.append(main, target);
		let field = ui.create(Tag::Input);
		ui.set_attr(field, "id", "user");
		ui.set_attr(field, "placeholder", "Fallback");
		ui.append(target, field);
		let label = ui.create(Tag::Label);
		ui.set_attr(label, "for", "user");
		ui.append_text(label, "Name");
		ui.append(main, label);
		ui.focus(target);
		let check = |ui: &mut Document, expected: &str| {
			ui.flush();
			let nodes = by_id(ui.accessibility_focused(None));
			assert_eq!(nodes[&node_id(field)].label(), Some(expected));
		};
		check(ui, "Name");
		ui.detach(label);
		check(ui, "Fallback");
		ui.append(main, label);
		check(ui, "Name");
		ui.focus(field);
		ui.set_attr(label, "for", "other");
		check(ui, "Fallback");
		ui.set_attr(label, "for", "user");
		check(ui, "Name");
		ui.remove_attr(label, "for");
		check(ui, "Fallback");
		ui.set_attr(label, "for", "user");
		ui.remove(label);
		check(ui, "Fallback");
	}

	#[test]
	fn duplicate_references_use_tree_order_in_every_snapshot() {
		let (mut app, main, _) = app(0);
		let ui = &mut app.ui;
		let (first, _) = row(ui, main, "First");
		let (second, _) = row(ui, main, "Second");
		ui.set_attr(first, "id", "cap");
		ui.set_attr(second, "id", "cap");
		let button = ui.create(Tag::Button);
		ui.set_attr(button, "aria-labelledby", "cap");
		ui.append(main, button);
		ui.focus(button);
		let check = |ui: &mut Document, expected: &str| {
			ui.flush();
			let update = ui.accessibility_update(None, false).unwrap();
			for snapshot in [update, ui.accessibility_tree(None), ui.accessibility_focused(None)] {
				assert_eq!(by_id(snapshot)[&node_id(button)].label(), Some(expected));
			}
		};
		check(ui, "First");
		ui.insert_before(main, second, Some(first));
		check(ui, "Second");
	}

	/// Painted text with a width-dependent line box and a read counter.
	struct Cells {
		text:  String,
		stamp: u64,
		reads: Rc<std::cell::Cell<usize>>,
	}

	impl crate::Painted for Cells {
		fn paint(&mut self, _: &mut crate::PaintCx<'_>) {}

		fn accessible_generation(&self) -> Option<u64> {
			Some(self.stamp)
		}

		fn accessible_text(&self, doc: &Document, id: NodeId) -> AccessibleText {
			self.reads.set(self.reads.get() + 1);
			AccessibleText {
				text: self.text.clone(),
				selection: (2, 2),
				line_rects: vec![gfx::Rect::new(0.0, 0.0, doc.box_size(id).w, 20.0)],
				..AccessibleText::default()
			}
		}
	}

	#[test]
	fn painted_runs_reuse_segmentation_when_geometry_moves() {
		let (mut app, main, _) = app(0);
		let body = app.ui.body();
		let spacer = app.ui.create(Tag::Div);
		app.ui.set_style(spacer, "height:10px");
		app.ui.insert_before(body, spacer, Some(main));
		let grid = app.ui.create(Tag::Div);
		app.ui.set_style(grid, "width:100px;height:40px");
		app.ui.append(main, grid);
		let reads = Rc::new(std::cell::Cell::new(0));
		app.ui.set_painted(grid, Cells {
			text:  format!("{}\nend", "a".repeat(256)),
			stamp: 1,
			reads: Rc::clone(&reads),
		});
		app.ui.flush();
		let first = by_id(app.ui.accessibility_update(Some("T"), false).unwrap());
		assert_eq!(reads.get(), 1);
		let run = first[&node_id(grid)].children()[1];
		let initial = &first[&run];
		assert_eq!(initial.value(), Some("a\n"), "a second run on the same line");
		let mut expected = initial.clone();
		let original = initial.bounds().unwrap();
		let count = |app: &App| app.ui.a11y.cache.scratch.painted_segmentations;
		assert_eq!(count(&app), 1);

		app.ui.set_style(spacer, "height:30px");
		app.ui.flush();
		let moved = by_id(app.ui.accessibility_update(Some("T"), false).unwrap());
		assert!(app.ui.a11y.cache.scratch.visited.contains(&grid));
		assert_eq!(reads.get(), 1, "a move needs just the held local rectangles");
		assert_eq!(count(&app), 1);
		let placed = moved[&run].bounds().unwrap();
		assert_eq!((placed.y0 - original.y0, placed.y1 - original.y1), (20.0, 20.0));
		expected.set_bounds(placed);
		assert_eq!(moved[&run], expected, "all non-geometry properties stand");

		app.ui.set_style(grid, "width:150px;height:40px");
		app.ui.flush();
		let resized = by_id(app.ui.accessibility_update(Some("T"), false).unwrap());
		assert_eq!(reads.get(), 2, "the width-dependent local rectangle is read again");
		assert_eq!(count(&app), 1, "resizing does not segment text");
		let wider = resized[&run].bounds().unwrap();
		assert_eq!(wider.x1 - wider.x0, 150.0);
		expected.set_bounds(wider);
		assert_eq!(resized[&run], expected);

		{
			let mut content = app.ui.painted_mut::<Cells>(grid).unwrap();
			content.stamp += 1;
			content.text = "new".into();
		}
		let changed = by_id(app.ui.accessibility_update(Some("T"), false).unwrap());
		assert_eq!(changed[&node_id(grid)].value(), Some("new"));
		assert_eq!(count(&app), 2, "a new generation resegments");

		app.ui.set_painted(grid, Cells {
			text:  "replacement".into(),
			stamp: 2,
			reads: Rc::clone(&reads),
		});
		app.ui.flush();
		let replaced = by_id(app.ui.accessibility_update(Some("T"), false).unwrap());
		assert_eq!(replaced[&node_id(grid)].value(), Some("replacement"));
		assert_eq!(count(&app), 3, "a new painter may reuse a generation number");
	}

	#[test]
	fn a_tree_sent_after_skipped_updates_is_the_fresh_one() {
		let (mut app, main, mut rows) = app(12);
		// A frame's worth of changes: a row leaves, one changes, one joins.
		let frame = |app: &mut App, rows: &mut Vec<(NodeId, NodeId)>, round: usize| {
			let (gone, _) = rows.remove(0);
			app.ui.remove(gone);
			app.ui.set_text(rows[0].1, &format!("changed {round}"));
			rows.push(row(&mut app.ui, main, &format!("new {round}")));
			app.ui.update(0.0);
		};
		// Nobody reads the window yet: frames pass without an update.
		for round in 0..3 {
			frame(&mut app, &mut rows, round);
		}
		let first = app
			.ui
			.accessibility_update(Some("T"), true)
			.expect("complete tree");
		assert!(first.tree.is_some(), "the first update is complete");
		let mut platform = Tree::new(first.clone(), true);
		assert_eq!(by_id(first), fresh(&app), "on activation");

		// The host sends nothing for longer than the record holds.
		for round in 3..200 {
			frame(&mut app, &mut rows, round);
		}
		assert!(matches!(app.ui.a11y.changes, Changes::All(_)), "the record overflowed");
		let update = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("changes");
		assert!(update.tree.is_none(), "incremental against the tree it sent");
		platform.update_and_process_changes(update, &mut Quiet);
		let state = platform.state();
		let mut held = BTreeMap::new();
		let mut stack = vec![state.root()];
		while let Some(node) = stack.pop() {
			held.insert(node.locate().0, node.data().clone());
			stack.extend(node.children());
		}
		assert_eq!(held, fresh(&app), "after the skipped updates");
		let cache = &app.ui.a11y.cache;
		assert!(cache.entries.iter().all(|(node, _)| app.ui.contains(node)), "freed nodes forgotten");

		// Asked for again (another reader activates) after more of them.
		for round in 200..203 {
			frame(&mut app, &mut rows, round);
		}
		let again = app
			.ui
			.accessibility_update(Some("T"), true)
			.expect("complete tree");
		assert_eq!(by_id(again), fresh(&app), "on another activation");
	}

	#[test]
	fn freed_nodes_are_forgotten_by_the_next_update() {
		let (mut app, main, mut rows) = app(4);
		app.ui.update(0.0);
		app.ui.accessibility_update(Some("T"), false);
		let known = app.ui.a11y.cache.entries.len();
		for round in 0..50 {
			let (gone, _) = rows.remove(0);
			app.ui.remove(gone);
			rows.push(row(&mut app.ui, main, &format!("new {round}")));
			app.ui.update(0.0);
			app.ui.accessibility_update(Some("T"), false);
			assert_eq!(app.ui.a11y.cache.entries.len(), known, "round {round}");
		}
		// More freed between two updates than the list holds.
		for round in 50..80 {
			let (gone, _) = rows.remove(0);
			app.ui.remove(gone);
			rows.push(row(&mut app.ui, main, &format!("new {round}")));
		}
		assert!(app.ui.a11y.cache.swamped, "the list gave up");
		app.ui.update(0.0);
		app.ui.accessibility_update(Some("T"), false);
		assert_eq!(app.ui.a11y.cache.entries.len(), known, "every node checked");
	}

	/// A freed node's slot goes to a new node before the next update: what
	/// the freed node held is still released, so a child that outlived it is
	/// sent again once it is attached elsewhere.
	#[test]
	fn a_reused_slot_still_releases_what_the_freed_node_held() {
		let (mut app, main, _) = app(1);
		let (gone, kept) = row(&mut app.ui, main, "kept");
		app.ui.update(0.0);
		let first = app
			.ui
			.accessibility_update(Some("T"), true)
			.expect("first tree");
		let mut platform = Tree::new(first, true);

		app.ui.detach(kept);
		app.ui.remove(gone);
		let (new, _) = row(&mut app.ui, main, "new");
		assert_eq!(node_id(new).0 as u32, node_id(gone).0 as u32, "the slot is reused");
		for reattach in [false, true] {
			if reattach {
				app.ui.append(main, kept);
			}
			app.ui.update(0.0);
			let update = app
				.ui
				.accessibility_update(Some("T"), false)
				.expect("changed");
			platform.update_and_process_changes(update, &mut Count::default());
			assert_eq!(held(&platform), fresh(&app), "reattached: {reattach}");
		}
	}

	#[test]
	fn a_text_change_walks_its_ancestors_and_itself() {
		let (mut app, main, rows) = app(8);
		app.ui.update(0.0);
		app.ui.accessibility_update(Some("T"), false);
		let (p, text) = rows[3];
		app.ui.set_text(text, "row X");
		app.ui.update(0.0);
		let update = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("text changed");
		assert!(by_id(update).contains_key(&node_id(text)), "the changed node is sent");
		let chain = [app.ui.root(), app.ui.body(), main, p, text];
		let visited = &app.ui.a11y.cache.scratch.visited;
		assert!(visited.contains(&text), "the changed node is rebuilt");
		assert!(visited.iter().all(|node| chain.contains(node)), "{visited:?} outside {chain:?}");
	}

	/// Counts what an applied update changes in the platform's tree.
	#[derive(Default)]
	struct Count {
		added:   usize,
		updated: usize,
		removed: usize,
	}

	impl TreeChangeHandler for Count {
		fn node_added(&mut self, _: &NodeRef) {
			self.added += 1;
		}

		fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {
			self.updated += 1;
		}

		fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}

		fn node_removed(&mut self, _: &NodeRef) {
			self.removed += 1;
		}
	}

	/// The nodes the platform holds, by id.
	fn held(platform: &Tree) -> BTreeMap<AkId, Node> {
		let mut held = BTreeMap::new();
		let mut stack = vec![platform.state().root()];
		while let Some(node) = stack.pop() {
			held.insert(node.locate().0, node.data().clone());
			stack.extend(node.children());
		}
		held
	}

	/// Mounts a code row reading `text` in three spans: the row and its
	/// spans' parent.
	fn code_row(ui: &mut Document, text: &str) -> (NodeId, NodeId) {
		let row = ui.create(Tag::Div);
		let line = ui.create(Tag::Span);
		ui.append(row, line);
		tokens(ui, line, text);
		(row, line)
	}

	/// Fills `line` with three spans reading `text`, as a highlighter paints
	/// a line again.
	fn tokens(ui: &mut Document, line: NodeId, text: &str) {
		#[derive(Clone, Copy, PartialEq, Eq, Hash)]
		struct Slot(u64, u8);
		struct Gen(u64);
		let generation = if let Some(g) = ui.state_mut::<Gen>(line) {
			g.0 = g.0.wrapping_add(1);
			g.0
		} else {
			ui.set_state(line, Gen(1));
			1
		};
		ui.reconcile_children(
			line,
			(0..3u8).map(|k| (line, Slot(generation, k), k)),
			|doc, parent, _, &k| {
				let token = doc.create(Tag::Span);
				doc.append_text(token, &format!("{text}.{k}"));
				doc.append(parent, token);
				token
			},
			|_, _, _, _| {},
		);
	}

	#[test]
	fn a_change_in_a_virtual_list_sends_its_item_and_a_moving_window_reindexes_items() {
		let (mut app, main, _) = app(0);
		app.ui
			.set_style(main, "display:block;height:400px;overflow:auto");
		let list = app.ui.create(Tag::Div);
		app.ui.append(main, list);
		app.ui
			.set_uniform_items(list, crate::ItemSelection::Mount, 1000, 20.0);
		app.ui.flush();
		let window = app.ui.wanted_items(list);
		let mut rows: Vec<(NodeId, NodeId)> = window
			.clone()
			.map(|i| code_row(&mut app.ui, &format!("line {i}")))
			.collect();
		for &(row, _) in &rows {
			app.ui.append(list, row);
		}
		let mount = |app: &mut App, first: usize, rows: &[(NodeId, NodeId)]| {
			let els: Vec<NodeId> = rows.iter().map(|&(row, _)| row).collect();
			app.ui.set_mounted_items(list, first, &els);
			app.ui.update(0.0);
		};
		mount(&mut app, window.start, &rows);
		assert!(rows.len() >= 20, "a window of {} rows", rows.len());
		let first = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("first tree");
		let mut platform = Tree::new(first, true);

		// A highlighter paints one line again: new spans, new text nodes.
		tokens(&mut app.ui, rows[7].1, "edited");
		app.ui.update(0.0);
		let update = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("changed");
		let sent: Vec<usize> = update
			.nodes
			.iter()
			.map(|(_, n)| n.children().len())
			.collect();
		assert!(sent.len() <= 4 && sent.iter().all(|&kids| kids <= 3), "sent {sent:?}");
		let values: Vec<&str> = update.nodes.iter().filter_map(|(_, n)| n.value()).collect();
		assert_eq!(values, ["edited.0", "edited.1", "edited.2"]);
		platform.update_and_process_changes(update, &mut Quiet);
		assert_eq!(held(&platform), fresh(&app));

		// The window moves on: its first row leaves, one joins at its end.
		let (gone, _) = rows.remove(0);
		app.ui.remove(gone);
		let end = window.end;
		let joined = code_row(&mut app.ui, &format!("line {end}"));
		app.ui.append(list, joined.0);
		rows.push(joined);
		mount(&mut app, window.start + 1, &rows);
		let update = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("moved");
		let mut count = Count::default();
		platform.update_and_process_changes(update, &mut count);
		assert_eq!((count.added, count.removed), (4, 4), "a row and its three labels each way");
		assert!(
			count.updated <= rows.len() + 1,
			"{} updated for {} rows: the rows move up one place, their content stays",
			count.updated,
			rows.len()
		);
		assert_eq!(held(&platform), fresh(&app));
	}

	#[test]
	fn inspection_leaves_virtual_items_out_as_the_platform_filters_them() {
		let (mut app, main, _) = app(0);
		app.ui
			.set_style(main, "display:block;height:400px;overflow:auto");
		let list = app.ui.create(Tag::Div);
		app.ui.append(main, list);
		app.ui
			.set_uniform_items(list, crate::ItemSelection::Mount, 100, 20.0);
		app.ui.flush();
		let window = app.ui.wanted_items(list);
		let rows: Vec<(NodeId, NodeId)> = window
			.clone()
			.map(|i| code_row(&mut app.ui, &format!("line {i}")))
			.collect();
		for &(row, _) in &rows {
			app.ui.append(list, row);
		}
		let els: Vec<NodeId> = rows.iter().map(|&(row, _)| row).collect();
		app.ui.set_mounted_items(list, window.start, &els);
		app.ui.update(0.0);
		let platform = by_id(tree(&app.ui, Some("T"), Shape::Platform));
		let inspected = by_id(app.ui.accessibility_tree(Some("T")));
		let row = node_id(rows[0].0);
		assert!(platform.contains_key(&row), "the platform holds the item");
		assert!(!inspected.contains_key(&row), "a reader never sees it");
		let labels = |tree: &BTreeMap<AkId, Node>| -> Vec<String> {
			let mut labels: Vec<String> = tree
				.values()
				.filter_map(|n| n.value().map(str::to_owned))
				.collect();
			labels.sort();
			labels
		};
		assert_eq!(labels(&inspected), labels(&platform), "the same text either way");
		assert!(inspected.values().all(|n| !n.children().contains(&row)), "no node lists the item");
	}

	#[test]
	fn content_hidden_through_a_rebuild_of_everything_comes_back_as_it_is() {
		let (mut app, main, _) = app(0);
		// A labelled panel whose rows sit in a silent group: the group's
		// content joins the panel's children.
		let panel = app.ui.create(Tag::Div);
		app.ui.set_attr(panel, "aria-label", "Panel");
		app.ui.append(main, panel);
		let group = app.ui.create(Tag::Div);
		app.ui.append(panel, group);
		let rows: Vec<(NodeId, NodeId)> = (0..3)
			.map(|i| row(&mut app.ui, group, &format!("row {i}")))
			.collect();
		app.ui.update(0.0);
		let first = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("first tree");
		let mut platform = Tree::new(first, true);

		// The panel hides and a row inside it goes, among more changes than
		// the record holds: the update rebuilds everything it walks, which
		// stops at the hidden panel.
		app.ui.set_attr(panel, "aria-hidden", "true");
		app.ui.remove(rows[0].0);
		let replacement = row(&mut app.ui, group, "replacement");
		for _ in 0..200 {
			let span = app.ui.create(Tag::Span);
			app.ui.append(main, span);
			app.ui.remove(span);
		}
		app.ui.update(0.0);
		assert!(matches!(app.ui.a11y.changes, Changes::All(_)), "the record overflowed");
		let hidden = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("panel hidden");
		platform.update_and_process_changes(hidden, &mut Quiet);

		app.ui.remove_attr(panel, "aria-hidden");
		app.ui.update(0.0);
		let shown = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("panel shown");
		assert!(shown.tree.is_none(), "an incremental update brings the panel back");
		let gone = node_id(rows[0].0);
		assert!(
			shown
				.nodes
				.iter()
				.all(|(_, n)| !n.children().contains(&gone)),
			"no node lists the removed row"
		);
		assert!(
			shown
				.nodes
				.iter()
				.any(|(id, _)| *id == node_id(replacement.0)),
			"the replacement joins, not the freed row"
		);
		platform.update_and_process_changes(shown, &mut Quiet);
		assert_eq!(held(&platform), fresh(&app));
	}

	#[test]
	fn replacing_a_field_exposes_only_the_new_owners_text_runs() {
		let (mut app, main, _) = app(0);
		let old = app.ui.create(Tag::Textarea);
		app.ui.append(main, old);
		app.ui.set_input_value(old, "old\nsecond\nthird");
		app.ui.update(0.0);
		let first = app.ui.accessibility_update(Some("T"), false).unwrap();
		let mut platform = Tree::new(first, true);

		app.ui.remove(old);
		let fresh_field = app.ui.create(Tag::Textarea);
		app.ui.append(main, fresh_field);
		app.ui.set_input_value(fresh_field, "日本");
		app.ui.update(1.0);
		let update = app.ui.accessibility_update(Some("T"), false).unwrap();
		assert!(update.tree.is_none(), "slot reuse should not need a full fallback");
		let id = node_id(fresh_field);
		let field = update.nodes.iter().find(|(k, _)| *k == id).unwrap();
		let sel = field.1.text_selection().unwrap();
		assert!(field.1.children().contains(&sel.focus.node));
		platform.update_and_process_changes(update, &mut Quiet);
		assert_eq!(held(&platform), fresh(&app));
	}

	#[test]
	fn an_update_listing_a_child_the_platform_lacks_becomes_the_whole_tree() {
		let (mut app, main, rows) = app(3);
		app.ui.update(0.0);
		let first = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("first tree");
		let mut platform = Tree::new(first, true);

		// The walk loses track of a row the platform holds (as stale outputs
		// once did): the next update lists it without sending it.
		let (lost, _) = rows[0];
		app.ui
			.a11y
			.cache
			.entries
			.get_mut(lost)
			.expect("row entry")
			.live = false;
		row(&mut app.ui, main, "joined");
		app.ui.update(0.0);
		let update = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("row joined");
		assert!(update.tree.is_some(), "the whole tree replaces an update the platform lacks");
		platform.update_and_process_changes(update, &mut Quiet);
		assert_eq!(held(&platform), fresh(&app));
	}

	/// Mounts a chain of `depth` divs under `parent`, each appended to the
	/// one before once attached, with `leaves` paragraphs each (every node
	/// a recorded root nesting the ones below it, as rendering a list
	/// records them); returns the chain's top and how many nodes it holds.
	fn chain(ui: &mut Document, parent: NodeId, depth: usize, leaves: usize) -> (NodeId, usize) {
		let top = ui.create(Tag::Div);
		ui.append(parent, top);
		let mut at = top;
		let mut count = 1;
		for level in 0..depth {
			for leaf in 0..leaves {
				row(ui, at, &format!("{level}.{leaf}"));
				count += 2;
			}
			let next = ui.create(Tag::Div);
			ui.append(at, next);
			at = next;
			count += 1;
		}
		(top, count)
	}

	/// The update after the last one, with the steps the reference check
	/// took.
	fn holds_steps(app: &mut App) -> usize {
		app.ui.a11y.cache.scratch.holds_steps = 0;
		app.ui.update(0.0);
		app.ui.accessibility_update(Some("T"), false);
		app.ui.a11y.cache.scratch.holds_steps
	}

	#[test]
	fn a_nested_mount_checks_its_references_in_linear_steps() {
		let (mut app, main, _) = app(1);
		let caption = app.ui.create(Tag::Span);
		app.ui.set_attr(caption, "id", "cap");
		app.ui.append(main, caption);
		app.ui.append_text(caption, "Caption");
		let button = app.ui.create(Tag::Button);
		app.ui.set_attr(button, "aria-labelledby", "cap");
		app.ui.append(main, button);
		app.ui.update(0.0);
		app.ui
			.accessibility_update(Some("T"), false)
			.expect("first tree");

		// A big mount and a handful of holders: their climbs answer.
		chain(&mut app.ui, main, 200, 8);
		let steps = holds_steps(&mut app);
		assert!((1..=64).contains(&steps), "{steps} steps for one holder");

		// Many holders, deep: the mount's walk answers, each node once
		// though every node of it is a recorded root.
		let side = app.ui.create(Tag::Div);
		app.ui.append(main, side);
		for at in 0..64 {
			let (mut deepest, _) = chain(&mut app.ui, side, 16, 0);
			let holder = app.ui.create(Tag::Span);
			app.ui.set_attr(holder, "id", format!("deep{at}"));
			while let Some(&child) = app.ui.node(deepest).children.first() {
				deepest = child;
			}
			app.ui.append(deepest, holder);
		}
		app.ui.update(0.0);
		app.ui.accessibility_update(Some("T"), false);
		let (_, nodes) = chain(&mut app.ui, main, 48, 2);
		let steps = holds_steps(&mut app);
		// Walking each recorded root's subtree took about `depth / 2` times
		// as many.
		assert!((1..=6 * nodes).contains(&steps), "{steps} steps for {nodes} nodes");
	}

	#[test]
	fn a_holder_moving_with_its_subtree_renames_its_referrer() {
		let (mut app, main, _) = app(1);
		let source = app.ui.create(Tag::Section);
		app.ui.append(main, source);
		let (top, _) = chain(&mut app.ui, source, 6, 1);
		let mut deepest = top;
		while let Some(&child) = app.ui.node(deepest).children.last() {
			deepest = child;
		}
		let caption = app.ui.create(Tag::Span);
		app.ui.set_attr(caption, "id", "cap");
		app.ui.append(deepest, caption);
		app.ui.append_text(caption, "Caption");
		let button = app.ui.create(Tag::Button);
		app.ui.set_attr(button, "aria-labelledby", "cap");
		app.ui.append(main, button);
		app.ui.append_text(button, "content");
		// Holders elsewhere, so the check walks rather than skips.
		for at in 0..4 {
			let other = app.ui.create(Tag::Span);
			app.ui.set_attr(other, "id", format!("other{at}"));
			app.ui.append(main, other);
		}
		app.ui.update(0.0);
		let first = app
			.ui
			.accessibility_update(Some("T"), false)
			.expect("first tree");
		let mut platform = Tree::new(first, true);
		let label = |platform: &Tree| held(platform)[&node_id(button)].label().map(str::to_owned);
		assert_eq!(label(&platform).as_deref(), Some("Caption"));

		let step = |app: &mut App, platform: &mut Tree| {
			app.ui.update(0.0);
			if let Some(update) = app.ui.accessibility_update(Some("T"), false) {
				platform.update_and_process_changes(update, &mut Quiet);
			}
			assert_eq!(held(platform), fresh(app));
		};
		app.ui.detach(top);
		step(&mut app, &mut platform);
		assert_eq!(label(&platform).as_deref(), Some("content"), "its label left with the subtree");
		app.ui.append(main, top);
		step(&mut app, &mut platform);
		assert_eq!(label(&platform).as_deref(), Some("Caption"), "and came back with it");
		app.ui.remove(top);
		step(&mut app, &mut platform);
		assert_eq!(label(&platform).as_deref(), Some("content"), "and left freed");
	}

	#[test]
	fn only_a_change_at_the_focus_is_an_echo() {
		let (mut app, main, rows) = app(1);
		let field = app.ui.create(Tag::Input);
		app.ui.append(main, field);
		let button = app.ui.create(Tag::Button);
		app.ui.append(main, button);
		app.ui.focus(field);
		let pending = |app: &mut App| {
			app.ui.update(0.0);
			(app.ui.accessibility_pending(Some("T")), app.ui.accessibility_echo())
		};
		assert_eq!(pending(&mut app), (Pending::Urgent, false), "the first tree");
		app.ui.accessibility_update(Some("T"), false);

		app.ui.set_text(rows[0].1, "changed");
		assert_eq!(pending(&mut app), (Pending::Deferrable, false), "away from the focus");
		app.ui.set_input_value(field, "typed");
		assert_eq!(pending(&mut app), (Pending::Urgent, true), "typing into the focused field");
		// Unsent, the typing stays recorded: the move still outranks it.
		app.ui.focus(button);
		assert_eq!(pending(&mut app), (Pending::Urgent, false), "a focus move");
	}

	/// A xorshift generator: the same mutations on every run.
	struct Rng(u64);

	impl Rng {
		/// The next number below `n`.
		fn below(&mut self, n: usize) -> usize {
			self.0 ^= self.0 << 13;
			self.0 ^= self.0 >> 7;
			self.0 ^= self.0 << 17;
			(self.0 % n as u64) as usize
		}

		/// One of `items`.
		fn pick<T: Copy>(&mut self, items: &[T]) -> T {
			items[self.below(items.len())]
		}
	}

	/// Whether `node` is `of` or inside it.
	fn inside(ui: &Document, node: NodeId, of: NodeId) -> bool {
		let mut at = Some(node);
		while let Some(n) = at {
			if n == of {
				return true;
			}
			at = ui.node(n).parent;
		}
		false
	}

	/// Toggles attribute `name` (set to `value`) on `node`.
	fn toggle(ui: &mut Document, node: NodeId, name: &str, value: &'static str) {
		if ui.attr(node, name).is_some() {
			ui.remove_attr(node, name);
		} else {
			ui.set_attr(node, name, value);
		}
	}

	/// One random mutation of the nodes in `pool` below `main` (`lists`:
	/// the virtual containers); only creations while the pool is small.
	fn mutate(
		ui: &mut Document,
		rng: &mut Rng,
		pool: &mut Vec<NodeId>,
		lists: &mut Vec<NodeId>,
		main: NodeId,
	) {
		pool.retain(|&n| ui.contains(n));
		let field = |ui: &Document, n: NodeId| {
			matches!(ui.node(n).kind, NodeKind::Element(Tag::Input | Tag::Textarea))
		};
		let parents: Vec<NodeId> = pool
			.iter()
			.copied()
			.filter(|&n| !ui.node(n).is_text() && !field(ui, n))
			.collect();
		let inner: Vec<NodeId> = parents.iter().copied().filter(|&n| n != main).collect();
		let any = rng.pick(pool);
		let inner = if inner.is_empty() {
			main
		} else {
			rng.pick(&inner)
		};
		let parent = rng.pick(&parents);
		match if pool.len() < 40 { 0 } else { rng.below(20) } {
			0..=4 => {
				const TAGS: [Tag; 12] = [
					Tag::Div,
					Tag::Div,
					Tag::Span,
					Tag::P,
					Tag::Button,
					Tag::Section,
					Tag::Ul,
					Tag::Li,
					Tag::A,
					Tag::Label,
					Tag::Input,
					Tag::Textarea,
				];
				let tag = rng.pick(&TAGS);
				let el = ui.create(tag);
				if tag == Tag::A {
					ui.set_attr(el, "href", "#");
				}
				if !field(ui, el) && rng.below(3) > 0 {
					pool.push(ui.append_text(el, &format!("t{}", rng.below(100))));
				}
				ui.append(parent, el);
				pool.push(el);
			},
			5 => pool.push(ui.append_text(parent, &format!("x{}", rng.below(100)))),
			6 if any != main => ui.remove(any),
			7 if any != main && ui.node(any).parent.is_some() => ui.detach(any),
			8 | 9 if any != main && !inside(ui, parent, any) => {
				let kids = ui.node(parent).children.clone();
				let before = (!kids.is_empty() && rng.below(2) == 0)
					.then(|| rng.pick(&kids))
					.filter(|&before| before != any);
				if ui.node(any).parent.is_some() {
					ui.detach(any);
				}
				ui.insert_before(parent, any, before);
			},
			10 => toggle(ui, inner, "aria-hidden", "true"),
			11 => toggle(ui, inner, "inert", ""),
			12 => toggle(ui, inner, "aria-label", "L"),
			13 | 14 => {
				const STYLES: [&str; 12] = [
					"",
					"display:none",
					"visibility:hidden",
					"display:contents",
					"display:flex",
					"height:20px;overflow:auto",
					"height:15px;overflow:hidden",
					"position:sticky;top:0",
					"position:fixed;top:5px",
					"position:absolute;left:3px;top:2px",
					"transform:translateX(5px)",
					"width:10px;white-space:pre-wrap",
				];
				ui.set_style(inner, rng.pick(&STYLES));
			},
			15 => {
				const ROLES: [&str; 5] = ["none", "group", "list", "listitem", "presentation"];
				if ui.attr(inner, "role").is_some() {
					ui.remove_attr(inner, "role");
				} else {
					ui.set_attr(inner, "role", rng.pick(&ROLES));
				}
			},
			16 => {
				let name = rng.pick(&["id", "aria-labelledby", "aria-describedby", "for"]);
				ui.set_attr(inner, name, format!("r{}", rng.below(6)));
			},
			17 => {
				let value = format!("v{} w{}\nline", rng.below(100), rng.below(10));
				match ui.node(any).kind {
					NodeKind::Text(_) => ui.set_text(any, &value[..rng.below(4)]),
					NodeKind::Element(Tag::Input | Tag::Textarea) => ui.set_input_value(any, &value),
					NodeKind::Element(Tag::Button) if inside(ui, any, ui.root()) => ui.focus(any),
					NodeKind::Element(_) => {},
				}
			},
			18 if inner != main && rng.below(3) == 0 => ui.set_text(inner, ""),
			19 if matches!(ui.node(inner).kind, NodeKind::Element(Tag::Div))
				&& !lists.contains(&inner) =>
			{
				ui.set_style(inner, "display:block;height:100px;overflow:auto");
				ui.set_uniform_items(inner, crate::ItemSelection::Mount, 1000, 20.0);
				lists.push(inner);
			},
			_ => {},
		}
	}

	#[test]
	fn incremental_updates_keep_the_platform_tree_through_random_mutations() {
		for seed in 0..120 {
			let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (seed << 1 | 1));
			let (mut app, main, _) = app(0);
			let (mut pool, mut lists) = (vec![main], Vec::new());
			for _ in 0..80 {
				mutate(&mut app.ui, &mut rng, &mut pool, &mut lists, main);
			}
			app.ui.update(0.0);
			let first = app
				.ui
				.accessibility_update(Some("T"), false)
				.expect("first tree");
			let mut platform = Tree::new(first, true);
			for step in 0..60 {
				// Now and then frames go by without an update for longer than
				// the record holds (an idle client, a hidden window), as nodes
				// come and go.
				let churn = if rng.below(8) == 0 {
					100 + rng.below(300)
				} else {
					0
				};
				for _ in 0..churn {
					let span = app.ui.create(Tag::Span);
					app.ui.append(main, span);
					app.ui.remove(span);
				}
				for _ in 0..=rng.below(6) + churn / 5 {
					mutate(&mut app.ui, &mut rng, &mut pool, &mut lists, main);
				}
				lists.retain(|&list| app.ui.contains(list));
				for &list in &lists {
					let items: Vec<NodeId> = app
						.ui
						.node(list)
						.children
						.iter()
						.copied()
						.filter(|&c| !app.ui.node(c).is_text())
						.collect();
					app.ui.set_mounted_items(list, rng.below(900), &items);
				}
				app.ui.update(0.0);
				if let Some(update) = app.ui.accessibility_update(Some("T"), false) {
					assert!(
						update.tree.is_none(),
						"seed {seed} step {step}: an update lists children the platform lacks"
					);
					platform.update_and_process_changes(update, &mut Quiet);
				}
				assert_eq!(held(&platform), fresh(&app), "seed {seed} step {step}");
			}
		}
	}
}
