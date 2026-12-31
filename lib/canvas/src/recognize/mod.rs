//! Hold-to-snap shape recognition: a stroke held still at its end becomes
//! the shape it resembles.
//!
//! [`Hold`] times the stillness; [`recognize`] turns the held stroke (with
//! the stroke just before it, when that came within [`MULTI_STROKE_MS`]) into
//! a rectangle, ellipse, triangle, diamond, hexagon, parallelogram, star,
//! database cylinder (an ellipse and the U hanging from it), pill, square
//! bracket, curly brace, arc, line, arrow, double-headed arrow or elbow
//! connector (three legs at right angles). Figures come back
//! as oriented boxes, so a tilted rectangle stays tilted and a bracket
//! turned on its side stays turned. Scribbles ([`is_scribble`]) never snap.
//!
//! The closed-figure classifier is the old engines' (a `$1` point-cloud
//! matcher plus corner, loop and line heuristics) with its sloppy-rectangle
//! fix (corners are found at several simplification tolerances and
//! near-collinear ones are merged, so a jittery rectangle is not taken for
//! an ellipse), corrected by how closely each figure's outline follows the
//! stroke. Open figures (brackets, braces) are read from the stroke's
//! profile across its spine.

mod cloud;
mod curve;
mod cylinder;
mod elbow;
mod hold;
mod open;
mod scribble;
mod star;

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use stencil_math::DVec2;

use self::{cloud::Template, open::ARC_POINTS};
pub use self::{
	hold::{ARC_DELAY_MS, HOLD_MS, Hold, HoldState, MIN_POINTS, MOVE_EPSILON_PX},
	scribble::{covers, is_scratch_out, is_scribble},
};
use crate::{
	geom::{self, DRect, flatten::Polyline},
	model::Form,
};

/// A recognition below this confidence leaves the ink alone.
pub const CONFIDENCE: f64 = 0.82;
/// A stroke finished at most this long (ms) before the held one may join
/// it as one figure (two L strokes making a rectangle).
pub const MULTI_STROKE_MS: f64 = 2000.0;

/// A stroke coming back within this share of its diagonal of its start is
/// a closed loop: a square left open for 40% of its last side still closes,
/// a C (half its diagonal) or a U (seven tenths) does not.
const CLOSED_LOOP_RATIO: f64 = 0.32;
/// A loop can only close once the stroke has drawn this share of its
/// length: before that it is still leaving its start.
const LOOP_MIN_SHARE: f64 = 0.5;
const ARROW_MIN_CONFIDENCE: f64 = 0.78;
const LINE_MIN_CONFIDENCE: f64 = 0.72;
/// A stroke read without the flicks at its ends is a line only when it
/// strays at most this share of its length.
const UNHOOKED_STRAIGHTNESS: f64 = 0.04;
const ELLIPSE_MIN_CONFIDENCE: f64 = 0.7;
/// The ellipse template must beat the rectangle's by this much.
const ELLIPSE_OVER_RECT: f64 = 0.005;
/// Closed figures tilted less than this stay axis-aligned.
const MIN_TILT: f64 = 10.0 * PI / 180.0;
/// A tilted reading must fit this much better than the upright one.
const TILT_ADVANTAGE: f64 = 0.85;
/// Evenly spaced samples a closed figure's fit is measured at.
const FIT_SAMPLES: usize = 64;
/// Another figure replaces the heuristics' when its outline strays less
/// than this share of theirs from the stroke.
const FIT_OVERRIDE: f64 = 0.6;
/// The least improvement (share of the box's diagonal) that counts as a
/// better fit.
const FIT_MIN_GAIN: f64 = 0.004;
/// When the heuristics find nothing, the best-fitting figure is taken if
/// the stroke strays at most this share of the box's diagonal from it.
const FIT_FALLBACK: f64 = 0.02;
/// The leans (shares of the shorter side) a drawn parallelogram is measured
/// against: a hand leans it anywhere from a quarter to a half, and snaps it
/// to the form's own lean.
const PARALLELOGRAM_LEANS: [f64; 4] = [0.25, 0.35, 0.45, 0.55];
/// How far in (shares of the height, at most [`HEXAGON_MAX_POINT`] of the
/// width) the points of a drawn hexagon are measured: a hand points them
/// anywhere, and snaps them to the form's own.
const HEXAGON_POINTS: [f64; 4] = [0.2, 0.27, 0.34, 0.41];
const HEXAGON_MAX_POINT: f64 = 0.45;
/// The corner radii (shares of the shorter side) a drawn pill is measured
/// against: a box rounded by less is a rectangle.
const PILL_RADII: [f64; 3] = [0.3, 0.4, 0.5];
/// A hexagon, parallelogram, star or pill must fit at least this well (mean
/// distance, share of the box's diagonal, both ways): their outlines bend
/// to fit odd loops that the older figures leave alone.
const NEW_FORM_MAX_ERROR: f64 = 0.03;

