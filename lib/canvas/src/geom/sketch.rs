//! The seeded hand-drawn ("sketch") stroke generator.
//!
//! Ported from the old engines (`sketch.ts` and its Rust port) with the
//! same constants and RNG call order: the same seed always wobbles the same
//! way, so pan and zoom never shimmer.

use stencil_math::DVec2;

use crate::model::Id;

/// One hand-drawn pass: a polyline stroked at the shape's width.
pub type Stroke = Vec<DVec2>;

/// Peak endpoint jitter at roughness 1, local units.
const BASE_ROUGHNESS: f64 = 1.5;
/// Peak perpendicular bow of the middle control points at roughness 1.
const BASE_BOWING: f64 = 2.5;
/// Overlaid passes per edge; two read as a confident retraced stroke.
const PASSES: usize = 2;
/// The most hachure scan lines one fill draws: a larger fill spreads them
/// wider than its gap (at that size each is a hairline on screen anyway).
pub const MAX_HACHURE_ROWS: usize = 2048;
/// Largest seed (`2^31 - 1`, the TS range).
const MAX_SEED: u64 = 0x7fff_ffff;
/// Hachure scan-line angle.
pub const HACHURE_ANGLE: f64 = -std::f64::consts::FRAC_PI_4;
/// How far sketch geometry may stray outside the clean outline (endpoint
/// scatter plus the capped bow's reach), for bounds.
pub const MARGIN: f64 = 8.0;

/// mulberry32: the sketch RNG, identical to the TS `makeSketchRng`.
#[derive(Clone, Debug)]
pub struct Rng {
	state: u32,
}

impl Rng {
	/// A generator seeded with `seed`.
	#[must_use]
	pub const fn new(seed: u32) -> Self {
		Self { state: seed }
	}

	/// The next float in `[0, 1)`.
	pub fn next_f64(&mut self) -> f64 {
		self.state = self.state.wrapping_add(0x6d2b_79f5);
		let mut t = self.state;
		t = (t ^ (t >> 15)).wrapping_mul(t | 1);
		t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 0x3d));
		f64::from(t ^ (t >> 14)) / 4_294_967_296.0
	}

	/// Uniform in `[min, max)`.
	pub fn range(&mut self, min: f64, max: f64) -> f64 {
		min + self.next_f64() * (max - min)
	}
}

/// The sketch seed of a shape, in `[1, 2^31 - 1]`.
///
/// FNV-1a over its id and an optional `variant` (a box's form, a pen's size;
/// quantized `×100`, rounded). Never its points or extent: a shape keeps its
/// hand while it is drawn, moved, bent or resized, as in tldraw and
/// Excalidraw, instead of wobbling anew every frame. Congruent shapes differ
/// by id.
#[must_use]
pub fn seed(id: Id, variant: Option<f64>) -> u32 {
	let mut hash = stencil_hash::Fnv32::new();
	hash.write(&id.0.to_le_bytes());
	if let Some(v) = variant {
		hash.write(&((v * 100.0).round() as i64).to_le_bytes());
	}
	((u64::from(hash.finish()) % MAX_SEED) + 1) as u32
}

/// Samples the cubic into `out` (end included, start excluded) with a count
/// from the chord only, so it is deterministic.
fn flatten_cubic(out: &mut Vec<DVec2>, a: DVec2, c1: DVec2, c2: DVec2, b: DVec2) {
	let segments = ((a.distance(b) / 8.0).ceil() as usize).clamp(4, 24);
	for i in 1..=segments {
		out.push(super::flatten::cubic_at(a, c1, c2, b, i as f64 / segments as f64));
	}
}

