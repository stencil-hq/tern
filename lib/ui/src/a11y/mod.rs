//! Accessibility: the document as an [AccessKit](accesskit) tree for the
//! platform accessibility APIs (`VoiceOver`, Narrator, screen readers), and
//! assistive-technology actions back into the document.
//!
//! # The tree
//!
//! [`Document::accessibility_update`] maps the laid-out document the way a
//! browser does (HTML-AAM and WAI-ARIA 1.2):
//!
//! - The root is a `Window` node named by the window title; `html` and `body`
//!   are not exposed, their content hangs off the window.
//! - Roles come from tags (`button`, `a[href]` → link, `input` / `textarea` →
//!   text inputs, `h1`–`h4` → headings with a level, lists, tables, `nav` /
//!   `main` / `aside` / `header` / `footer` / named `section` / `article`
//!   landmarks, `img` and named `svg` → images, `hr` → separator, `code`,
//!   `mark`, `del`) and are overridden by the first recognized `role` token
//!   (`presentation` / `none` hide the element but keep its content, unless it
//!   is focusable). Generic elements that are clickable (a `Click` handler) or
//!   focusable become groups, generic scroll containers scroll views; other
//!   generic elements are left out (their content joins their nearest exposed
//!   ancestor's, as platform adapters would flatten them) unless they are space
//!   roots (below), items of a virtual container ([`crate::items`]) with
//!   content (adapters flatten them still; the platform's tree keeps each
//!   item's content under it, so the window moving re-indexes items, not every
//!   node inside them) or carry a name, a description, a live region or a busy
//!   state.
//! - Names follow accname: `aria-labelledby` > `aria-label` > native
//!   (`<label>`, `alt`, a field's `title` then `placeholder`) > content (for
//!   name-from-content roles: buttons, links, headings, cells, menu items,
//!   options, tabs, …) > `title`. Descriptions come from `aria-describedby`,
//!   else a `title` not used as the name.
//! - States: disabled (`disabled` on controls, `aria-disabled`), focusable and
//!   focused, `aria-checked` (with `mixed`), `aria-pressed`, `aria-expanded`,
//!   `aria-selected`, `aria-current`, `aria-haspopup`, `aria-level`,
//!   `aria-setsize` / `aria-posinset` (set on each item; the position becomes
//!   AccessKit's zero-based `position_in_set`), `aria-value*`, `aria-modal`,
//!   live regions (`aria-live`, `aria-atomic`, `aria-busy`, and the implicit
//!   ones of `alert`, `status`, `log`), read-only, required, placeholder.
//! - Text nodes are `Label` nodes whose value is their (whitespace-collapsed)
//!   text; content of roles with presentational children (buttons, tabs,
//!   options, checkboxes, images, …) only feeds their name.
//! - Pruned: `display: none` (and `[hidden]`), `aria-hidden="true"` and `inert`
//!   subtrees, generated pseudo-elements, SVG content, unnamed `svg` icons and
//!   generic leaves with nothing to say. `visibility: hidden` elements are
//!   skipped but their visible descendants stay.
//! - Bounds are the border boxes through transforms and scroll offsets, in
//!   viewport CSS px (the host's view points) composed with the `transform`s of
//!   their ancestors: an exposed element clipping its content (a scroll
//!   container) or moved as a layer (`position: absolute` / `fixed`, or
//!   transformed) whose place is a translation and axis-aligned scale carries
//!   its position and scroll offset as its `transform`, and its own bounds and
//!   those below it are in its unscrolled content space, so moving or scrolling
//!   it changes its node alone. Scroll containers report their scroll position
//!   and range and clip their children (AccessKit drops children scrolled far
//!   out of view).
//!
//! Text fields expose their value (masked for `type="password"`), their
//! caret and selection as a `text_selection`, and one `TextRun` child per
//! visual line (split every 255 characters) with character lengths
//! (grapheme clusters), per-character positions and widths from the shaped
//! paragraph, and word starts matching option-arrow motion, so a screen
//! reader can read and move by character, word and line. Elements with an
//! edit context ([`crate::input::edit`]) are text boxes (multi-line and
//! read-only per the context) exposing the window of text their app reports
//! the same way, one run per line bounded by the line boxes the app gives,
//! in place of their DOM content; `SetTextSelection` and
//! `ReplaceSelectedText` on them reach the app as
//! [`crate::BeforeInput::Select`] and [`crate::BeforeInput::Insert`].
//! Elements that paint their text themselves (a terminal grid) expose it
//! through their [`crate::Painted`] content
//! ([`crate::Painted::accessible_text`]): a
//! read-only multi-line text box unless the author gives a role, with the
//! window of text it reports exposed the same way, in place of their DOM
//! content.
//!
//! Node ids are stable per element ([`node_id`]: the slotmap key); the
//! window is [`WINDOW`].
//!
//! # Updates
//!
//! Updates are incremental. The document records every node it changes
//! (DOM, attributes, text, state, handlers, the longhands the tree reads)
//! and every node whose geometry changes (boxes moved or resized by layout,
//! inline content reflowed, scrolling, transforms). An update rebuilds the
//! changed nodes, those of their ancestors whose names come from their
//! content (the others only gather their children again) and the elements
//! naming or describing themselves after them by `id` or `<label>`; moved
//! subtrees only refresh their bounds, down to content whose place in its
//! scroll container's content space stands (scrolling one sends it alone,
//! moving a layer the layer alone). Everything else is reused as the last
//! update left it. The update carries the nodes whose value changed (a
//! parent whose children changed among them) and every node newly
//! reachable; the platform drops what is no longer reachable. The first
//! update, and one asked for with `full` (an assistive technology just
//! activated), carries the complete tree and its
//! [`TreeInfo`](accesskit::TreeInfo); incremental ones leave it out.
//! Painted text ([`crate::Painted::accessible_generation`]) is polled by its
//! generation at each
//! [`Document::accessibility_pending`] and update (hosts call them only
//! while an assistive technology is active): a changed generation rebuilds
//! its element, and its text is read only then.
//!
//! Updates coalesce: [`Document::accessibility_pending`] tells a host whether
//! the changes since the last update are urgent (the first tree, a focus
//! move, a change at or inside the focused element: send now) or may wait
//! ([`Pending::Deferrable`]: content streaming in, layout, scrolling), in
//! which case the host sends them at most every [`DEFER_MS`]. Platform
//! adapters pay per updated node (macOS filters each through its ancestry),
//! so deferrable content changing every frame reaches them at most four
//! times a second (less often during interaction).
//! While a wheel scroll goes on, geometry alone waits for it to pause, as
//! hover does: a scroll reaches them once it settles. A change at or inside
//! the focused element is urgent as the echo of what the user just did
//! ([`Document::accessibility_echo`]): the ones the document makes on its
//! own (a field following streamed output, hover styles in a focused list)
//! would otherwise send an update every frame, so a host lets those
//! coalesce too unless the user or an assistive technology acted since the
//! last update.
//!
//! # Actions
//!
//! [`Document::accessibility_action`] performs an assistive technology's
//! request: `Click` (and `Expand` / `Collapse`) runs the element's
//! primary-click path (`PointerDown`, `:active`, focus, `PointerUp`, `Click`),
//! `Focus` / `Blur` move keyboard focus, `ScrollIntoView` and the scroll
//! actions scroll containers, `SetValue` / `ReplaceSelectedText` edit a text
//! field through its normal edit path (undo, `Input` events),
//! `SetTextSelection` moves its caret, `ShowContextMenu` sends the secondary
//! press apps open context menus from, `Increment` / `Decrement` send `ArrowUp`
//! / `ArrowDown` to the element.