/// What a stroke was recognized as. Points are local to
/// [`Recognized::origin`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
	/// A box shape spanning `(0, 0)`–`(w, h)`.
	Geo {
		/// Outline.
		form: Form,
		/// Width; negative for a mirrored form (a parallelogram leaning
		/// left), whose box then spans `(w, 0)`–`(0, h)`.
		w:    f64,
		/// Height.
		h:    f64,
	},
	/// A straight line from the origin to `end`.
	Line {
		/// Second end, local.
		end: DVec2,
	},
	/// An arrow from the origin (its tail) to `end` (its tip).
	Arrow {
		/// Tip, local.
		end:    DVec2,
		/// A head at the tail too.
		double: bool,
	},
	/// An elbow connector from the origin to `end`: along local x to
	/// `bend`, along y to `end.y`, along x to `end`.
	Elbow {
		/// The far end, local.
		end:  DVec2,
		/// Where the middle leg crosses, local x.
		bend: f64,
		/// A head at `end` (the stroke hooked there).
		head: bool,
	},
	/// An open smooth curve through `points`, the first at the origin: a
	/// circular arc (a parenthesis) or a curved line.
	Curve {
		/// Evenly spaced along the curve, local.
		points: [DVec2; ARC_POINTS],
	},
}

/// A recognized figure, placed like a shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recognized {
	/// The figure.
	pub kind:     Kind,
	/// Page position of the local origin.
	pub origin:   DVec2,
	/// Rotation about the origin, radians, clockwise.
	pub rotation: f64,
	/// Confidence, `0..=1` (at least [`CONFIDENCE`]).
	pub score:    f64,
	/// How many of the given strokes, counted from the last, the figure
	/// replaces (1, or 2 for a two-stroke figure).
	pub strokes:  usize,
}

/// The figure the last of `strokes` (page points) draws, alone or joined
/// with the one before it.
///
/// `None` when nothing is confident enough. Pass the previous stroke only
/// when it finished within [`MULTI_STROKE_MS`].
#[must_use]
pub fn recognize(strokes: &[&[DVec2]]) -> Option<Recognized> {
	let (&last, earlier) = strokes.split_last()?;
	// A cap and its body explain both strokes: the cap alone is a
	// confident ellipse, but not the figure.
	if let Some(prev) = earlier.last()
		&& let Some(cylinder) = cylinder::two_strokes(prev, last)
	{
		return Some(Recognized { strokes: 2, ..cylinder });
	}
	let single = figure(last).filter(|r| r.score >= CONFIDENCE);
	let joined = earlier
		.last()
		.and_then(|prev| figure(&join(prev, last)))
		.filter(|r| r.score >= CONFIDENCE)
		.map(|r| Recognized { strokes: 2, ..r });
	match (single, joined) {
		(Some(single), Some(joined)) => Some(if joined.score >= single.score {
			joined
		} else {
			single
		}),
		(single, joined) => single.or(joined),
	}
}

/// `prev` then `next`, `next` reversed when that brings its start nearer to
/// where `prev` ended.
fn join(prev: &[DVec2], next: &[DVec2]) -> Vec<DVec2> {
	let mut points = Vec::with_capacity(prev.len() + next.len());
	points.extend_from_slice(prev);
	match (prev.last(), next.first(), next.last()) {
		(Some(end), Some(a), Some(b)) if end.distance(*b) < end.distance(*a) => {
			points.extend(next.iter().rev());
		},
		_ => points.extend_from_slice(next),
	}
	points
}

