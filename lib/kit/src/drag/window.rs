//! Moving a floating card by its title, within its parent. Leave layout in
//! charge of the default position and size, including during animations:
//! the drag owns only the independent CSS `translate` longhand.

use stencil_math::{Rect, Size, Vec2};
use stencil_ui::{
	Cursor, Document, Event, EventKind, NodeId, PointerButton, Tag,
	css::{Property as P, Transform},
};

use super::{Arm, Axis};

#[derive(Default)]
struct Window {
	/// Displacement from the laid-out position, in parent layout pixels.
	offset:    Vec2,
	/// Last user placement, independent of temporary clipping during a
	/// gesture or while a pane is smaller than usual.
	preferred: Vec2,
	/// Local CSS translation already written, including any zoom change.
	applied:   Vec2,
	layout:    Option<Layout>,
	hold:      Option<Hold>,
}

/// Only re-fit for layout changes. A host sliding between tabs should not
/// push the card around as it crosses the viewport edge.
#[derive(Clone, Copy, PartialEq)]
struct Layout {
	viewport: Size,
	area:     Size,
	card:     Rect,
	zoom:     f32,
	visible:  Rect,
}

struct Insets {
	top:    f32,
	bottom: f32,
}

/// The system bars cover these edges of the viewport, in window points.
pub fn set_insets(doc: &mut Document, top: f32, bottom: f32) {
	let root = doc.root();
	if top == 0.0 && bottom == 0.0 {
		doc.take_state::<Insets>(root);
	} else {
		doc.set_state(root, Insets { top, bottom });
	}
}

struct Hold {
	pointer: u32,
	arm:     Arm,
	/// Parent-local pointer position minus the initial displacement.
	start:   Vec2,
}

/// A dialog in a dedicated layer. Both boxes can change independently.
/// A custom caption inside the card can opt in with `data-window-handle`.
pub fn dialog(doc: &mut Document, layer: NodeId, card: NodeId, head: &'static str) {
	panel(doc, card, head, true);
	doc.observe_size(layer, move |doc, _, _| fit(doc, card));
}

/// The window form of a settings sheet. Its wide form has two title areas.
pub fn settings(doc: &mut Document, card: NodeId, floating: bool) {
	bind(doc, card, floating, |doc, card, n| {
		doc.has_class(n, "pf-brand") || (doc.has_class(card, "wide") && doc.has_class(n, "pf-head"))
	});
}

/// A panel which may also become a docked sheet. Call [`fit`] when the
/// containing region changes size; its size observer belongs to the host.
pub fn panel(doc: &mut Document, card: NodeId, head: &'static str, floating: bool) {
	bind(doc, card, floating, move |doc, _, n| doc.has_class(n, head));
}

fn bind(
	doc: &mut Document,
	card: NodeId,
	floating: bool,
	header: impl Fn(&Document, NodeId, NodeId) -> bool + 'static,
) {
	enable(doc, card, floating);
	if !floating || doc.state::<Window>(card).is_some() {
		return;
	}
	doc.set_state(card, Window::default());
	doc.observe_size(card, |doc, card, _| fit(doc, card));
	doc.on_event(card, EventKind::PointerDown, move |doc, ev| {
		if ev.button != PointerButton::Primary
			|| (cfg!(target_os = "macos") && ev.mods.secondary)
			|| !ev.pointer.primary
			|| ev.is_prevented()
			|| !doc.has_class(card, "movable")
		{
			return;
		}
		// Only the caption and empty header space. Controls (including
		// custom tabs, links and their descendants) own their presses.
		for n in doc.inclusive_ancestors(ev.target) {
			if n == card
				|| matches!(
					doc.node(n).tag(),
					Some(Tag::Button | Tag::Input | Tag::Textarea | Tag::Label | Tag::A)
				)
				|| doc.attr(n, "tabindex").is_some()
				|| doc.attr(n, "data-act").is_some()
				|| doc.attr(n, "data-href").is_some()
				|| doc.attr(n, "data-no-drag").is_some()
				|| doc.has_class(n, "seg")
				|| doc.user_scrollable(n) != [false; 2]
			{
				return;
			}
			if header(doc, card, n) || doc.attr(n, "data-window-handle").is_some() {
				break;
			}
		}
		let Some(point) = local_pointer(doc, card, ev) else {
			return;
		};
		let window = doc.state_mut::<Window>(card).unwrap();
		window.hold = Some(Hold {
			pointer: ev.pointer.id,
			arm:     Arm::new(Vec2::new(ev.x, ev.y), 3.0, Axis::Both),
			start:   point - window.offset,
		});
		ev.prevent();
		ev.stop();
		super::capture(doc, card);
		doc.set_cursor(card, Some(Cursor::Grabbing));
	});
	doc.on_event(card, EventKind::PointerMove, move |doc, ev| {
		let pressed = doc.input().pressed() == Some(PointerButton::Primary);
		let Some(hold) = doc.state_mut::<Window>(card).and_then(|w| w.hold.as_mut()) else {
			return;
		};
		if !pressed {
			release(doc, ev);
			return;
		}
		if hold.pointer != ev.pointer.id || !hold.arm.advance(Vec2::new(ev.x, ev.y)) {
			return;
		}
		let start = hold.start;
		doc.deny_click();
		ev.stop();
		if let Some(point) = local_pointer(doc, card, ev) {
			place(doc, card, Some(point - start));
		}
	});
	for kind in [EventKind::PointerUp, EventKind::PointerCancel, EventKind::LostPointerCapture] {
		doc.on_event(card, kind, release);
	}
}

