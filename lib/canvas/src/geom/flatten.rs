//! Path flattening and the small planar predicates every hit test, brush
//! and binding uses: distances to segments, segment crossings, polygon
//! containment and ray exits.

use stencil_math::{DSize, DVec2};

use super::{DRect, El, Path};

/// One flattened contour of a [`Path`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Polyline {
	/// The vertices, in order (the closing edge is implied when `closed`).
	pub points: Vec<DVec2>,
	/// Whether the contour returns to its first vertex.
	pub closed: bool,
}

impl Polyline {
	/// The edges, including the closing one of a closed contour. A single
	/// vertex yields one degenerate edge so points still measure distance.
	pub fn edges(&self) -> impl Iterator<Item = (DVec2, DVec2)> + '_ {
		let n = self.points.len();
		let count = match n {
			0 => 0,
			1 => 1,
			_ if self.closed => n,
			_ => n - 1,
		};
		(0..count).map(move |i| (self.points[i], self.points[(i + 1) % n]))
	}

	/// The distance from `p` to the nearest edge; infinite when empty.
	#[must_use]
	pub fn distance(&self, p: DVec2) -> f64 {
		self
			.edges()
			.map(|(a, b)| segment_distance(p, a, b))
			.fold(f64::INFINITY, f64::min)
	}

	/// Total length along the edges.
	#[must_use]
	pub fn length(&self) -> f64 {
		self.edges().map(|(a, b)| a.distance(b)).sum()
	}

	/// How far along the contour from its first vertex its point nearest
	/// `p` lies (the first such point on a tie); `0` when empty.
	#[must_use]
	pub fn along(&self, p: DVec2) -> f64 {
		let (mut best, mut at, mut walked) = (f64::INFINITY, 0.0, 0.0);
		for (a, b) in self.edges() {
			let d = b - a;
			let len = d.length();
			let t = if len > 0.0 {
				((p - a).dot(d) / (len * len)).clamp(0.0, 1.0)
			} else {
				0.0
			};
			let dist = p.distance(a + d * t);
			if dist < best {
				(best, at) = (dist, walked + len * t);
			}
			walked += len;
		}
		at
	}

	/// The point `distance` along the contour from its first vertex (clamped
	/// to its ends); the origin when empty.
	#[must_use]
	pub fn at_length(&self, distance: f64) -> DVec2 {
		let mut left = distance.max(0.0);
		let mut last = self.points.first().copied().unwrap_or_default();
		for (a, b) in self.edges() {
			let len = a.distance(b);
			if left <= len && len > 0.0 {
				return a.lerp(b, left / len);
			}
			left -= len;
			last = b;
		}
		last
	}
}

/// Flattens `path` into polylines whose chords stay within `tolerance`
/// local units of the curves. Each `Move` starts a polyline; `Close`
/// marks the current one closed.
#[must_use]
pub fn flatten(path: &Path, tolerance: f64) -> Vec<Polyline> {
	let tol = tolerance.max(1e-6);
	let mut out: Vec<Polyline> = Vec::new();
	let mut current = Polyline::default();
	let mut pen = DVec2::ZERO;
	let flush = |current: &mut Polyline, out: &mut Vec<Polyline>| {
		if !current.points.is_empty() {
			out.push(std::mem::take(current));
		}
	};
	for el in &path.els {
		match *el {
			El::Move(p) => {
				flush(&mut current, &mut out);
				current.points.push(p);
				pen = p;
			},
			El::Line(p) => {
				if current.points.is_empty() {
					current.points.push(pen);
				}
				current.points.push(p);
				pen = p;
			},
			El::Quad(c, p) => {
				if current.points.is_empty() {
					current.points.push(pen);
				}
				let dd = (pen - 2.0 * c + p).length();
				let n = steps(dd * 0.25, tol);
				for i in 1..=n {
					let t = i as f64 / n as f64;
					let u = 1.0 - t;
					current
						.points
						.push(u * u * pen + 2.0 * u * t * c + t * t * p);
				}
				pen = p;
			},
			El::Cubic(c1, c2, p) => {
				if current.points.is_empty() {
					current.points.push(pen);
				}
				let dd = (pen - 2.0 * c1 + c2)
					.length()
					.max((c1 - 2.0 * c2 + p).length());
				let n = steps(dd * 0.75, tol);
				for i in 1..=n {
					current
						.points
						.push(cubic_at(pen, c1, c2, p, i as f64 / n as f64));
				}
				pen = p;
			},
			El::Close => {
				if let Some(&first) = current.points.first() {
					current.closed = true;
					pen = first;
					flush(&mut current, &mut out);
				}
			},
		}
	}
	flush(&mut current, &mut out);
	out
}