/// One stroke's figure, whatever its confidence.
fn figure(points: &[DVec2]) -> Option<Recognized> {
	if points.len() < MIN_POINTS {
		return None;
	}
	let bounds = DRect::from_points(points.iter().copied())?;
	let diag = bounds.w.hypot(bounds.h);
	if diag < 8.0 || !(8.0..f64::INFINITY).contains(&cloud::length(points)) {
		return None;
	}
	let upright =
		|kind, origin, score| Recognized { kind, origin, rotation: 0.0, score, strokes: 1 };
	// Drawn in one go, a cylinder's loops and a double arrow's barbs can
	// pass for a scribble.
	if let Some(cylinder) = cylinder::one_stroke(points) {
		return Some(cylinder);
	}
	if let Some((score, tail, tip)) = double_arrow(points, diag) {
		return Some(upright(Kind::Arrow { end: tip - tail, double: true }, tail, score));
	}
	if is_scribble(points) {
		return None;
	}
	let cloud = cloud::prepare(points);
	let closed = closed_loop(points, diag);

	if closed.is_none()
		&& let Some((score, tail, tip)) = arrow(points, diag, &cloud)
		&& score >= ARROW_MIN_CONFIDENCE
	{
		return Some(upright(Kind::Arrow { end: tip - tail, double: false }, tail, score));
	}
	// A line as drawn, or without the flicks the pen left at its ends when
	// what remains is very straight (a thin brace's arms are no flicks).
	let unhooked = curve::unhooked(points);
	let unhooked = (unhooked.len() < points.len()
		&& straightness(unhooked) <= UNHOOKED_STRAIGHTNESS)
		.then_some(unhooked);
	let (straight, line) = std::iter::once(points)
		.chain(unhooked)
		.map(|p| (p, line_confidence(p)))
		.max_by(|a, b| a.1.total_cmp(&b.1))
		.expect("one reading at least");
	let line = if line == 0.0 {
		0.0
	} else {
		line.max(cloud::confidence(&cloud, Template::Line))
	};
	if line >= LINE_MIN_CONFIDENCE {
		let (first, last) = (straight[0], straight[straight.len() - 1]);
		return Some(upright(Kind::Line { end: last - first }, first, line));
	}
	match closed {
		// A star read by its points first: the strict fit wants a regular
		// one, and a lopsided pentagram's corners mislead the heuristics.
		Some(closed) => star::loose(points).or_else(|| closed_figure(closed)),
		None => elbow::figure(points, diag)
			.or_else(|| open::figure(points))
			.or_else(|| curve::loose(points)),
	}
}

/// The loop a stroke draws, cut where it comes back closest to its start
/// (a hand closing a figure runs on past where it began, along the first
/// edge); `None` when it never comes back within [`CLOSED_LOOP_RATIO`] of
/// its diagonal `diag`, or when what follows the cut leaves the loop's
/// beginning instead of retracing it (an arrow drawn head first passes its
/// start on the way down its stem).
fn closed_loop(points: &[DVec2], diag: f64) -> Option<&[DVec2]> {
	let start = *points.first()?;
	let total = cloud::length(points);
	let mut travelled = 0.0;
	let mut best: Option<(usize, f64)> = None;
	for (i, &[p, q]) in points.array_windows().enumerate() {
		travelled += p.distance(q);
		if travelled < total * LOOP_MIN_SHARE {
			continue;
		}
		let d = q.distance(start);
		if best.is_none_or(|(_, b)| d < b) {
			best = Some((i + 1, d));
		}
	}
	let (end, d) = best?;
	let near = CLOSED_LOOP_RATIO * diag;
	let (cut, rest) = points.split_at(end + 1);
	let retraces = rest.iter().all(|&p| {
		cut.array_windows()
			.any(|&[a, b]| segment_distance(p, a, b) <= near)
	});
	(d <= near && retraces).then_some(cut)
}

/// A closed stroke as an upright or tilted box figure, whichever reading
/// fits the stroke better (the upright one unless the tilted one is clearly
/// better).
fn closed_figure(points: &[DVec2]) -> Option<Recognized> {
	let center = points.iter().copied().sum::<DVec2>() / points.len() as f64;
	let samples = cloud::resample(points, FIT_SAMPLES);
	let upright = classify(points, &samples, center, 0.0);
	let tilt = hull_tilt(points);
	let tilted = (tilt.abs() >= MIN_TILT)
		.then(|| classify(points, &samples, center, tilt))
		.flatten()
		// A tilted diamond is a tilted rectangle's frame misread.
		.filter(|(_, form, _)| *form != Form::Diamond);
	let (frame, form, score) = match (upright, tilted) {
		(Some(u), Some(t)) => {
			if fits_better(&t.0, &u.0, TILT_ADVANTAGE) {
				t
			} else {
				u
			}
		},
		(u, t) => u.or(t)?,
	};
	let w = frame.w.max(1.0);
	Some(Recognized {
		kind: Kind::Geo { form, w: if frame.mirrored { -w } else { w }, h: frame.h.max(1.0) },
		origin: frame.origin,
		rotation: frame.rotation,
		score,
		strokes: 1,
	})
}

