//! Shared vector outlines, builders, stroke styles and path geometry.
//!
//! The `d` grammar (all commands, absolute and relative,
//! arcs converted to cubics), shape outlines, affine transforms, flattening
//! into polylines, bounds, markers, and SVG path data serialization.

use std::{
	any::Any,
	cmp::Ordering,
	f32::consts::{FRAC_PI_2, TAU},
	f64::consts::PI,
	fmt::{self, Write as _},
	iter::repeat_n,
	str::from_utf8,
	sync::Arc,
};

use stencil_math::{Affine2, Rect, Vec2};

mod data;
mod decoration;
mod storage;
mod trim;

#[doc(hidden)]
pub use data::Command as PathCommand;
pub use data::PathData;
pub use decoration::{DecorationGeometry, DecorationLine, DecorationStyle};
use storage::Retained;

/// One absolute path segment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
	/// Starts a subpath.
	Move(Vec2),
	/// Straight line to the point.
	Line(Vec2),
	/// Quadratic Bézier (control, end).
	Quad(Vec2, Vec2),
	/// Cubic Bézier (control 1, control 2, end).
	Cubic(Vec2, Vec2, Vec2),
	/// Closes the current subpath.
	Close,
}

/// How to decide which regions of a self-overlapping path count as inside.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FillRule {
	/// Inside where the winding number is nonzero (SVG `nonzero`).
	#[default]
	NonZero = 0,
	/// Inside where an odd number of edges is crossed (SVG `evenodd`).
	EvenOdd = 1,
}

/// The shape drawn at open contour ends, for [`StrokeStyle::cap`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineCap {
	/// Ends flush with the endpoint.
	#[default]
	Butt,
	/// A half-disc beyond the endpoint.
	Round,
	/// A half-square beyond the endpoint.
	Square,
}

/// The shape drawn where segments meet, for [`StrokeStyle::join`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineJoin {
	/// A sharp corner, beveled past [`StrokeStyle::miter_limit`].
	#[default]
	Miter,
	/// A sharp corner, clipped at [`StrokeStyle::miter_limit`] (SVG
	/// `miter-clip`).
	MiterClip,
	/// A circular arc.
	Round,
	/// A straight cut across the corner.
	Bevel,
}

/// How to outline a path in its local coordinate space.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
	/// Line width in local units; non-positive or non-finite draws nothing.
	pub width:       f32,
	/// Open contour ends.
	pub cap:         LineCap,
	/// Segment joins.
	pub join:        LineJoin,
	/// Miter length limit, in widths, before a miter join bevels.
	pub miter_limit: f32,
	/// Dash intervals (on, off, …) and the offset into them. An invalid
	/// pattern (odd count, negative interval, zero sum) strokes solid.
	pub dash:        Option<(Arc<[f32]>, f32)>,
}

impl StrokeStyle {
	/// Whether all stroke inputs have exactly the same representation.
	pub fn eq_bits(&self, other: &Self) -> bool {
		self.width.to_bits() == other.width.to_bits()
			&& self.cap == other.cap
			&& self.join == other.join
			&& self.miter_limit.to_bits() == other.miter_limit.to_bits()
			&& match (&self.dash, &other.dash) {
				(None, None) => true,
				(Some((a, offset_a)), Some((b, offset_b))) => {
					offset_a.to_bits() == offset_b.to_bits()
						&& (Arc::ptr_eq(a, b)
							|| a.len() == b.len()
								&& a
									.iter()
									.zip(b.iter())
									.all(|(a, b)| a.to_bits() == b.to_bits()))
				},
				_ => false,
			}
	}

	/// The stroke as used by the shared path stroker.
	pub fn skia_stroke(&self) -> tiny_skia_path::Stroke {
		let mut stroke = self.solid_skia_stroke();
		stroke.dash = self.dash.as_ref().and_then(|(intervals, offset)| {
			tiny_skia_path::StrokeDash::new(intervals.to_vec(), *offset)
		});
		stroke
	}

	const fn solid_skia_stroke(&self) -> tiny_skia_path::Stroke {
		use tiny_skia_path::{LineCap as Cap, LineJoin as Join, Stroke};
		Stroke {
			width:       self.width,
			miter_limit: self.miter_limit,
			line_cap:    match self.cap {
				LineCap::Butt => Cap::Butt,
				LineCap::Round => Cap::Round,
				LineCap::Square => Cap::Square,
			},
			line_join:   match self.join {
				LineJoin::Miter => Join::Miter,
				LineJoin::MiterClip => Join::MiterClip,
				LineJoin::Round => Join::Round,
				LineJoin::Bevel => Join::Bevel,
			},
			dash:        None,
		}
	}
}

impl Default for StrokeStyle {
	/// A solid one-unit line with butt caps, miter joins and a miter limit
	/// of 4.
	fn default() -> Self {
		Self {
			width:       1.0,
			cap:         LineCap::Butt,
			join:        LineJoin::Miter,
			miter_limit: 4.0,
			dash:        None,
		}
	}
}

/// Receives absolute segments when constructing or replaying an outline.
pub trait PathSink {
	/// Starts a contour at `p`.
	fn move_to(&mut self, p: Vec2);
	/// Adds a line from the pen to `p`.
	fn line_to(&mut self, p: Vec2);
	/// Adds a quadratic Bézier with control `c` ending at `p`.
	fn quad_to(&mut self, c: Vec2, p: Vec2);
	/// Adds a cubic Bézier with controls `c1` and `c2` ending at `p`.
	fn cubic_to(&mut self, c1: Vec2, c2: Vec2, p: Vec2);
	/// Closes the contour by returning the pen to its start.
	fn close(&mut self);
}

/// A mutable outline whose segment storage can be reused across shapes.
#[derive(Clone, Debug, Default)]
pub struct PathBuilder {
	/// Segments in order; every subpath starts with [`Seg::Move`].
	pub segs: Vec<Seg>,
}

/// Flattened subpaths: points plus `(start, end, closed)` ranges.
#[derive(Clone, Debug, Default)]
pub struct Polylines {
	/// All points.
	pub points: Vec<Vec2>,
	/// Point ranges per subpath and whether it was closed with `Z`.
	pub ranges: Vec<(usize, usize, bool)>,
}

/// Which SVG marker property applies at a path vertex.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerPosition {
	/// The first vertex of the path (`marker-start`).
	Start,
	/// A vertex other than the first or last (`marker-mid`).
	Mid,
	/// The last vertex of the path (`marker-end`).
	End,
}

/// The position and automatic orientation of an SVG marker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerVertex {
	/// Marker origin in path coordinates.
	pub point:     Vec2,
	/// Automatic orientation in radians from the positive x-axis.
	pub angle_rad: f32,
	/// Which marker property applies here.
	pub position:  MarkerPosition,
}

/// Kappa for quarter-circle cubics.
const KAPPA: f32 = 0.552_284_8;

impl PathBuilder {
	/// Starts an empty outline builder.
	pub const fn new() -> Self {
		Self { segs: Vec::new() }
	}

	/// Starts an empty outline builder with space for `segments` segments.
	pub fn with_capacity(segments: usize) -> Self {
		Self { segs: Vec::with_capacity(segments) }
	}

	/// Returns a closed rectangle, or `None` if it is empty or non-finite.
	pub fn from_rect(rect: Rect) -> Option<Path> {
		if !(rect.right() > rect.x && rect.bottom() > rect.y) {
			return None;
		}
		let segs = rect_contour(rect.x, rect.y, rect.w, rect.h);
		Retained::collect(segs.len(), segs.into_iter()).map(Path)
	}

	/// Returns a closed circle, or `None` if its radius is not positive
	/// or a point would not be finite.
	pub fn from_circle(center: Vec2, radius: f32) -> Option<Path> {
		Self::from_ellipse(center, Vec2::splat(radius))
	}