/// Maximum subdivisions of one curve span, however fine the requested spacing.
const MAX_STEPS: usize = 512;

/// Segments needed so a curve with second-difference measure `deviation`
/// stays within `tol`.
fn steps(deviation: f64, tol: f64) -> usize {
	((deviation / tol).sqrt().ceil() as usize).clamp(1, MAX_STEPS)
}

/// A point on the cubic Bézier `a`, `c1`, `c2`, `b` at `t`.
#[must_use]
pub fn cubic_at(a: DVec2, c1: DVec2, c2: DVec2, b: DVec2, t: f64) -> DVec2 {
	let u = 1.0 - t;
	u * u * u * a + 3.0 * u * u * t * c1 + 3.0 * u * t * t * c2 + t * t * t * b
}

/// The distance from `p` to the segment `a`–`b`.
#[must_use]
pub fn segment_distance(p: DVec2, a: DVec2, b: DVec2) -> f64 {
	let d = b - a;
	let len2 = d.length_squared();
	let t = if len2 > 0.0 {
		((p - a).dot(d) / len2).clamp(0.0, 1.0)
	} else {
		0.0
	};
	p.distance(a + d * t)
}

/// Whether segments `a`–`b` and `c`–`d` intersect (touching counts).
#[must_use]
pub fn segments_cross(a: DVec2, b: DVec2, c: DVec2, d: DVec2) -> bool {
	let side = |p: DVec2, q: DVec2, r: DVec2| (q - p).perp_dot(r - p);
	let (d1, d2) = (side(c, d, a), side(c, d, b));
	let (d3, d4) = (side(a, b, c), side(a, b, d));
	if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
		&& ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
	{
		return true;
	}
	let on = |p: DVec2, q: DVec2, r: DVec2, s: f64| {
		s == 0.0
			&& r.x >= p.x.min(q.x)
			&& r.x <= p.x.max(q.x)
			&& r.y >= p.y.min(q.y)
			&& r.y <= p.y.max(q.y)
	};
	on(c, d, a, d1) || on(c, d, b, d2) || on(a, b, c, d3) || on(a, b, d, d4)
}

/// The distance between segments `a`–`b` and `c`–`d` (zero when they
/// cross).
#[must_use]
pub fn segment_segment_distance(a: DVec2, b: DVec2, c: DVec2, d: DVec2) -> f64 {
	if segments_cross(a, b, c, d) {
		return 0.0;
	}
	segment_distance(a, c, d)
		.min(segment_distance(b, c, d))
		.min(segment_distance(c, a, b))
		.min(segment_distance(d, a, b))
}

/// Whether `p` is inside the closed polygon `poly` (even-odd, so concave
/// and self-crossing lassos work).
#[must_use]
pub fn polygon_contains(poly: &[DVec2], p: DVec2) -> bool {
	let n = poly.len();
	if n < 3 {
		return false;
	}
	let mut inside = false;
	let mut j = n - 1;
	for i in 0..n {
		let (a, b) = (poly[i], poly[j]);
		if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
			inside = !inside;
		}
		j = i;
	}
	inside
}

/// A turn sharper than this (radians) is a corner [`smooth`] keeps.
pub const CORNER: f64 = 55.0 * std::f64::consts::PI / 180.0;

/// At most this many bands sort a [`Region`]'s edges.
const MAX_BANDS: usize = 4096;
/// How far [`Region::cover`] grows the rectangle it is asked about, so an
/// outline that grazes it counts as passing through.
const COVER_SLACK: f64 = 1e-6;

/// How a rectangle lies against a [`Region`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
	/// Wholly inside: the outline misses it and it sits on the inside.
	Inside,
	/// Wholly outside: the outline misses it and it sits outside.
	Outside,
	/// The outline passes through it.
	Partly,
}

/// A closed polygon (a brush's area) prepared for many even-odd queries.
///
/// Its edges are sorted into horizontal bands, so containment, crossings
/// and inside lengths visit only the edges near what they ask about.
/// Containment agrees with [`polygon_contains`] on the same points.
#[derive(Clone, Debug, Default)]
pub struct Region {
	/// The vertices (the closing edge is implied).
	points: Vec<DVec2>,
	/// The vertices' smallest coordinates…
	lo:     DVec2,
	/// …and largest.
	hi:     DVec2,
	/// Bands per unit of height (zero for a flat region's one band).
	scale:  f64,
	/// Band `i` holds `edges[starts[i]..starts[i + 1]]`; empty when the
	/// region has fewer than three vertices.
	starts: Vec<usize>,
	/// Edge indices by band: edge `k` runs from vertex `k` to the next.
	edges:  Vec<usize>,
}