/// The closed forms a looped stroke is fitted with (the cylinder takes two
/// loops, see [`cylinder`]).
const CLOSED_FORMS: [Form; 8] = [
	Form::Rect,
	Form::Ellipse,
	Form::Triangle,
	Form::Diamond,
	Form::Hexagon,
	Form::Parallelogram,
	Form::Star,
	Form::Pill,
];

/// The closed figure the points draw in the frame turned by `rotation`
/// about `center`: the old engines' heuristics propose one, and how closely
/// each figure's outline follows the stroke (`samples`, evenly spaced)
/// corrects them where they misread jitter as corners or corners as curves.
fn classify(
	points: &[DVec2],
	samples: &[DVec2],
	center: DVec2,
	rotation: f64,
) -> Option<(Frame, Form, f64)> {
	let turn = DVec2::from_angle(-rotation);
	let local: Vec<DVec2> = points.iter().map(|&p| turn.rotate(p - center)).collect();
	let proposal = propose(&local);
	let fits = CLOSED_FORMS.map(|form| (fit(points, samples, center, form, rotation), form));
	let (best, best_form) = *fits
		.iter()
		.filter(|(frame, form)| {
			!measures_coverage(*form) || frame.error <= NEW_FORM_MAX_ERROR * frame.w.hypot(frame.h)
		})
		.min_by(|a, b| a.0.error.total_cmp(&b.0.error))
		.expect("the older figures always fit");
	let Some((form, score)) = proposal else {
		let diag = best.w.hypot(best.h);
		return (best.error <= FIT_FALLBACK * diag).then_some((best, best_form, CONFIDENCE));
	};
	let proposed = fits
		.iter()
		.find(|(_, f)| *f == form)
		.expect("every form is fitted")
		.0;
	Some(if best_form != form && fits_better(&best, &proposed, FIT_OVERRIDE) {
		(best, best_form, score.max(CONFIDENCE))
	} else {
		(proposed, form, score)
	})
}

/// Whether `a` strays less than `ratio` of `b`'s error from the stroke, by
/// a margin that rounding cannot fake.
fn fits_better(a: &Frame, b: &Frame, ratio: f64) -> bool {
	a.error < b.error * ratio && b.error - a.error > FIT_MIN_GAIN * b.w.hypot(b.h)
}

/// The old engines' closed-figure classifier, in the points' own axes.
fn propose(points: &[DVec2]) -> Option<(Form, f64)> {
	let bounds = DRect::from_points(points.iter().copied())?;
	let cloud = cloud::prepare(points);
	let cloud_confidence = cloud::best(&cloud, &Template::CLOSED);
	if let Some(form) = polygon_form(&corners(points, bounds), bounds) {
		return Some((form, cloud_confidence.max(CONFIDENCE)));
	}
	let ellipse = ellipse_confidence(points, bounds);
	let ellipse_template = cloud::confidence(&cloud, Template::Ellipse);
	let rect_template = cloud::confidence(&cloud, Template::Rect);
	(ellipse >= ELLIPSE_MIN_CONFIDENCE && ellipse_template >= rect_template + ELLIPSE_OVER_RECT)
		.then(|| (Form::Ellipse, ellipse_template.max(ellipse)))
}

/// A box placed around a figure: rotation, page origin, size and how far
/// the stroke strays from the figure's outline in it (mean distance).
#[derive(Clone, Copy, Debug)]
struct Frame {
	rotation: f64,
	/// The page point of the form's local origin: the box's top-left
	/// corner, or its top-right one when mirrored.
	origin:   DVec2,
	w:        f64,
	h:        f64,
	/// The form is mirrored left to right (its width goes negative).
	mirrored: bool,
	error:    f64,
}

/// Whether `form`'s fit also measures how much of its outline the stroke
/// leaves out ([`fit`]).
const fn measures_coverage(form: Form) -> bool {
	matches!(form, Form::Hexagon | Form::Parallelogram | Form::Star | Form::Pill)
}