	/// Returns a closed ellipse, or `None` for zero area or non-finite bounds.
	pub fn from_ellipse(center: Vec2, radii: Vec2) -> Option<Path> {
		if !(radii.x > 0.0 && radii.y > 0.0 && (radii * 2.0).is_finite()) {
			return None;
		}
		let lo = center - radii;
		let hi = center + radii;
		if !(lo.x < hi.x && lo.y < hi.y) {
			return None;
		}
		let segs = ellipse_contour(center, radii.x, radii.y);
		Retained::collect(segs.len(), segs.into_iter()).map(Path)
	}

	/// Starts a contour at `p`.
	pub fn move_to(&mut self, p: Vec2) {
		self.segs.push(Seg::Move(p));
	}

	/// Adds a line from the pen to `p`.
	pub fn line_to(&mut self, p: Vec2) {
		self.segs.push(Seg::Line(p));
	}

	/// Adds a quadratic Bézier with control `c` ending at `p`.
	pub fn quad_to(&mut self, c: Vec2, p: Vec2) {
		self.segs.push(Seg::Quad(c, p));
	}

	/// Adds a cubic Bézier with controls `c1` and `c2` ending at `p`.
	pub fn cubic_to(&mut self, c1: Vec2, c2: Vec2, p: Vec2) {
		self.segs.push(Seg::Cubic(c1, c2, p));
	}

	/// Closes the contour by returning the pen to its start.
	pub fn close(&mut self) {
		self.segs.push(Seg::Close);
	}

	/// Removes every segment.
	pub fn clear(&mut self) {
		self.segs.clear();
	}

	/// Appends the segments of path data `d`. Parsing stops at the first error,
	/// keeping what came before (SVG error handling).
	pub fn parse(&mut self, d: &str) {
		data::parse_into(d, self);
	}

	/// Appends an elliptical arc from `from` to `to` as cubics (SVG 1.1 F.6
	/// endpoint-to-center conversion, radii scaled up when too small).
	#[expect(clippy::too_many_arguments, reason = "the arc command's parameters")]
	pub fn arc(
		&mut self,
		from: Vec2,
		to: Vec2,
		rx: f32,
		ry: f32,
		rot_deg: f32,
		large: bool,
		sweep: bool,
	) {
		let (mut rx, mut ry) = (rx.abs(), ry.abs());
		if from == to {
			return;
		}
		if rx == 0.0 || ry == 0.0 {
			self.segs.push(Seg::Line(to));
			return;
		}
		let (sin, cos) = rot_deg.to_radians().sin_cos();
		let rot = Vec2::new(cos, sin);
		let d = (from - to) * 0.5;
		let p = d.rotate(Vec2::new(cos, -sin));
		let lambda = (p.x * p.x) / (rx * rx) + (p.y * p.y) / (ry * ry);
		if lambda > 1.0 {
			let k = lambda.sqrt();
			rx *= k;
			ry *= k;
		}
		let num = (rx * rx * ry * ry - rx * rx * p.y * p.y - ry * ry * p.x * p.x).max(0.0);
		let den = rx * rx * p.y * p.y + ry * ry * p.x * p.x;
		let mut co = if den > 0.0 { (num / den).sqrt() } else { 0.0 };
		if large == sweep {
			co = -co;
		}
		let cp = Vec2::new(co * rx * p.y / ry, -co * ry * p.x / rx);
		let mid = (from + to) * 0.5;
		let center = cp.rotate(rot) + mid;
		let radii = Vec2::new(rx, ry);
		let u = (p - cp) / radii;
		let v = (-p - cp) / radii;
		let theta = Vec2::X.angle_to(u);
		let mut delta = u.angle_to(v);
		if !sweep && delta > 0.0 {
			delta -= TAU;
		} else if sweep && delta < 0.0 {
			delta += TAU;
		}
		let n = (delta.abs() / FRAC_PI_2).ceil().max(1.0);
		let step = delta / n;
		let k = 4.0 / 3.0 * (step / 4.0).tan();
		let point = |t: f32| {
			let (s, c) = t.sin_cos();
			let e = Vec2::new(rx * c, ry * s);
			center + e.rotate(rot)
		};
		let deriv = |t: f32| {
			let (s, c) = t.sin_cos();
			let e = Vec2::new(-rx * s, ry * c);
			e.rotate(rot)
		};
		let mut t = theta;
		#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "n is 1..=4")]
		let count = n as u32;
		for i in 0..count {
			let t1 = t + step;
			let (p0, p1) = (point(t), if i + 1 == count { to } else { point(t1) });
			self
				.segs
				.push(Seg::Cubic(p0 + deriv(t) * k, p1 - deriv(t1) * k, p1));
			t = t1;
		}
	}

	/// Appends an ellipse (four cubics, clockwise from the right, closed).
	pub fn ellipse(&mut self, c: Vec2, rx: f32, ry: f32) {
		self.segs.extend(ellipse_contour(c, rx, ry));
	}

	/// Appends a rectangle with corner radii `rx`/`ry` (clockwise from the top
	/// left, closed; SVG `rect` outline order).
	pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) {
		if rx <= 0.0 || ry <= 0.0 {
			self.segs.extend(rect_contour(x, y, w, h));
			return;
		}
		let (kx, ky) = (rx * (1.0 - KAPPA), ry * (1.0 - KAPPA));
		let (r, b) = (x + w, y + h);
		let v = Vec2::new;
		self.segs.push(Seg::Move(v(x + rx, y)));
		self.segs.push(Seg::Line(v(r - rx, y)));
		self
			.segs
			.push(Seg::Cubic(v(r - kx, y), v(r, y + ky), v(r, y + ry)));
		self.segs.push(Seg::Line(v(r, b - ry)));
		self
			.segs
			.push(Seg::Cubic(v(r, b - ky), v(r - kx, b), v(r - rx, b)));
		self.segs.push(Seg::Line(v(x + rx, b)));
		self
			.segs
			.push(Seg::Cubic(v(x + kx, b), v(x, b - ky), v(x, b - ry)));
		self.segs.push(Seg::Line(v(x, y + ry)));
		self
			.segs
			.push(Seg::Cubic(v(x, y + ky), v(x + kx, y), v(x + rx, y)));
		self.segs.push(Seg::Close);
	}

	/// Appends a closed rectangle, clamping each corner radius to half of its
	/// corresponding dimension. Non-positive dimensions produce no outline.
	pub fn push_rect(&mut self, x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) {
		if w > 0.0 && h > 0.0 {
			self.rect(x, y, w, h, rx.min(w * 0.5), ry.min(h * 0.5));
		}
	}

	/// Appends a closed circle. A non-positive radius produces no outline.
	pub fn push_circle(&mut self, cx: f32, cy: f32, r: f32) {
		self.push_ellipse(cx, cy, r, r);
	}

	/// Appends a closed ellipse clockwise from the right. Non-positive radii
	/// produce no outline.
	pub fn push_ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32) {
		if rx > 0.0 && ry > 0.0 {
			self.ellipse(Vec2::new(cx, cy), rx, ry);
		}
	}

	/// Appends a line as its own subpath, including a zero-length line.
	pub fn push_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
		self.segs.push(Seg::Move(Vec2::new(x1, y1)));
		self.segs.push(Seg::Line(Vec2::new(x2, y2)));
	}

	/// Appends an open polyline or a closed polygon. An empty list is ignored.
	pub fn push_polyline(&mut self, points: &[Vec2], closed: bool) {
		let Some((&first, rest)) = points.split_first() else {
			return;
		};
		self.segs.push(Seg::Move(first));
		self.segs.extend(rest.iter().copied().map(Seg::Line));
		if closed {
			self.segs.push(Seg::Close);
		}
	}

	/// Parses the complete coordinate pairs at the start of an SVG `points`
	/// attribute, stopping at an invalid or unpaired coordinate.
	pub fn parse_points(s: &str) -> Vec<Vec2> {
		let mut scanner = Scanner { b: s.as_bytes(), i: 0 };
		let mut points = Vec::new();
		while let Some(point) = scanner.point() {
			points.push(point);
		}
		points
	}

	/// Maps every point through `m` (affine maps keep Béziers exact).
	pub fn transform(&mut self, m: &Affine2) {
		for seg in &mut self.segs {
			*seg = transformed(*seg, m);
		}
	}

	/// Returns the bounds of all points, including controls, as `[min, max]`.
	pub fn hull(&self) -> Option<[Vec2; 2]> {
		let mut hull = None;
		for &seg in &self.segs {
			for p in points(seg) {
				include(&mut hull, p);
			}
		}
		hull
	}

	/// Returns the curve extrema as `[min, max]`, the SVG object bounding box.
	pub fn bounds(&self) -> Option<[Vec2; 2]> {
		tight_hull(&self.segs)
	}

	/// Returns the bounds of the curves, excluding off-curve control points.
	pub fn tight_bounds(&self) -> Option<Rect> {
		tight_hull(&self.segs).map(hull_rect)
	}

	/// Appends absolute SVG `d` commands, rounding to at most `precision`
	/// decimal places.
	pub fn write_d(&self, precision: u8, out: &mut String) {
		write_d(&self.segs, precision, out);
	}

	/// Returns SVG marker vertices in path order with automatic tangent angles.
	pub fn marker_vertices(&self) -> Vec<MarkerVertex> {
		marker_vertices(&self.segs)
	}

	/// Replaces `out` with polylines within `tolerance` in path units.
	pub fn flatten(&self, tolerance: f32, out: &mut Polylines) {
		flatten(&self.segs, tolerance, out);
	}

	/// Retains the outline, or returns `None` if it has no drawing segment or a
	/// non-finite point.
	pub fn finish(&self) -> Option<Path> {
		Retained::collect(self.segs.len(), self.segs.iter().copied()).map(Path)
	}
}

