//! Focus: focusable elements, the `:focus` / `:focus-visible` /
//! `:focus-within` flags, Tab navigation and the document focus API.

use super::{ChainKind, EventKind, dispatch::queue, edit, field, set_chain, set_flag};
use crate::{
	Atom, AttrValue, Document, ElementState, Node, NodeId, ScrollBlock, Tag,
	css::{Keyword, Property},
};

/// Whether `node` can take focus: `<input>`, `<textarea>` and `<button>`
/// (unless `disabled`), links (`a[href]`; like macOS browsers, Tab skips
/// them unless they have a `tabindex`), elements with an edit context and
/// elements with a `tabindex` attribute.
pub(super) fn focusable(doc: &Document, node: NodeId) -> bool {
	let n = doc.node(node);
	if n.pseudo.is_some() || !doc.layer_allows(node) {
		return false;
	}
	match n.tag() {
		None => false,
		Some(Tag::Input | Tag::Textarea | Tag::Button) => n.attr(Atom::new("disabled")).is_none(),
		Some(Tag::A) => {
			n.attr(Atom::new("href")).is_some() || n.attr(Atom::new("tabindex")).is_some()
		},
		Some(_) => n.attr(Atom::new("tabindex")).is_some() || n.input.edit.is_some(),
	}
}

/// The parsed `tabindex` attribute.
fn tab_index(node: &Node, attr: Atom) -> Option<i32> {
	match node.attr(attr)? {
		AttrValue::Num(n) => Some(*n as i32),
		AttrValue::Str(s) => Some(s.trim().parse().unwrap_or(0)),
		AttrValue::Bool(_) => Some(0),
	}
}

/// The focused text field (`<input>` / `<textarea>`), if any.
pub(super) fn focused_field(doc: &Document) -> Option<NodeId> {
	doc.focused().filter(|&n| field::is_field(doc, n))
}

/// The focused element with an edit context, if any.
pub(super) fn edit_context(doc: &Document) -> Option<NodeId> {
	doc.focused().filter(|&n| edit::is_edit(doc, n))
}

/// What moved focus (Blink's `FocusType`, reduced to what the heuristic
/// reads).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusType {
	/// A pointer press (focus or blur by clicking).
	Mouse,
	/// Sequential navigation (Tab / Shift-Tab).
	Keyboard,
	/// App code ([`Document::focus`] / [`Document::blur`]): leaves the
	/// heuristic's inputs alone.
	Script,
}

/// Blink's `:focus-visible` rule (`MatchesFocusVisiblePseudoClass`) for the
/// focused `node`: the window is key, and the node takes text (a text field
/// or an edit context), or no pointer pressed or moved focus last
/// ([`pointer_pressed`]), or a qualifying key went down since then.
fn focus_visible(doc: &Document, node: NodeId) -> bool {
	let input = &doc.input;
	!input.window_blurred
		&& (field::is_field(doc, node)
			|| edit::is_edit(doc, node)
			|| !input.last_focus_mouse
			|| input.had_keyboard_event)
}

/// Re-evaluates `:focus-visible` on the focused element after one of its
/// inputs changed.
pub(super) fn update_visible(doc: &mut Document) {
	if let Some(node) = doc.focused() {
		let visible = focus_visible(doc, node);
		set_flag(doc, node, ElementState::FOCUS_VISIBLE, visible);
	}
}

/// A key went down (Blink `UpdateHadKeyboardEvent`): any key without
/// Control, Option or Command, before the event is dispatched, so a
/// mouse-focused element starts matching `:focus-visible`.
pub(super) fn key_pressed(doc: &mut Document, ctrl: bool, alt: bool, meta: bool) {
	if !ctrl && !alt && !meta && !doc.input.had_keyboard_event {
		doc.input.had_keyboard_event = true;
		update_visible(doc);
	}
}

/// A primary pointer went down, before the press is dispatched: until the
/// next qualifying key, focus shows no ring outside text fields, wherever it
/// sits and however the press moves it.
///
/// Blink notes a click only when its default action moves focus. A list or
/// tree that keeps focus on its root, or takes it from its own press handler,
/// never gets there, so a click after typing ringed the clicked row.
pub(super) fn pointer_pressed(doc: &mut Document) {
	if !doc.input.last_focus_mouse || doc.input.had_keyboard_event {
		doc.input.last_focus_mouse = true;
		doc.input.had_keyboard_event = false;
		update_visible(doc);
	}
}