/// The outlines a drawn `form` is measured against in a `w`×`h` box: its
/// own, or a range of them for the forms a hand proportions freely.
fn outlines(form: Form, w: f64, h: f64) -> Vec<Vec<Polyline>> {
	let polygon = |points| vec![Polyline { points, closed: true }];
	match form {
		Form::Parallelogram => PARALLELOGRAM_LEANS
			.iter()
			.map(|&lean| {
				let s = lean * w.abs().min(h.abs()) * w.signum();
				polygon(vec![
					DVec2::new(s, 0.0),
					DVec2::new(w, 0.0),
					DVec2::new(w - s, h),
					DVec2::new(0.0, h),
				])
			})
			.collect(),
		Form::Hexagon => HEXAGON_POINTS
			.iter()
			.map(|&point| {
				let q = (point * h.abs()).min(HEXAGON_MAX_POINT * w.abs()) * w.signum();
				polygon(vec![
					DVec2::new(q, 0.0),
					DVec2::new(w - q, 0.0),
					DVec2::new(w, h * 0.5),
					DVec2::new(w - q, h),
					DVec2::new(q, h),
					DVec2::new(0.0, h * 0.5),
				])
			})
			.collect(),
		Form::Pill => PILL_RADII
			.iter()
			.map(|&radius| geom::rounded_contours(w, h, radius * w.abs().min(h.abs())))
			.collect(),
		_ => vec![geom::form_contours(form, w, h)],
	}
}

/// Points evenly spaced along `contours`, about `n` in all (at least two on
/// each).
fn spaced(contours: &[Polyline], n: usize) -> Vec<DVec2> {
	let total: f64 = contours.iter().map(Polyline::length).sum();
	if total <= 0.0 {
		return Vec::new();
	}
	contours
		.iter()
		.flat_map(|line| {
			let length = line.length();
			let count = ((length / total * n as f64).ceil() as usize).max(2);
			(0..count).map(move |i| line.at_length(length * i as f64 / (count - 1) as f64))
		})
		.collect()
}

/// The box around `points` turned by `rotation` (about `center`), with the
/// mean distance of `samples` from `form`'s outline in it (for the forms
/// that [`measures_coverage`], the larger of that and the mean distance of the
/// outline from the stroke, so a loop along part of it does not fit).
///
/// Forms that a half turn does not map onto themselves try more boxes and
/// keep the best: a triangle the four quarter turns (its apex on any side),
/// a hexagon and a parallelogram the two (points or flat sides up), a
/// parallelogram both leans too. A star finds its own turn from its points.
fn fit(points: &[DVec2], samples: &[DVec2], center: DVec2, form: Form, rotation: f64) -> Frame {
	let (rotation, turns, mirrors): (f64, &[f64], &[bool]) = match form {
		Form::Triangle => (rotation, &[0.0, FRAC_PI_2, PI, -FRAC_PI_2], &[false]),
		Form::Hexagon => (rotation, &[0.0, FRAC_PI_2], &[false]),
		Form::Parallelogram => (rotation, &[0.0, FRAC_PI_2], &[false, true]),
		Form::Star => (star_turn(samples, center), &[0.0], &[false]),
		_ => (rotation, &[0.0], &[false]),
	};
	turns
		.iter()
		.flat_map(|&turn| mirrors.iter().map(move |&mirrored| (turn, mirrored)))
		.map(|(turn, mirrored)| {
			let rotation = normalize_angle(rotation + turn);
			let back = DVec2::from_angle(-rotation);
			let b =
				DRect::from_points(points.iter().map(|&p| back.rotate(p - center))).unwrap_or_default();
			// The form's local origin, in the turned frame.
			let corner = if mirrored {
				DVec2::new(b.x + b.w, b.y)
			} else {
				b.origin()
			};
			let w = if mirrored { -b.w } else { b.w };
			let local: Vec<DVec2> = samples
				.iter()
				.map(|&p| back.rotate(p - center) - corner)
				.collect();
			let stroke = Polyline { points: local, closed: true };
			let error = outlines(form, w, b.h)
				.iter()
				.map(|outline| {
					let strays = stroke
						.points
						.iter()
						.map(|&p| distance_to(p, outline))
						.sum::<f64>()
						/ stroke.points.len() as f64;
					if !measures_coverage(form) {
						return strays;
					}
					let missed = spaced(outline, FIT_SAMPLES);
					let missed = missed.iter().map(|&p| stroke.distance(p)).sum::<f64>()
						/ missed.len().max(1) as f64;
					strays.max(missed)
				})
				.fold(f64::INFINITY, f64::min);
			let origin = center + DVec2::from_angle(rotation).rotate(corner);
			Frame { rotation, origin, w: b.w, h: b.h, mirrored, error }
		})
		.min_by(|a, b| a.error.total_cmp(&b.error))
		.expect("at least one box")
}