fn rect_contour(x: f32, y: f32, w: f32, h: f32) -> [Seg; 5] {
	[
		Seg::Move(Vec2::new(x, y)),
		Seg::Line(Vec2::new(x + w, y)),
		Seg::Line(Vec2::new(x + w, y + h)),
		Seg::Line(Vec2::new(x, y + h)),
		Seg::Close,
	]
}

fn ellipse_contour(c: Vec2, rx: f32, ry: f32) -> [Seg; 6] {
	let (kx, ky) = (rx * KAPPA, ry * KAPPA);
	[
		Seg::Move(c + Vec2::new(rx, 0.0)),
		Seg::Cubic(c + Vec2::new(rx, ky), c + Vec2::new(kx, ry), c + Vec2::new(0.0, ry)),
		Seg::Cubic(c + Vec2::new(-kx, ry), c + Vec2::new(-rx, ky), c + Vec2::new(-rx, 0.0)),
		Seg::Cubic(c + Vec2::new(-rx, -ky), c + Vec2::new(-kx, -ry), c + Vec2::new(0.0, -ry)),
		Seg::Cubic(c + Vec2::new(kx, -ry), c + Vec2::new(rx, -ky), c + Vec2::new(rx, 0.0)),
		Seg::Close,
	]
}

impl PathSink for PathBuilder {
	fn move_to(&mut self, p: Vec2) {
		self.move_to(p);
	}

	fn line_to(&mut self, p: Vec2) {
		self.line_to(p);
	}

	fn quad_to(&mut self, c: Vec2, p: Vec2) {
		self.quad_to(c, p);
	}

	fn cubic_to(&mut self, c1: Vec2, c2: Vec2, p: Vec2) {
		self.cubic_to(c1, c2, p);
	}

	fn close(&mut self) {
		self.close();
	}
}

impl From<&Path> for PathBuilder {
	fn from(path: &Path) -> Self {
		Self { segs: path.segs().to_vec() }
	}
}

/// Simple orthogonal contours that a renderer can scan without tessellation.
#[derive(Clone, Copy, Debug)]
pub enum AxisPath {
	/// Closed rectangle, from its minimum to its maximum coordinate.
	Rect(Vec2, Vec2),
	/// Open horizontal or vertical line, in path order.
	Line(Vec2, Vec2),
	/// A single contour of horizontal and vertical lines.
	Orthogonal,
}

/// An immutable outline shared by reference count across renderers.
#[derive(Clone)]
pub struct Path(Arc<Retained>);

impl PartialEq for Path {
	fn eq(&self, other: &Self) -> bool {
		self.id() == other.id()
	}
}

impl fmt::Debug for Path {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Path")
			.field("id", &self.id())
			.field("segments", &self.segs().len())
			.finish()
	}
}

impl Path {
	/// Detects a single rectangle, axis-aligned line, or orthogonal contour.
	pub fn axis_path(&self) -> Option<AxisPath> {
		let orthogonal = |a: Vec2, b: Vec2| a != b && (a.x == b.x || a.y == b.y);
		match self.segs() {
			[Seg::Move(a), Seg::Line(b)] if orthogonal(*a, *b) => return Some(AxisPath::Line(*a, *b)),
			[Seg::Move(a), Seg::Line(b), Seg::Line(c), Seg::Line(d), Seg::Close]
			| [Seg::Move(a), Seg::Line(b), Seg::Line(c), Seg::Line(d), Seg::Line(_), Seg::Close]
				if self.segs().len() == 5 || matches!(self.segs()[4], Seg::Line(p) if p == *a) =>
			{
				let horizontal_first = a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x;
				let vertical_first = a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y;
				if (horizontal_first || vertical_first) && a.x != c.x && a.y != c.y {
					return Some(AxisPath::Rect(a.min(*c), a.max(*c)));
				}
			},
			_ => {},
		}
		match self.segs() {
			[Seg::Move(first), rest @ ..] if !rest.is_empty() => {
				let mut last = *first;
				for (i, segment) in rest.iter().enumerate() {
					let to = match *segment {
						Seg::Line(to) => to,
						Seg::Close if i + 1 == rest.len() => *first,
						_ => return None,
					};
					if last.x != to.x && last.y != to.y {
						return None;
					}
					last = to;
				}
				Some(AxisPath::Orthogonal)
			},
			_ => None,
		}
	}

	/// Borrows the absolute segments in drawing order.
	pub fn segs(&self) -> &[Seg] {
		&self.0.segs
	}

	/// Returns the process-unique outline identity shared by its clones.
	pub fn id(&self) -> u64 {
		self.0.header.id
	}

	/// Returns the cached bounds of the path points, including Bézier controls.
	pub fn bounds(&self) -> Rect {
		self.0.header.bounds
	}

	/// Returns the bounds of the curves, excluding off-curve control points.
	pub fn tight_bounds(&self) -> Rect {
		hull_rect(tight_hull(self.segs()).expect("retained paths contain finite points"))
	}

	/// Converts this path to the common stroker and renderer's geometry.
	pub fn skia_outline(&self) -> Option<tiny_skia_path::Path> {
		let segs = self.segs();
		let points = segs
			.iter()
			.map(|s| match s {
				Seg::Move(_) | Seg::Line(_) => 1,
				Seg::Quad(..) => 2,
				Seg::Cubic(..) => 3,
				Seg::Close => 0,
			})
			.sum();
		let mut out = tiny_skia_path::PathBuilder::with_capacity(segs.len(), points);
		for &seg in segs {
			match seg {
				Seg::Move(p) => out.move_to(p.x, p.y),
				Seg::Line(p) => out.line_to(p.x, p.y),
				Seg::Quad(c, p) => out.quad_to(c.x, c.y, p.x, p.y),
				Seg::Cubic(a, b, p) => out.cubic_to(a.x, a.y, b.x, b.y, p.x, p.y),
				Seg::Close => out.close(),
			}
		}
		out.finish()
	}

	/// Tight bounds of the continuous stroke outline mapped through `m`.
	/// Dash gaps do not affect a geometric stroke bounding box.
	pub fn stroke_bounds(&self, style: &StrokeStyle, m: Affine2) -> Option<Rect> {
		let mut outline = self
			.skia_outline()?
			.stroke(&style.solid_skia_stroke(), 1.0)?;
		if m != Affine2::IDENTITY {
			let [sx, ky, kx, sy, tx, ty] = m.to_cols_array();
			outline =
				outline.transform(tiny_skia_path::Transform::from_row(sx, ky, kx, sy, tx, ty))?;
		}
		let bounds = outline.compute_tight_bounds()?;
		Some(Rect::new(bounds.x(), bounds.y(), bounds.width(), bounds.height()))
	}