fn local_pointer(doc: &Document, card: NodeId, ev: &Event) -> Option<Vec2> {
	doc.to_local(doc.parent(card)?, ev.x, ev.y)
}

fn release(doc: &mut Document, ev: &mut Event) {
	let card = ev.current;
	let window = doc.state_mut::<Window>(card).unwrap();
	if window
		.hold
		.as_ref()
		.is_some_and(|h| h.pointer == ev.pointer.id)
	{
		window.hold = None;
		doc.set_cursor(card, None);
	}
}

/// Switch an installed window between a floating card and a fixed sheet.
pub fn enable(doc: &mut Document, card: NodeId, floating: bool) {
	if doc.has_class(card, "movable") == floating {
		return;
	}
	doc.toggle_class(card, "movable", floating);
	if !floating {
		reset(doc, card);
	}
}

/// Base translation for transient motion such as a validation shake.
pub(crate) fn translation(doc: &Document, card: NodeId) -> Vec2 {
	doc.state::<Window>(card).map_or(Vec2::ZERO, |w| w.applied)
}

/// A reused card opens at its original position, never a prior session's.
pub fn reset(doc: &mut Document, card: NodeId) {
	if let Some(window) = doc.state_mut::<Window>(card) {
		*window = Window::default();
		doc.refit_size_when(card, None);
		crate::motion::stop_shake(doc, card);
		doc.set_cursor(card, None);
		doc.style(card).clear(P::Translate);
	}
}

/// Keep all controls reachable when the window or its container resizes.
pub fn fit(doc: &mut Document, card: NodeId) {
	if doc
		.state::<Window>(card)
		.is_some_and(|w| w.layout.is_some())
	{
		place(doc, card, None);
	}
}

struct InTransit;

/// A container being swiped away should carry its windows with it, not
/// squeeze them into the part still on screen. Resume fitting on arrival.
pub fn transit(doc: &mut Document, host: NodeId, moving: bool) {
	if moving {
		doc.set_state(host, InTransit);
	} else {
		doc.take_state::<InTransit>(host);
	}
}

fn visible_area(doc: &Document, parent: NodeId) -> Option<Rect> {
	if doc
		.inclusive_ancestors(parent)
		.any(|n| doc.state::<InTransit>(n).is_some())
	{
		return None;
	}
	let mut area = doc.visible_local_bounds(parent)?.raw();
	if let Some(insets) = doc.state::<Insets>(doc.root()) {
		let top = doc.to_local(parent, 0.0, insets.top)?.y;
		let bottom = doc.to_local(parent, 0.0, doc.viewport.h - insets.bottom)?.y;
		let end = area.bottom().min(bottom);
		area.y = area.y.max(top);
		area.h = end - area.y;
		if area.is_empty() {
			return None;
		}
	}
	Some(area)
}

/// A fixed-size host can be clipped without either observed box resizing.
/// Only moved windows need to follow their visible region.
fn bounds_changed(doc: &Document, card: NodeId) -> bool {
	// Size observations may have arrived while placement was suspended.
	layout_for(doc, card).is_some_and(|l| doc.state::<Window>(card).unwrap().layout != Some(l))
}

fn layout_for(doc: &Document, card: NodeId) -> Option<Layout> {
	let parent = doc.parent(card)?;
	let size = doc.box_size(card);
	if size.is_empty() {
		return None;
	}
	Some(Layout {
		viewport: doc.viewport,
		area:     doc.box_size(parent),
		card:     Rect::from_origin_size(doc.offset_in(card, parent), size),
		zoom:     doc.node(card).style().computed.zoom(),
		visible:  visible_area(doc, parent)?,
	})
}

fn place(doc: &mut Document, card: NodeId, drag: Option<Vec2>) {
	let Some(layout) = layout_for(doc, card) else {
		return;
	};
	let area = layout.visible;
	let size = layout.card.size();
	let origin = layout.card.origin();
	let window = doc.state::<Window>(card).unwrap();
	if drag.is_none() && window.layout == Some(layout) {
		return;
	}
	// The title bar spans the width, but only the top of the card is a
	// handle. When the card won't fit, keep that edge in the visible slice
	// even if the footer has to extend beyond the host.
	let min = Vec2::new(area.x.min((layout.area.w - size.w).max(0.0)), area.y);
	let max = area.max() - Vec2::from(size);
	let offset = (origin + drag.unwrap_or(window.preferred)).clamp(min, max.max(min)) - origin;
	doc.refit_size_when(card, Some(bounds_changed));
	let delta = offset / layout.zoom;
	let window = doc.state_mut::<Window>(card).unwrap();
	window.layout = Some(layout);
	window.offset = offset;
	if drag.is_some() {
		window.preferred = offset;
	}
	if window.applied != delta {
		window.applied = delta;
		crate::motion::stop_shake(doc, card);
		doc.style(card)
			.set(P::Translate, Transform::translate(delta.x, delta.y));
	}
}
