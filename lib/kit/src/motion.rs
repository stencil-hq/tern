//! Motion helpers shared by every animated surface.
//!
//! Analytic springs, interruptible follow, shape-correct FLIP, and
//! document-time completion. [`SpringAnimation`] supplies modern
//! duration/bounce presets; [`Follow`] drives trailing motion and bounded
//! acceleration squash without layout.
//!
//! # Example
//! ```ignore
//! use stencil_kit::motion::{Keyframe, spring_animate};
//! use stencil_ui::{anim::Fill, css::{Property as P, Transform}};
//!
//! // The glass bar's opening squash (`openBar`).
//! spring_animate(ui, bar, 190.0, 15.5, Fill::Both, |a, _v, t| {
//! 	Keyframe::new()
//! 		.set(P::Transform, Transform::scale((0.45 + 0.55 * a) as f32))
//! 		.set(P::Opacity, (t / 0.09).min(1.0) as f32)
//! });
//! ```

use std::{array, collections::HashMap, hash::Hash};

use stencil_math::{DInsets, DRect, DVec2};
use stencil_ui::{
	Document, NodeId,
	anim::{AnimId, Fill, Timing},
	css::{InsetRect, Length, Property, TimingFunction, Transform, Value},
	gfx::Rect,
};

pub mod droplet;
pub mod fling;
mod follow;
mod glide;
pub mod layout;
mod leave;
pub mod plane;
mod replace;
pub mod ring;
mod run;
mod shake;
mod shape;

pub use follow::{Follow, FollowParams, FollowSample, SquashStretch};
pub use glide::{Glide, Presented, clip_frame, clip_glide, glide, presented};
pub use leave::leave;
pub use replace::replace;
pub use run::{SpringAnimation, SpringCallbacks, SpringRun};
pub use shake::shake;
pub(crate) use shake::stop_shake;
pub use shape::{FlipGeometry, FlipRect, flip_morph_spring};
pub use stencil_ui::anim::Keyframe;

/// Timing for a single iteration of `duration` ms with `easing` and `fill`.
pub fn timing(duration: f64, easing: TimingFunction, fill: Fill) -> Timing {
	Timing { duration, easing, fill, ..Timing::default() }
}

/// A damped spring's position and velocity (the page's `{ x, v }`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spring {
	/// Position.
	pub x: f64,
	/// Velocity per second.
	pub v: f64,
}

impl Spring {
	/// A spring at rest at `x`.
	pub const fn at(x: f64) -> Self {
		Self { x, v: 0.0 }
	}

	/// Advances `dt` seconds toward `target` using [`fling::SpringParams`]'s
	/// analytic solution. Retargeting preserves position and velocity; long
	/// frames do not require integration substeps.
	pub fn step(&mut self, target: f64, k: f64, c: f64, dt: f64) {
		if !dt.is_finite() || dt <= 0.0 {
			return;
		}
		let (x, v) = (fling::SpringParams { k, c }).eval(self.x - target, self.v, dt);
		self.x = target + x;
		self.v = v;
	}
}

/// Rate (Hz) spring curves are pre-sampled into keyframes at: one sample
/// per frame of a 120 Hz display, so a `ProMotion` panel sees the curve
/// itself rather than straight lines between 60 Hz samples.
pub const SAMPLE_HZ: f64 = 120.0;

/// Pre-samples a 0→1 spring into [`SAMPLE_HZ`] keyframes (`springAnimate`).
///
/// `frame_at(x, v, t)` builds the frame for position `x`, velocity `v` at `t`
/// seconds under stiffness `k` and damping `c`. Sampling stops once settled
/// (after 0.12 s) or at 2.4 s; the last frame is `frame_at(1, 0, t)`. Returns
/// the frames and the duration in ms.
pub fn spring_frames(
	k: f64,
	c: f64,
	mut frame_at: impl FnMut(f64, f64, f64) -> Keyframe,
) -> (Vec<Keyframe>, f64) {
	const DT: f64 = 1.0 / SAMPLE_HZ;
	let mut out = Vec::new();
	let mut sample = |x: f64, v: f64, t: f64| out.push(frame_at(x, v, t));
	let mut spring = Spring::default();
	let mut t = 0.0_f64;
	loop {
		if t > 2.4 || (t > 0.12 && (spring.x - 1.0).abs() < 0.0015 && spring.v.abs() < 0.02) {
			sample(1.0, 0.0, t);
			break;
		}
		sample(spring.x, spring.v, t);
		spring.step(1.0, k, c, DT);
		t += DT;
	}
	(out, (t * 1000.0).max(16.0))
}