/// Moves focus to `node` (or nowhere), updating flags and queueing Blur /
/// Focus. Focusing the already focused element changes nothing (Blink's
/// `FocusController::SetFocusedElement` returns early).
pub(super) fn set_focus(doc: &mut Document, node: Option<NodeId>, kind: FocusType) {
	let old = doc.input.focused;
	if old == node {
		return;
	}
	match kind {
		FocusType::Mouse => {
			doc.input.last_focus_mouse = true;
			doc.input.had_keyboard_event = false;
		},
		FocusType::Keyboard => doc.input.last_focus_mouse = false,
		FocusType::Script => {},
	}
	if let Some(old) = old.filter(|&n| doc.contains(n)) {
		set_flag(doc, old, ElementState::FOCUS, false);
		set_flag(doc, old, ElementState::FOCUS_VISIBLE, false);
		if field::is_field(doc, old) {
			field::blurred(doc, old);
		}
		edit::blurred(doc, old);
		queue(doc, EventKind::Blur, old);
		queue(doc, EventKind::FocusOut, old);
	}
	doc.input.focused = node;
	doc.input.caret = None;
	// Focus holds `content-visibility: auto` ancestors relevant.
	if !doc.visibility.auto.is_empty() {
		doc.visibility.dirty = true;
	}
	set_chain(doc, ChainKind::FocusWithin, node);
	if let Some(node) = node {
		set_flag(doc, node, ElementState::FOCUS, true);
		let visible = focus_visible(doc, node);
		set_flag(doc, node, ElementState::FOCUS_VISIBLE, visible);
		if field::is_field(doc, node) {
			field::focused(doc, node);
		}
		edit::publish_caret(doc, node);
		queue(doc, EventKind::Focus, node);
		queue(doc, EventKind::FocusIn, node);
	}
}

/// [`Document::set_focus_boundary`]'s flag in `Node::layer_flags`.
const BOUNDARY: u8 = 16;

/// Whether sequential navigation stays inside `node` while focus is in it:
/// a declared focus boundary, or the root of an active layer that owns the
/// window's keyboard navigation ([`crate::top_layer::KeyScope::Local`]).
/// A window-modal layer confines it to its band besides
/// ([`Document::layer_allows`]).
fn boundary(doc: &Document, node: NodeId) -> bool {
	doc.focus_boundary(node) || doc.layer_scopes_keys(node)
}

impl Document {
	/// Whether `node` was declared a focus boundary
	/// ([`Self::set_focus_boundary`]).
	pub(crate) fn focus_boundary(&self, node: NodeId) -> bool {
		self.node(node).layer_flags & BOUNDARY != 0
	}
}

/// Where sequential navigation runs: the innermost boundary around focus,
/// else the document.
fn scope(doc: &Document) -> NodeId {
	doc.focused()
		.and_then(|f| doc.inclusive_ancestors(f).find(|&n| boundary(doc, n)))
		.unwrap_or_else(|| doc.root())
}

/// Focusable elements under `root` in sequential navigation order: positive
/// `tabindex` ascending, then tree order; skips `tabindex < 0`, disabled
/// controls, `inert` subtrees, unrendered elements and what a window-modal
/// layer blocks. With `from` (an element out of that order, such as a
/// `tabindex="-1"` row), also where it sits: the index in the order of the
/// first `tabindex="0"` element after it in tree order (its descendants
/// first), the order's length when none follows.
fn tab_order(doc: &Document, root: NodeId, from: Option<NodeId>) -> (Vec<NodeId>, Option<usize>) {
	let tabindex = Atom::new("tabindex");
	let disabled = Atom::new("disabled");
	let inert = Atom::new("inert");
	let mut order: Vec<(i32, NodeId)> = Vec::new();
	let mut zeros_before = None;
	let mut stack = vec![root];
	while let Some(node) = stack.pop() {
		if Some(node) == from {
			zeros_before = Some(order.iter().filter(|&&(index, _)| index == 0).count());
		}
		let n = doc.node(node);
		let Some(tag) = n.tag() else {
			continue;
		};
		let style = &n.style.computed;
		if n.pseudo.is_some() || style.is(Property::Display, Keyword::None) || n.attr(inert).is_some()
		{
			continue;
		}
		// Skipped contents are out of reach until scrolled to
		// ([`Document::scroll_into_view`] lays them out).
		if !crate::visibility::skips(n) {
			stack.extend(n.children.iter().rev().copied());
		}
		let control = matches!(tag, Tag::Input | Tag::Textarea | Tag::Button);
		let index = match tab_index(n, tabindex) {
			Some(index) => index,
			None if control || n.input.edit.is_some() => 0,
			None => continue,
		};
		if !doc.layer_allows(node)
			|| index < 0
			|| (control && n.attr(disabled).is_some())
			|| style.is(Property::Visibility, Keyword::Hidden)
		{
			continue;
		}
		order.push((index, node));
	}
	order.sort_by_key(|&(index, _)| if index > 0 { index } else { i32::MAX });
	let positives = order.iter().filter(|&&(index, _)| index > 0).count();
	let start = zeros_before.map(|zeros| positives + zeros);
	(order.into_iter().map(|(_, node)| node).collect(), start)
}