/// One wobbly pass from `a` to `b`: jittered ends and one cubic whose
/// third-point controls bow across the edge.
fn line_stroke(rng: &mut Rng, a: DVec2, b: DVec2, roughness: f64) -> Stroke {
	let d = b - a;
	let length = if d.length() == 0.0 { 1.0 } else { d.length() };
	let u = d / length;
	let n = u.perp();
	let span = length;
	// Endpoint scatter, damped on short edges so tiny shapes stay legible.
	let amp = (BASE_ROUGHNESS * roughness).min(span * 0.1);
	// Bow grows with length, capped, and never beyond a tenth of a short
	// edge (a curve sampled into short edges would bead).
	let bow = (BASE_BOWING * roughness + span * 0.025)
		.min(6.0)
		.min(span * 0.1);

	// RNG order as in sketch.ts: start, end, bows, control jitter.
	let start = a + DVec2::new(rng.range(-amp, amp), rng.range(-amp, amp));
	let end = b + DVec2::new(rng.range(-amp, amp), rng.range(-amp, amp));
	let bow1 = rng.range(-bow, bow);
	let bow2 = rng.range(-bow, bow);
	let third = (b - a) / 3.0;
	let c1 = a + third + n * bow1 + DVec2::new(rng.range(-amp, amp), rng.range(-amp, amp)) * 0.5;
	let c2 =
		a + third * 2.0 + n * bow2 + DVec2::new(rng.range(-amp, amp), rng.range(-amp, amp)) * 0.5;

	let mut stroke = Vec::with_capacity(25);
	stroke.push(start);
	flatten_cubic(&mut stroke, start, c1, c2, end);
	stroke
}

/// A jittered edge: `PASSES` overlaid strokes.
pub fn line(rng: &mut Rng, a: DVec2, b: DVec2, roughness: f64) -> Vec<Stroke> {
	(0..PASSES)
		.map(|_| line_stroke(rng, a, b, roughness))
		.collect()
}

/// Open passes along a polyline, edge by edge.
pub fn polyline(rng: &mut Rng, path: &[DVec2], roughness: f64) -> Vec<Stroke> {
	path
		.array_windows()
		.flat_map(|&[a, b]| line(rng, a, b, roughness))
		.collect()
}

/// A closed outline through the polygon's vertices.
pub fn polygon(rng: &mut Rng, vertices: &[DVec2], roughness: f64) -> Vec<Stroke> {
	let mut out = polyline(rng, vertices, roughness);
	if vertices.len() > 2 {
		out.extend(line(rng, vertices[vertices.len() - 1], vertices[0], roughness));
	}
	out
}

/// One piece of a path as a cubic: start, controls, end, and whether it is
/// a curve (a line's controls lie on it).
#[derive(Clone, Copy)]
struct Piece {
	a:      DVec2,
	c1:     DVec2,
	c2:     DVec2,
	b:      DVec2,
	curved: bool,
}

/// A path's contours as cubic pieces, with whether each closes.
fn pieces(path: &super::Path) -> Vec<(Vec<Piece>, bool)> {
	use super::El;
	let mut contours: Vec<(Vec<Piece>, bool)> = Vec::new();
	let (mut start, mut pen) = (DVec2::ZERO, DVec2::ZERO);
	let line = |a: DVec2, b: DVec2| Piece {
		a,
		c1: a.lerp(b, 1.0 / 3.0),
		c2: a.lerp(b, 2.0 / 3.0),
		b,
		curved: false,
	};
	for el in &path.els {
		let piece = match *el {
			El::Move(p) => {
				contours.push((Vec::new(), false));
				(start, pen) = (p, p);
				continue;
			},
			El::Line(p) => line(pen, p),
			El::Quad(c, p) => Piece {
				a:      pen,
				c1:     pen.lerp(c, 2.0 / 3.0),
				c2:     p.lerp(c, 2.0 / 3.0),
				b:      p,
				curved: true,
			},
			El::Cubic(c1, c2, p) => Piece { a: pen, c1, c2, b: p, curved: true },
			El::Close => {
				if let Some((pieces, closed)) = contours.last_mut() {
					*closed = true;
					if pen.distance(start) > 1e-9 {
						pieces.push(line(pen, start));
					}
				}
				pen = start;
				continue;
			},
		};
		pen = piece.b;
		if let Some((pieces, _)) = contours.last_mut() {
			pieces.push(piece);
		}
	}
	contours.retain(|(pieces, _)| !pieces.is_empty());
	contours
}