/// Runs [`spring_frames`] on `node` as a linear WAAPI animation with `fill`
/// (the page's default is [`Fill::Both`]).
pub fn spring_animate(
	doc: &mut Document,
	node: NodeId,
	k: f64,
	c: f64,
	fill: Fill,
	frame_at: impl FnMut(f64, f64, f64) -> Keyframe,
) -> AnimId {
	let (frames, duration) = spring_frames(k, c, frame_at);
	doc.animate(node, frames, timing(duration, TimingFunction::Linear, fill))
}

/// A rounded rectangle in CSS px: the droplet's shape (its box and corner
/// radius).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DropRect {
	/// The box.
	pub rect: DRect,
	/// Corner radius.
	pub r:    f64,
}

impl DropRect {
	/// A rounded rectangle at `(left, top)` of `width`×`height` with corner
	/// radius `r`.
	pub const fn new(left: f64, top: f64, width: f64, height: f64, r: f64) -> Self {
		Self { rect: DRect::new(left, top, width, height), r }
	}
}

/// `transform-origin: <x> <y>` in CSS px.
pub fn origin(x: f64, y: f64) -> Value {
	Value::Position(stencil_ui::css::Position { x: Length::from(x), y: Length::from(y) })
}

/// `clip-path: inset(<top> <right> <bottom> <left> round <radius>)` in CSS px,
/// the crop every reveal and clip-glide frame uses.
pub fn inset(top: f64, right: f64, bottom: f64, left: f64, radius: f64) -> Value {
	let px = Length::from;
	Value::from(InsetRect {
		top:    px(top),
		right:  px(right),
		bottom: px(bottom),
		left:   px(left),
		radii:  array::from_fn(|_| (px(radius), px(radius))),
	})
}

// ---------------------------------------------------------- layout motion

/// `--out` (.16, 1, .3, 1), the house curve for arrivals and for things
/// settling into a new place: most of the way in the first third, no
/// overshoot.
pub const OUT: TimingFunction = TimingFunction::CubicBezier(0.16, 1.0, 0.3, 1.0);

/// FLIP: `node`, already laid out at `to`, travels from `from` back into place.
///
/// Only `transform` animates, starting at opacity `fade` (1: no fade). Its box
/// keeps its new size throughout. `None` (nothing started) when it neither
/// moved nor fades.
pub fn flip(
	ui: &mut stencil_ui::Document,
	node: NodeId,
	from: Rect,
	to: Rect,
	fade: f32,
	timing: Timing,
) -> Option<AnimId> {
	let d = (from.origin() - to.origin()).as_dvec2();
	if d.x.abs() < 0.5 && d.y.abs() < 0.5 && fade >= 1.0 {
		return None;
	}
	let keys = vec![
		Keyframe::new()
			.set(Property::Transform, Transform::translate(d.x, d.y))
			.set(Property::Opacity, fade),
		Keyframe::new()
			.set(Property::Transform, Transform::translate(Length::ZERO, Length::ZERO))
			.set(Property::Opacity, 1.0_f32),
	];
	let anim = ui.animate(node, keys, timing);
	glide::record(ui, node, anim, glide::Path::Eased { from, to, timing });
	Some(anim)
}

/// FLIP around a change to keyed nodes in `container`, on `timing`'s
/// curve: [`flip_keyed`] in [`FlipSpace::Container`], a box laid out at no
/// height (hidden) before or after staying put.
///
/// Measures every `(key, node)` that `nodes` lists, runs `change`, then has
/// each node `nodes` lists afterwards whose key it listed before travel from
/// its old place into its new one ([`flip`] on `timing`, no fade). Once
/// `change` removed `container` only `change` runs. Returns what `change`
/// returns.
pub fn flip_children<K, I, R>(
	doc: &mut Document,
	container: NodeId,
	nodes: impl Fn(&Document) -> I,
	change: impl FnOnce(&mut Document) -> R,
	timing: Timing,
) -> R
where
	K: Eq + Hash,
	I: IntoIterator<Item = (K, NodeId)>,
{
	flip_keyed(
		doc,
		FlipSpace::Container { node: container, stay_hidden: true },
		nodes,
		|doc, _| change(doc),
		FlipMotion::Eased(timing),
		|_, _| {},
	)
}

