//! Cross-out scribbles: many back-and-forth reversals densely covering
//! their box, and not a closed loop. A scribble never snaps to a shape.
//!
//! A scratch-out ([`is_scratch_out`]) is a scribble that erases the ink it
//! [`covers`]: it runs back and forth along one direction for at least five
//! passes, however densely, which handwriting does not (an `m`'s humps all
//! go the same way, a `w` has only four passes), and it is quick, which
//! hatching and shading are not. Coverage counts what the scribble actually
//! went over (the cells of its footprint), not the box or hull around it.

use stencil_math::DVec2;

use super::cloud;
use crate::geom::DRect;

const MIN_POINTS: usize = 8;
const MIN_SIZE: f64 = 8.0;
const RASTER_SIZE: usize = 24;
const MIN_AXIS_REVERSALS: usize = 5;
const MIN_FILL_RATIO: f64 = 0.18;
const MAX_FILL_RATIO: f64 = 1.4;
const MIN_RASTER_DENSITY: f64 = 0.08;
const MAX_RASTER_DENSITY: f64 = 0.65;
const CLOSED_LOOP_MAX_ENDPOINT_RATIO: f64 = 0.2;
const CLOSED_LOOP_MIN_AREA_RATIO: f64 = 0.25;
/// A scratch-out turns back on itself at least this many times between
/// nearly opposite passes.
const MIN_SCRATCH_TURNS: usize = 4;
/// Resampling step for finding passes, as a share of the diagonal.
const PASS_STEP_RATIO: f64 = 1.0 / 64.0;
/// Samples either side of a point that measure its turn.
const TURN_WINDOW: usize = 2;
/// A turn sharper than this (cosine between the directions before and
/// after) ends a pass: more than 120°.
const TURN_COS: f64 = -0.5;
/// Consecutive passes this opposed (cosine of their chords) go back and
/// forth: within ~37° of opposite.
const OPPOSED_COS: f64 = -0.8;
/// A scratch-out's mean speed is at least this, view px per ms (shading is
/// slower; quick strokes measure ~1–3).
const MIN_SCRATCH_SPEED: f64 = 0.8;
/// A stroke is covered when this share of its center line lies under the
/// scribble.
const COVERED_SHARE: f64 = 0.6;
/// A stroke's coverage is measured at about this many even samples.
const COVERAGE_SAMPLES: f64 = 128.0;

/// Whether `points` (one stroke, page space) scribble something out.
#[must_use]
pub fn is_scribble(points: &[DVec2]) -> bool {
	if points.len() < MIN_POINTS {
		return false;
	}
	let Some(bounds) = DRect::from_points(points.iter().copied()) else {
		return false;
	};
	if bounds.w < MIN_SIZE || bounds.h < MIN_SIZE {
		return false;
	}
	let diag = bounds.w.hypot(bounds.h);
	if is_closed_loop(points, bounds, diag) {
		return false;
	}
	if axis_reversals(points, (diag * 0.01).max(0.5)) < MIN_AXIS_REVERSALS {
		return false;
	}
	let stroke_width = (diag * 0.025).max(1.0);
	let fill = cloud::length(points) * stroke_width / (bounds.w * bounds.h);
	if !(MIN_FILL_RATIO..=MAX_FILL_RATIO).contains(&fill) {
		return false;
	}
	(MIN_RASTER_DENSITY..=MAX_RASTER_DENSITY).contains(&raster_density(points, bounds))
}

