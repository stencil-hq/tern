//! Engine-driven scroll physics of touch pans (`UIScrollView`'s): rubber-band
//! resistance past a scroll container's edges while a finger drags it,
//! momentum after the finger lifts, and the spring back of overscroll.
//!
//! - **Rubber band.** Finger travel `s` past an edge displaces the content by
//!   `(1 − 1 / (s·k / d + 1))·d` for a scrollport of size `d` and resistance
//!   `k` ([`crate::InputTuning::rubber_band_resistance`]): it follows the
//!   finger at first and never reaches `d`. Moving back first gives up the
//!   stretch. `overscroll-behavior: none` on an axis turns it off there
//!   (`contain` keeps it).
//! - **Momentum.** A lift faster than [`crate::InputTuning::fling_min`] keeps
//!   scrolling at the lift velocity, decaying by
//!   [`crate::InputTuning::fling_decay`] per ms, until slower than
//!   [`crate::InputTuning::fling_stop`]. It is reported to the scroll machinery
//!   as momentum phases, so scroll-snap containers settle (preferring the
//!   position ahead) once it ends. Momentum reaching an edge carries its
//!   velocity into the overscroll spring.
//! - **Spring.** Overscroll returns to the edge along a critically damped
//!   spring of rate [`crate::InputTuning::spring_rate`] (no oscillation past
//!   the edge).
//!
//! The rates are the document's [`crate::InputTuning`] (its host config's).
//!
//! Overscroll is paint-only ([`super::NodeInput::overscroll`]); scroll
//! offsets never leave their range. Motions run from [`super::tick`]. A
//! container removed mid-gesture (an app re-render) is ignored: grabbing,
//! dragging or releasing it does nothing.

use smallvec::SmallVec;

use super::{ScrollPhase, scroll};
use crate::{Document, NodeId, css::Keyword, gfx::Vec2};

/// Overscroll (px) and spring velocity (px per ms) under which the spring
/// is at rest.
const REST: [f32; 2] = [0.25, 0.005];

/// Moves this recent (ms) before a lift give it its velocity ([`Tracker`]);
/// fingers that rested longer lift without momentum.
const VELOCITY_WINDOW_MS: f64 = 100.0;

/// Even finite coordinates can overflow when subtracted. Ignore the
/// affected axis without losing the other one's motion.
const fn finite(value: f32) -> f32 {
	if value.is_finite() { value } else { 0.0 }
}

/// Recent positions of a pan or a trackpad scroll with their times, oldest
/// first: its velocity when the fingers lift.
#[derive(Clone, Debug, Default)]
pub(super) struct Tracker {
	samples: SmallVec<[(f64, Vec2); 8]>,
}

impl Tracker {
	/// Records position `pos` at time `now` (ms), forgetting samples older
	/// than the velocity window (moves at one time share a sample).
	pub(super) fn sample(&mut self, now: f64, pos: Vec2) {
		match self.samples.last_mut() {
			Some((t, p)) if *t == now => *p = pos,
			_ => self.samples.push((now, pos)),
		}
		self.samples.retain(|(t, _)| now - *t <= VELOCITY_WINDOW_MS);
	}

	/// Velocity over the window, px per ms (zero under 1 ms of samples).
	pub(super) fn velocity(&self) -> Vec2 {
		let (Some(&(t0, p0)), Some(&(t1, p1))) = (self.samples.first(), self.samples.last()) else {
			return Vec2::ZERO;
		};
		#[expect(clippy::cast_possible_truncation, reason = "a window of ms")]
		let dt = (t1 - t0) as f32;
		if dt < 1.0 {
			return Vec2::ZERO;
		}
		((p1 - p0) / dt).map(finite)
	}
}

/// The engine motion of one scroll container.
#[derive(Clone, Copy, Debug)]
pub(super) struct Motion {
	/// The scroll container.
	node:   NodeId,
	/// Momentum velocity per axis, CSS px per ms (scroll-delta convention);
	/// zero once stopped.
	fling:  Vec2,
	/// Whether the momentum phase was reported begun.
	began:  bool,
	/// Overscroll spring velocity per axis, CSS px per ms.
	spring: Vec2,
	/// Document time of the last step.
	last:   f64,
}

/// Content displacement of finger travel `stretch` past an edge of a
/// scrollport `dim` px long, at resistance `k`.
fn resist(k: f32, stretch: f32, dim: f32) -> f32 {
	if stretch == 0.0 || dim <= 0.0 {
		return 0.0;
	}
	let x = (1.0 - 1.0 / (stretch.abs() * k / dim + 1.0)) * dim;
	finite(x).copysign(stretch)
}