#[cfg(feature = "inspect")]
pub mod audit;
mod build;
mod names;
pub(crate) mod roles;
#[cfg(test)]
mod tests;
pub(crate) mod text;
#[cfg(feature = "inspect")]
pub mod touch;

use std::rc::Rc;

pub use accesskit;
use accesskit::{ActionRequest, TextSelection, TreeId, TreeUpdate};
use slotmap::{Key, KeyData};
use smallvec::SmallVec;
use stencil_hash::HashMap;

use self::build::Trim;
use crate::{
	AccessibleText, Atom, ComputedStyle, Document, EventKind, NodeId, Nodes, css::Property,
};

/// An [`accesskit::TreeUpdate`] of the root tree whose nodes the document
/// shares ([`Document::accessibility_changes`]): a platform that keeps nodes
/// holds these rather than copies of them.
pub struct Update {
	/// The new and changed nodes.
	pub nodes: Vec<(accesskit::NodeId, Rc<accesskit::Node>)>,
	/// The tree's information, on a complete update.
	pub tree:  Option<accesskit::TreeInfo>,
	/// The node with keyboard focus.
	pub focus: accesskit::NodeId,
}

impl From<Update> for TreeUpdate {
	fn from(update: Update) -> Self {
		Self {
			nodes:   update
				.nodes
				.into_iter()
				.map(|(id, node)| (id, Rc::unwrap_or_clone(node)))
				.collect(),
			tree:    update.tree,
			tree_id: TreeId::ROOT,
			focus:   update.focus,
		}
	}
}