/// Whether `points` (one stroke, page space, drawn in `ms` at `zoom`)
/// scratch something out: a quick scribble going back and forth along one
/// direction, pass after pass, over a box it covers.
#[must_use]
pub fn is_scratch_out(points: &[DVec2], ms: f64, zoom: f64) -> bool {
	if points.len() < MIN_POINTS {
		return false;
	}
	// Samples all in one frame (`ms` 0) are as quick as it gets.
	if ms > 0.0 && cloud::length(points) * zoom / ms < MIN_SCRATCH_SPEED {
		return false;
	}
	let Some(bounds) = DRect::from_points(points.iter().copied()) else {
		return false;
	};
	if bounds.w < MIN_SIZE || bounds.h < MIN_SIZE {
		return false;
	}
	let diag = bounds.w.hypot(bounds.h);
	// A star's passes go back and forth too, but it closes on itself.
	!is_closed_loop(points, bounds, diag)
		&& opposed_turns(points, diag) >= MIN_SCRATCH_TURNS
		&& raster_density(points, bounds) >= MIN_RASTER_DENSITY
}

/// Whether a scribble through `scribble` covers a stroke whose center line
/// runs through `line` (same space).
///
/// Most of the line's length must lie in the scribble's footprint: the
/// cells of at least `margin` it went through, grown
/// by one cell.
#[must_use]
pub fn covers(scribble: &[DVec2], line: &[DVec2], margin: f64) -> bool {
	let Some(print) = Footprint::of(scribble, margin) else {
		return false;
	};
	if line.is_empty() || !line.iter().all(|p| p.is_finite()) {
		return false;
	}
	let total = cloud::length(line);
	if !total.is_finite() {
		return false;
	}
	// Even samples along the line, so its length counts, not where its
	// points happen to bunch up.
	let step = (total / COVERAGE_SAMPLES).max(0.25);
	let samples = resample(line, step);
	let under = samples.iter().filter(|&&p| print.contains(p)).count();
	under as f64 >= COVERED_SHARE * samples.len() as f64
}

/// The cells of a grid over a scribble that it passes through, grown by one
/// cell: the area it actually went over.
struct Footprint {
	/// The grid's corner (one spare cell above and left of the scribble).
	origin: DVec2,
	/// Cell edge.
	cell:   f64,
	cols:   usize,
	rows:   usize,
	cells:  Vec<bool>,
}

impl Footprint {
	/// The footprint of `points` on a grid of [`RASTER_SIZE`] cells across
	/// its diagonal, each at least `min_cell`; `None` for no points.
	fn of(points: &[DVec2], min_cell: f64) -> Option<Self> {
		let bounds = DRect::from_points(points.iter().copied())?;
		let cell = (bounds.w.hypot(bounds.h) / RASTER_SIZE as f64)
			.max(min_cell)
			.max(1e-3);
		let origin = bounds.origin() - DVec2::splat(cell);
		let cols = (bounds.w / cell).ceil() as usize + 3;
		let rows = (bounds.h / cell).ceil() as usize + 3;
		let mut print = Self { origin, cell, cols, rows, cells: vec![false; cols * rows] };
		let mut touched = vec![false; cols * rows];
		for p in resample(points, cell * 0.5) {
			if let Some(i) = print.index(p) {
				touched[i] = true;
			}
		}
		for (i, _) in touched.iter().enumerate().filter(|(_, t)| **t) {
			let (x, y) = (i % cols, i / cols);
			for ny in y.saturating_sub(1)..=(y + 1).min(rows - 1) {
				for nx in x.saturating_sub(1)..=(x + 1).min(cols - 1) {
					print.cells[ny * cols + nx] = true;
				}
			}
		}
		Some(print)
	}

	/// The cell `p` falls in, if on the grid.
	fn index(&self, p: DVec2) -> Option<usize> {
		let c = ((p - self.origin) / self.cell).floor();
		if c.x < 0.0 || c.y < 0.0 {
			return None;
		}
		let (x, y) = (c.x as usize, c.y as usize);
		(x < self.cols && y < self.rows).then_some(y * self.cols + x)
	}

	/// Whether `p` lies in the footprint.
	fn contains(&self, p: DVec2) -> bool {
		self.index(p).is_some_and(|i| self.cells[i])
	}
}