/// Whether the path turns sharply (more than 30°) where `before` meets
/// `after`.
fn is_cusp(before: &Piece, after: &Piece) -> bool {
	let out = |p: &Piece| {
		[p.b - p.c2, p.b - p.c1, p.b - p.a]
			.into_iter()
			.find_map(DVec2::try_normalize)
	};
	let into = |p: &Piece| {
		[p.c1 - p.a, p.c2 - p.a, p.b - p.a]
			.into_iter()
			.find_map(DVec2::try_normalize)
	};
	match (out(before), into(after)) {
		(Some(u), Some(v)) => u.dot(v) < (30.0_f64).to_radians().cos(),
		_ => false,
	}
}

/// The most a curve's control handle turns about its joint in a sketch
/// pass, radians.
const CURVE_TURN: f64 = 0.06;

/// How far (radians) a piece's handles may turn about its joints: a
/// line's as far as its bow, a curve's [`CURVE_TURN`].
fn max_turn(piece: &Piece, roughness: f64) -> f64 {
	if piece.curved {
		return CURVE_TURN * roughness;
	}
	let span = piece.a.distance(piece.b);
	if span <= 0.0 {
		return 0.0;
	}
	let bow = (BASE_BOWING * roughness + span * 0.025)
		.min(6.0)
		.min(span * 0.1)
		* 0.5;
	bow / (span / 3.0)
}

/// Passes along a path of lines and curves: each pass one continuous
/// stroke per contour, its joints jittered and its handles turned about
/// them (a line's turned handles bow it).
///
/// Smooth joints are moved per pass and turn both handles alike, so the
/// stroke stays smooth through them; sharp ones (a brace's point and curls'
/// ends, a cylinder's rim) are moved once for every pass, so the passes
/// meet there instead of forking. Curves are sampled by their control
/// polygon's length, so tight curls stay round.
pub fn path(rng: &mut Rng, path: &super::Path, roughness: f64) -> Vec<Stroke> {
	let amp = BASE_ROUGHNESS * roughness;
	let nudge = |rng: &mut Rng, p: DVec2, reach: f64| {
		let a = amp.min(reach * 0.1);
		p + DVec2::new(rng.range(-a, a), rng.range(-a, a))
	};
	let mut out = Vec::new();
	for (pieces, closed) in pieces(path) {
		let n = pieces.len();
		// Joint `j` starts piece `j`; joint `n` ends the last one (the first
		// again when closed). How far each may move: a tenth of its shorter
		// neighbor.
		let reach = |j: usize| {
			let before = (j > 0 || closed).then(|| pieces[(j + n - 1) % n]);
			let after = (j < n).then(|| pieces[j % n]);
			[before, after]
				.into_iter()
				.flatten()
				.map(|p| p.a.distance(p.b))
				.fold(f64::INFINITY, f64::min)
		};
		let sharp: Vec<bool> = (0..n)
			.map(|j| (j > 0 || closed) && is_cusp(&pieces[(j + n - 1) % n], &pieces[j]))
			.collect();
		let fixed: Vec<Option<DVec2>> = (0..n)
			.map(|j| sharp[j].then(|| nudge(rng, pieces[j].a, reach(j))))
			.collect();
		// The joints a pass turns handles about: every one, the last being
		// the first again when closed.
		let ends = if closed { n } else { n + 1 };
		for _ in 0..PASSES {
			let mut joints: Vec<DVec2> = (0..n)
				.map(|j| fixed[j].unwrap_or_else(|| nudge(rng, pieces[j].a, reach(j))))
				.collect();
			joints.push(if closed {
				joints[0]
			} else {
				nudge(rng, pieces[n - 1].b, reach(n))
			});
			// Each joint's turns of the handle before it and the one after.
			let mut turns: Vec<(f64, f64)> = (0..ends)
				.map(|j| {
					let before = (j > 0 || closed).then(|| &pieces[(j + n - 1) % n]);
					let after = (j < n).then(|| &pieces[j]);
					match (before, after) {
						(Some(b), Some(a)) if !sharp[j] => {
							let limit = max_turn(b, roughness).min(max_turn(a, roughness));
							let t = rng.range(-limit, limit);
							(t, t)
						},
						_ => {
							let mut turn = |piece: Option<&Piece>| {
								piece.map_or_default(|p| {
									let limit = max_turn(p, roughness);
									rng.range(-limit, limit)
								})
							};
							(turn(before), turn(after))
						},
					}
				})
				.collect();
			if closed {
				turns.push(turns[0]);
			}
			let mut stroke: Stroke = vec![joints[0]];
			for (j, piece) in pieces.iter().enumerate() {
				let (a, b) = (joints[j], joints[j + 1]);
				// The handles move with their joints and turn about them.
				let c1 = a + DVec2::from_angle(turns[j].1).rotate(piece.c1 - piece.a);
				let c2 = b + DVec2::from_angle(turns[j + 1].0).rotate(piece.c2 - piece.b);
				if piece.curved {
					let reach = a.distance(c1) + c1.distance(c2) + c2.distance(b);
					let segments = ((reach / 4.0).ceil() as usize).clamp(8, 32);
					stroke.extend(
						(1..=segments)
							.map(|i| super::flatten::cubic_at(a, c1, c2, b, i as f64 / segments as f64)),
					);
				} else {
					flatten_cubic(&mut stroke, a, c1, c2, b);
				}
			}
			out.push(stroke);
		}
	}
	out
}