	/// Maps the outline through `m`, returning `None` if a point is no longer
	/// finite.
	pub fn transformed(&self, m: &Affine2) -> Option<Self> {
		if *m == Affine2::IDENTITY {
			return Some(self.clone());
		}
		let segs = self.segs();
		Retained::collect(segs.len(), segs.iter().map(|&seg| transformed(seg, m))).map(Self)
	}

	/// Retains the leading `part` of the outline's total length, preserving its
	/// curves.
	pub fn trimmed(&self, part: f32) -> Option<Self> {
		if part >= 1.0 {
			return Some(self.clone());
		}
		if part <= 0.0 || part.is_nan() {
			return None;
		}
		let (head, tail) = trim::prefix(self.segs(), f64::from(part));
		Retained::collect(head.len() + usize::from(tail.is_some()), head.iter().copied().chain(tail))
			.map(Self)
	}

	/// Replaces `out` with polylines within `tolerance` in path units.
	pub fn flatten(&self, tolerance: f32, out: &mut Polylines) {
		flatten(self.segs(), tolerance, out);
	}

	/// Appends absolute SVG `d` commands, rounding to at most `precision`
	/// decimal places.
	pub fn write_d(&self, precision: u8, out: &mut String) {
		write_d(self.segs(), precision, out);
	}

	/// Returns SVG marker vertices in path order with automatic tangent angles.
	pub fn marker_vertices(&self) -> Vec<MarkerVertex> {
		marker_vertices(self.segs())
	}

	/// Replays the outline into another builder, glyph pen or writer.
	pub fn emit(&self, sink: &mut dyn PathSink) {
		for &seg in self.segs() {
			match seg {
				Seg::Move(p) => sink.move_to(p),
				Seg::Line(p) => sink.line_to(p),
				Seg::Quad(c, p) => sink.quad_to(c, p),
				Seg::Cubic(c1, c2, p) => sink.cubic_to(c1, c2, p),
				Seg::Close => sink.close(),
			}
		}
	}

	/// Gets or initializes the renderer-private value of type `T`, shared by
	/// all clones independently of values of other types.
	pub fn slot<T: Any + Send + Sync>(&self, init: impl FnOnce() -> T) -> &T {
		self.0.slot(init)
	}
}

fn transformed(seg: Seg, m: &Affine2) -> Seg {
	let t = |p| m.transform_point2(p);
	match seg {
		Seg::Move(p) => Seg::Move(t(p)),
		Seg::Line(p) => Seg::Line(t(p)),
		Seg::Quad(a, p) => Seg::Quad(t(a), t(p)),
		Seg::Cubic(a, b, p) => Seg::Cubic(t(a), t(b), t(p)),
		Seg::Close => Seg::Close,
	}
}

fn points(seg: Seg) -> impl Iterator<Item = Vec2> {
	let (points, len) = match seg {
		Seg::Move(p) | Seg::Line(p) => ([p, Vec2::ZERO, Vec2::ZERO], 1),
		Seg::Quad(a, p) => ([a, p, Vec2::ZERO], 2),
		Seg::Cubic(a, b, p) => ([a, b, p], 3),
		Seg::Close => ([Vec2::ZERO; 3], 0),
	};
	points.into_iter().take(len)
}

fn include(hull: &mut Option<[Vec2; 2]>, p: Vec2) {
	*hull = Some(match *hull {
		Some([lo, hi]) => [lo.min(p), hi.max(p)],
		None => [p, p],
	});
}

fn hull_rect([lo, hi]: [Vec2; 2]) -> Rect {
	Rect::new(lo.x, lo.y, hi.x - lo.x, hi.y - lo.y)
}

fn tight_hull(segs: &[Seg]) -> Option<[Vec2; 2]> {
	let mut lo = Vec2::splat(f32::INFINITY);
	let mut hi = Vec2::splat(f32::NEG_INFINITY);
	let mut current = Vec2::ZERO;
	let mut start = Vec2::ZERO;
	for &seg in segs {
		let end = match seg {
			Seg::Move(p) => {
				start = p;
				p
			},
			Seg::Line(p) | Seg::Quad(_, p) | Seg::Cubic(_, _, p) => p,
			Seg::Close => {
				current = start;
				continue;
			},
		};
		lo = lo.min(end);
		hi = hi.max(end);
		match seg {
			Seg::Quad(a, _) => {
				for axis in 0..2 {
					if a[axis] >= lo[axis] && a[axis] <= hi[axis] {
						continue;
					}
					let (p0, p1, p2) =
						(f64::from(current[axis]), f64::from(a[axis]), f64::from(end[axis]));
					let d0 = p1 - p0;
					let denominator = (p2 - p1) - d0;
					if denominator != 0.0 {
						let t = -d0 / denominator;
						if t > 0.0 && t < 1.0 {
							let p = lerp(lerp(p0, p1, t), lerp(p1, p2, t), t) as f32;
							lo[axis] = lo[axis].min(p);
							hi[axis] = hi[axis].max(p);
						}
					}
				}
			},
			Seg::Cubic(a, b, _) => {
				for axis in 0..2 {
					if a[axis].min(b[axis]) >= lo[axis] && a[axis].max(b[axis]) <= hi[axis] {
						continue;
					}
					let (p0, p1, p2, p3) = (
						f64::from(current[axis]),
						f64::from(a[axis]),
						f64::from(b[axis]),
						f64::from(end[axis]),
					);
					let (d0, d1, d2) = (p1 - p0, p2 - p1, p3 - p2);
					let change = d1 - d0;
					for t in precise_quadratic_roots((d2 - d1) - change, 2.0 * change, d0)
						.into_iter()
						.flatten()
					{
						if t > 0.0 && t < 1.0 {
							let (a, b, c) = (lerp(p0, p1, t), lerp(p1, p2, t), lerp(p2, p3, t));
							let p = lerp(lerp(a, b, t), lerp(b, c, t), t) as f32;
							lo[axis] = lo[axis].min(p);
							hi[axis] = hi[axis].max(p);
						}
					}
				}
			},
			_ => {},
		}
		current = end;
	}
	(lo.x <= hi.x && lo.y <= hi.y).then_some([lo, hi])
}

fn write_d(segs: &[Seg], precision: u8, out: &mut String) {
	let precision = usize::from(precision);
	for &seg in segs {
		let (command, points, count) = match seg {
			Seg::Move(p) => ('M', [p, Vec2::ZERO, Vec2::ZERO], 1),
			Seg::Line(p) => ('L', [p, Vec2::ZERO, Vec2::ZERO], 1),
			Seg::Quad(a, p) => ('Q', [a, p, Vec2::ZERO], 2),
			Seg::Cubic(a, b, p) => ('C', [a, b, p], 3),
			Seg::Close => ('Z', [Vec2::ZERO; 3], 0),
		};
		out.push(command);
		let mut coordinates = points[..count].iter().flat_map(|p| [p.x, p.y]);
		if let Some(first) = coordinates.next() {
			write_coordinate(first, precision, out);
			for value in coordinates {
				out.push(' ');
				write_coordinate(value, precision, out);
			}
		}
	}
}

fn marker_vertices(segs: &[Seg]) -> Vec<MarkerVertex> {
	let mut out = Vec::with_capacity(segs.len());
	let mut remaining = segs;
	let mut first = Vec2::ZERO;
	while !remaining.is_empty() {
		if let [Seg::Move(point), rest @ ..] = remaining {
			first = *point;
			remaining = rest;
		}
		let end = remaining
			.iter()
			.position(|seg| matches!(seg, Seg::Move(_) | Seg::Close));
		let closed = end.is_some_and(|i| remaining[i] == Seg::Close);
		let (subpath, rest) =
			remaining.split_at(end.map_or(remaining.len(), |i| i + usize::from(closed)));
		append_marker_subpath(first, subpath, closed, &mut out);
		remaining = rest;
	}
	if out.len() == 1 {
		out.push(out[0]);
	}
	if let Some(first) = out.first_mut() {
		first.position = MarkerPosition::Start;
	}
	if let Some(last) = out.last_mut() {
		last.position = MarkerPosition::End;
	}
	out
}