impl Region {
	/// The region inside the closed polygon `points` (fewer than three
	/// points hold nothing).
	#[must_use]
	pub fn new(points: Vec<DVec2>) -> Self {
		let n = points.len();
		if n < 3 {
			return Self { points, ..Self::default() };
		}
		let (lo, hi) = points
			.iter()
			.fold((points[0], points[0]), |(lo, hi), &p| (lo.min(p), hi.max(p)));
		let height = hi.y - lo.y;
		let count = if height > 0.0 { n.min(MAX_BANDS) } else { 1 };
		let scale = if height > 0.0 {
			count as f64 / height
		} else {
			0.0
		};
		let mut region =
			Self { points, lo, hi, scale, starts: vec![0; count + 1], edges: Vec::new() };
		for k in 0..n {
			for b in region.edge_bands(k) {
				region.starts[b + 1] += 1;
			}
		}
		for b in 0..count {
			region.starts[b + 1] += region.starts[b];
		}
		let mut fill = region.starts.clone();
		region.edges = vec![0; region.starts[count]];
		for k in 0..n {
			for b in region.edge_bands(k) {
				region.edges[fill[b]] = k;
				fill[b] += 1;
			}
		}
		region
	}

	/// The vertices it was made from.
	#[must_use]
	pub fn points(&self) -> &[DVec2] {
		&self.points
	}

	/// Whether it holds nothing (fewer than three vertices).
	#[must_use]
	pub const fn is_empty(&self) -> bool {
		self.starts.is_empty()
	}

	/// The box around its vertices; `None` when it holds nothing.
	#[must_use]
	pub fn bounds(&self) -> Option<DRect> {
		let size = self.hi - self.lo;
		(!self.is_empty()).then(|| DRect::from_origin_size(self.lo, DSize::from(size)))
	}

	/// The band height `y` falls in (clamped to the first and last).
	fn band(&self, y: f64) -> usize {
		let last = self.starts.len().saturating_sub(2);
		(((y - self.lo.y) * self.scale).floor().max(0.0) as usize).min(last)
	}

	/// The bands edge `k` spans.
	fn edge_bands(&self, k: usize) -> std::ops::RangeInclusive<usize> {
		let (p, q) = (self.points[k], self.points[(k + 1) % self.points.len()]);
		self.band(p.y.min(q.y))..=self.band(p.y.max(q.y))
	}

	/// The edges that may reach heights `lo..=hi`, as (start, end) vertex
	/// pairs; an edge spanning several bands comes once per band.
	fn near(&self, lo: f64, hi: f64) -> impl Iterator<Item = (DVec2, DVec2)> + '_ {
		let bands = if self.is_empty() || hi < self.lo.y || lo > self.hi.y {
			1..1
		} else {
			self.band(lo)..self.band(hi) + 1
		};
		let n = self.points.len();
		bands.flat_map(move |b| {
			self.edges[self.starts[b]..self.starts[b + 1]]
				.iter()
				.map(move |&k| (self.points[k], self.points[(k + 1) % n]))
		})
	}

	/// Whether `p` is inside (even-odd), as [`polygon_contains`] says.
	#[must_use]
	pub fn contains(&self, p: DVec2) -> bool {
		// Above or below every vertex no edge spans `p.y`.
		if self.is_empty() || p.y < self.lo.y || p.y > self.hi.y {
			return false;
		}
		let mut inside = false;
		// Each edge once: only the band `p.y` falls in. Ends taken in
		// `polygon_contains`'s order, so the arithmetic is the same.
		for (b, a) in self.near(p.y, p.y) {
			if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
				inside = !inside;
			}
		}
		inside
	}

	/// Whether segment `a`–`b` meets the outline (touching counts).
	#[must_use]
	pub fn crosses(&self, a: DVec2, b: DVec2) -> bool {
		self
			.near(a.y.min(b.y), a.y.max(b.y))
			.any(|(p, q)| segments_cross(a, b, p, q))
	}

	/// How much of segment `a`–`b` lies inside (even-odd), split where it
	/// crosses the outline; `cuts` is scratch.
	pub(crate) fn inside_length(&self, a: DVec2, b: DVec2, cuts: &mut Vec<f64>) -> f64 {
		if self.is_empty() {
			return 0.0;
		}
		let d = b - a;
		cuts.clear();
		cuts.extend([0.0, 1.0]);
		for (p, q) in self.near(a.y.min(b.y), a.y.max(b.y)) {
			let e = q - p;
			let denom = d.perp_dot(e);
			if denom.abs() < 1e-12 {
				continue;
			}
			let ap = p - a;
			let (t, s) = (ap.perp_dot(e) / denom, ap.perp_dot(d) / denom);
			if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&s) {
				cuts.push(t);
			}
		}
		// An edge met in two bands cuts twice at the same place: the empty
		// span between is skipped.
		cuts.sort_unstable_by(f64::total_cmp);
		let length = d.length();
		cuts
			.array_windows()
			.filter(|&&[t0, t1]| t1 > t0 && self.contains(a + d * f64::midpoint(t0, t1)))
			.map(|&[t0, t1]| (t1 - t0) * length)
			.sum()
	}

	/// How `rect` lies against the region: when the outline misses it, the
	/// whole rectangle is on one side, which one point decides.
	#[must_use]
	pub fn cover(&self, rect: DRect) -> Cover {
		let (lo, hi) = (rect.origin() - COVER_SLACK, rect.max() + COVER_SLACK);
		if self.is_empty()
			|| hi.x < self.lo.x
			|| lo.x > self.hi.x
			|| hi.y < self.lo.y
			|| lo.y > self.hi.y
		{
			return Cover::Outside;
		}
		if self
			.near(lo.y, hi.y)
			.any(|(p, q)| segment_meets_box(p, q, lo, hi))
		{
			return Cover::Partly;
		}
		if self.contains(rect.center()) {
			Cover::Inside
		} else {
			Cover::Outside
		}
	}
}

