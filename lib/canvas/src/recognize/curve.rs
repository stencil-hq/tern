//! Curved lines, and the hooks a pen leaves on line ends.
//!
//! A curved line is a smooth open stroke that bends one way, or bends and
//! bends back once (a bow, an `S`), never round on itself: it snaps to a
//! clean curve through [`ARC_POINTS`] anchors evenly spaced along the
//! stroke smoothed. Hooks where the pen landed or lifted (a flick sharply
//! off the stroke's way, short) are left out first, here and for lines.

use stencil_math::DVec2;

use super::{ARC_POINTS, Kind, Recognized, cloud};
use crate::geom::flatten::Polyline;

/// Evenly spaced samples a stroke is read at.
const SAMPLES: usize = 64;
/// The most of a stroke's length a hook at either end may take.
const HOOK_SHARE: f64 = 0.05;
/// A hook leaves the stroke's way by at least this much (radians).
const HOOK_TURN: f64 = 0.9;
/// After a hook the stroke keeps its way for at least this share of the
/// reach before the reach ends.
const SETTLED: f64 = 0.3;
/// Samples either side of each smoothed sample averaged in.
const SMOOTH: usize = 2;
/// Samples either side a bend is measured over (unsmoothed)…
const SPAN: usize = 3;
/// …and no bend over them is sharper than this (radians): a corner is no
/// curve.
const MAX_BEND: f64 = 0.8;
/// Turning smaller than this (radians, per run of one sign) is a wobble.
const WOBBLE: f64 = 0.3;
/// A curve turns at least this much in all (radians): less is a line.
const MIN_TURN: f64 = 0.35;
/// One bend turns at most this much (radians): a `C` past it, a hook or
/// a spiral is no curved line.
const MAX_RUN: f64 = 3.3;
/// The ends are at least this share of the stroke's length apart.
const MIN_CHORD: f64 = 0.4;
/// Confidence of a curved line.
const SCORE: f64 = 0.86;

/// `points` without the hooks at its ends: the steps within
/// [`HOOK_SHARE`] of the stroke's length from either end that leave its
/// way (as it goes just inside that end) by more than [`HOOK_TURN`].
pub(super) fn unhooked(points: &[DVec2]) -> &[DVec2] {
	let n = points.len();
	let total = cloud::length(points);
	if n < 8 || total <= 0.0 {
		return points;
	}
	let reach = HOOK_SHARE * total;
	// The last index within `reach` of the start along the stroke, and the
	// first within `reach` of the end.
	let mut along = 0.0;
	let head = (1..n)
		.find(|&i| {
			along += points[i - 1].distance(points[i]);
			along > reach
		})
		.unwrap_or(n - 1);
	along = 0.0;
	let tail = (0..n - 1)
		.rev()
		.find(|&i| {
			along += points[i].distance(points[i + 1]);
			along > reach
		})
		.unwrap_or(0);
	if head + 2 >= tail {
		return points;
	}
	// The way the stroke goes just inside each end.
	let ahead = (2 * head).min(tail);
	let behind = (2 * tail).saturating_sub(n - 1).max(head);
	let way_in = (points[ahead] - points[head]).normalize_or_zero();
	let way_out = (points[tail] - points[behind]).normalize_or_zero();
	let off = |a: DVec2, b: DVec2, way: DVec2| {
		(b - a)
			.try_normalize()
			.is_some_and(|d| d.angle_to(way).abs() > HOOK_TURN)
	};
	let start = (0..head)
		.rev()
		.find(|&i| off(points[i], points[i + 1], way_in))
		.map_or_default(|i| i + 1);
	let end = (tail..n - 1)
		.find(|&i| off(points[i], points[i + 1], way_out))
		.unwrap_or(n - 1);
	// A hook ends well inside the reach; one running on past it is part of
	// the figure (a bracket's serif), not a flick.
	let settled = |a: usize, b: usize| cloud::length(&points[a..=b]) >= SETTLED * reach;
	let start = if start == 0 || settled(start, head) {
		start
	} else {
		0
	};
	let end = if end == n - 1 || settled(tail, end) {
		end
	} else {
		n - 1
	};
	&points[start..=end]
}

/// The curved line an open stroke draws, if it is one (see the module
/// docs).
pub(super) fn loose(points: &[DVec2]) -> Option<Recognized> {
	let raw = cloud::resample(unhooked(points), SAMPLES);
	let n = raw.len();
	if n < 4 * SPAN + 2 * SMOOTH {
		return None;
	}
	// Smoothed, ends kept.
	let s: Vec<DVec2> = (0..n)
		.map(|i| {
			let (lo, hi) = (i.saturating_sub(SMOOTH), (i + SMOOTH).min(n - 1));
			let reach = (i - lo).min(hi - i);
			let window = &raw[i - reach..=i + reach];
			window.iter().copied().sum::<DVec2>() / window.len() as f64
		})
		.collect();
	let length = cloud::length(&s);
	if length <= 0.0 || s[0].distance(s[n - 1]) < MIN_CHORD * length {
		return None;
	}
	let bend = |i: usize| {
		(raw[i] - raw[i - SPAN])
			.angle_to(raw[i + SPAN] - raw[i])
			.abs()
	};
	if (SPAN..n - SPAN).any(|i| bend(i) > MAX_BEND) {
		return None;
	}
	// The turning in runs of one sign, wobbles left out.
	let mut runs: Vec<f64> = Vec::new();
	for &[a, b, c] in s.array_windows() {
		let t = (b - a).angle_to(c - b);
		match runs.last_mut() {
			Some(run) if run.signum() == t.signum() || t == 0.0 => *run += t,
			_ => runs.push(t),
		}
	}
	let bends: Vec<f64> = runs.into_iter().filter(|r| r.abs() >= WOBBLE).collect();
	let total: f64 = bends.iter().map(|b| b.abs()).sum();
	// One bend, or a bend and a bend back (wobbles between merged).
	let mut merged: Vec<f64> = Vec::new();
	for b in bends {
		match merged.last_mut() {
			Some(m) if m.signum() == b.signum() => *m += b,
			_ => merged.push(b),
		}
	}
	if total < MIN_TURN || merged.len() > 2 || merged.iter().any(|b| b.abs() > MAX_RUN) {
		return None;
	}
	let line = Polyline { points: s, closed: false };
	let at = |k: usize| line.at_length(length * k as f64 / (ARC_POINTS - 1) as f64);
	let origin = at(0);
	Some(Recognized {
		kind: Kind::Curve { points: std::array::from_fn(|k| at(k) - origin) },
		origin,
		rotation: 0.0,
		score: SCORE,
		strokes: 1,
	})
}