/// How many times the stroke turns back between nearly opposite passes.
fn opposed_turns(points: &[DVec2], diag: f64) -> usize {
	let step = (diag * PASS_STEP_RATIO).max(0.5);
	let samples = resample(points, step);
	let k = TURN_WINDOW;
	if samples.len() < 2 * k + 1 {
		return 0;
	}
	let turn = |i: usize| {
		let before = (samples[i] - samples[i - k]).normalize_or_zero();
		let after = (samples[i + k] - samples[i]).normalize_or_zero();
		before.dot(after)
	};
	// Pass ends: the sharpest sample of every sharp turn.
	let mut ends = vec![0];
	let mut i = k;
	while i + k < samples.len() {
		if turn(i) >= TURN_COS {
			i += 1;
			continue;
		}
		let mut sharpest = i;
		while i + k < samples.len() && turn(i) < TURN_COS {
			if turn(i) < turn(sharpest) {
				sharpest = i;
			}
			i += 1;
		}
		ends.push(sharpest);
	}
	ends.push(samples.len() - 1);
	let chords: Vec<DVec2> = ends
		.array_windows()
		.map(|&[a, b]| samples[b] - samples[a])
		.filter(|c| c.length() > 2.0 * step)
		.map(DVec2::normalize)
		.collect();
	chords
		.array_windows()
		.filter(|&&[a, b]| a.dot(b) < OPPOSED_COS)
		.count()
}

/// Hard cap on resampled points emitted by [`resample`].
const MAX_RESAMPLE_POINTS: usize = 10_000;

/// The polyline resampled every `step` along its length (ends kept).
fn resample(points: &[DVec2], step: f64) -> Vec<DVec2> {
	if !step.is_finite() || step <= 0.0 {
		return Vec::new();
	}
	let Some(&first) = points.first() else {
		return Vec::new();
	};
	let mut out = vec![first];
	let mut carried = 0.0;
	for &[a, b] in points.array_windows() {
		if out.len() >= MAX_RESAMPLE_POINTS {
			break;
		}
		if !a.is_finite() || !b.is_finite() {
			continue;
		}
		let length = a.distance(b);
		if !length.is_finite() || length <= 0.0 {
			continue;
		}
		let first = step - carried;
		if first > length {
			carried += length;
			continue;
		}
		let raw_count = ((length - first) / step).floor() + 1.0;
		if !raw_count.is_finite() || raw_count <= 0.0 {
			break;
		}
		let remaining = MAX_RESAMPLE_POINTS - out.len();
		let count = if raw_count >= remaining as f64 {
			remaining
		} else {
			raw_count as usize
		};
		if count == 0 {
			break;
		}
		out.extend((0..count).map(|i| a.lerp(b, (i as f64).mul_add(step, first) / length)));
		carried = length - ((count - 1) as f64).mul_add(step, first);
	}
	if let Some(&last) = points.last()
		&& last.is_finite()
		&& out.len() < MAX_RESAMPLE_POINTS
		&& out.last().is_some_and(|p| p.distance(last) > 1e-9)
	{
		out.push(last);
	}
	out
}

fn is_closed_loop(points: &[DVec2], bounds: DRect, diag: f64) -> bool {
	let (first, last) = (points[0], points[points.len() - 1]);
	if first.distance(last) > CLOSED_LOOP_MAX_ENDPOINT_RATIO * diag {
		return false;
	}
	let area = points
		.array_windows()
		.map(|&[a, b]| a.perp_dot(b))
		.sum::<f64>()
		.abs()
		/ 2.0;
	area / (bounds.w * bounds.h) >= CLOSED_LOOP_MIN_AREA_RATIO
}

fn axis_reversals(points: &[DVec2], tolerance: f64) -> usize {
	let mut reversals = 0;
	let mut signs = [0.0_f64; 2];
	for &[a, b] in points.array_windows() {
		let d = b - a;
		for (axis, sign) in [d.x, d.y].into_iter().zip(&mut signs) {
			if axis.abs() > tolerance {
				let next = axis.signum();
				if *sign != 0.0 && next != *sign {
					reversals += 1;
				}
				*sign = next;
			}
		}
	}
	reversals
}