impl From<TreeUpdate> for Update {
	/// `update` is of the root tree, as every update of a document is.
	fn from(update: TreeUpdate) -> Self {
		Self {
			nodes: update
				.nodes
				.into_iter()
				.map(|(id, node)| (id, Rc::new(node)))
				.collect(),
			tree:  update.tree,
			focus: update.focus,
		}
	}
}

/// An element's painted text ([`crate::Painted::accessible_text`]) and the
/// generation the tree last saw.
struct Content {
	/// The element's [`crate::Painted`] content.
	slot: Rc<crate::painted::Slot>,
	/// Its generation as last polled; `None` while it reports no text.
	seen: Option<u64>,
}

impl Content {
	/// The generation its content reports now (the last one seen while it
	/// is borrowed).
	fn generation(&self) -> Option<u64> {
		self
			.slot
			.value
			.try_borrow()
			.map_or(self.seen, |painted| painted.accessible_generation())
	}

	/// The window of text element `node` shows.
	fn text(&self, doc: &Document, node: NodeId) -> AccessibleText {
		self
			.slot
			.value
			.try_borrow()
			.map_or_default(|painted| painted.accessible_text(doc, node))
	}
}

/// The id of the tree's root `Window` node.
pub const WINDOW: accesskit::NodeId = accesskit::NodeId(0);

/// Bit 32 of an element id: the low bit of its slotmap version, always set
/// for live keys. Text runs and [`WINDOW`] leave it clear.
const ELEMENT_BIT: u64 = 1 << 32;

/// The AccessKit id of element `id` (its slotmap key, stable while the
/// element lives).
pub fn node_id(id: NodeId) -> accesskit::NodeId {
	accesskit::NodeId(id.data().as_ffi())
}

/// The element behind AccessKit id `id`; `None` for [`WINDOW`], text runs and
/// removed elements.
pub fn element(doc: &Document, id: accesskit::NodeId) -> Option<NodeId> {
	key(id).filter(|&node| doc.contains(node))
}

/// The document node AccessKit id `id` was made from (live or not); `None`
/// for [`WINDOW`] and text runs.
fn key(id: accesskit::NodeId) -> Option<NodeId> {
	(id.0 & ELEMENT_BIT != 0).then(|| NodeId::from(KeyData::from_ffi(id.0)))
}

/// What a recorded change of a node touched (see
/// [`A11yState::record`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
	/// Its content, attributes, state, handlers, children or a longhand the
	/// tree reads: rebuild it and whatever reads it.
	Node,
	/// Its geometry only (its box moved or resized, its inline content
	/// reflowed, it scrolled, its transform changed): refresh the bounds of
	/// its subtree.
	Geometry,
}

/// Whether a computed style change from `old` to `new` changes what the
/// accessibility tree shows of an element beyond geometry: the longhands
/// the tree reads (pruning, visibility, text whitespace, scroll
/// containers) and whether it is a layer (a space root, see
/// [`build::layer`]).
pub(crate) fn reads_style(old: &ComputedStyle, new: &ComputedStyle) -> bool {
	[
		Property::Display,
		Property::Visibility,
		Property::WhiteSpace,
		Property::OverflowX,
		Property::OverflowY,
	]
	.into_iter()
	.any(|p| old.get(p) != new.get(p))
		|| build::layer(old) != build::layer(new)
}

/// Text field `field`'s selection between two character indices, as
/// AccessKit positions.
///
/// `anchor` and `focus` count grapheme clusters over the whole value; the
/// result points into the field's text runs. `None` when `field` is not a
/// live text field.
pub fn field_selection(
	doc: &Document,
	field: NodeId,
	anchor: usize,
	focus: usize,
) -> Option<TextSelection> {
	text::char_selection(doc, field, anchor, focus)
}

/// Whether element `node` has an explicit role that `Increment` /
/// `Decrement` adjust (`slider`, `spinbutton`, `scrollbar`).
pub(crate) fn adjustable(doc: &Document, node: NodeId) -> bool {
	doc.attr(node, "role")
		.and_then(crate::AttrValue::text)
		.and_then(|value| roles::explicit(&value))
		.is_some_and(|role| matches!(role, roles::Explicit::Role(role) if roles::adjustable(role)))
}