/// The finger travel [`resist`] turns into `over` (its inverse).
fn stretch_of(k: f32, over: f32, dim: f32) -> f32 {
	if over == 0.0 || dim <= 0.0 {
		return 0.0;
	}
	let frac = (over.abs() / dim).min(0.99);
	(dim / k * (1.0 / (1.0 - frac) - 1.0)).copysign(over)
}

/// Whether `node` rubber-bands on `axis`: the document allows it
/// ([`HostPrefs::rubber_band`](crate::HostPrefs::rubber_band)), the user
/// may scroll it there, it has something to scroll, and its
/// `overscroll-behavior` there is not `none` (`contain` keeps the effect,
/// as Chrome keeps the local overscroll effect of a box with local border
/// effects: `cc::OverscrollBehavior::HasXLocalBorderEffects`, honoured by
/// `InputHandler::ScrollUpdate` and `ElasticOverscrollController`).
fn bounces(doc: &Document, node: NodeId, axis: usize) -> bool {
	doc.host.prefs.rubber_band
		&& scroll::scroller(doc, node).is_some_and(|s| s.user[axis] && s.max[axis] > 0.0)
		&& scroll::overscroll_behavior(doc, node)[axis] != Keyword::None
}

/// Sets `node`'s overscroll, repainting it when it changed.
fn set_overscroll(doc: &mut Document, node: NodeId, over: Vec2) {
	if doc.node(node).input.overscroll != over {
		doc.node_mut(node).input.overscroll = over;
		doc.mark_scrolled(node);
	}
}

/// Stops the momentum of `motion` (its spring goes on), reporting the
/// momentum's end when it had begun.
fn stop_fling(doc: &mut Document, motion: &mut Motion) {
	if motion.fling == Vec2::ZERO {
		return;
	}
	motion.fling = Vec2::ZERO;
	if motion.began && doc.contains(motion.node) {
		scroll::pan(doc, motion.node, Vec2::ZERO, ScrollPhase::None, ScrollPhase::Canceled);
	}
}

/// A finger touched down over `from`: stops the momentum of `from` and its
/// ancestors (their springs go on). Returns whether one was moving.
pub(super) fn catch(doc: &mut Document, from: NodeId) -> bool {
	let mut motions = std::mem::take(&mut doc.input.motions);
	let mut caught = false;
	for motion in &mut motions {
		let on_path = motion.node == from || doc.ancestors(from).any(|n| n == motion.node);
		if on_path && motion.fling != Vec2::ZERO {
			stop_fling(doc, motion);
			caught = true;
		}
	}
	doc.input.motions = motions;
	caught
}

/// A pan of `node` starts: its motion stops, and its overscroll becomes the
/// finger stretch the pan continues from.
pub(super) fn grab(doc: &mut Document, node: NodeId) -> Vec2 {
	if !doc.contains(node) {
		return Vec2::ZERO;
	}
	let mut motions = std::mem::take(&mut doc.input.motions);
	motions.retain_mut(|motion| {
		if motion.node == node {
			stop_fling(doc, motion);
		}
		motion.node != node
	});
	doc.input.motions.extend(motions);
	let over = doc.node(node).input.overscroll;
	let dim = doc.client_size(node);
	let k = doc.host.tuning.rubber_band_resistance;
	Vec2::new(stretch_of(k, over.x, dim.w), stretch_of(k, over.y, dim.h))
}

/// A pan step: scrolls `node` by `delta` (scroll-delta convention; a
/// stretch past an edge gives way first), stretching past the edges it
/// cannot scroll beyond. `stretch` is the finger travel past the edges.
pub(super) fn drag(
	doc: &mut Document,
	node: NodeId,
	delta: Vec2,
	stretch: &mut Vec2,
	phase: ScrollPhase,
) {
	if !doc.contains(node) {
		return;
	}
	let delta = delta.map(finite);
	let mut scroll = delta;
	for axis in 0..2 {
		let (d, s) = (delta[axis], stretch[axis]);
		if s == 0.0 {
			continue;
		}
		if d * s < 0.0 {
			// Moving back: give up the stretch first.
			let back = d.abs().min(s.abs()).copysign(d);
			stretch[axis] += back;
			scroll[axis] -= back;
		} else {
			stretch[axis] += d;
			scroll[axis] = 0.0;
		}
	}
	let rest = scroll::pan(doc, node, scroll, phase, ScrollPhase::None);
	for axis in 0..2 {
		if rest[axis] != 0.0 && bounces(doc, node, axis) {
			stretch[axis] += rest[axis];
		}
		stretch[axis] = finite(stretch[axis]);
	}
	let dim = doc.client_size(node);
	let k = doc.host.tuning.rubber_band_resistance;
	set_overscroll(doc, node, Vec2::new(resist(k, stretch.x, dim.w), resist(k, stretch.y, dim.h)));
}