/// The share of a 24×24 grid over the bounds the polyline passes through.
fn raster_density(points: &[DVec2], bounds: DRect) -> f64 {
	let n = RASTER_SIZE;
	let mut cells = vec![false; n * n];
	let scale = DVec2::splat((n - 1) as f64) / DVec2::from(bounds.size());
	for &[a, b] in points.array_windows() {
		let d = b - a;
		let steps = (d.abs() * scale).max_element().ceil().max(1.0) as usize;
		for step in 0..=steps {
			let cell = ((a + d * (step as f64 / steps as f64) - bounds.origin()) * scale).round();
			let (x, y) = (cell.x.max(0.0) as usize, cell.y.max(0.0) as usize);
			cells[y.min(n - 1) * n + x.min(n - 1)] = true;
		}
	}
	cells.iter().filter(|&&c| c).count() as f64 / cells.len() as f64
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A tight zigzag 20 wide along `from`–`to`, a turn every 2 units.
	fn scrub(from: DVec2, to: DVec2) -> Vec<DVec2> {
		let n = (from.distance(to) / 2.0).ceil() as usize;
		let normal = (to - from).normalize().perp() * 10.0;
		(0..=n)
			.map(|i| {
				let side = if i % 2 == 0 { 1.0 } else { -1.0 };
				from.lerp(to, i as f64 / n as f64) + normal * side
			})
			.collect()
	}

	#[test]
	fn coverage_counts_length_not_points() {
		// A 200-long line whose first 20 units hold most of its points.
		let mut line: Vec<DVec2> = (0..=100)
			.map(|i| DVec2::new(f64::from(i) * 0.2, 0.0))
			.collect();
		line.extend([DVec2::new(100.0, 0.0), DVec2::new(200.0, 0.0)]);
		let start = scrub(DVec2::ZERO, DVec2::new(30.0, 0.0));
		assert!(!covers(&start, &line, 1.0), "only its dense end is under the scribble");
		let all = scrub(DVec2::ZERO, DVec2::new(210.0, 0.0));
		assert!(covers(&all, &line, 1.0), "most of its length is");
	}

	#[test]
	fn coverage_is_what_the_scribble_went_over_not_its_hull() {
		// A V of scribbling: down from the top left, back up to the top
		// right. Ink between its arms is inside its hull but untouched.
		let mut v = scrub(DVec2::ZERO, DVec2::new(100.0, 200.0));
		v.extend(scrub(DVec2::new(100.0, 200.0), DVec2::new(200.0, 0.0)));
		let between = [DVec2::new(70.0, 40.0), DVec2::new(130.0, 40.0)];
		assert!(!covers(&v, &between, 2.0));
		let under = [DVec2::new(92.0, 180.0), DVec2::new(108.0, 180.0)];
		assert!(covers(&v, &under, 2.0), "ink under the scribble is covered");
	}

	#[test]
	fn slow_hatching_is_not_a_scratch_out() {
		let hatch = scrub(DVec2::ZERO, DVec2::new(120.0, 0.0));
		let length = cloud::length(&hatch);
		assert!(is_scratch_out(&hatch, length / 2.0, 1.0), "2 px/ms scratches out");
		assert!(!is_scratch_out(&hatch, length / 0.4, 1.0), "0.4 px/ms is shading");
		assert!(is_scratch_out(&hatch, length / 0.4, 4.0), "speed is measured on screen");
	}
}

#[cfg(test)]
mod nan_tests {
	use super::*;

	#[test]
	fn covers_rejects_non_finite_polylines() {
		assert!(!covers(&[DVec2::ZERO], &[DVec2::ZERO, DVec2::new(1e18, 0.0), DVec2::NAN], 1.0,));
		assert!(!covers(&[DVec2::ZERO], &[DVec2::ZERO, DVec2::new(1e9, 0.0), DVec2::NAN], 1.0,));
		assert!(!covers(&[DVec2::ZERO], &[DVec2::ZERO, DVec2::new(f64::INFINITY, 0.0)], 1.0,));
	}
}