/// Whether adjustable element `node` ([`adjustable`]) runs left to right:
/// a slider unless `aria-orientation` says `vertical`, a scroll bar only
/// when it says `horizontal` (ARIA's defaults). Its arrow keys along that
/// axis step it, so `Increment` presses → there and ↑ elsewhere.
pub(crate) fn horizontal(doc: &Document, node: NodeId) -> bool {
	let text = |name| {
		doc.attr(node, name)
			.and_then(crate::AttrValue::text)
			.map(|value| value.trim().to_ascii_lowercase())
	};
	let orientation = text("aria-orientation");
	match text("role").as_deref() {
		Some("slider") => orientation.as_deref() != Some("vertical"),
		Some("scrollbar") => orientation.as_deref() == Some("horizontal"),
		_ => false,
	}
}

/// The event subscriptions of an element that make it actionable for
/// assistive technologies (kept by [`Document::on`] / [`Document::off`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Listeners(u8);

impl Listeners {
	/// A `Click` handler.
	const CLICK: u8 = 1;
	/// A `PointerDown` handler (context menus open from secondary presses).
	const POINTER_DOWN: u8 = 1 << 1;

	/// The subscriptions among handler kinds `kinds`.
	pub(crate) fn of(kinds: impl Iterator<Item = EventKind>) -> Self {
		Self(kinds.fold(0, |bits, kind| {
			bits
				| match kind {
					EventKind::Click => Self::CLICK,
					EventKind::PointerDown => Self::POINTER_DOWN,
					_ => 0,
				}
		}))
	}

	/// Has a `Click` handler.
	const fn click(self) -> bool {
		self.0 & Self::CLICK != 0
	}

	/// Has a `PointerDown` handler.
	const fn pointer_down(self) -> bool {
		self.0 & Self::POINTER_DOWN != 0
	}
}

/// How long (ms) changes that may wait coalesce between accessibility
/// updates: [`Pending::Deferrable`] changes reach the platform at most this
/// often (4 Hz), however often the document changes.
pub const DEFER_MS: f64 = 250.0;
/// Like [`DEFER_MS`], but while the user is actively interacting:
/// [`Pending::Deferrable`] changes reach the platform at most this often (2.5
/// Hz) during interaction, reverting to [`DEFER_MS`] once interaction pauses.
pub const INTERACTING_DEFER_MS: f64 = 400.0;

/// How soon the changes since the last [`Document::accessibility_update`]
/// should reach the platform (see [Updates](self#updates)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
	/// Nothing to send yet: nothing the tree shows changed, or only
	/// geometry while a wheel scroll goes on (the document asks for a frame
	/// when the scroll pauses, see [`Document::next_timer_due`]).
	None,
	/// Changes away from the focus (content arriving, layout, scrolling,
	/// the title): they may wait and coalesce, [`DEFER_MS`] apart.
	Deferrable,
	/// The first tree, a focus move, or a change at or inside the focused
	/// element (typing, its selection, its state, the item a focused list
	/// selects): send now, an assistive technology echoes it. A host tells
	/// the last kind apart with [`Document::accessibility_echo`].
	Urgent,
}

/// Per-document accessibility state: handler subscriptions, the changes
/// since the last [`Document::accessibility_update`] and what it built.
#[derive(Default)]
pub struct A11yState {
	/// Elements with handlers that make them actionable.
	listeners:     HashMap<NodeId, Listeners>,
	/// Changes since the last update.
	changes:       Changes,
	/// Window title of the last update.
	title:         Option<String>,
	/// The focused element at the last update.
	focus:         Option<NodeId>,
	/// How many of the recorded changed nodes
	/// ([`build::Record::changed`]) [`Document::accessibility_pending`]
	/// checked against the focus.
	scanned:       usize,
	/// One of the checked changed nodes is at or inside the focus.
	urgent:        bool,
	/// Nodes the checks found outside the focus of the last update, each
	/// with its parent (so a check stops at the first one it meets).
	/// Cleared by each update and when one of them moves.
	outside:       HashMap<NodeId, u64>,
	/// Invalidates ancestry memoization on reparent without visiting cached
	/// nodes.
	outside_epoch: u64,
	/// The incremental walk's state.
	cache:         build::Cache,
	/// Elements whose text they paint themselves.
	contents:      HashMap<NodeId, Content>,
}

/// Changes recorded for the next incremental update.
#[derive(Default)]
enum Changes {
	/// No update built yet: nothing to be incremental against.
	#[default]
	Off,
	/// What changed.
	Some(build::Record),
	/// More nodes changed than the document holds (no update ran for a
	/// while): every node is rebuilt. Keep the superseded record until
	/// emission so invalidating it doesn't clear a hash table during input.
	All(build::Record),
}

