//! Drag autoscroll: while the pointer drags a document text selection past
//! the content edge of a scroll container holding the selection's anchor,
//! that container scrolls toward the pointer, faster the farther past it is
//! ([`SPEED`], up to [`MAX_SPEED`]), and the selection follows into the text
//! scrolled in. A box that cannot move that way leaves the axis to the next
//! container out, so a wide code block scrolls sideways inside a page that
//! scrolls down. Runs from [`super::tick`] on every frame it scrolls.
//!
//! A finger cannot go past a box that runs to the screen's edge, so a
//! dragged selection handle ([`super::handles`]) starts scrolling
//! [`TOUCH_EDGE`] inside the edge, the speed growing as it nears the edge
//! and past it, once the finger has really moved it (a handle nudged where
//! it stands by the edge scrolls nothing).

use super::{Drag, TextPos, Unit, handles, scroll, select};
use crate::{
	Document, NodeId, gfx,
	paint::{hit_test, to_local},
};

/// Scroll speed per CSS px the pointer is past the edge, CSS px per ms.
const SPEED: f32 = 0.02;

/// Fastest autoscroll, CSS px per ms.
const MAX_SPEED: f32 = 3.0;

/// How far inside a container's padding edge the pointer starts scrolling
/// it, CSS px (never deeper than its padding).
const EDGE: f32 = 16.0;

/// How far inside a container's edge a finger starts scrolling it, CSS px
/// (Apple's and Material's smallest touch target; never deeper than a
/// quarter of the box).
const TOUCH_EDGE: f32 = 44.0;

/// What a running selection drag extends.
#[derive(Clone, Copy)]
enum Dragged {
	/// A pointer's drag (or a finger's long press) through the text.
	Text { unit: Unit, origin: (TextPos, TextPos) },
	/// A selection handle.
	Handle,
}

/// Advances the autoscroll of a selection drag to the document time;
/// returns whether the pointer is past an edge that can still scroll (it
/// needs another frame).
pub(super) fn tick(doc: &mut Document) -> bool {
	let _span = tracing::trace_span!("autoscroll_tick").entered();
	let was = doc.input.autoscroll_at.is_some();
	let dragged = match (doc.input.drag, doc.input.pointer) {
		(Some(Drag::Text { unit, origin }), Some(pos)) => {
			Some((Dragged::Text { unit, origin }, origin.0.node, pos))
		},
		_ => handles::dragging_text(doc).map(|(anchor, pos)| (Dragged::Handle, anchor, pos)),
	};
	let Some((dragged, anchor, pos)) = dragged.filter(|&(_, anchor, _)| {
		// Cleared by a rewrite of its text, there is nothing to extend.
		doc.contains(anchor) && doc.input.selection.is_some()
	}) else {
		doc.input.autoscroll_at = None;
		if was {
			tracing::debug!("autoscroll stopped");
		}
		return false;
	};
	let touch = matches!(dragged, Dragged::Handle);
	let now = doc.now;
	let dt = doc
		.input
		.autoscroll_at
		.map_or_default(|at| (now - at) as f32);
	let chain: smallvec::SmallVec<[NodeId; 16]> = doc
		.ancestors(anchor)
		.filter(|&n| scroll::scroller(doc, n).is_some())
		.collect();
	let mut taken = [false; 2];
	let mut active = false;
	let mut moved = false;
	for node in chain {
		let Some(sc) = scroll::scroller(doc, node) else {
			continue;
		};
		let Some(local) = to_local(doc, node, pos[0], pos[1]) else {
			continue;
		};
		let l = &doc.node(node).layout;
		let size = gfx::Size::new(l.width, l.height);
		let mut delta = gfx::Vec2::ZERO;
		for axis in 0..2 {
			if taken[axis] || !sc.user[axis] || sc.max[axis] <= 0.0 {
				continue;
			}
			let extent = if axis == 0 { size.w } else { size.h };
			// A pointer: the border, then up to EDGE of padding, on each
			// side. A finger: TOUCH_EDGE in from the border box.
			let (b0, b1) = if touch {
				let band = TOUCH_EDGE.min(extent / 4.0);
				(band, band)
			} else if axis == 0 {
				let (b, p) = (&l.border, &l.padding);
				(b.left + p.left.min(EDGE), b.right + p.right.min(EDGE))
			} else {
				let (b, p) = (&l.border, &l.padding);
				(b.top + p.top.min(EDGE), b.bottom + p.bottom.min(EDGE))
			};
			let (lo, hi) = (b0, extent - b1);
			let past = if local[axis] < lo {
				local[axis] - lo
			} else if local[axis] > hi {
				local[axis] - hi
			} else {
				continue;
			};
			let at = doc.node(node).scroll[axis];
			if (past < 0.0 && at <= 0.0) || (past > 0.0 && at >= sc.max[axis]) {
				continue;
			}
			taken[axis] = true;
			active = true;
			let v = (past * SPEED).clamp(-MAX_SPEED, MAX_SPEED);
			delta[axis] = v * dt;
		}
		if delta != gfx::Vec2::ZERO {
			moved |= scroll::scroll_alone(doc, node, delta);
		}
		if taken == [true; 2] {
			break;
		}
	}
	doc.input.autoscroll_at = active.then_some(now);
	if active && !was {
		tracing::debug!("autoscroll started");
	} else if was && !active {
		tracing::debug!("autoscroll stopped");
	}
	if moved {
		match dragged {
			Dragged::Text { unit, origin } => {
				if let Some(hit) = hit_test(doc, pos[0], pos[1]) {
					select::drag(doc, hit, unit, origin, pos);
				}
			},
			Dragged::Handle => handles::follow(doc),
		}
	}
	active
}