/// The pan of `node` ended (`canceled`: taken away): momentum at
/// `velocity` (CSS px per ms, scroll-delta convention) on the axes that are
/// not stretched and fast enough, and the spring back of the others.
pub(super) fn release(doc: &mut Document, node: NodeId, velocity: Vec2, canceled: bool) {
	if !doc.contains(node) {
		return;
	}
	let phase = if canceled {
		ScrollPhase::Canceled
	} else {
		ScrollPhase::Ended
	};
	scroll::pan(doc, node, Vec2::ZERO, phase, ScrollPhase::None);
	let over = doc.node(node).input.overscroll;
	let fast = !canceled && velocity.length() >= doc.host.tuning.fling_min;
	let fling = Vec2::new(
		if fast && over.x == 0.0 {
			velocity.x
		} else {
			0.0
		},
		if fast && over.y == 0.0 {
			velocity.y
		} else {
			0.0
		},
	);
	if fling != Vec2::ZERO || over != Vec2::ZERO {
		let now = doc.now;
		doc.input
			.motions
			.push(Motion { node, fling, began: false, spring: Vec2::ZERO, last: now });
	}
}

/// Advances every motion to the document time; returns whether any runs on.
pub(super) fn tick(doc: &mut Document) -> bool {
	if doc.input.motions.is_empty() {
		return false;
	}
	let mut motions = std::mem::take(&mut doc.input.motions);
	motions.retain_mut(|motion| step(doc, motion));
	// Motions started meanwhile (none do today) stay after the running ones.
	motions.append(&mut doc.input.motions);
	doc.input.motions = motions;
	!doc.input.motions.is_empty()
}

/// Advances `motion` to the document time; returns whether it runs on.
fn step(doc: &mut Document, motion: &mut Motion) -> bool {
	let node = motion.node;
	if !doc.contains(node) || !doc.is_attached(node) {
		return false;
	}
	#[expect(clippy::cast_possible_truncation, reason = "frame intervals")]
	let dt = (doc.now - motion.last).max(0.0) as f32;
	motion.last = doc.now;
	if dt == 0.0 {
		return true;
	}
	let tuning = doc.host.tuning;
	if motion.fling != Vec2::ZERO {
		let decay = tuning.fling_decay.powf(dt);
		// Distance covered by the exponentially decaying velocity over `dt`.
		let log_decay = tuning.fling_decay.ln();
		let mut travel = Vec2::ZERO;
		for axis in 0..2 {
			let v = motion.fling[axis];
			let distance = v * (decay - 1.0) / log_decay;
			let next = v * decay;
			if distance.is_finite() && next.is_finite() {
				travel[axis] = distance;
				motion.fling[axis] = next;
			} else {
				motion.fling[axis] = 0.0;
			}
		}
		let phase = if motion.began {
			ScrollPhase::Changed
		} else {
			ScrollPhase::Began
		};
		motion.began = true;
		let rest = scroll::pan(doc, node, travel, ScrollPhase::None, phase);
		for axis in 0..2 {
			if rest[axis] != 0.0 {
				if bounces(doc, node, axis) {
					// From the edge, v·t·exp(−w·t) peaks at v/(w·e).
					// Like a drag, never stretch beyond a scrollport: even a
					// finite spring offset can overflow device-pixel snapping.
					let size = doc.client_size(node);
					let limit = [size.w, size.h][axis] * tuning.spring_rate * std::f32::consts::E;
					let v = motion.fling[axis];
					motion.spring[axis] = v.abs().min(limit).copysign(v);
				}
				motion.fling[axis] = 0.0;
			}
		}
		if motion.fling.length() < tuning.fling_stop {
			motion.fling = Vec2::ZERO;
			scroll::pan(doc, node, Vec2::ZERO, ScrollPhase::None, ScrollPhase::Ended);
		}
	}
	let mut over = doc.node(node).input.overscroll;
	let w = tuning.spring_rate;
	let e = (-w * dt).exp();
	for axis in 0..2 {
		let (x, v) = (over[axis], motion.spring[axis]);
		if x == 0.0 && v == 0.0 {
			continue;
		}
		// Critically damped: x(t) = (x₀ + (v₀ + w·x₀)·t)·e^(−w·t).
		let k = v + w * x;
		let (x, v) = ((x + k * dt) * e, (v - w * k * dt) * e);
		let rest = !x.is_finite() || !v.is_finite() || (x.abs() < REST[0] && v.abs() < REST[1]);
		over[axis] = if rest { 0.0 } else { x };
		motion.spring[axis] = if rest { 0.0 } else { v };
	}
	set_overscroll(doc, node, over);
	motion.fling != Vec2::ZERO || motion.spring != Vec2::ZERO || over != Vec2::ZERO
}