/// The turn that puts one of a star's five points straight up: the
/// five-fold mean direction of the stroke about `center`, its far points
/// weighing most. Upright within [`MIN_TILT`].
fn star_turn(samples: &[DVec2], center: DVec2) -> f64 {
	let sum = samples
		.iter()
		.map(|&p| {
			let d = p - center;
			DVec2::from_angle(5.0 * d.y.atan2(d.x)) * d.length_squared().powi(2)
		})
		.sum::<DVec2>();
	if sum == DVec2::ZERO {
		return 0.0;
	}
	// A point straight up sits at -90°, five times which is -90° again.
	let turn = normalize_angle(sum.to_angle() + FRAC_PI_2) / 5.0;
	if turn.abs() < MIN_TILT { 0.0 } else { turn }
}

/// The distance from `p` to the nearest of `contours`.
fn distance_to(p: DVec2, contours: &[Polyline]) -> f64 {
	contours
		.iter()
		.map(|c| c.distance(p))
		.fold(f64::INFINITY, f64::min)
}

fn segment_distance(p: DVec2, a: DVec2, b: DVec2) -> f64 {
	let d = b - a;
	let t = if d == DVec2::ZERO {
		0.0
	} else {
		((p - a).dot(d) / d.length_squared()).clamp(0.0, 1.0)
	};
	p.distance(a + d * t)
}

/// `angle` in `(-π, π]`.
fn normalize_angle(angle: f64) -> f64 {
	let a = angle.rem_euclid(TAU);
	if a > PI { a - TAU } else { a }
}

/// The tilt of the smallest-area box around the points, in `(-45°, 45°]`.
fn hull_tilt(points: &[DVec2]) -> f64 {
	let hull = convex_hull(points);
	if hull.len() < 3 {
		return 0.0;
	}
	let mut best = (f64::INFINITY, 0.0);
	for i in 0..hull.len() {
		let edge = hull[(i + 1) % hull.len()] - hull[i];
		if edge == DVec2::ZERO {
			continue;
		}
		let angle = edge.y.atan2(edge.x);
		let back = DVec2::from_angle(-angle);
		let b = DRect::from_points(hull.iter().map(|&p| back.rotate(p))).unwrap_or_default();
		if b.w * b.h < best.0 {
			best = (b.w * b.h, angle);
		}
	}
	let tilt = best.1 - FRAC_PI_2 * (best.1 / FRAC_PI_2).round();
	if tilt <= -PI / 4.0 {
		tilt + FRAC_PI_2
	} else {
		tilt
	}
}

/// Andrew's monotone chain, counter-clockwise without repeats.
fn convex_hull(points: &[DVec2]) -> Vec<DVec2> {
	let mut sorted = points.to_vec();
	sorted.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
	sorted.dedup();
	if sorted.len() < 3 {
		return sorted;
	}
	let cross = |o: DVec2, a: DVec2, b: DVec2| (a - o).perp_dot(b - o);
	let reversed: Vec<DVec2> = sorted.iter().rev().copied().collect();
	let mut hull: Vec<DVec2> = Vec::with_capacity(sorted.len() * 2);
	// Lower chain, then upper; each ends where the other starts.
	for pass in [&sorted, &reversed] {
		let floor = hull.len() + 2;
		for &p in pass {
			while hull.len() >= floor && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
				hull.pop();
			}
			hull.push(p);
		}
		hull.pop();
	}
	hull
}

fn perpendicular_distance(p: DVec2, a: DVec2, b: DVec2) -> f64 {
	let d = b - a;
	let length = d.length();
	if length == 0.0 {
		p.distance(a)
	} else {
		d.perp_dot(a - p).abs() / length
	}
}

fn max_perpendicular_distance(points: &[DVec2], a: DVec2, b: DVec2) -> f64 {
	points
		.iter()
		.map(|&p| perpendicular_distance(p, a, b))
		.fold(0.0, f64::max)
}

/// Ramer–Douglas–Peucker simplification.
fn rdp(points: &[DVec2], epsilon: f64) -> Vec<DVec2> {
	if points.len() < 3 {
		return points.to_vec();
	}
	let (first, last) = (points[0], points[points.len() - 1]);
	let (index, distance) = points[1..points.len() - 1]
		.iter()
		.enumerate()
		.map(|(i, &p)| (i + 1, perpendicular_distance(p, first, last)))
		.fold((0, 0.0), |best, next| if next.1 > best.1 { next } else { best });
	if distance > epsilon {
		let mut left = rdp(&points[..=index], epsilon);
		left.pop();
		left.extend(rdp(&points[index..], epsilon));
		left
	} else {
		vec![first, last]
	}
}