impl A11yState {
	pub(crate) fn invalidate_all(&mut self) {
		if let Changes::Some(record) = &mut self.changes {
			self.changes = Changes::All(std::mem::take(record));
		}
	}

	/// Records a change of node `id` (`nodes`: the document's node count,
	/// bounding the record).
	pub(crate) fn record(&mut self, id: NodeId, change: Change, nodes: usize) {
		let Changes::Some(record) = &mut self.changes else {
			return;
		};
		let bits = record.nodes.entry(id).or_default();
		let bit = match change {
			Change::Node => build::CHANGED,
			Change::Geometry => build::MOVED,
		};
		if bit == build::CHANGED && *bits & build::CHANGED == 0 {
			record.changed.push(id);
		}
		*bits |= bit;
		if record.nodes.len() > nodes.max(64) {
			self.invalidate_all();
		}
	}

	/// Records that subtree `root` was attached or detached (the `id`
	/// references inside it resolve or stop resolving).
	pub(crate) fn reparented(&mut self, root: NodeId) {
		// Every ancestor of a node outside the focus is too: none of `root`'s
		// subtree is known unless `root` is.
		if self.outside.get(&root) == Some(&self.outside_epoch) {
			self.outside_epoch = self.outside_epoch.wrapping_add(1);
			self.scanned = 0;
		}
		let Changes::Some(record) = &mut self.changes else {
			return;
		};
		record.subtrees.push(root);
		if record.subtrees.len() > 2 * record.nodes.len() + 64 {
			self.invalidate_all();
		}
	}

	/// Adds the accessibility action exposed by a newly registered listener.
	pub(crate) fn add_listener(&mut self, node: NodeId, kind: EventKind) -> bool {
		let next = Listeners(self.listeners(node).0 | Listeners::of(std::iter::once(kind)).0);
		self.set_listeners(node, next)
	}

	/// Records `node`'s subscriptions; returns whether they changed.
	pub(crate) fn set_listeners(&mut self, node: NodeId, kinds: Listeners) -> bool {
		if kinds == Listeners::default() {
			!self.listeners.is_empty() && self.listeners.remove(&node).is_some()
		} else {
			self.listeners.insert(node, kinds) != Some(kinds)
		}
	}

	/// `node`'s subscriptions.
	fn listeners(&self, node: NodeId) -> Listeners {
		if self.listeners.is_empty() {
			return Listeners::default();
		}
		self.listeners.get(&node).copied().unwrap_or_default()
	}

	/// The text `node` paints itself, if it reports one.
	fn content(&self, node: NodeId) -> Option<&Content> {
		if self.contents.is_empty() {
			return None;
		}
		self.contents.get(&node).filter(|c| c.seen.is_some())
	}

	/// Records the elements whose painted text's generation changed since
	/// the last poll (`nodes`: the document's node count).
	fn poll_contents(&mut self, nodes: usize) {
		if self.contents.is_empty() {
			return;
		}
		let mut changed: SmallVec<[NodeId; 4]> = SmallVec::new();
		for (&id, content) in &mut self.contents {
			let generation = content.generation();
			if generation != content.seen {
				content.seen = generation;
				changed.push(id);
			}
		}
		for id in changed {
			self.record(id, Change::Node, nodes);
		}
	}

	/// Node `node`'s [`crate::Painted`] content became `slot` (`None`:
	/// removed): it exposes its text while it reports one
	/// ([`crate::Painted::accessible_generation`]); one reporting none now is
	/// checked again on [`Self::painted_updated`].
	pub(crate) fn painted(&mut self, node: NodeId, slot: Option<&Rc<crate::painted::Slot>>) {
		if !self.contents.is_empty() {
			self.contents.remove(&node);
		}
		if let Some(slot) = slot {
			self.painted_updated(node, slot);
		}
	}

	/// Node `node`'s [`crate::Painted`] content `slot` changed: it starts
	/// exposing its text once it reports one (polling follows it from then).
	pub(crate) fn painted_updated(&mut self, node: NodeId, slot: &Rc<crate::painted::Slot>) {
		if self.contents.contains_key(&node) {
			return;
		}
		let content = Content { slot: Rc::clone(slot), seen: None };
		let seen = content.generation();
		if seen.is_some() {
			self.contents.insert(node, Content { seen, ..content });
		}
	}

	/// Node `node` is freed: its painted text goes, and the next update
	/// drops what the walk kept of it.
	pub(crate) fn freed(&mut self, node: NodeId) {
		if !self.contents.is_empty() {
			self.contents.remove(&node);
		}
		self.cache.freed(node);
	}
}