fn flatten(segs: &[Seg], tolerance: f32, out: &mut Polylines) {
	out.points.clear();
	out.ranges.clear();
	let tol = tolerance.max(1e-4);
	let mut start = 0;
	let mut cur = Vec2::ZERO;
	let mut first = Vec2::ZERO;
	let mut open = false;
	let finish = |out: &mut Polylines, start: usize, closed: bool| {
		if out.points.len() > start {
			out.ranges.push((start, out.points.len(), closed));
		}
	};
	for seg in segs {
		match *seg {
			Seg::Move(p) => {
				if open {
					finish(out, start, false);
				}
				start = out.points.len();
				out.points.push(p);
				cur = p;
				first = p;
				open = true;
			},
			Seg::Line(p) => {
				out.points.push(p);
				cur = p;
			},
			Seg::Quad(a, p) => {
				let dd = (cur - 2.0 * a + p).length();
				let n = segments((0.25 * dd / tol).sqrt());
				for i in 1..=n {
					out.points.push(quad_at(cur, a, p, step(i, n)));
				}
				cur = p;
			},
			Seg::Cubic(a, b, p) => {
				let dd = (cur - 2.0 * a + b).length().max((a - 2.0 * b + p).length());
				let n = segments((0.75 * dd / tol).sqrt());
				for i in 1..=n {
					out.points.push(cubic_at(cur, a, b, p, step(i, n)));
				}
				cur = p;
			},
			Seg::Close => {
				if open {
					if cur != first {
						out.points.push(first);
					}
					finish(out, start, true);
				}
				// A segment after Z starts a new subpath at the start point.
				start = out.points.len();
				out.points.push(first);
				cur = first;
				open = true;
			},
		}
	}
	if open {
		finish(out, start, false);
	}
	// Drop lone points (a `Z` or `M` without drawing segments after it).
	out.ranges.retain(|&(s, e, _)| e - s > 1);
}

impl Polylines {
	/// The points of subpath `range`.
	pub fn points(&self, range: (usize, usize, bool)) -> &[Vec2] {
		&self.points[range.0..range.1]
	}

	/// Total length of every subpath.
	pub fn length(&self) -> f32 {
		self
			.ranges
			.iter()
			.map(|&r| {
				self
					.points(r)
					.array_windows()
					.map(|&[a, b]| a.distance(b))
					.sum::<f32>()
			})
			.sum()
	}

	/// Whether `p` is inside the filled area (subpaths implicitly closed) with
	/// the nonzero or even-odd rule.
	pub fn contains(&self, p: Vec2, even_odd: bool) -> bool {
		let mut winding = 0i32;
		for &r in &self.ranges {
			let pts = self.points(r);
			let n = pts.len();
			for i in 0..n {
				let a = pts[i];
				let b = pts[(i + 1) % n];
				if (a.y <= p.y) != (b.y <= p.y) {
					let x = a.x + (p.y - a.y) / (b.y - a.y) * (b.x - a.x);
					if x > p.x {
						winding += if b.y > a.y { 1 } else { -1 };
					}
				}
			}
		}
		if even_odd {
			winding % 2 != 0
		} else {
			winding != 0
		}
	}

	/// Distance from `p` to the nearest point of any subpath's outline.
	pub fn distance(&self, p: Vec2) -> f32 {
		let mut best = f32::INFINITY;
		for &r in &self.ranges {
			let pts = self.points(r);
			if let [only] = pts {
				best = best.min(only.distance(p));
			}
			for &[a, b] in pts.array_windows() {
				let ab = b - a;
				let len2 = ab.length_squared();
				let t = if len2 > 0.0 {
					((p - a).dot(ab) / len2).clamp(0.0, 1.0)
				} else {
					0.0
				};
				best = best.min((a + ab * t).distance(p));
			}
		}
		best
	}
}

/// Subdivision count for a flattening estimate.
const fn segments(estimate: f32) -> u32 {
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_sign_loss,
		reason = "clamped to 1..=256"
	)]
	let n = estimate.ceil().clamp(1.0, 256.0) as u32;
	n
}

/// Parameter of step `i` of `n`.
fn step(i: u32, n: u32) -> f32 {
	#[expect(clippy::cast_precision_loss, reason = "n <= 256")]
	let t = i as f32 / n as f32;
	t
}

/// Point on a quadratic Bézier.
fn quad_at(p0: Vec2, a: Vec2, p: Vec2, t: f32) -> Vec2 {
	let u = 1.0 - t;
	p0 * (u * u) + a * (2.0 * u * t) + p * (t * t)
}

/// Point on a cubic Bézier.
fn cubic_at(p0: Vec2, a: Vec2, b: Vec2, p: Vec2, t: f32) -> Vec2 {
	let u = 1.0 - t;
	p0 * (u * u * u) + a * (3.0 * u * u * t) + b * (3.0 * u * t * t) + p * (t * t * t)
}

/// Interpolates in double precision for evaluating extrema.
fn lerp(a: f64, b: f64, t: f64) -> f64 {
	a * (1.0 - t) + b * t
}

/// Real roots without a scale-dependent epsilon or cancellation in the small
/// root.
fn precise_quadratic_roots(a: f64, b: f64, c: f64) -> [Option<f64>; 2] {
	if a == 0.0 {
		return [(b != 0.0).then_some(-c / b), None];
	}
	let disc = b * b - 4.0 * a * c;
	if disc <= 0.0 {
		return [(disc == 0.0).then_some(-0.5 * b / a), None];
	}
	let q = -0.5 * (b + disc.sqrt().copysign(b));
	[Some(q / a), Some(c / q)]
}

fn write_coordinate(value: f32, precision: usize, out: &mut String) {
	let start = out.len();
	write!(out, "{value:.precision$}").expect("writing to a String cannot fail");
	let number = &out[start..];
	let number = if precision != 0 && value.is_finite() {
		number.trim_end_matches('0').trim_end_matches('.')
	} else {
		number
	};
	if number == "-0" {
		out.truncate(start);
		out.push('0');
	} else {
		out.truncate(start + number.len());
	}
}

fn append_marker_subpath(first: Vec2, segments: &[Seg], closed: bool, out: &mut Vec<MarkerVertex>) {
	let base = out.len();
	let mut point = first;
	let mut first_start = None;
	let mut previous_end = None;
	let mut zeros = 0;
	for &seg in segments {
		let (end, directions) = match seg {
			Seg::Line(p) => (p, line_directions(point, p)),
			Seg::Quad(a, p) => (p, curve_directions(point, &[a], p)),
			Seg::Cubic(a, b, p) => (p, curve_directions(point, &[a, b], p)),
			Seg::Close => (first, line_directions(point, first)),
			Seg::Move(_) => unreachable!("subpath traversal excludes moveto"),
		};
		if let Some((start, end)) = directions {
			let incoming = previous_end.unwrap_or(start);
			if zeros == 0 {
				out.push(marker(point, bisect(incoming, start)));
			} else {
				// A zero segment borrows its start direction from the preceding
				// nonzero segment and its end direction from the following one.
				out.push(marker(point, incoming));
				out.extend(repeat_n(marker(point, bisect(incoming, start)), zeros - 1));
				out.push(marker(point, start));
				zeros = 0;
			}
			first_start.get_or_insert(start);
			previous_end = Some(end);
		} else {
			zeros += 1;
		}
		point = end;
	}
	let end = previous_end.unwrap_or(0.0);
	out.extend(repeat_n(marker(point, end), zeros));
	let last = if closed {
		let seam = bisect(end, first_start.unwrap_or(end));
		out[base].angle_rad = seam as f32;
		seam
	} else {
		end
	};
	out.push(marker(point, last));
}

const fn marker(point: Vec2, angle: f64) -> MarkerVertex {
	MarkerVertex { point, angle_rad: angle as f32, position: MarkerPosition::Mid }
}