/// Whether segment `a`–`b` meets the closed box `lo`–`hi` (Liang–Barsky).
fn segment_meets_box(a: DVec2, b: DVec2, lo: DVec2, hi: DVec2) -> bool {
	let d = b - a;
	let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
	for (p, q) in [(-d.x, a.x - lo.x), (d.x, hi.x - a.x), (-d.y, a.y - lo.y), (d.y, hi.y - a.y)] {
		if p == 0.0 {
			if q < 0.0 {
				return false;
			}
		} else {
			let t = q / p;
			if p < 0.0 {
				t0 = t0.max(t);
			} else {
				t1 = t1.min(t);
			}
			if t0 > t1 {
				return false;
			}
		}
	}
	true
}

/// A smooth open curve through `points`: centripetal Catmull-Rom, which
/// never loops or cusps.
///
/// A point the path turns at by more than
/// [`CORNER`] stays a corner: the spans on both sides leave it along their
/// chords, so the curve never bulges out past it.
///
/// Sampled about `step` apart
/// (each span in even parameter steps): calls `emit` with each sample, the
/// index of the input point its span starts at and how far along that span
/// it is (`0..1`), ending with the last point (its own index, 0). Points
/// closer than `step / 8` to the previous one are skipped. Each span has
/// at most 512 subdivisions. A nonpositive or non-finite `step` emits the
/// input polyline unchanged.
pub fn smooth(points: &[DVec2], step: f64, mut emit: impl FnMut(DVec2, usize, f64)) {
	if !step.is_finite() || step <= 0.0 {
		for (i, &p) in points.iter().enumerate() {
			emit(p, i, 0.0);
		}
		return;
	}
	let mut kept: Vec<usize> = Vec::with_capacity(points.len());
	for (i, p) in points.iter().enumerate() {
		if kept
			.last()
			.is_none_or(|&k| points[k].distance(*p) >= step / 8.0)
		{
			kept.push(i);
		}
	}
	let n = kept.len();
	let Some(&last) = kept.last() else {
		return;
	};
	let at = |i: usize| points[kept[i]];
	let corner = |i: usize| {
		let a = (at(i) - at(i - 1)).normalize_or_zero();
		let b = (at(i + 1) - at(i)).normalize_or_zero();
		a.dot(b) < CORNER.cos()
	};
	for (i, &start) in kept.iter().enumerate().take(n - 1) {
		let (p1, p2) = (at(i), at(i + 1));
		emit(p1, start, 0.0);
		let length = p1.distance(p2);
		let steps = ((length / step).ceil() as usize).clamp(1, MAX_STEPS);
		if steps == 1 {
			continue;
		}
		// Missing neighbors at the ends, and those across a corner:
		// mirrored, so the span runs straight into it.
		let p0 = if i > 0 && !corner(i) {
			at(i - 1)
		} else {
			2.0 * p1 - p2
		};
		let p3 = if i + 2 < n && !corner(i + 1) {
			at(i + 2)
		} else {
			2.0 * p2 - p1
		};
		let knot = |d: f64| d.sqrt().max(1e-6);
		let t1 = knot(p0.distance(p1));
		let t2 = t1 + knot(length);
		let t3 = t2 + knot(p2.distance(p3));
		// At extreme scales consecutive knots can coincide or overflow.
		// Keep the chord rather than divide by an unusable knot interval.
		if !(t1 < t2 && t2 < t3 && t3.is_finite()) {
			continue;
		}
		let lerp =
			|a: DVec2, b: DVec2, ta: f64, tb: f64, t: f64| a + (b - a) * ((t - ta) / (tb - ta));
		for s in 1..steps {
			let u = s as f64 / steps as f64;
			let t = t1 + (t2 - t1) * u;
			let a1 = lerp(p0, p1, 0.0, t1, t);
			let a2 = lerp(p1, p2, t1, t2, t);
			let a3 = lerp(p2, p3, t2, t3, t);
			let b1 = lerp(a1, a2, 0.0, t2, t);
			let b2 = lerp(a2, a3, t1, t3, t);
			emit(lerp(b1, b2, t1, t2, t), start, u);
		}
	}
	emit(points[last], last, 0.0);
}