thread_local! {
	/// The names as this thread's interner numbers them (it keeps every
	/// atom for the thread's lifetime, so they never go stale).
	static NAMES: Names = Names::intern();
}

/// Attribute names the tree builder reads, interned once per thread.
#[derive(Clone, Copy)]
struct Names {
	/// `alt`.
	alt:                  Atom,
	/// `aria-atomic`.
	aria_atomic:          Atom,
	/// `aria-busy`.
	aria_busy:            Atom,
	/// `aria-checked`.
	aria_checked:         Atom,
	/// `aria-current`.
	aria_current:         Atom,
	/// `aria-describedby`.
	aria_describedby:     Atom,
	/// `aria-description`.
	aria_description:     Atom,
	/// `aria-disabled`.
	aria_disabled:        Atom,
	/// `aria-expanded`.
	aria_expanded:        Atom,
	/// `aria-haspopup`.
	aria_haspopup:        Atom,
	/// `aria-hidden`.
	aria_hidden:          Atom,
	/// `aria-keyshortcuts`.
	aria_keyshortcuts:    Atom,
	/// `aria-label`.
	aria_label:           Atom,
	/// `aria-labelledby`.
	aria_labelledby:      Atom,
	/// `aria-level`.
	aria_level:           Atom,
	/// `aria-live`.
	aria_live:            Atom,
	/// `aria-modal`.
	aria_modal:           Atom,
	/// `aria-multiselectable`.
	aria_multiselectable: Atom,
	/// `aria-orientation`.
	aria_orientation:     Atom,
	/// `aria-placeholder`.
	aria_placeholder:     Atom,
	/// `aria-posinset`.
	aria_posinset:        Atom,
	/// `aria-pressed`.
	aria_pressed:         Atom,
	/// `aria-readonly`.
	aria_readonly:        Atom,
	/// `aria-required`.
	aria_required:        Atom,
	/// `aria-roledescription`.
	aria_roledescription: Atom,
	/// `aria-selected`.
	aria_selected:        Atom,
	/// `aria-setsize`.
	aria_setsize:         Atom,
	/// `aria-valuemax`.
	aria_valuemax:        Atom,
	/// `aria-valuemin`.
	aria_valuemin:        Atom,
	/// `aria-valuenow`.
	aria_valuenow:        Atom,
	/// `aria-valuetext`.
	aria_valuetext:       Atom,
	/// `dir`.
	dir:                  Atom,
	/// `disabled`.
	disabled:             Atom,
	/// `for`.
	for_:                 Atom,
	/// `href`.
	href:                 Atom,
	/// `id`.
	id:                   Atom,
	/// `inert`.
	inert:                Atom,
	/// `lang`.
	lang:                 Atom,
	/// `placeholder`.
	placeholder:          Atom,
	/// `readonly`.
	readonly:             Atom,
	/// `required`.
	required:             Atom,
	/// `role`.
	role:                 Atom,
	/// `scope`.
	scope:                Atom,
	/// `title`.
	title:                Atom,
	/// `type`.
	type_:                Atom,
}

impl Names {
	/// The names, interned on the thread's first call.
	fn new() -> Self {
		NAMES.with(|names| *names)
	}

	/// Interns every name.
	fn intern() -> Self {
		Self {
			alt:                  Atom::new("alt"),
			aria_atomic:          Atom::new("aria-atomic"),
			aria_busy:            Atom::new("aria-busy"),
			aria_checked:         Atom::new("aria-checked"),
			aria_current:         Atom::new("aria-current"),
			aria_describedby:     Atom::new("aria-describedby"),
			aria_description:     Atom::new("aria-description"),
			aria_disabled:        Atom::new("aria-disabled"),
			aria_expanded:        Atom::new("aria-expanded"),
			aria_haspopup:        Atom::new("aria-haspopup"),
			aria_hidden:          Atom::new("aria-hidden"),
			aria_keyshortcuts:    Atom::new("aria-keyshortcuts"),
			aria_label:           Atom::new("aria-label"),
			aria_labelledby:      Atom::new("aria-labelledby"),
			aria_level:           Atom::new("aria-level"),
			aria_live:            Atom::new("aria-live"),
			aria_modal:           Atom::new("aria-modal"),
			aria_multiselectable: Atom::new("aria-multiselectable"),
			aria_orientation:     Atom::new("aria-orientation"),
			aria_placeholder:     Atom::new("aria-placeholder"),
			aria_posinset:        Atom::new("aria-posinset"),
			aria_pressed:         Atom::new("aria-pressed"),
			aria_readonly:        Atom::new("aria-readonly"),
			aria_required:        Atom::new("aria-required"),
			aria_roledescription: Atom::new("aria-roledescription"),
			aria_selected:        Atom::new("aria-selected"),
			aria_setsize:         Atom::new("aria-setsize"),
			aria_valuemax:        Atom::new("aria-valuemax"),
			aria_valuemin:        Atom::new("aria-valuemin"),
			aria_valuenow:        Atom::new("aria-valuenow"),
			aria_valuetext:       Atom::new("aria-valuetext"),
			dir:                  Atom::new("dir"),
			disabled:             Atom::new("disabled"),
			for_:                 Atom::new("for"),
			href:                 Atom::new("href"),
			id:                   Atom::new("id"),
			inert:                Atom::new("inert"),
			lang:                 Atom::new("lang"),
			placeholder:          Atom::new("placeholder"),
			readonly:             Atom::new("readonly"),
			required:             Atom::new("required"),
			role:                 Atom::new("role"),
			scope:                Atom::new("scope"),
			title:                Atom::new("title"),
			type_:                Atom::new("type"),
		}
	}
}