/// Tab / Shift-Tab: focuses the next / previous element in tab order
/// (wrapping) within the innermost focus boundary around focus and the
/// frontmost modal band, selecting an `<input>`'s content like a browser (a
/// `<textarea>` keeps its selection), and scrolls it into view as little as
/// needed (sequential focus navigation's "scroll into view if needed").
/// Returns whether anything is focusable.
pub(super) fn move_focus(doc: &mut Document, forward: bool) -> bool {
	let focused = doc.focused();
	let (order, start) = tab_order(doc, scope(doc), focused);
	let len = order.len();
	if len == 0 {
		return false;
	}
	let current = focused.and_then(|f| order.iter().position(|&n| n == f));
	// Focus out of the order (a `tabindex="-1"` row) goes on from where it
	// is, as a browser's sequential navigation starting point does.
	let next = match (current, start, forward) {
		(Some(i), _, true) => (i + 1) % len,
		(Some(i), _, false) => (i + len - 1) % len,
		(None, Some(s), true) => s % len,
		(None, Some(s), false) => (s + len - 1) % len,
		(None, None, true) => 0,
		(None, None, false) => len - 1,
	};
	let node = order[next];
	set_focus(doc, Some(node), FocusType::Keyboard);
	if doc.node(node).tag() == Some(Tag::Input) {
		field::select_all(doc, node);
	}
	doc.scroll_into_view(node, ScrollBlock::Nearest);
	true
}

impl Document {
	/// Focuses `node` (DOM `el.focus()`); only focusable elements (`<input>`,
	/// `<button>`, `a[href]`, edit contexts, `tabindex`) take focus.
	/// `:focus-visible` follows Blink: text fields and edit contexts always,
	/// other elements unless a pointer pressed or moved focus last with no
	/// key pressed since (any primary press counts, not only one whose
	/// default action moves focus). The Focus/Blur events are
	/// delivered by the next [`Document::handle_input`] or
	/// [`Document::dispatch_pending`].
	pub fn focus(&mut self, node: NodeId) {
		if self.contains(node) && focusable(self, node) {
			crate::visibility::activate(self, node);
			set_focus(self, Some(node), FocusType::Script);
		}
	}

	/// Removes focus from the focused element (DOM `el.blur()`).
	pub fn blur(&mut self) {
		set_focus(self, None, FocusType::Script);
	}

	/// Moves focus as Tab (`forward`) or Shift-Tab does, for a control that
	/// takes the key itself (a grid's ⌥Tab out of its cells). Returns
	/// whether anything took focus.
	pub fn tab_focus(&mut self, forward: bool) -> bool {
		move_focus(self, forward)
	}

	/// What Tab visits under `root`, in sequential navigation order (the
	/// order [`Self::tab_focus`] walks; from the last style pass, without a
	/// layout).
	pub fn tab_stops(&self, root: NodeId) -> Vec<NodeId> {
		if !self.contains(root) {
			return Vec::new();
		}
		let mut order = tab_order(self, root, None).0;
		order.retain(|&n| n != root);
		order
	}

	/// Keeps Tab and Shift-Tab cycling inside `root` while focus is in it
	/// (a sheet or bar that holds focus over a terminal that would keep
	/// every Tab): their keydown stops bubbling at `root`, then moves focus
	/// among its stops. A window-modal layer needs none: its band confines
	/// navigation already, and so does a layer owning the keyboard.
	pub fn set_focus_boundary(&mut self, root: NodeId, on: bool) {
		if let Some(n) = self.nodes.get_mut(root) {
			if on {
				n.layer_flags |= BOUNDARY;
			} else {
				n.layer_flags &= !BOUNDARY;
			}
		}
	}

	/// The focused element (DOM `document.activeElement`, `None` for body).
	pub fn focused(&self) -> Option<NodeId> {
		self.input.focused.filter(|&n| self.contains(n))
	}

	/// Whether the window is focused (key), per the last
	/// [`InputEvent::WindowFocus`](crate::InputEvent::WindowFocus).
	pub const fn window_focused(&self) -> bool {
		!self.input.window_blurred
	}

	/// Whether the focused element is an `<input type="password">` or an
	/// input marked secret ([`Self::set_secret`]), whose keystrokes the
	/// window keeps from other processes.
	pub fn password_focused(&self) -> bool {
		self.focused().is_some_and(|n| self.is_secret(n))
	}

	/// Whether text field or edit context `node` holds a secret: it is an
	/// `<input type="password">` (whatever its `role`) or marked secret
	/// ([`Self::set_secret`]). Its value shows and reads aloud as masks and
	/// never goes to the clipboard.
	pub fn is_secret(&self, node: NodeId) -> bool {
		let n = self.node(node);
		n.input.secret
			|| (n.tag() == Some(Tag::Input)
				&& n
					.attr(Atom::new("type"))
					.and_then(AttrValue::text)
					.is_some_and(|kind| kind.eq_ignore_ascii_case("password")))
	}
}