/// A closed stroke's corners: simplified at growing tolerances until three
/// or four remain once near-collinear bends merge into their edges; empty
/// when no tolerance gets there.
///
/// The loop is walked from its point farthest from the center (a corner, if
/// it has any) round to the same point: simplifying from wherever the pen
/// started would hang every chord on that seam, and a corner near it would
/// be lost.
fn corners(points: &[DVec2], bounds: DRect) -> Vec<DVec2> {
	let diag = bounds.w.hypot(bounds.h);
	let center = bounds.center();
	let far = (0..points.len())
		.max_by(|&a, &b| {
			points[a]
				.distance(center)
				.total_cmp(&points[b].distance(center))
		})
		.unwrap_or_default();
	let ring: Vec<DVec2> = points[far..]
		.iter()
		.chain(&points[..=far])
		.copied()
		.collect();
	for factor in [0.04, 0.055, 0.075] {
		let mut simplified = rdp(&ring, (factor * diag).max(1.0));
		if simplified.len() >= 2
			&& simplified[0].distance(simplified[simplified.len() - 1]) <= CLOSED_LOOP_RATIO * diag
		{
			simplified.pop();
		}
		merge_collinear(&mut simplified, (0.03 * diag).max(4.0));
		if matches!(simplified.len(), 3 | 4) {
			return simplified;
		}
	}
	Vec::new()
}

fn merge_collinear(corners: &mut Vec<DVec2>, tolerance: f64) {
	while corners.len() > 3 {
		let n = corners.len();
		let Some(index) = (0..n).find(|&i| {
			perpendicular_distance(corners[i], corners[(i + n - 1) % n], corners[(i + 1) % n])
				<= tolerance
		}) else {
			return;
		};
		corners.remove(index);
	}
}

/// Three corners make a triangle; four vote for a rectangle (near the
/// box's corners) or a diamond (near its edges' midpoints).
fn polygon_form(corners: &[DVec2], bounds: DRect) -> Option<Form> {
	match corners.len() {
		3 => return Some(Form::Triangle),
		4 => {},
		_ => return None,
	}
	let threshold = (0.24 * bounds.w.min(bounds.h)).max(4.0);
	let box_corners = bounds.corners();
	let c = bounds.center();
	let (lo, hi) = (bounds.origin(), bounds.max());
	let midpoints =
		[DVec2::new(c.x, lo.y), DVec2::new(hi.x, c.y), DVec2::new(c.x, hi.y), DVec2::new(lo.x, c.y)];
	let near = |p: DVec2, targets: &[DVec2]| {
		targets
			.iter()
			.map(|t| p.distance(*t))
			.fold(f64::INFINITY, f64::min)
			<= threshold
	};
	let rect = corners.iter().filter(|&&p| near(p, &box_corners)).count();
	let diamond = corners.iter().filter(|&&p| near(p, &midpoints)).count();
	if rect < 2 && diamond < 2 {
		return None;
	}
	Some(if diamond > rect {
		Form::Diamond
	} else {
		Form::Rect
	})
}

/// How evenly the points sit on the ellipse inscribed in the bounds.
fn ellipse_confidence(points: &[DVec2], bounds: DRect) -> f64 {
	let half = DVec2::from(bounds.size()) / 2.0;
	if half.x == 0.0 || half.y == 0.0 {
		return 0.0;
	}
	let c = bounds.center();
	let n = points.len() as f64;
	let radius = |p: &DVec2| ((*p - c) / half).length();
	let mean = points.iter().map(radius).sum::<f64>() / n;
	let stdev = (points
		.iter()
		.map(|p| (radius(p) - mean).powi(2))
		.sum::<f64>()
		/ n)
		.sqrt();
	if !(0.68..=1.18).contains(&mean) || stdev > 0.24 {
		return 0.0;
	}
	(1.0 - (1.0 - mean).abs() - stdev * 2.0).clamp(0.0, 1.0)
}

/// How far the points stray from the segment between their ends, as a
/// share of its length (infinite when the ends meet).
fn straightness(points: &[DVec2]) -> f64 {
	let (first, last) = (points[0], points[points.len() - 1]);
	let span = first.distance(last);
	if span == 0.0 {
		return f64::INFINITY;
	}
	max_perpendicular_distance(points, first, last) / span
}

/// Straight and direct: zero unless the stroke strays at most 8% of its
/// span and its span is at least 96% of its length.
fn line_confidence(points: &[DVec2]) -> f64 {
	let (first, last) = (points[0], points[points.len() - 1]);
	let (length, span) = (cloud::length(points), first.distance(last));
	if length == 0.0 || span == 0.0 {
		return 0.0;
	}
	let straightness = straightness(points);
	let directness = span / length;
	if straightness > 0.08 || directness < 0.96 {
		return 0.0;
	}
	(1.0 - straightness * 4.0 - (1.0 - directness) * 2.0).clamp(0.0, 1.0)
}