/// Where [`flip_keyed`] measures its nodes: the px their transforms move
/// them in.
pub enum FlipSpace<'a> {
	/// `node`'s own px: window px ([`Document::rect`]) over its
	/// [`current_zoom`](Document::current_zoom) after the change
	/// (the places `change` sees are the window px). Nothing travels once the
	/// change removed `node`; with `stay_hidden`, a box laid out at no height
	/// (hidden) before or after stays put.
	Container {
		/// The nodes' container.
		node:        NodeId,
		/// Whether a box hidden before or after stays put.
		stay_hidden: bool,
	},
	/// What `measure` returns for a node, before the change and after, as
	/// is: say a scrolling strip's content coordinates with a drag's shift
	/// in. Every node whose key was listed before travels.
	Measured(&'a mut dyn FnMut(&mut Document, NodeId) -> Rect),
}

/// How a FLIP's nodes travel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlipMotion {
	/// On an eased curve ([`flip`], no fade).
	Eased(Timing),
	/// On a spring, stiffness and damping, filling as given ([`flip_spring`]).
	Spring((f64, f64), Fill),
}

impl FlipMotion {
	/// Has `node`, laid out at `to`, travel from `from` on `transform`
	/// alone: the animation and how long it plays (ms). `None` when it didn't
	/// move.
	pub fn play(
		self,
		doc: &mut Document,
		node: NodeId,
		from: Rect,
		to: Rect,
	) -> Option<(AnimId, f64)> {
		match self {
			Self::Eased(t) => flip(doc, node, from, to, 1.0, t).map(|anim| (anim, t.duration)),
			Self::Spring(spring, fill) => flip_spring(doc, node, from, to, spring, fill),
		}
	}
}

/// A node a FLIP ([`flip_keyed`]) lists after its change.
#[derive(Clone, Copy, Debug)]
pub struct Flipped<K> {
	/// Its key.
	pub key:    K,
	/// The node.
	pub node:   NodeId,
	/// Where it was ([`FlipSpace`] px); `None`: new (its key listed only
	/// after the change).
	pub from:   Option<Rect>,
	/// Where it is.
	pub to:     Rect,
	/// Its travel and how long that plays (ms); `None`: new, it didn't move,
	/// or it stayed put hidden.
	pub travel: Option<(AnimId, f64)>,
}

/// FLIP around a change to keyed nodes, measured in `space`.
///
/// Measures every `(key, node)` that `nodes` lists, runs `change` with those
/// places by key, then has each node `nodes` lists afterwards whose key it
/// listed before travel from its old place into its new one on `motion`,
/// handing every node it lists afterwards, in order and with its travel
/// started, to `each` (to bring new ones in, follow the travel). Keys follow
/// a node rebuilt or moved under another parent. Once `change` removed a
/// [`FlipSpace::Container`] nothing more is measured or handed over.
/// Returns what `change` returns.
pub fn flip_keyed<K, I, R>(
	doc: &mut Document,
	mut space: FlipSpace<'_>,
	nodes: impl Fn(&Document) -> I,
	change: impl FnOnce(&mut Document, &HashMap<K, Rect>) -> R,
	motion: FlipMotion,
	mut each: impl FnMut(&mut Document, Flipped<K>),
) -> R
where
	K: Eq + Hash,
	I: IntoIterator<Item = (K, NodeId)>,
{
	let (container, stay_hidden) = match space {
		FlipSpace::Container { node, stay_hidden } => (Some(node), stay_hidden),
		FlipSpace::Measured(_) => (None, false),
	};
	let mut measure = |doc: &mut Document, node: NodeId| match &mut space {
		FlipSpace::Container { .. } => doc.rect(node).raw(),
		FlipSpace::Measured(m) => m(doc, node),
	};
	let before: HashMap<K, Rect> = nodes(doc)
		.into_iter()
		.map(|(key, node)| (key, measure(doc, node)))
		.collect();
	let out = change(doc, &before);
	let zoom = match container {
		Some(c) if !doc.contains(c) => return out,
		Some(c) => Some(doc.current_zoom(c)),
		None => None,
	};
	let local = |r: Rect| match zoom {
		Some(z) => Rect::from_origin_size(r.origin() / z, r.size() / z),
		None => r,
	};
	for (key, node) in nodes(doc) {
		let was = before.get(&key).copied();
		let at = measure(doc, node);
		let (from, to) = (was.map(local), local(at));
		let travel = match (was, from) {
			(Some(was), Some(from)) if !stay_hidden || (was.h > 0.0 && at.h > 0.0) => {
				motion.play(doc, node, from, to)
			},
			_ => None,
		};
		each(doc, Flipped { key, node, from, to, travel });
	}
	out
}