/// The ellipse inscribed in the `w`×`h` box as a hand draws it.
///
/// One smooth loop from a random start whose radius drifts slowly (one and two
/// waves round the loop, never beading), running on past its start and ending a
/// little off it, so the closing overlap shows.
pub fn ellipse(rng: &mut Rng, w: f64, h: f64, roughness: f64) -> Vec<Stroke> {
	use std::f64::consts::TAU;
	let half = DVec2::new(w, h) * 0.5;
	let (c, r) = (half, half);
	let size = r.x.abs().max(r.y.abs()).max(f64::EPSILON);
	// The drift, relative to the radius: up to the base roughness, and at
	// most a twentieth of a small ellipse so it stays round.
	let wobble = (BASE_ROUGHNESS * roughness).min(size * 0.05) / size;
	let (a1, p1) = (rng.range(-1.0, 1.0) * wobble, rng.range(0.0, TAU));
	let (a2, p2) = (rng.range(-0.5, 0.5) * wobble, rng.range(0.0, TAU));
	let start = rng.range(0.0, TAU);
	let sweep = TAU + rng.range(0.12, 0.3) * roughness.min(1.0);
	let drift = rng.range(-1.0, 1.0) * wobble;
	let perimeter = TAU * (r.x.abs() + r.y.abs()) * 0.5;
	let steps = ((perimeter / 4.0).ceil() as usize).clamp(24, 160);
	let stroke = (0..=steps)
		.map(|i| {
			let t = i as f64 / steps as f64;
			let angle = start + t * sweep;
			let k = 1.0 + a1 * (angle + p1).sin() + a2 * (2.0 * angle + p2).sin() + drift * t;
			c + DVec2::from_angle(angle) * r * k
		})
		.collect();
	vec![stroke]
}