fn line_directions(from: Vec2, to: Vec2) -> Option<(f64, f64)> {
	(from != to).then(|| {
		let angle = direction(from, to);
		(angle, angle)
	})
}

fn curve_directions(from: Vec2, controls: &[Vec2], to: Vec2) -> Option<(f64, f64)> {
	let first = controls.iter().copied().find(|&p| p != from).unwrap_or(to);
	(from != first).then(|| {
		let last = controls
			.iter()
			.rev()
			.copied()
			.find(|&p| p != to)
			.unwrap_or(from);
		(direction(from, first), direction(last, to))
	})
}

fn direction(from: Vec2, to: Vec2) -> f64 {
	let x = f64::from(to.x) - f64::from(from.x);
	let y = f64::from(to.y) - f64::from(from.y);
	(y + 0.0).atan2(x)
}

fn bisect(incoming: f64, outgoing: f64) -> f64 {
	let mid = f64::midpoint(incoming, outgoing);
	// Average along the shorter arc, including an exact reversal where
	// adding two normalized tangents would give an undefined direction.
	if (incoming - outgoing).abs() > PI {
		if mid > 0.0 { mid - PI } else { mid + PI }
	} else {
		mid
	}
}

const F32_MANTISSA_LIMIT: u32 = 1 << f32::MANTISSA_DIGITS;

// Each power is exact: even at 10^10 its odd factor (5^10) fits in 24 bits.
const F32_POW10: [f32; 11] = [1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

#[derive(Clone, Copy)]
struct ScanCursor<'a> {
	bytes: &'a [u8],
	i:     usize,
	byte:  u8,
}

impl<'a> ScanCursor<'a> {
	fn new(bytes: &'a [u8], i: usize) -> Self {
		// NUL, like end of input, never belongs to a number or separator.
		Self { bytes, i, byte: bytes.get(i).copied().unwrap_or_default() }
	}

	fn advance(&mut self) {
		*self = Self::new(self.bytes, self.i + 1);
	}

	fn skip_ws(&mut self) {
		while self.byte.is_ascii_whitespace() {
			self.advance();
		}
	}

	fn skip_sep(&mut self) {
		self.skip_ws();
		if self.byte == b',' {
			self.advance();
			self.skip_ws();
		}
	}

	fn sign(&mut self) -> bool {
		let negative = self.byte == b'-';
		if negative || self.byte == b'+' {
			self.advance();
		}
		negative
	}

	#[inline]
	fn digits(&mut self, mut value: u32) -> u32 {
		while value < F32_MANTISSA_LIMIT {
			let digit = u32::from(self.byte).wrapping_sub(u32::from(b'0'));
			if digit > 9 {
				return value;
			}
			value = value * 10 + digit;
			self.advance();
		}
		// Once too large for the exact conversion, just find the token end.
		while self.byte.is_ascii_digit() {
			self.advance();
		}
		value
	}
}

fn small_decimal(mantissa: u32, exponent: u32, exp_negative: bool, fraction: usize) -> Option<f32> {
	// Leave huge explicit exponents to the standard parser, even when a long
	// fraction could cancel them out.
	if mantissa >= F32_MANTISSA_LIMIT || exponent >= 1000 {
		return None;
	}
	let exponent = if exp_negative {
		-(exponent as i32)
	} else {
		exponent as i32
	};
	let exponent = exponent.checked_sub(i32::try_from(fraction).ok()?)?;
	let &power = F32_POW10.get(exponent.unsigned_abs() as usize)?;
	let mantissa = mantissa as f32;
	// Both operands are exact, so the single operation rounds the decimal
	// directly.
	Some(match exponent.cmp(&0) {
		Ordering::Less => mantissa / power,
		Ordering::Greater => mantissa * power,
		Ordering::Equal => mantissa,
	})
}

/// Numbers, flags and separators of SVG micro-syntaxes (path data, lists).
pub struct Scanner<'a> {
	/// Input bytes.
	pub b: &'a [u8],
	/// Read position.
	pub i: usize,
}