/// An arrow drawn either way: its confidence, tail and tip.
fn arrow(points: &[DVec2], diag: f64, cloud: &[DVec2]) -> Option<(f64, DVec2, DVec2)> {
	let reversed: Vec<DVec2> = points.iter().rev().copied().collect();
	let forward = arrow_hooks(points, diag);
	let backward = arrow_hooks(&reversed, diag);
	let (hooks, tail, tip) = match (forward, backward) {
		(Some(f), Some(b)) => {
			if b.0 > f.0 {
				b
			} else {
				f
			}
		},
		(f, b) => f.or(b)?,
	};
	Some((hooks.max(cloud::confidence(cloud, Template::Arrow)), tail, tip))
}

/// A straight stem with hooks turning back at both of its ends (`↔`, drawn
/// from one head's barb through the stem to the other head): confidence
/// and the stem's ends, in drawing order.
///
/// The stem is the longest edge of the simplified stroke and spans most of
/// it; everything before it must be hooks at its first end (or that end
/// revisited between them), everything after hooks at its second.
fn double_arrow(points: &[DVec2], diag: f64) -> Option<(f64, DVec2, DVec2)> {
	let epsilon = (0.04 * diag).max(1.0);
	let simplified = rdp(points, epsilon);
	if simplified.len() < 4 {
		return None;
	}
	let at = (0..simplified.len() - 1).max_by(|&a, &b| {
		let length = |i: usize| simplified[i].distance(simplified[i + 1]);
		length(a).total_cmp(&length(b))
	})?;
	let (tail, tip) = (simplified[at], simplified[at + 1]);
	let stem = tail.distance(tip);
	if stem < 8.0 || stem < 0.75 * diag {
		return None;
	}
	let u = (tip - tail) / stem;
	// The barbs at `end`, whose stem leaves it along `out` (pointing away):
	// None when anything else is there.
	let hooks = |end: DVec2, out: DVec2, others: &[DVec2]| {
		let mut count = 0_usize;
		for &p in others {
			let v = p - end;
			let length = v.length();
			if length < 0.08 * stem {
				continue;
			}
			let back = -v.dot(out) / length;
			let across = v.perp_dot(out).abs() / length;
			if length > 0.45 * stem || back < 0.45 || across < 0.25 {
				return None;
			}
			count += 1;
		}
		(count > 0).then_some(count)
	};
	let before = hooks(tail, -u, &simplified[..at])?;
	let after = hooks(tip, u, &simplified[at + 2..])?;
	let confidence = 0.8 + 0.04 * before.min(2) as f64 + 0.04 * after.min(2) as f64;
	Some((confidence, tail, tip))
}

/// A straight stem from the first point to the farthest one, then at least
/// one hook turning back from it: confidence, tail, tip.
fn arrow_hooks(points: &[DVec2], diag: f64) -> Option<(f64, DVec2, DVec2)> {
	let epsilon = (0.04 * diag).max(1.0);
	let simplified = rdp(points, epsilon);
	if simplified.len() < 4 {
		return None;
	}
	let first = simplified[0];
	let reach = simplified
		.iter()
		.map(|p| p.distance(first))
		.fold(0.0, f64::max);
	// The tip is where the stem first gets (about) farthest: a head drawn
	// as two hooks comes back to the tip between them, maybe a little
	// farther out, and that second visit must not swallow the first hook.
	let tip_index = simplified
		.iter()
		.position(|p| p.distance(first) >= reach - epsilon)?;
	let stem = simplified[tip_index].distance(first);
	if tip_index == 0 || stem < 8.0 {
		return None;
	}
	let tip = simplified[tip_index];
	let deviation = max_perpendicular_distance(&simplified[..=tip_index], first, tip) / stem;
	if deviation > 0.12 {
		return None;
	}
	let u = (tip - first) / stem;
	let hooks = simplified[tip_index + 1..]
		.iter()
		.filter(|&&head| {
			let v = head - tip;
			let length = v.length();
			if length < 0.08 * stem || length > 0.45 * stem {
				return false;
			}
			-v.dot(u) / length >= 0.45 && v.perp_dot(u).abs() / length >= 0.25
		})
		.count();
	if hooks == 0 {
		return None;
	}
	let confidence = (0.78 + hooks.min(2) as f64 * 0.08 - deviation).clamp(0.0, 1.0);
	Some((confidence, first, tip))
}

#[cfg(test)]
mod tests;