/// [`flip`] on a spring (stiffness `k`, damping `c`, [`spring_frames`]):
/// `node`, laid out at `to`, travels from `from` on `transform` alone.
/// Returns the animation and its duration in ms; `None` when it didn't
/// move.
pub fn flip_spring(
	doc: &mut Document,
	node: NodeId,
	from: Rect,
	to: Rect,
	(k, c): (f64, f64),
	fill: Fill,
) -> Option<(AnimId, f64)> {
	let d = (from.origin() - to.origin()).as_dvec2();
	if d.x.abs() < 0.5 && d.y.abs() < 0.5 {
		return None;
	}
	let (keys, ms) = spring_frames(k, c, |x, _, _| {
		Keyframe::new()
			.set(Property::Transform, Transform::translate(d.x * (1.0 - x), d.y * (1.0 - x)))
	});
	let anim = doc.animate(node, keys, timing(ms, TimingFunction::Linear, fill));
	let spring = fling::SpringParams { k, c };
	glide::record(doc, node, anim, glide::Path::Unit { from, to, spring });
	Some((anim, ms))
}

/// Which edge of a moving rectangle a node's content keeps to along one
/// axis ([`reveal`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pin {
	/// The left (top) edge.
	#[default]
	Start,
	/// The right (bottom) edge.
	End,
}

/// Shows `node` as exactly the rectangle `from`, moving to `to`.
///
/// Its box stays laid out at `layout`: a `transform` places the content and a
/// `clip-path: inset()` crops it to the rectangle. All three rectangles are
/// in one coordinate space (CSS px; only differences matter).
///
/// Along each axis the content keeps to one edge of the moving rectangle
/// (`pin`: x, y). A pane sliding in from the right pins [`Pin::Start`], so
/// its content rides the moving left edge; a pane giving way pins the edge
/// that stays put, so it is cropped rather than moved.
///
/// Nothing about the box changes while this plays, so a terminal grid
/// inside keeps its columns and rows mid-motion; lay the node out at its
/// new size once the motion ends (one resize, no reflow on the way). Both
/// properties are linear in the rectangle, so the two keyframes on
/// `timing`'s easing trace the rectangle's eased path exactly. A rectangle
/// larger than `layout` along an axis shows the box uncropped there.
///
/// `radius` rounds the crop's corners (px; 0: square, as for panes). A
/// pill that slides and changes width at once is this with the pill laid
/// out over both places and its own radius: the crop is the pill.
///
/// [`presented`] reads where it shows the node mid-flight, and a [`glide`]
/// started over it turns from there.
pub fn reveal(
	doc: &mut Document,
	node: NodeId,
	layout: Rect,
	from: Rect,
	to: Rect,
	pin: (Pin, Pin),
	radius: f32,
	timing: Timing,
) -> AnimId {
	let frame = |r: Rect| reveal_frame(layout, r, pin, radius);
	let anim = doc.animate(node, vec![frame(from), frame(to)], timing);
	glide::record(doc, node, anim, glide::Path::Eased { from, to, timing });
	anim
}

/// [`reveal`] on a spring rather than an eased curve.
///
/// Stiffness `k`, damping `c`, sampled by [`spring_frames`], for a shape the
/// eye follows as it settles: a tab's fill gliding to a new tab (critically
/// damped, `c = 2√k`, lands without overshoot). Returns the animation and
/// its duration in ms.
pub fn reveal_spring(
	doc: &mut Document,
	node: NodeId,
	layout: Rect,
	(from, to): (Rect, Rect),
	pin: (Pin, Pin),
	radius: f32,
	(k, c): (f64, f64),
	fill: Fill,
) -> (AnimId, f64) {
	let frame = |r: Rect| reveal_frame(layout, r, pin, radius);
	#[expect(clippy::cast_possible_truncation, reason = "CSS px")]
	let at = |x: f64| from.lerp(&to, x as f32);
	let (keys, ms) = spring_frames(k, c, |x, _, _| frame(at(x)));
	let anim = doc.animate(node, keys, timing(ms, TimingFunction::Linear, fill));
	let spring = fling::SpringParams { k, c };
	glide::record(doc, node, anim, glide::Path::Unit { from, to, spring });
	(anim, ms)
}