impl Document {
	/// Whether an incremental accessibility update has work to do, including
	/// geometry that [`Self::accessibility_pending`] defers during scrolling.
	pub fn accessibility_dirty(&self, title: Option<&str>) -> bool {
		let state = &self.a11y;
		!state.cache.built()
			|| !matches!(&state.changes, Changes::Some(record) if record.is_empty())
			|| state.title.as_deref() != title
			|| state.focus != self.focused()
			|| state
				.contents
				.values()
				.any(|content| content.generation() != content.seen)
	}

	/// The accessibility tree changes since the last call, for a window
	/// titled `title` (see [Updates](self#updates)): `None` when nothing
	/// the tree shows changed. `full` (an assistive technology just
	/// activated) asks for the complete tree, as does the first call. Layout
	/// must be current: call after the frame's [`Document::update`].
	pub fn accessibility_update(&mut self, title: Option<&str>, full: bool) -> Option<TreeUpdate> {
		self.accessibility_changes(title, full).map(Into::into)
	}

	/// [`Document::accessibility_update`]'s changes, their nodes shared with
	/// what the document keeps of them.
	pub fn accessibility_changes(&mut self, title: Option<&str>, full: bool) -> Option<Update> {
		let _span = tracing::trace_span!("a11y_update", full).entered();
		let nodes = self.nodes.len();
		self.a11y.poll_contents(nodes);
		let changes = std::mem::take(&mut self.a11y.changes);
		let retitled = self.a11y.title.as_deref() != title;
		let refocused = self.a11y.focus != self.focused();
		let mut cache = std::mem::take(&mut self.a11y.cache);
		let (update, mut record) = match changes {
			Changes::Some(record) if !full && cache.built() => {
				if record.is_empty() && !retitled && !refocused {
					self.a11y.cache = cache;
					self.a11y.changes = Changes::Some(record);
					return None;
				}
				cache.invalidate(self, &record);
				(build::update(self, title, &mut cache, false, false), record)
			},
			Changes::All(record) if !full && cache.built() => {
				cache.scan(self);
				cache.invalidate_all();
				(build::update(self, title, &mut cache, true, false), record)
			},
			_ => {
				cache.scan(self);
				(build::update(self, title, &mut cache, true, true), build::Record::default())
			},
		};
		// An update the platform could not apply would panic its adapter:
		// replace its whole tree instead, naming the children it lacked (the
		// walk lost track of them: a bug to find, not a state to live with).
		let update = {
			let dangling = match &update {
				Some(update) if update.tree.is_none() => cache.dangling(self, update),
				_ => Vec::new(),
			};
			if dangling.is_empty() {
				update
			} else {
				tracing::error!(
					count = dangling.len(),
					first = ?&dangling[..dangling.len().min(8)],
					nodes = update.as_ref().map_or(0, |update| update.nodes.len()),
					"accessibility update lists children the platform lacks: sending the whole tree"
				);
				cache.scan(self);
				build::update(self, title, &mut cache, true, true)
			}
		};
		record.clear();
		let focus = self.focused();
		let state = &mut self.a11y;
		state.cache = cache;
		state.changes = Changes::Some(record);
		state.focus = focus;
		state.scanned = 0;
		state.urgent = false;
		state.outside.trim_keeping(build::SCRATCH_RESERVE);
		state.outside.clear();
		if retitled {
			state.title = title.map(str::to_owned);
		}
		update
	}

