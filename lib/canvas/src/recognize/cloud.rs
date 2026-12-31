//! `$1`-style point-cloud matching against unit templates: resample to 32
//! points, normalize to the unit box around the centroid, greedily match.

use std::sync::LazyLock;

use stencil_math::DVec2;

use crate::geom::DRect;

/// Points a stroke is resampled to.
const RESAMPLE_COUNT: usize = 32;
/// Cloud distance that maps to zero confidence.
const CONFIDENCE_DISTANCE_SCALE: f64 = 6.0;

/// A template figure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Template {
	Rect,
	Ellipse,
	Triangle,
	Diamond,
	Line,
	Arrow,
}

impl Template {
	/// The closed figures a looped stroke is compared with.
	pub(super) const CLOSED: [Self; 4] = [Self::Rect, Self::Ellipse, Self::Triangle, Self::Diamond];
}

/// The polyline length of `points`.
pub(super) fn length(points: &[DVec2]) -> f64 {
	points.array_windows().map(|&[a, b]| a.distance(b)).sum()
}

/// A stroke as a matchable cloud.
pub(super) fn prepare(points: &[DVec2]) -> Vec<DVec2> {
	// Match in stroke-local coordinates: a sample interval can be smaller
	// than the spacing between representable page coordinates.
	let origin = points.first().copied().unwrap_or_default();
	normalize(&samples_from(points, RESAMPLE_COUNT, origin))
}

/// How well `cloud` matches `template`, `0..=1`.
pub(super) fn confidence(cloud: &[DVec2], template: Template) -> f64 {
	let templates = &*TEMPLATES;
	let index = match template {
		Template::Rect => 0,
		Template::Ellipse => 1,
		Template::Triangle => 2,
		Template::Diamond => 3,
		Template::Line => 4,
		Template::Arrow => 5,
	};
	confidence_from_distance(greedy_match(cloud, &templates[index]))
}

/// The best confidence among `templates`.
pub(super) fn best(cloud: &[DVec2], templates: &[Template]) -> f64 {
	templates
		.iter()
		.map(|&t| confidence(cloud, t))
		.fold(0.0, f64::max)
}

fn confidence_from_distance(distance: f64) -> f64 {
	(1.0 - distance / CONFIDENCE_DISTANCE_SCALE).clamp(0.0, 1.0)
}

static TEMPLATES: LazyLock<[Vec<DVec2>; 6]> = LazyLock::new(|| {
	let v = DVec2::new;
	[
		prepare(&trace(&[v(0.0, 0.0), v(1.0, 0.0), v(1.0, 1.0), v(0.0, 1.0)], true)),
		prepare(&ellipse(64)),
		prepare(&trace(&[v(0.5, 0.0), v(1.0, 1.0), v(0.0, 1.0)], true)),
		prepare(&trace(&[v(0.5, 0.0), v(1.0, 0.5), v(0.5, 1.0), v(0.0, 0.5)], true)),
		prepare(&[v(0.0, 0.0), v(1.0, 0.0)]),
		prepare(&trace(&[v(0.0, 0.5), v(1.0, 0.5), v(0.8, 0.3), v(1.0, 0.5), v(0.8, 0.7)], false)),
	]
});

/// Sixteen points per edge through `corners`.
fn trace(corners: &[DVec2], closed: bool) -> Vec<DVec2> {
	const PER_EDGE: usize = 16;
	let edges = if closed {
		corners.len()
	} else {
		corners.len() - 1
	};
	let mut points = Vec::with_capacity(edges * PER_EDGE + 1);
	for i in 0..edges {
		let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
		points.extend((0..PER_EDGE).map(|s| a.lerp(b, s as f64 / PER_EDGE as f64)));
	}
	points.push(if closed {
		corners[0]
	} else {
		corners[corners.len() - 1]
	});
	points
}

fn ellipse(n: usize) -> Vec<DVec2> {
	let mut points: Vec<DVec2> = (0..n)
		.map(|i| {
			let angle = i as f64 / n as f64 * std::f64::consts::TAU;
			DVec2::splat(0.5) + DVec2::from_angle(angle) * 0.5
		})
		.collect();
	points.push(DVec2::new(1.0, 0.5));
	points
}

/// Uniform arc-length resampling to exactly `count` points.
pub(super) fn resample(points: &[DVec2], count: usize) -> Vec<DVec2> {
	samples_from(points, count, DVec2::ZERO)
}

fn samples_from(points: &[DVec2], count: usize, origin: DVec2) -> Vec<DVec2> {
	let Some(&first) = points.first() else {
		return Vec::new();
	};
	if count < 2 {
		return vec![first - origin; count];
	}
	let interval = length(points) / (count - 1) as f64;
	let mut sampled = Vec::with_capacity(count);
	sampled.push(first - origin);
	// Walk the original segments, never a rounded sample. Each target is
	// an arc length fixed by its index; reserve the last slot for the tip.
	let mut walked = 0.0;
	for &[a, b] in points.array_windows() {
		let segment = a.distance(b);
		if segment == 0.0 {
			continue;
		}
		let end = walked + segment;
		while sampled.len() < count - 1 {
			let target = interval * sampled.len() as f64;
			if target > end {
				break;
			}
			let t = ((target - walked) / segment).clamp(0.0, 1.0);
			sampled.push((a - origin) + (b - a) * t);
		}
		walked = end;
	}
	sampled.resize(count, points[points.len() - 1] - origin);
	sampled
}

/// Scaled by the bounds' larger side and centered on the centroid.
fn normalize(points: &[DVec2]) -> Vec<DVec2> {
	let bounds = DRect::from_points(points.iter().copied()).unwrap_or_default();
	let scale = bounds.w.max(bounds.h);
	if scale == 0.0 {
		return vec![DVec2::ZERO; points.len()];
	}
	let scaled: Vec<DVec2> = points
		.iter()
		.map(|&p| (p - bounds.origin()) / scale)
		.collect();
	let centroid = scaled.iter().copied().sum::<DVec2>() / scaled.len() as f64;
	scaled.into_iter().map(|p| p - centroid).collect()
}

fn cloud_distance(points: &[DVec2], template: &[DVec2], start: usize) -> f64 {
	let n = points.len();
	let mut matched = vec![false; template.len()];
	let mut sum = 0.0;
	let mut i = start;
	loop {
		let p = points[i];
		let nearest = template
			.iter()
			.enumerate()
			.filter(|(j, _)| !matched[*j])
			.map(|(j, t)| (j, p.distance(*t)))
			.min_by(|a, b| a.1.total_cmp(&b.1));
		let Some((j, distance)) = nearest else {
			break;
		};
		matched[j] = true;
		let weight = 1.0 - ((i + n - start) % n) as f64 / n as f64;
		sum += weight * distance;
		i = (i + 1) % n;
		if i == start {
			break;
		}
	}
	sum
}

fn greedy_match(points: &[DVec2], template: &[DVec2]) -> f64 {
	let step = points.len().isqrt().max(1);
	let min = (0..points.len())
		.step_by(step)
		.map(|i| cloud_distance(points, template, i).min(cloud_distance(template, points, i)))
		.fold(f64::INFINITY, f64::min);
	min / points.len() as f64
}