/// `points` thinned to within `tolerance` (Ramer–Douglas–Peucker).
///
/// Every dropped vertex lies within `tolerance` of the result, which keeps
/// the ends of an open polyline and, for a `closed` ring, its first vertex
/// and the one farthest from it. Fewer than three points, or a tolerance
/// that is not positive, come back as they are.
#[must_use]
pub fn simplify(points: &[DVec2], tolerance: f64, closed: bool) -> Vec<DVec2> {
	let n = points.len();
	if n < 3 || tolerance.is_nan() || tolerance <= 0.0 {
		return points.to_vec();
	}
	let mut keep = vec![false; n];
	keep[0] = true;
	// Spans as (first, last) indices; `n` stands for the first vertex again,
	// closing a ring.
	let mut spans = Vec::with_capacity(32);
	if closed {
		let far = (1..n)
			.max_by(|&a, &b| {
				points[a]
					.distance_squared(points[0])
					.total_cmp(&points[b].distance_squared(points[0]))
			})
			.unwrap_or(n - 1);
		keep[far] = true;
		spans.push((0, far));
		spans.push((far, n));
	} else {
		keep[n - 1] = true;
		spans.push((0, n - 1));
	}
	while let Some((a, b)) = spans.pop() {
		let (pa, pb) = (points[a], points[b % n]);
		let mut worst = (tolerance, None);
		for (i, &p) in points.iter().enumerate().take(b).skip(a + 1) {
			let d = segment_distance(p, pa, pb);
			if d > worst.0 {
				worst = (d, Some(i));
			}
		}
		if let (_, Some(i)) = worst {
			keep[i] = true;
			spans.push((a, i));
			spans.push((i, b));
		}
	}
	points
		.iter()
		.zip(keep)
		.filter_map(|(&p, k)| k.then_some(p))
		.collect()
}

/// Where the ray `from + t·dir` (`t > 0`) first crosses the closed
/// polygon's boundary; from inside, where it leaves.
#[must_use]
pub fn ray_exit(from: DVec2, dir: DVec2, poly: &[DVec2]) -> Option<DVec2> {
	let n = poly.len();
	let mut best: Option<f64> = None;
	for i in 0..n {
		let (a, b) = (poly[i], poly[(i + 1) % n]);
		let e = b - a;
		let denom = dir.perp_dot(e);
		if denom.abs() < 1e-12 {
			continue;
		}
		let ao = a - from;
		let t = ao.perp_dot(e) / denom;
		let s = ao.perp_dot(dir) / denom;
		if t >= 1e-9 && (-1e-9..=1.0 + 1e-9).contains(&s) && best.is_none_or(|bt| t < bt) {
			best = Some(t);
		}
	}
	best.map(|t| from + dir * t)
}

/// At most this many rows of hatching cross one path: a larger one keeps
/// every `n`-th line, so the rows still lie on the same lines.
const MAX_HATCH_ROWS: f64 = 4096.0;