impl Scanner<'_> {
	/// Skips white space.
	pub fn skip_ws(&mut self) {
		let mut cursor = ScanCursor::new(self.b, self.i);
		cursor.skip_ws();
		self.i = cursor.i;
	}

	/// Skips white space and at most one comma.
	pub fn skip_sep(&mut self) {
		let mut cursor = ScanCursor::new(self.b, self.i);
		cursor.skip_sep();
		self.i = cursor.i;
	}

	/// One number (`-1.5e3`, `.5`, `+2`), then a separator.
	pub fn number(&mut self) -> Option<f32> {
		let mut cursor = ScanCursor::new(self.b, self.i);
		cursor.skip_ws();
		let start = cursor.i;
		let negative = cursor.sign();
		let int_start = cursor.i;
		let mut mantissa = cursor.digits(0);
		let has_int = cursor.i != int_start;
		let fraction = if cursor.byte == b'.' {
			cursor.advance();
			let frac_start = cursor.i;
			mantissa = cursor.digits(mantissa);
			cursor.i - frac_start
		} else {
			0
		};
		if !has_int && fraction == 0 {
			self.i = start;
			return None;
		}
		let mut exponent = 0;
		let mut exp_negative = false;
		if matches!(cursor.byte, b'e' | b'E') {
			let mut exp = cursor;
			exp.advance();
			exp_negative = exp.sign();
			let exp_start = exp.i;
			exponent = exp.digits(0);
			if exp.i != exp_start {
				cursor = exp;
			}
		}
		let v = if let Some(v) = small_decimal(mantissa, exponent, exp_negative, fraction) {
			if negative { -v } else { v }
		} else {
			// If conversion fails, only the leading whitespace was consumed.
			self.i = start;
			// Scanner accepts arbitrary bytes, but the token just scanned is
			// ASCII.
			from_utf8(&cursor.bytes[start..cursor.i])
				.ok()?
				.parse::<f32>()
				.ok()?
		};
		cursor.skip_sep();
		self.i = cursor.i;
		v.is_finite().then_some(v)
	}

	/// An `x y` pair.
	pub fn point(&mut self) -> Option<Vec2> {
		Some(Vec2::new(self.number()?, self.number()?))
	}

	/// An arc flag (`0`/`1`, may be followed directly by the next number).
	pub fn flag(&mut self) -> Option<bool> {
		self.skip_ws();
		let v = match self.b.get(self.i)? {
			b'0' => false,
			b'1' => true,
			_ => return None,
		};
		self.i += 1;
		self.skip_sep();
		Some(v)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parse(d: &str) -> Vec<Seg> {
		let mut p = PathBuilder::default();
		p.parse(d);
		p.segs
	}

	#[test]
	fn relative_commands_and_implicit_lineto() {
		let v = Vec2::new;
		assert_eq!(parse("m10 20 5 5h-3v2z l1-1"), vec![
			Seg::Move(v(10.0, 20.0)),
			Seg::Line(v(15.0, 25.0)),
			Seg::Line(v(12.0, 25.0)),
			Seg::Line(v(12.0, 27.0)),
			Seg::Close,
			Seg::Line(v(11.0, 19.0)),
		]);
	}

	#[test]
	fn smooth_curves_reflect_previous_control() {
		let v = Vec2::new;
		let segs = parse("M0 0C0 10 10 10 10 0S20-10 20 0Q25 5 30 0T40 0");
		assert_eq!(segs[2], Seg::Cubic(v(10.0, -10.0), v(20.0, -10.0), v(20.0, 0.0)));
		assert_eq!(segs[4], Seg::Quad(v(35.0, -5.0), v(40.0, 0.0)));
	}

	fn assert_number_bits(input: &str, token: &str, consumed: usize) {
		let mut s = Scanner { b: input.as_bytes(), i: 0 };
		let expected = token.parse::<f32>().ok().filter(|v| v.is_finite());
		assert_eq!(s.number().map(f32::to_bits), expected.map(f32::to_bits), "{input}");
		assert_eq!(s.i, consumed, "{input}");
	}

	#[test]
	fn number_bits_match_standard_parser_at_boundaries() {
		for token in [
			"0",
			"-0",
			"+0",
			"-.0",
			"7.",
			"+.5",
			"-12.345",
			"16777215",
			"16777216",
			"16777217",
			"1677721.5",
			"1677721.6",
			"1677721609.125",
			"16777215e10",
			"16777215e-10",
			"16777215e11",
			"16777215e-11",
			"1.25E+12",
			"00001e-00002",
			"000000000000000000000000000042",
			"0.123456789012345678901234567890",
			"1.000000059604644775390625",
			"3.4028235e38",
			"3.4028236e38",
			"1.17549435e-38",
			"1.40129846e-45",
			"-1e-46",
			"-0e99999999999999999999999999999",
			"1e99999999999999999999999999999",
			"-1e-99999999999999999999999999999",
		] {
			assert_number_bits(token, token, token.len());
		}
		for (input, token, consumed) in [
			("1e", "1", 1),
			("1E+", "1", 1),
			("-0e-.", "-0", 2),
			("  +1.25e2 \t, -5", "+1.25e2", 13),
			(" .e1", ".", 1),
			(" +", "+", 1),
			(" \t-.\x0c,1", "-.", 2),
			("1,\t,.25", "1", 3),
			("1 \x0b,2", "1", 2),
			("1\tsuffix", "1", 2),
			("1\0,2", "1", 1),
			(" 1e500 , \t,", "1e500", 10),
		] {
			assert_number_bits(input, token, consumed);
		}
	}

	#[test]
	fn number_fallback_stops_before_malformed_exponent_in_byte_input() {
		let mut s = Scanner { b: b"\xff\t-16777216e+\xff", i: 1 };
		assert_eq!(s.number().map(f32::to_bits), Some((-16_777_216.0_f32).to_bits()));
		assert_eq!(s.i, 11);
		assert_eq!(s.number(), None);
		assert_eq!(s.i, 11);
	}

	#[test]
	fn number_bits_match_standard_parser_for_varied_decimals() {
		use std::fmt::Write as _;

		let mut state = 0xd192_ed03_u32;
		let mut next = || {
			state ^= state << 13;
			state ^= state >> 17;
			state ^= state << 5;
			state
		};
		let heads = ["", " ", "\t\r\n\x0c"];
		let tails = [
			("", ""),
			("", "-7"),
			("", "e+."),
			(" ", "e-"),
			(" \t,\n", ",2"),
			("\x0c", "\x0b,"),
			(",", "\0"),
			("", "é2"),
		];
		for i in 0..4096 {
			let (int_width, fraction_width) = match i % 4 {
				0 => (next() % 5 + 1, Some(next() % 6)),
				1 => (next() % 32 + 1, None),
				2 => (0, Some(next() % 32 + 1)),
				_ => (next() % 32 + 1, Some(next() % 32)),
			};
			let sign = ["", "-", "+"][(next() % 3) as usize];
			let mut token = String::from(sign);
			for _ in 0..int_width {
				token.push(char::from(b'0' + (next() % 10) as u8));
			}
			if let Some(width) = fraction_width {
				token.push('.');
				for _ in 0..width {
					token.push(char::from(b'0' + (next() % 10) as u8));
				}
			}
			if next() % 3 != 0 {
				let exp = if i % 4 == 0 {
					(next() % 25) as i32 - 12
				} else {
					(next() % 121) as i32 - 60
				};
				if next() % 2 == 0 {
					write!(token, "e{exp}").unwrap();
				} else {
					write!(token, "E{exp:+}").unwrap();
				}
			}
			let head = heads[next() as usize % heads.len()];
			let (separator, tail) = tails[next() as usize % tails.len()];
			let input = format!("{head}{token}{separator}{tail}");
			assert_number_bits(&input, &token, head.len() + token.len() + separator.len());
		}
	}

	#[test]
	fn compact_numbers_and_arc_flags() {
		let segs = parse("M.5.5L-1e1-2a5 5 0 1010 0");
		assert_eq!(segs[0], Seg::Move(Vec2::new(0.5, 0.5)));
		assert_eq!(segs[1], Seg::Line(Vec2::new(-10.0, -2.0)));
		let Some(Seg::Cubic(.., end)) = segs.last() else {
			panic!("arc becomes cubics: {segs:?}");
		};
		assert!(end.x.abs() < 1e-4 && (end.y + 2.0).abs() < 1e-4, "{end}");
		// A half circle of radius 5 over a chord of 10; sweep 0 runs through
		// decreasing angles, i.e. below the chord in y-down coordinates.
		let mut p = PathBuilder::default();
		p.parse("M-10-2a5 5 0 1010 0");
		let [lo, hi] = p.bounds().unwrap();
		assert!((lo.y + 2.0).abs() < 0.01 && (hi.y - 3.0).abs() < 0.01, "{lo} {hi}");
		assert!((lo.x + 10.0).abs() < 0.01 && hi.x.abs() < 0.01, "{lo} {hi}");
	}

	#[test]
	fn errors_keep_the_valid_prefix() {
		assert_eq!(parse("M1 1 L2 2 L3"), vec![
			Seg::Move(Vec2::new(1.0, 1.0)),
			Seg::Line(Vec2::new(2.0, 2.0))
		]);
		assert!(parse("L1 1").is_empty());
	}

	#[test]
	fn flattened_length_and_containment() {
		let mut p = PathBuilder::default();
		p.ellipse(Vec2::new(0.0, 0.0), 10.0, 10.0);
		let mut out = Polylines::default();
		p.flatten(0.01, &mut out);
		assert!((out.length() - TAU * 10.0).abs() < 0.05, "{}", out.length());
		assert!(out.contains(Vec2::new(3.0, 3.0), false));
		assert!(!out.contains(Vec2::new(9.0, 9.0), false));
		assert!((out.distance(Vec2::new(0.0, 12.0)) - 2.0).abs() < 0.01);
	}

	#[test]
	fn shape_builders_use_svg_geometry() {
		let mut p = PathBuilder::default();
		p.push_ellipse(5.0, -2.0, 3.0, 7.0);
		assert_eq!(p.tight_bounds(), Some(Rect::new(2.0, -9.0, 6.0, 14.0)));
		assert_eq!(p.segs.first(), Some(&Seg::Move(Vec2::new(8.0, -2.0))));
		assert_eq!(p.segs.last(), Some(&Seg::Close));
		p.clear();
		p.push_rect(1.0, 2.0, 8.0, 6.0, 9.0, 8.0);
		assert_eq!(p.tight_bounds(), Some(Rect::new(1.0, 2.0, 8.0, 6.0)));
		assert_eq!(p.segs.first(), Some(&Seg::Move(Vec2::new(5.0, 2.0))));
		assert!(matches!(p.segs[2], Seg::Cubic(.., end) if end == Vec2::new(9.0, 5.0)));
	}

	#[test]
	fn point_lists_keep_only_complete_pairs() {
		let points = PathBuilder::parse_points(" .5,-2e1 +4 5\n6,7 8");
		let v = Vec2::new;
		assert_eq!(points, [v(0.5, -20.0), v(4.0, 5.0), v(6.0, 7.0)]);
		assert_eq!(PathBuilder::parse_points("1,2,,3,4"), [v(1.0, 2.0)]);
		let mut p = PathBuilder::default();
		p.push_polyline(&points, true);
		assert_eq!(p.segs, [
			Seg::Move(points[0]),
			Seg::Line(points[1]),
			Seg::Line(points[2]),
			Seg::Close
		]);
	}

	#[test]
	fn tight_bounds_find_both_cubic_extrema() {
		let p = PathBuilder { segs: parse("M0 0 C1 12 2 -12 3 0") };
		let r = p.tight_bounds().unwrap();
		let peak = 2.0 * 3.0_f32.sqrt();
		assert_eq!((r.x, r.w), (0.0, 3.0));
		assert!((r.y + peak).abs() < 1e-6 && (r.h - 2.0 * peak).abs() < 1e-6, "{r:?}");
	}

	#[test]
	fn tight_bounds_use_the_subpath_start_after_close_and_find_tiny_extrema() {
		let p = PathBuilder { segs: parse("M0 4 L10 0 Z Q0 12 0 0") };
		assert_eq!(p.tight_bounds(), Some(Rect::new(0.0, 0.0, 10.0, 7.2)));
		let p = PathBuilder { segs: parse("M0 0 Q1 1e-10 2 0") };
		assert_eq!(p.tight_bounds(), Some(Rect::new(0.0, 0.0, 2.0, 5e-11)));
	}

	#[test]
	fn path_data_serialization_rounds_and_reparses() {
		let p = PathBuilder { segs: parse("M-0.001 10 L3.50 -2 Q0.5 0 1 4 C1 2 3 4 5 6 Z") };
		let mut d = String::new();
		p.write_d(2, &mut d);
		assert_eq!(d, "M0 10L3.5 -2Q0.5 0 1 4C1 2 3 4 5 6Z");
		let mut rounded = p.segs;
		rounded[0] = Seg::Move(Vec2::new(0.0, 10.0));
		assert_eq!(parse(&d), rounded);
	}

	#[test]
	fn retaining_and_emitting_preserves_contours_and_curves() {
		let p = PathBuilder { segs: parse("M1 2L3 4Q5 6 7 8C9 10 11 12 13 14ZM15 16L17 18") };
		let retained = p.finish().unwrap();
		let mut replay = PathBuilder::default();
		retained.emit(&mut replay);
		assert_eq!(replay.finish().unwrap().segs(), p.segs.as_slice());
		assert_eq!(PathBuilder::from(&retained).segs, p.segs);
	}

	#[test]
	fn finish_needs_a_drawing_segment_and_finite_points() {
		let mut p = PathBuilder::default();
		assert!(p.finish().is_none());
		p.move_to(Vec2::ZERO);
		p.close();
		assert!(p.finish().is_none());
		p.line_to(Vec2::ZERO);
		assert!(p.finish().is_some(), "a zero-length line can still have caps");
		p.cubic_to(Vec2::X, Vec2::new(f32::NAN, 1.0), Vec2::Y);
		assert!(p.finish().is_none());
		let _ = p.segs.pop();
		p.move_to(Vec2::new(1.0, f32::INFINITY));
		assert!(p.finish().is_none());
	}

	#[test]
	fn clones_share_outline_identity_and_slots_by_type() {
		let builder = PathBuilder { segs: parse("M0 0L10 0") };
		let a = builder.finish().unwrap();
		let b = a.clone();
		assert_eq!(a.id(), b.id());
		assert_eq!(a, b);
		assert_ne!(a, builder.finish().unwrap());
		assert_eq!(a.slot(|| 17_u32), &17);
		assert_eq!(b.slot(|| 19_u32), &17);
		assert_eq!(b.slot(|| "other type"), &"other type");
		assert_eq!(a.slot(|| "fresh value"), &"other type");
		assert_eq!(a.slot(|| 23_u32), &17);
	}

	#[test]
	fn shape_constructors_close_finite_nonempty_contours() {
		let rect = Rect::new(-2.0, 3.0, 8.0, 10.0);
		let path = PathBuilder::from_rect(rect).unwrap();
		assert_eq!(path.bounds(), rect);
		assert_eq!(path.segs().last(), Some(&Seg::Close));
		assert!(PathBuilder::from_rect(Rect { w: 0.0, ..rect }).is_none());
		assert!(PathBuilder::from_rect(Rect { h: -1.0, ..rect }).is_none());
		assert!(PathBuilder::from_rect(Rect { w: f32::INFINITY, ..rect }).is_none());

		let center = Vec2::new(4.0, 5.0);
		let path = PathBuilder::from_circle(center, 2.0).unwrap();
		assert_eq!(path.bounds(), Rect::new(2.0, 3.0, 4.0, 4.0));
		assert!(
			path.segs()[1..5]
				.iter()
				.all(|seg| matches!(seg, Seg::Cubic(..)))
		);
		assert_eq!(path.segs().last(), Some(&Seg::Close));
		assert!(PathBuilder::from_circle(center, 0.0).is_none());
		assert!(PathBuilder::from_circle(center, f32::NAN).is_none());
		assert!(PathBuilder::from_circle(Vec2::splat(f32::INFINITY), 2.0).is_none());
	}

	#[test]
	fn trimming_a_two_segment_line_uses_total_length() {
		let p = PathBuilder { segs: parse("M0 0L4 0L20 0") }
			.finish()
			.unwrap();
		assert_eq!(p.trimmed(0.5).unwrap().segs(), parse("M0 0L4 0L10 0"));
		assert_eq!(p.trimmed(1.0), Some(p));
	}

	#[test]
	fn trimming_moves_to_each_contour_and_only_closes_completed_contours() {
		let p = PathBuilder { segs: parse("M0 0L10 0M0 5L10 5M20 0L30 0L30 10L20 10Z") }
			.finish()
			.unwrap();
		assert!(p.trimmed(0.0).is_none());
		assert_eq!(p.trimmed(0.25).unwrap().segs().last(), Some(&Seg::Line(Vec2::new(5.0, 5.0))));
		assert!(matches!(p.trimmed(0.9).unwrap().segs().last(),
			Some(Seg::Line(end)) if end.distance(Vec2::new(20.0, 6.0)) < 1e-4));
		assert_eq!(p.trimmed(1.0).unwrap().segs().last(), Some(&Seg::Close));

		let curve = PathBuilder { segs: parse("M0 0C2 0 9 0 10 0") }
			.finish()
			.unwrap();
		assert!(matches!(curve.trimmed(0.5).unwrap().segs().last(),
			Some(Seg::Cubic(.., end)) if end.distance(Vec2::new(5.0, 0.0)) < 0.1));
	}

	#[test]
	fn marker_tangents_fall_back_through_coincident_controls_and_zero_segments() {
		use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

		let p = PathBuilder { segs: parse("M2 3L2 3C2 3 2 5 2 5Q2 5 5 5L5 5") };
		let marks = p.marker_vertices();
		assert_eq!(marks.len(), 5);
		assert_eq!(marks[0].position, MarkerPosition::Start);
		assert_eq!(marks[4].position, MarkerPosition::End);
		assert_eq!(marks[0].point, marks[1].point);
		assert_eq!(marks[3].point, marks[4].point);
		for (mark, expected) in marks
			.iter()
			.zip([FRAC_PI_2, FRAC_PI_2, FRAC_PI_4, 0.0, 0.0])
		{
			assert!((mark.angle_rad - expected).abs() < 1e-6, "{mark:?}");
		}
	}

	#[test]
	fn marker_seam_bisects_at_both_closed_vertices_and_positions_are_path_wide() {
		use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

		let p = PathBuilder { segs: parse("M0 0L4 0L0 3Z M10 10L10 12") };
		let marks = p.marker_vertices();
		assert_eq!(marks.len(), 6);
		assert_eq!(marks[0].position, MarkerPosition::Start);
		assert_eq!(marks[5].position, MarkerPosition::End);
		assert!(
			marks[1..5]
				.iter()
				.all(|m| m.position == MarkerPosition::Mid)
		);
		assert_eq!(marks[0].point, marks[3].point);
		assert!((marks[0].angle_rad + FRAC_PI_4).abs() < 1e-6);
		assert_eq!(marks[0].angle_rad, marks[3].angle_rad);
		assert!((marks[4].angle_rad - FRAC_PI_2).abs() < 1e-6);
	}

	#[test]
	fn consecutive_zero_segments_do_not_erase_marker_vertices() {
		use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

		let p = PathBuilder { segs: parse("M0 0L1 0L1 0L1 0L1 1") };
		let marks = p.marker_vertices();
		assert_eq!(marks.len(), 5);
		for (mark, angle) in marks[1..4].iter().zip([0.0, FRAC_PI_4, FRAC_PI_2]) {
			assert_eq!(mark.point, Vec2::X);
			assert!((mark.angle_rad - angle).abs() < 1e-6, "{mark:?}");
		}
	}
}