	/// How soon the changes since the last
	/// [`Document::accessibility_update`] for a window titled `title` should
	/// reach the platform (see [Updates](self#updates)). Checks only the
	/// changes recorded since its last call.
	pub fn accessibility_pending(&mut self, title: Option<&str>) -> Pending {
		let focus = self.focused();
		let nodes = self.nodes.len();
		self.a11y.poll_contents(nodes);
		let state = &mut self.a11y;
		let record = match &state.changes {
			_ if !state.cache.built() => return Pending::Urgent,
			Changes::Off => return Pending::Urgent,
			_ if focus != state.focus => return Pending::Urgent,
			Changes::All(_) => return Pending::Deferrable,
			Changes::Some(record) => record,
		};
		let (mut scanned, mut urgent) = (state.scanned, state.urgent);
		if let Some(focus) = focus {
			while !urgent && scanned < record.changed.len() {
				urgent = within(
					&self.nodes,
					&mut state.outside,
					state.outside_epoch,
					record.changed[scanned],
					focus,
				);
				scanned += 1;
			}
		}
		let retitled = state.title.as_deref() != title;
		// Geometry alone waits for a wheel scroll to pause, as hover does:
		// the scroll reaches the platform once, where it settles.
		let geometry =
			!record.is_empty() && record.changed.is_empty() && record.subtrees.is_empty() && !retitled;
		let held = if geometry {
			self.input.hover_held(self.now)
		} else {
			None
		};
		let pending = if urgent {
			Pending::Urgent
		} else if let Some(until) = held {
			self.wake_at(until);
			Pending::None
		} else if !record.is_empty() || retitled {
			Pending::Deferrable
		} else {
			Pending::None
		};
		self.a11y.scanned = scanned;
		self.a11y.urgent = urgent;
		pending
	}

	/// Whether the [`Pending::Urgent`] that
	/// [`Document::accessibility_pending`] last reported is an echo: nothing
	/// but a change at or inside the focused element (`false` for the first
	/// tree and a focus move). An assistive technology speaks those as the
	/// outcome of what the user just did, so a host sends them at once after
	/// an action and lets the ones the document makes on its own coalesce
	/// like [`Pending::Deferrable`] ones (see [Updates](self#updates)).
	pub fn accessibility_echo(&self) -> bool {
		let state = &self.a11y;
		state.urgent
			&& state.cache.built()
			&& matches!(state.changes, Changes::Some(_))
			&& self.focused() == state.focus
	}

	/// The complete accessibility tree for a window titled `title`, for
	/// inspection: leaves [`Document::accessibility_update`]'s change tracking
	/// alone, and the unnamed items of virtual containers its updates keep
	/// out, as platform adapters filter them from what clients read.
	pub fn accessibility_tree(&self, title: Option<&str>) -> TreeUpdate {
		build::tree(self, title, build::Shape::Inspection)
	}

	/// A shallow accessibility tree holding only the window, the focused
	/// element, its ancestor chain and its own content: leaves
	/// [`Document::accessibility_update`]'s change tracking alone so
	/// focused-only platform queries (`AXFocusedUIElement`) do not hydrate the
	/// whole document.
	pub fn accessibility_focused(&self, title: Option<&str>) -> TreeUpdate {
		build::focused(self, title)
	}
}

/// Whether node `id` (live or not) is `focus` or inside it. The walk up
/// stops at the first node of `outside` (see [`A11yState::outside`]), where
/// the nodes it passed join it when it does not reach `focus`.
fn within(
	nodes: &Nodes,
	outside: &mut HashMap<NodeId, u64>,
	epoch: u64,
	id: NodeId,
	focus: NodeId,
) -> bool {
	let mut path: SmallVec<[NodeId; 32]> = SmallVec::new();
	let mut at = Some(id);
	while let Some(node) = at {
		if node == focus {
			return true;
		}
		if outside.get(&node) == Some(&epoch) {
			break;
		}
		path.push(node);
		at = nodes.get(node).and_then(|n| n.parent);
	}
	outside.extend(path.into_iter().map(|node| (node, epoch)));
	false
}

impl Document {
	/// Performs an assistive technology's action request on its target
	/// element (see the [module docs](self)) and delivers the events it
	/// raised, like [`Document::handle_input`]. Returns whether it was
	/// performed: `false` for unknown targets, actions the target does not
	/// support and disabled controls.
	pub fn accessibility_action(&mut self, request: &ActionRequest) -> bool {
		crate::input::perform_action(self, request)
	}
}