/// Scan-line hachure: segments at `angle`, `gap` apart (wider when the
/// polygon spans more than [`MAX_HACHURE_ROWS`] gaps), clipped to the
/// polygon by even-odd crossing pairs (concave outlines hatch correctly).
pub fn hachure(rng: &mut Rng, vertices: &[DVec2], gap: f64, angle: f64) -> Vec<(DVec2, DVec2)> {
	if vertices.len() < 3 || gap <= 0.0 {
		return Vec::new();
	}
	let (sin, cos) = angle.sin_cos();
	let rotated: Vec<DVec2> = vertices
		.iter()
		.map(|p| p.rotate(DVec2::new(cos, -sin)))
		.collect();
	let min_y = rotated.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
	let max_y = rotated
		.iter()
		.map(|p| p.y)
		.fold(f64::NEG_INFINITY, f64::max);
	if !min_y.is_finite() || !max_y.is_finite() {
		return Vec::new();
	}
	let back = |x: f64, y: f64| DVec2::new(x, y).rotate(DVec2::new(cos, sin));
	let mut out = Vec::new();
	let mut crossings: Vec<f64> = Vec::new();
	let gap = gap.max((max_y - min_y) / MAX_HACHURE_ROWS as f64);
	let first = min_y + gap * (0.4 + rng.next_f64() * 0.2);
	let rows = (((max_y - first) / gap).ceil().max(0.0) as usize).min(MAX_HACHURE_ROWS);
	for row in 0..rows {
		let y = first + row as f64 * gap;
		crossings.clear();
		for i in 0..rotated.len() {
			let (a, b) = (rotated[i], rotated[(i + 1) % rotated.len()]);
			if (a.y <= y && b.y > y) || (b.y <= y && a.y > y) {
				crossings.push(a.x + (y - a.y) / (b.y - a.y) * (b.x - a.x));
			}
		}
		crossings.sort_by(f64::total_cmp);
		for [a, b] in crossings.as_chunks::<2>().0 {
			out.push((back(*a, y), back(*b, y)));
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::geom::flatten::polygon_contains;

	#[test]
	fn mulberry_matches_the_reference_sequence() {
		// mulberry32(1) in JS: 0.6270739405881613, 0.002735721180215478
		let mut rng = Rng::new(1);
		assert!((rng.next_f64() - 0.627_073_940_588_161_3).abs() < 1e-15);
		assert!((rng.next_f64() - 0.002_735_721_180_215_478).abs() < 1e-15);
	}

	#[test]
	fn a_sketched_ellipse_is_one_smooth_loop_that_overlaps_its_start() {
		for seed in 1..40 {
			let strokes = ellipse(&mut Rng::new(seed), 200.0, 100.0, 1.0);
			assert_eq!(strokes.len(), 1);
			let stroke = &strokes[0];
			// Radius as a share of the true ellipse's in each point's direction.
			let k: Vec<f64> = stroke
				.iter()
				.map(|p| ((p.x - 100.0) / 100.0).hypot((p.y - 50.0) / 50.0))
				.collect();
			assert!(k.iter().all(|k| (k - 1.0).abs() < 0.06), "seed {seed}: stays round");
			let bead = k
				.array_windows()
				.map(|&[a, b]| (b - a).abs())
				.fold(0.0, f64::max);
			assert!(bead < 0.01, "seed {seed}: drifts slowly, never beads ({bead})");
			// The direction it ends in lies past where it began.
			let turn = |p: DVec2| ((p.y - 50.0) / 50.0).atan2((p.x - 100.0) / 100.0);
			let (first, last) = (turn(stroke[0]), turn(stroke[stroke.len() - 1]));
			let past = (last - first).rem_euclid(std::f64::consts::TAU);
			assert!((0.1..0.32).contains(&past), "seed {seed}: overlaps its start by {past}");
		}
	}

	#[test]
	fn same_seed_same_strokes() {
		let run = |s| line(&mut Rng::new(s), DVec2::ZERO, DVec2::new(100.0, 0.0), 1.0);
		assert_eq!(run(1234), run(1234));
		assert_ne!(run(1234), run(99));
	}

	#[test]
	fn seed_mixes_id_and_variant() {
		let a = seed(Id(1), Some(10.0));
		assert_eq!(a, seed(Id(1), Some(10.0)));
		assert_ne!(a, seed(Id(1), Some(11.0)));
		assert_ne!(a, seed(Id(1), None));
		assert_ne!(a, seed(Id(2), Some(10.0)));
		assert!((1..=MAX_SEED as u32).contains(&a));
	}

	#[test]
	fn passes_hug_the_edge() {
		let passes = line(&mut Rng::new(42), DVec2::ZERO, DVec2::new(100.0, 0.0), 1.0);
		assert_eq!(passes.len(), 2);
		for pass in &passes {
			assert!(pass.len() >= 5);
			assert!(pass.iter().all(|p| p.y.abs() < MARGIN));
		}
	}

	#[test]
	fn path_passes_meet_at_sharp_joints_and_curves_stay_round() {
		let mut v = crate::geom::Path::default();
		v.move_to(DVec2::ZERO)
			.line_to(DVec2::new(50.0, 100.0))
			.line_to(DVec2::new(100.0, 0.0));
		let passes = path(&mut Rng::new(5), &v, 1.0);
		assert_eq!(passes.len(), 2);
		let tip = |pass: &Stroke| {
			pass
				.iter()
				.copied()
				.max_by(|a, b| a.y.total_cmp(&b.y))
				.unwrap()
		};
		assert!(tip(&passes[0]).distance(tip(&passes[1])) < 0.5, "no forked point");
		assert_ne!(passes[0][0], passes[1][0], "the free ends wobble apart");

		let mut curl = crate::geom::Path::default();
		curl
			.move_to(DVec2::ZERO)
			.quad_to(DVec2::new(20.0, 0.0), DVec2::new(20.0, 20.0));
		for pass in path(&mut Rng::new(5), &curl, 1.0) {
			assert!(pass.len() >= 9, "a curl is sampled finely: {}", pass.len());
		}
	}

	#[test]
	fn path_passes_stay_smooth_through_smooth_joints() {
		// A half circle of two quarter cubics, a line on from its end.
		let k = 0.552_284_749_830_793_4 * 100.0;
		let mut arc = crate::geom::Path::default();
		arc.move_to(DVec2::new(0.0, -100.0))
			.cubic_to(DVec2::new(k, -100.0), DVec2::new(100.0, -k), DVec2::new(100.0, 0.0))
			.cubic_to(DVec2::new(100.0, k), DVec2::new(k, 100.0), DVec2::new(0.0, 100.0))
			.line_to(DVec2::new(-150.0, 100.0));
		for seed in 1..20 {
			for pass in path(&mut Rng::new(seed), &arc, 1.0) {
				for &[a, b, c] in pass.array_windows() {
					let (u, v) = ((b - a).normalize(), (c - b).normalize());
					let turn = u.perp_dot(v).atan2(u.dot(v)).abs();
					assert!(turn < 15.0_f64.to_radians(), "seed {seed}: a kink of {turn} rad");
				}
			}
		}
	}

	#[test]
	fn hachure_stays_inside_concave_outlines() {
		let l = [
			DVec2::ZERO,
			DVec2::new(100.0, 0.0),
			DVec2::new(100.0, 30.0),
			DVec2::new(30.0, 30.0),
			DVec2::new(30.0, 100.0),
			DVec2::new(0.0, 100.0),
		];
		let lines = hachure(&mut Rng::new(3), &l, 6.0, HACHURE_ANGLE);
		assert!(!lines.is_empty());
		for (a, b) in lines {
			assert!(polygon_contains(&l, (a + b) * 0.5));
		}
	}

	#[test]
	fn hachure_of_a_huge_fill_is_bounded_and_still_covers_it() {
		let side = 1e7;
		let square =
			[DVec2::ZERO, DVec2::new(side, 0.0), DVec2::new(side, side), DVec2::new(0.0, side)];
		let lines = hachure(&mut Rng::new(3), &square, 6.0, HACHURE_ANGLE);
		assert!(
			lines.len() > MAX_HACHURE_ROWS / 2 && lines.len() <= MAX_HACHURE_ROWS,
			"{}",
			lines.len()
		);
		// The rows still reach both far corners.
		let near = |p: DVec2| {
			lines
				.iter()
				.any(|(a, b)| a.distance(p).min(b.distance(p)) < side * 0.01)
		};
		assert!(near(DVec2::ZERO) && near(DVec2::splat(side)));
	}
}