/// How [`reveal`] shows rectangle `v` of a box laid out at `l`.
///
/// The content's offset and the crop (top, right, bottom, left) in the box's
/// own px, the content keeping to the `pin` edges. For callers composing the
/// reveal with more of their own transform.
pub fn reveal_geometry(l: Rect, v: Rect, (pin_x, pin_y): (Pin, Pin)) -> (DVec2, DInsets) {
	// Per axis: where the content box starts, and the crop before and
	// after the visible span (in the box's own coordinates).
	let axis = |l0: f32, lw: f32, v0: f32, vw: f32, pin: Pin| {
		let a = if pin == Pin::End { 1.0 } else { 0.0 };
		let at = v0 + a * (vw - lw);
		let before = (v0 - at).max(0.0);
		let after = (lw - (v0 - at) - vw).max(0.0);
		(f64::from(at - l0), f64::from(before), f64::from(after))
	};
	let (dx, left, right) = axis(l.x, l.w, v.x, v.w, pin_x);
	let (dy, top, bottom) = axis(l.y, l.h, v.y, v.h, pin_y);
	(DVec2::new(dx, dy), DInsets::new(top, right, bottom, left))
}

/// [`reveal`]'s keyframe showing rectangle `v` of a box laid out at `l`.
fn reveal_frame(l: Rect, v: Rect, pin: (Pin, Pin), radius: f32) -> Keyframe {
	let (offset, crop) = reveal_geometry(l, v, pin);
	Keyframe::new()
		.set(Property::Transform, Transform::translate(offset.x, offset.y))
		.set(
			Property::ClipPath,
			inset(crop.top, crop.right, crop.bottom, crop.left, f64::from(radius)),
		)
}

#[cfg(test)]
mod tests {
	use stencil_ui::css::DeclValue;

	use super::*;

	#[test]
	fn spring_settles_near_target_and_ends_exactly_on_it() {
		let (frames, ms) =
			spring_frames(190.0, 15.5, |x, _, _| Keyframe::new().set(Property::Opacity, x));
		// SAMPLE_HZ samples plus the forced final frame.
		#[expect(clippy::cast_precision_loss, reason = "frame counts are small")]
		let expected = (frames.len() - 1) as f64 * 1000.0 / SAMPLE_HZ;
		assert!((ms - expected).abs() < 0.5, "{ms} vs {expected}");
		assert!(ms < 2400.0, "an underdamped 190/15.5 spring settles well before the cap");
		assert_eq!(frames.last().unwrap().props[0].value, DeclValue::Value(Value::Number(1.0)));
	}

	fn reveal_values(l: Rect, v: Rect, pin: (Pin, Pin)) -> (Value, Value) {
		let frame = reveal_frame(l, v, pin, 0.0);
		let value = |p| {
			let decl = frame.props.iter().find(|d| d.property == p).unwrap();
			let DeclValue::Value(value) = &decl.value else {
				panic!("expected a typed {p:?}")
			};
			value.clone()
		};
		(value(Property::Transform), value(Property::ClipPath))
	}

	#[test]
	fn reveal_pins_content_to_the_chosen_edge_and_crops_to_the_rectangle() {
		let box_ = Rect::new(100.0, 0.0, 400.0, 300.0);
		// Riding in from the right edge, pinned to the moving left edge: the
		// content starts one box width right, cropped to nothing.
		let entering = Rect::new(500.0, 0.0, 0.0, 300.0);
		assert_eq!(
			reveal_values(box_, entering, (Pin::Start, Pin::Start)),
			(Transform::translate(400.0, 0.0).into(), inset(0.0, 400.0, 0.0, 0.0, 0.0))
		);
		// Giving way to the right, pinned to the edge that stays put: not
		// moved, cropped on the right.
		let half = Rect::new(100.0, 0.0, 200.0, 300.0);
		assert_eq!(
			reveal_values(box_, half, (Pin::Start, Pin::Start)),
			(Transform::translate(0.0, 0.0).into(), inset(0.0, 200.0, 0.0, 0.0, 0.0))
		);
		// The same span pinned to its right edge: the box shifts left so its
		// right half shows.
		assert_eq!(
			reveal_values(box_, half, (Pin::End, Pin::Start)),
			(Transform::translate(-200.0, 0.0).into(), inset(0.0, 0.0, 0.0, 200.0, 0.0))
		);
	}

	#[test]
	fn stiff_underdamped_spring_overshoots_before_settling() {
		let mut s = Spring::default();
		let mut peak = 0.0_f64;
		for _ in 0..120 {
			s.step(1.0, 190.0, 15.5, 1.0 / 60.0);
			peak = peak.max(s.x);
		}
		assert!(peak > 1.05, "peak {peak}");
		assert!((s.x - 1.0).abs() < 0.01);
	}

	#[test]
	fn slow_spring_hits_the_time_cap() {
		let (_, ms) = spring_frames(1.0, 0.5, |_, _, _| Keyframe::new());
		assert!(ms > 2400.0 && ms < 2440.0, "{ms}");
	}
}