/// Diagonal hatching over the inside of `path`, as `move`/`line` pairs.
///
/// The inside is nonzero with open contours closed, flattened at
/// `tolerance`; the hatching is the parts inside of the lines
/// `x + y = k·gap·√2` for every integer `k` (`/` on a y-down page, `gap`
/// apart across them).
#[must_use]
pub fn hatch(path: &Path, gap: f64, tolerance: f64) -> Path {
	use std::f64::consts::FRAC_1_SQRT_2;
	let mut out = Path::default();
	if gap.is_nan() || gap <= 0.0 {
		return out;
	}
	// `v` runs across the lines, `u` along them.
	let v_of = |p: DVec2| (p.x + p.y) * FRAC_1_SQRT_2;
	let u_of = |p: DVec2| (p.x - p.y) * FRAC_1_SQRT_2;
	let back = |u: f64, v: f64| DVec2::new(u + v, v - u) * FRAC_1_SQRT_2;
	let contours: Vec<Polyline> = flatten(path, tolerance)
		.into_iter()
		.filter(|c| c.points.len() >= 3)
		.collect();
	let (lo, hi) = contours.iter().flat_map(|c| &c.points).fold(
		(f64::INFINITY, f64::NEG_INFINITY),
		|(lo, hi), &p| {
			let v = v_of(p);
			(lo.min(v), hi.max(v))
		},
	);
	let (first, last) = ((lo / gap).ceil(), (hi / gap).floor());
	if first.is_nan() || last.is_nan() || first > last {
		return out;
	}
	let step = ((last - first + 1.0) / MAX_HATCH_ROWS).ceil().max(1.0);
	let rows = ((last - first) / step).floor() as usize + 1;
	let mut cuts: Vec<(f64, i32)> = Vec::new();
	for row in 0..rows {
		let v = (first + row as f64 * step) * gap;
		cuts.clear();
		for c in &contours {
			let n = c.points.len();
			for i in 0..n {
				let (a, b) = (c.points[i], c.points[(i + 1) % n]);
				let (va, vb) = (v_of(a), v_of(b));
				if (va <= v) != (vb <= v) {
					let u = u_of(a) + (u_of(b) - u_of(a)) * (v - va) / (vb - va);
					cuts.push((u, if vb > va { 1 } else { -1 }));
				}
			}
		}
		cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
		let (mut winding, mut from) = (0, 0.0);
		for &(u, turn) in &cuts {
			let was = winding;
			winding += turn;
			if was == 0 {
				from = u;
			} else if winding == 0 && u > from {
				out.move_to(back(from, v)).line_to(back(u, v));
			}
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn curves_flatten_within_tolerance() {
		let mut path = Path::default();
		path
			.move_to(DVec2::ZERO)
			.quad_to(DVec2::new(50.0, 100.0), DVec2::new(100.0, 0.0));
		let lines = flatten(&path, 0.1);
		assert_eq!(lines.len(), 1);
		let pts = &lines[0].points;
		assert!(pts.len() > 8);
		for &[a, b] in pts.array_windows() {
			let mid = (a + b) * 0.5;
			// exact curve point nearest the chord midpoint lies within tolerance
			let best = (0..=2000)
				.map(|i| {
					let t = f64::from(i) / 2000.0;
					let u = 1.0 - t;
					(2.0 * u * t * DVec2::new(50.0, 100.0) + t * t * DVec2::new(100.0, 0.0))
						.distance(mid)
				})
				.fold(f64::INFINITY, f64::min);
			assert!(best <= 0.11, "chord sag {best}");
		}
	}

	#[test]
	fn contours_split_and_close() {
		let mut path = Path::polyline(&[DVec2::ZERO, DVec2::X, DVec2::ONE], true);
		path.move_to(DVec2::splat(5.0)).line_to(DVec2::splat(6.0));
		let lines = flatten(&path, 0.5);
		assert_eq!(lines.len(), 2);
		assert!(lines[0].closed && !lines[1].closed);
		assert_eq!(lines[0].edges().count(), 3);
	}

	#[test]
	fn concave_containment_and_crossings() {
		// a "C" shape: the notch is outside
		let c = [
			DVec2::new(0.0, 0.0),
			DVec2::new(10.0, 0.0),
			DVec2::new(10.0, 3.0),
			DVec2::new(3.0, 3.0),
			DVec2::new(3.0, 7.0),
			DVec2::new(10.0, 7.0),
			DVec2::new(10.0, 10.0),
			DVec2::new(0.0, 10.0),
		];
		assert!(polygon_contains(&c, DVec2::new(1.0, 5.0)));
		assert!(!polygon_contains(&c, DVec2::new(6.0, 5.0)));
		assert!(segments_cross(
			DVec2::ZERO,
			DVec2::splat(2.0),
			DVec2::new(0.0, 2.0),
			DVec2::new(2.0, 0.0)
		));
		assert!(!segments_cross(DVec2::ZERO, DVec2::X, DVec2::new(0.0, 1.0), DVec2::ONE));
		assert!(
			(segment_distance(DVec2::new(5.0, 3.0), DVec2::ZERO, DVec2::new(10.0, 0.0)) - 3.0).abs()
				< 1e-12
		);
		let exit = ray_exit(DVec2::splat(5.0), DVec2::X, &[
			DVec2::ZERO,
			DVec2::new(10.0, 0.0),
			DVec2::splat(10.0),
			DVec2::new(0.0, 10.0),
		]);
		assert_eq!(exit, Some(DVec2::new(10.0, 5.0)));
	}

	#[test]
	fn inside_length_counts_what_lies_inside_between_crossings() {
		let length = |a: DVec2, b: DVec2, poly: &[DVec2]| {
			Region::new(poly.to_vec()).inside_length(a, b, &mut Vec::new())
		};
		let square = [
			DVec2::new(10.0, -10.0),
			DVec2::new(90.0, -10.0),
			DVec2::new(90.0, 10.0),
			DVec2::new(10.0, 10.0),
		];
		let (a, b) = (DVec2::ZERO, DVec2::new(100.0, 0.0));
		assert!((length(a, b, &square) - 80.0).abs() < 1e-9, "both ends outside");
		// A "U" whose notch the segment runs through: two separate stretches.
		let u = [
			DVec2::new(0.0, -10.0),
			DVec2::new(100.0, -10.0),
			DVec2::new(100.0, 10.0),
			DVec2::new(70.0, 10.0),
			DVec2::new(70.0, -5.0),
			DVec2::new(30.0, -5.0),
			DVec2::new(30.0, 10.0),
			DVec2::new(0.0, 10.0),
		];
		assert!((length(a, b, &u) - 60.0).abs() < 1e-9);
		assert!((length(a, b, &u[..2]) - 0.0).abs() < 1e-9, "two points hold nothing");
	}

	#[test]
	fn a_region_agrees_with_polygon_contains_and_crossings() {
		// A wobbly loop that crosses itself (a figure eight), with a flat
		// stretch and repeated vertices.
		let mut ring: Vec<DVec2> = (0..300)
			.map(|i| {
				let t = f64::from(i) / 300.0 * std::f64::consts::TAU;
				DVec2::new(100.0 * t.sin(), 60.0 * (2.0 * t).sin() + 3.0 * (t * 17.0).cos())
			})
			.collect();
		ring.extend([DVec2::new(0.0, 20.0), DVec2::new(40.0, 20.0), DVec2::new(40.0, 20.0)]);
		let region = Region::new(ring.clone());
		let mut seed = 7_u64;
		let mut unit = || {
			seed ^= seed << 13;
			seed ^= seed >> 7;
			seed ^= seed << 17;
			(seed >> 11) as f64 / (1_u64 << 53) as f64
		};
		for _ in 0..4000 {
			let p = DVec2::new(unit() * 240.0 - 120.0, unit() * 160.0 - 80.0);
			assert_eq!(region.contains(p), polygon_contains(&ring, p), "{p}");
			let q = p + DVec2::new(unit() * 60.0 - 30.0, unit() * 60.0 - 30.0);
			let n = ring.len();
			let crosses = (0..n).any(|j| segments_cross(p, q, ring[j], ring[(j + 1) % n]));
			assert_eq!(region.crosses(p, q), crosses, "{p}–{q}");
		}
		for v in &ring {
			assert_eq!(region.contains(*v), polygon_contains(&ring, *v), "vertex {v}");
		}
		assert!(!Region::new(ring[..2].to_vec()).contains(DVec2::ZERO));
	}

	#[test]
	fn a_rectangle_is_inside_outside_or_crossed_by_a_concave_region() {
		// A "U": its notch is inside the bounds but outside the region.
		let u = Region::new(vec![
			DVec2::new(0.0, 0.0),
			DVec2::new(30.0, 0.0),
			DVec2::new(30.0, 70.0),
			DVec2::new(70.0, 70.0),
			DVec2::new(70.0, 0.0),
			DVec2::new(100.0, 0.0),
			DVec2::new(100.0, 100.0),
			DVec2::new(0.0, 100.0),
		]);
		assert_eq!(u.cover(DRect::new(40.0, 10.0, 20.0, 20.0)), Cover::Outside, "in the notch");
		assert_eq!(u.cover(DRect::new(5.0, 75.0, 90.0, 20.0)), Cover::Inside, "in the base");
		assert_eq!(u.cover(DRect::new(20.0, 10.0, 20.0, 20.0)), Cover::Partly, "across an arm");
		assert_eq!(u.cover(DRect::new(200.0, 10.0, 5.0, 5.0)), Cover::Outside, "beyond it");
		assert_eq!(u.cover(DRect::new(-10.0, -10.0, 200.0, 200.0)), Cover::Partly, "around it");
		assert_eq!(u.cover(DRect::new(30.0, 30.0, 10.0, 10.0)), Cover::Partly, "on an edge");
		assert_eq!(u.bounds(), Some(DRect::new(0.0, 0.0, 100.0, 100.0)));
	}

	#[test]
	fn simplify_drops_what_lies_within_tolerance_and_keeps_the_rest() {
		// A wobbly line: the wobble is under the tolerance, the step is not.
		let mut line: Vec<DVec2> = (0..=100)
			.map(|i| DVec2::new(f64::from(i), if i % 2 == 0 { 0.0 } else { 0.2 }))
			.collect();
		line.push(DVec2::new(100.0, 50.0));
		let out = simplify(&line, 0.5, false);
		assert_eq!(out, [DVec2::ZERO, DVec2::new(100.0, 0.0), DVec2::new(100.0, 50.0)]);
		for p in &line {
			let near = out
				.array_windows()
				.map(|&[a, b]| segment_distance(*p, a, b))
				.fold(f64::INFINITY, f64::min);
			assert!(near <= 0.5, "{p} strays {near}");
		}
		// A ring keeps its corners, whatever vertex it starts at.
		let square: Vec<DVec2> = (0..40)
			.map(|i| {
				let t = f64::from(i % 10) * 10.0;
				match i / 10 {
					0 => DVec2::new(t, 0.0),
					1 => DVec2::new(100.0, t),
					2 => DVec2::new(100.0 - t, 100.0),
					_ => DVec2::new(0.0, 100.0 - t),
				}
			})
			.collect();
		let ring = simplify(&square, 0.1, true);
		assert_eq!(ring.len(), 4, "{ring:?}");
		assert!(ring.contains(&DVec2::new(100.0, 100.0)));
		assert_eq!(simplify(&line[..2], 1.0, false), line[..2], "too short to thin");
	}

	#[test]
	fn smooth_without_a_usable_step_keeps_the_input_vertices() {
		let points = [DVec2::ZERO, DVec2::X, DVec2::ONE];
		for step in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
			let mut out = Vec::new();
			smooth(&points, step, |p, i, u| {
				assert!(out.len() < points.len());
				out.push((p, i, u));
			});
			assert_eq!(out, [(points[0], 0, 0.0), (points[1], 1, 0.0), (points[2], 2, 0.0)]);
		}
	}

	#[test]
	fn fine_smoothing_covers_each_span_with_bounded_work() {
		let points = [DVec2::ZERO, DVec2::new(10.0, 0.0), DVec2::splat(10.0)];
		for step in [2.5, 1e-20, f64::from_bits(1)] {
			let mut out = Vec::new();
			smooth(&points, step, |p, i, u| {
				assert!(out.len() <= 2 * MAX_STEPS);
				out.push((p, i, u));
			});
			let steps = if step == 2.5 { 4 } else { MAX_STEPS };
			assert_eq!(out.len(), 2 * steps + 1);
			for (s, &(p, i, u)) in out[..2 * steps].iter().enumerate() {
				assert_eq!(i, s / steps);
				assert_eq!(u, (s % steps) as f64 / steps as f64);
				assert!(p.distance(points[i].lerp(points[i + 1], u)) < 1e-12);
			}
			assert_eq!(out.last(), Some(&(points[2], 2, 0.0)));
		}
	}

	#[test]
	fn smoothing_unrepresentable_knots_keeps_the_chord() {
		let points = [DVec2::ZERO, DVec2::new(1e200, 0.0)];
		let mut out = Vec::new();
		smooth(&points, 1.0, |p, _, _| {
			assert!(out.len() < points.len());
			out.push(p);
		});
		assert_eq!(out, points);
	}

	#[test]
	fn smooth_keeps_corners_and_rounds_gentle_turns() {
		let corner = [DVec2::ZERO, DVec2::new(100.0, 0.0), DVec2::new(100.0, 100.0)];
		let mut out = Vec::new();
		smooth(&corner, 2.0, |p, _, _| out.push(p));
		assert_eq!(out.first(), Some(&DVec2::ZERO));
		assert_eq!(out.last(), Some(&DVec2::new(100.0, 100.0)));
		assert!(
			out.iter()
				.any(|p| p.distance(DVec2::new(100.0, 0.0)) < 1e-9)
		);
		assert!(out.array_windows().all(|&[a, b]| a.distance(b) <= 3.0), "dense samples");
		let past = |p: &DVec2| p.x > 100.0 + 1e-9 || p.y < -1e-9;
		assert!(!out.iter().any(past), "a right angle stays a corner: {out:?}");
		// A hairpin with a tiny last span stays near its points.
		let hairpin = [DVec2::ZERO, DVec2::new(100.0, 0.0), DVec2::new(101.0, 1.0)];
		out.clear();
		smooth(&hairpin, 1.0, |p, _, _| out.push(p));
		assert!(out.iter().all(|p| p.x <= 101.5 && p.y >= -1.5), "{out:?}");
		// Points 10° apart on a circle: the curve between them stays on it.
		let circle: Vec<DVec2> = (0..=18)
			.map(|i| DVec2::from_angle(f64::from(i) * 10f64.to_radians()) * 100.0)
			.collect();
		out.clear();
		smooth(&circle, 2.0, |p, _, _| out.push(p));
		// (The end spans run in along their chords, which sag 0.38.)
		assert!(out.iter().all(|p| (p.length() - 100.0).abs() < 0.5), "smooth between points");
	}
}
