//! The per-kind implementations behind the module's public functions.

use stencil_math::{DAffine2, DSize, DVec2};

use super::{
	Blend, Cap, DRect, HIGHLIGHTER_ALPHA, Hit, Outline, Paint, Part, Path,
	arrow::{self, HeadShape, route_line},
	flatten::{
		Cover, Polyline, Region, flatten, polygon_contains, ray_exit, segment_segment_distance,
	},
	sketch::{self, Rng},
};
use crate::{
	ink,
	model::{Bind, Color, Curve, FillStyle, Form, Kind, Look, Pen, Shape, Stroke, Swatch},
};

/// Flattening tolerance of outlines used for hit tests and bindings.
const TOLERANCE: f64 = 0.1;
/// The air between a bound arrow end and its shape's outline, beyond half
/// of both strokes (page units).
const BIND_GAP: f64 = 4.0;
/// The share of a shape's geometry (by length) a lasso must hold to
/// capture it.
const ENCLOSED: f64 = 0.6;
/// Bézier circle constant.
const KAPPA: f64 = 0.552_284_749_830_793_4;
/// Segments of the ellipse polygon hachure fills clip to.
const ELLIPSE_HACHURE_SEGMENTS: usize = 48;
/// A hexagon's points reach in this share of its width, at most…
const HEXAGON_POINT: f64 = 0.25;
/// …or this share of its height (`tan 30°`: regular, and as pointed when
/// wider).
const HEXAGON_POINT_MAX: f64 = 0.29;
/// A parallelogram's lean, as a share of its shorter side.
const PARALLELOGRAM_LEAN: f64 = 0.35;
/// A cylinder's cap: half its height is this share of the width, at most…
const CYLINDER_CAP: f64 = 0.15;
/// …or this share of the whole height.
const CYLINDER_CAP_MAX: f64 = 0.2;
/// A brace's curls and the run into its point, as a share of its height,
/// at most…
const BRACE_CURL: f64 = 0.12;
/// …or this share of its depth.
const BRACE_CURL_MAX: f64 = 0.75;
/// A five-pointed star's inner radius over its outer one (regular).
const STAR_INNER: f64 = 0.381_966_011_250_105_2;
/// Samples per half ellipse of a cylinder's polygon.
const CYLINDER_ARC_SEGMENTS: usize = 24;

/// `magnitude` with the sign of `like` (mirrored forms keep their shape).
fn signed(magnitude: f64, like: f64) -> f64 {
	if like < 0.0 { -magnitude } else { magnitude }
}

/// How far a hexagon's points reach in from the sides of a `w`×`h` box.
fn hexagon_point(w: f64, h: f64) -> f64 {
	signed((HEXAGON_POINT * w.abs()).min(HEXAGON_POINT_MAX * h.abs()), w)
}

/// How far a parallelogram's top is shifted right of its bottom.
fn parallelogram_lean(w: f64, h: f64) -> f64 {
	signed(PARALLELOGRAM_LEAN * w.abs().min(h.abs()), w)
}

/// Half the height of a cylinder's cap ellipse.
fn cylinder_cap(w: f64, h: f64) -> f64 {
	signed((CYLINDER_CAP * w.abs()).min(CYLINDER_CAP_MAX * h.abs()), h)
}

/// The star's ten vertices (outer, inner, …, from the top point clockwise)
/// stretched over the `w`×`h` box.
fn star_vertices(w: f64, h: f64) -> Vec<DVec2> {
	let (half_w, top) = ((0.1 * std::f64::consts::PI).cos(), 1.0);
	let height = top + (0.2 * std::f64::consts::PI).cos();
	(0..10)
		.map(|i| {
			let r = if i % 2 == 0 { 1.0 } else { STAR_INNER };
			let angle = -std::f64::consts::FRAC_PI_2 + f64::from(i) * std::f64::consts::PI / 5.0;
			let p = DVec2::from_angle(angle) * r;
			(p + DVec2::new(half_w, top)) / DVec2::new(2.0 * half_w, height) * DVec2::new(w, h)
		})
		.collect()
}

/// Appends the half of the ellipse about `c` with radii `r` from its left
/// end to its right one (right to left when `reverse`), over the top
/// (`upper`) or under the bottom; a negative radius mirrors it.
fn half_ellipse(path: &mut Path, c: DVec2, r: DVec2, upper: bool, reverse: bool) {
	let k = r * KAPPA;
	let ry = if upper { -r.y } else { r.y };
	let ky = if upper { -k.y } else { k.y };
	let (from, to) = if reverse { (r.x, -r.x) } else { (-r.x, r.x) };
	let (kf, kt) = if reverse { (k.x, -k.x) } else { (-k.x, k.x) };
	path
		.cubic_to(c + DVec2::new(from, ky), c + DVec2::new(kf, ry), c + DVec2::new(0.0, ry))
		.cubic_to(c + DVec2::new(kt, ry), c + DVec2::new(to, ky), c + DVec2::new(to, 0.0));
}

/// The ellipse inscribed in the box from `a` to `b`, as four cubics.
pub(super) fn ellipse_path(a: DVec2, b: DVec2) -> Path {
	let c = (a + b) * 0.5;
	let r = (b - a) * 0.5;
	let k = r * KAPPA;
	let mut path = Path::default();
	path
		.move_to(c + r.with_y(0.0))
		.cubic_to(c + DVec2::new(r.x, k.y), c + DVec2::new(k.x, r.y), c + r.with_x(0.0))
		.cubic_to(c + DVec2::new(-k.x, r.y), c + DVec2::new(-r.x, k.y), c - r.with_y(0.0))
		.cubic_to(c - DVec2::new(r.x, k.y), c - DVec2::new(k.x, r.y), c - r.with_x(0.0))
		.cubic_to(c + DVec2::new(k.x, -r.y), c + DVec2::new(r.x, -k.y), c + r.with_y(0.0))
		.close();
	path
}

/// The vertices of a straight-sided form in its `w`×`h` box.
fn form_vertices(form: Form, w: f64, h: f64) -> Vec<DVec2> {
	match form {
		Form::Rect | Form::Note => {
			vec![DVec2::ZERO, DVec2::new(w, 0.0), DVec2::new(w, h), DVec2::new(0.0, h)]
		},
		Form::Diamond => vec![
			DVec2::new(w * 0.5, 0.0),
			DVec2::new(w, h * 0.5),
			DVec2::new(w * 0.5, h),
			DVec2::new(0.0, h * 0.5),
		],
		Form::Triangle => vec![DVec2::new(w * 0.5, 0.0), DVec2::new(w, h), DVec2::new(0.0, h)],
		Form::Ellipse => (0..ELLIPSE_HACHURE_SEGMENTS)
			.map(|i| {
				let t = i as f64 / ELLIPSE_HACHURE_SEGMENTS as f64 * std::f64::consts::TAU;
				DVec2::new(w * 0.5 * (1.0 + t.cos()), h * 0.5 * (1.0 + t.sin()))
			})
			.collect(),
		Form::Hexagon => {
			let q = hexagon_point(w, h);
			vec![
				DVec2::new(q, 0.0),
				DVec2::new(w - q, 0.0),
				DVec2::new(w, h * 0.5),
				DVec2::new(w - q, h),
				DVec2::new(q, h),
				DVec2::new(0.0, h * 0.5),
			]
		},
		Form::Parallelogram => {
			let s = parallelogram_lean(w, h);
			vec![DVec2::new(s, 0.0), DVec2::new(w, 0.0), DVec2::new(w - s, h), DVec2::new(0.0, h)]
		},
		Form::Star => star_vertices(w, h),
		Form::Cylinder => {
			let e = cylinder_cap(w, h);
			let n = CYLINDER_ARC_SEGMENTS;
			let arc = |cy: f64, from: f64, i: usize| {
				let t = from + i as f64 / n as f64 * std::f64::consts::PI;
				DVec2::new(w * 0.5 * (1.0 + t.cos()), cy + e * t.sin())
			};
			// The cap's back half left to right, the bottom's front half
			// right to left.
			(0..=n)
				.map(|i| arc(e, std::f64::consts::PI, i))
				.chain((0..=n).map(|i| arc(h - e, 0.0, i)))
				.collect()
		},
		Form::Bracket => vec![DVec2::new(w, 0.0), DVec2::ZERO, DVec2::new(0.0, h), DVec2::new(w, h)],
		Form::Brace | Form::Pill => {
			flatten(&form_path(form, w, h), 0.25)
				.into_iter()
				.next()
				.unwrap_or_default()
				.points
		},
	}
}

/// The `w`×`h` box with its corners rounded by `radius` (at most half the
/// shorter side; a mirrored box mirrors them), clockwise from the top
/// edge's start.
#[must_use]
pub(super) fn rounded_path(w: f64, h: f64, radius: f64) -> Path {
	let r = radius.clamp(0.0, 0.5 * w.abs().min(h.abs()));
	let (rx, ry) = (signed(r, w), signed(r, h));
	let (kx, ky) = (rx * (1.0 - KAPPA), ry * (1.0 - KAPPA));
	let at = DVec2::new;
	let mut path = Path::default();
	path
		.move_to(at(rx, 0.0))
		.line_to(at(w - rx, 0.0))
		.cubic_to(at(w - kx, 0.0), at(w, ky), at(w, ry))
		.line_to(at(w, h - ry))
		.cubic_to(at(w, h - ky), at(w - kx, h), at(w - rx, h))
		.line_to(at(rx, h))
		.cubic_to(at(kx, h), at(0.0, h - ky), at(0.0, h - ry))
		.line_to(at(0.0, ry))
		.cubic_to(at(0.0, ky), at(kx, 0.0), at(rx, 0.0))
		.close();
	path
}

/// A form's clean outline path: closed, except for the open forms.
fn form_path(form: Form, w: f64, h: f64) -> Path {
	match form {
		Form::Ellipse => ellipse_path(DVec2::ZERO, DVec2::new(w, h)),
		Form::Pill => rounded_path(w, h, 0.5 * w.abs().min(h.abs())),
		Form::Cylinder => {
			let e = cylinder_cap(w, h);
			let r = DVec2::new(w * 0.5, e);
			let mut path = Path::default();
			path.move_to(DVec2::new(0.0, e));
			half_ellipse(&mut path, DVec2::new(w * 0.5, e), r, true, false);
			path.line_to(DVec2::new(w, h - e));
			half_ellipse(&mut path, DVec2::new(w * 0.5, h - e), r, false, true);
			path.close();
			path
		},
		Form::Brace => {
			let c = signed((BRACE_CURL * h.abs()).min(BRACE_CURL_MAX * w.abs()), h);
			let (mid, spine) = (h * 0.5, w * 0.5);
			let at = DVec2::new;
			let mut path = Path::default();
			path
				.move_to(at(w, 0.0))
				.quad_to(at(spine, 0.0), at(spine, c))
				.line_to(at(spine, mid - c))
				.quad_to(at(spine, mid), at(0.0, mid))
				.quad_to(at(spine, mid), at(spine, mid + c))
				.line_to(at(spine, h - c))
				.quad_to(at(spine, h), at(w, h));
			path
		},
		_ => Path::polyline(&form_vertices(form, w, h), !form.is_open()),
	}
}

/// The stroke a form draws besides its outline: a cylinder cap's front
/// half.
fn form_rim(form: Form, w: f64, h: f64) -> Option<Path> {
	(form == Form::Cylinder).then(|| {
		let e = cylinder_cap(w, h);
		let mut path = Path::default();
		path.move_to(DVec2::new(0.0, e));
		half_ellipse(&mut path, DVec2::new(w * 0.5, e), DVec2::new(w * 0.5, e), false, false);
		path
	})
}

/// A form's painted geometry as flattened contours, local to its `w`×`h`
/// box: the outline (open for the open forms), then a cylinder's rim.
#[must_use]
pub(super) fn form_contours(form: Form, w: f64, h: f64) -> Vec<Polyline> {
	let mut contours = flatten(&form_path(form, w, h), TOLERANCE);
	if let Some(rim) = form_rim(form, w, h) {
		contours.extend(flatten(&rim, TOLERANCE));
	}
	contours
}

/// A curve's path: a segment through two anchors, a quadratic through
/// three, Catmull-Rom through more (periodic when closed).
pub(super) fn curve_path(curve: &Curve) -> Path {
	let p = &curve.points;
	let mut path = match p.len() {
		0..=2 => Path::polyline(p, false),
		3 => {
			let mut path = Path::default();
			path.move_to(p[0]).quad_to(p[1], p[2]);
			path
		},
		_ => return arrow::catmull_rom(p, curve.closed),
	};
	if curve.closed && p.len() >= 3 {
		path.close();
	}
	path
}

/// The vertices the sketch generator follows along a path: quadratics at
/// 24 samples and cubics at 16, as the old engines sampled curves; a closed
/// contour ends on its first vertex.
fn sample(path: &Path) -> Vec<DVec2> {
	let mut out = Vec::new();
	let mut pen = DVec2::ZERO;
	for el in &path.els {
		match *el {
			super::El::Move(p) | super::El::Line(p) => {
				out.push(p);
				pen = p;
			},
			super::El::Quad(c, p) => {
				for i in 1..=24 {
					let t = f64::from(i) / 24.0;
					let u = 1.0 - t;
					out.push(u * u * pen + 2.0 * u * t * c + t * t * p);
				}
				pen = p;
			},
			super::El::Cubic(c1, c2, p) => {
				for i in 1..=16 {
					out.push(super::flatten::cubic_at(pen, c1, c2, p, f64::from(i) / 16.0));
				}
				pen = p;
			},
			super::El::Close => {
				if let Some(&first) = out.first() {
					out.push(first);
				}
			},
		}
	}
	out
}

/// A shape's stroke paint.
const fn stroke_paint(stroke: &Stroke) -> Paint {
	Paint::Stroke { color: stroke.color, width: stroke.width, dash: stroke.dash, cap: Cap::Round }
}

/// Sketch passes as one multi-contour path.
fn passes_path(passes: &[sketch::Stroke]) -> Path {
	let mut path = Path::default();
	for pass in passes {
		path.els.extend(Path::polyline(pass, false).els);
	}
	path
}

/// Hachure fill segments at `angle` as one stroked part.
fn hachure_part(rng: &mut Rng, vertices: &[DVec2], fill: Color, width: f32, angle: f64) -> Part {
	let gap = (f64::from(width) * 4.0).max(4.0);
	let mut path = Path::default();
	for (a, b) in sketch::hachure(rng, vertices, gap, angle) {
		path.move_to(a).line_to(b);
	}
	Part {
		path,
		paint: Paint::Stroke {
			color: fill,
			width: (width * 0.6).max(0.5),
			dash:  crate::model::Dash::Solid,
			cap:   Cap::Round,
		},
	}
}

/// The parts that fill `clean` in `color` and `style`, under the outline.
///
/// The color ([`FillStyle::Solid`]) and the paper ([`FillStyle::Semi`])
/// fill the whole shape in every look, as tldraw's and Excalidraw's solid
/// fills do under their hand-drawn outlines. [`FillStyle::Pattern`] lays
/// lines over a faint tint: crisp hatching, or hand-drawn hachure when
/// sketched (`hand`: the RNG and the vertices the hachure clips to, the
/// outline width).
fn fill_parts(
	parts: &mut Vec<Part>,
	clean: &Path,
	hand: Option<(&mut Rng, &[DVec2], f32)>,
	color: Color,
	style: FillStyle,
) {
	match style {
		FillStyle::Semi => {
			let paper = Color::Swatch(Swatch::PAPER);
			parts.push(Part { path: clean.clone(), paint: Paint::Fill(paper) });
		},
		FillStyle::Solid => parts.push(Part { path: clean.clone(), paint: Paint::Fill(color) }),
		FillStyle::Pattern => {
			parts.push(Part { path: clean.clone(), paint: Paint::Tint(color) });
			parts.push(match hand {
				Some((rng, vertices, width)) => {
					hachure_part(rng, vertices, color, width, sketch::HACHURE_ANGLE)
				},
				None => Part { path: clean.clone(), paint: Paint::Hatch(color) },
			});
		},
	}
}

/// A closed, optionally filled outline: clean as fill + stroke, sketch as
/// hand fill + wobbly passes (outline drawn from the RNG first, as in TS).
fn closed_parts(
	parts: &mut Vec<Part>,
	clean: Path,
	sketch_passes: Option<(Rng, Vec<sketch::Stroke>, Vec<DVec2>)>,
	stroke: &Stroke,
	fill: Option<(Color, FillStyle)>,
) {
	match sketch_passes {
		None => {
			if let Some((color, style)) = fill {
				fill_parts(parts, &clean, None, color, style);
			}
			parts.push(Part { path: clean, paint: stroke_paint(stroke) });
		},
		Some((mut rng, passes, vertices)) => {
			if let Some((color, style)) = fill {
				let hand = Some((&mut rng, vertices.as_slice(), stroke.width));
				fill_parts(parts, &clean, hand, color, style);
			}
			parts.push(Part { path: passes_path(&passes), paint: stroke_paint(stroke) });
		},
	}
}

pub(super) fn frame(shape: &Shape) -> DRect {
	match &shape.kind {
		Kind::Geo(g) => DRect::from_corners(DVec2::ZERO, DVec2::new(g.w, g.h)),
		Kind::Text(t) => DRect::new(0.0, 0.0, t.w, t.h),
		Kind::Image(i) => DRect::new(0.0, 0.0, i.w, i.h),
		Kind::Line(l) => DRect::from_points(arrow::line_line(l).points).unwrap_or_default(),
		Kind::Arrow(a) => DRect::from_points(route_line(a).points).unwrap_or_default(),
		Kind::Polygon(p) => DRect::from_points(p.points.iter().copied()).unwrap_or_default(),
		Kind::Curve(c) => DRect::from_points(
			flatten(&curve_path(c), TOLERANCE)
				.into_iter()
				.flat_map(|l| l.points),
		)
		.unwrap_or_default(),
		Kind::Ink(i) => ink::bounds(i),
		Kind::Group => DRect::default(),
	}
}

pub(super) fn bounds(shape: &Shape) -> DRect {
	let stroked =
		|rect: DRect, stroke: &Stroke| rect.outset(f64::from(stroke.width) * 0.5 + sketch::MARGIN);
	match &shape.kind {
		Kind::Geo(g) if g.form == Form::Note => frame(shape).outset(super::NOTE_LIFT_REACH),
		Kind::Geo(g) => stroked(frame(shape), &g.stroke),
		Kind::Polygon(p) => stroked(frame(shape), &p.stroke),
		Kind::Curve(c) => stroked(frame(shape), &c.stroke),
		Kind::Line(_) | Kind::Arrow(_) => {
			let (edges, _) = contours(shape);
			let stroke = match &shape.kind {
				Kind::Line(l) => &l.stroke,
				Kind::Arrow(a) => &a.stroke,
				_ => unreachable!(),
			};
			let lines = edges
				.iter()
				.filter(|c| c.edge)
				.flat_map(|c| c.line.points.iter().copied());
			let mut rect = stroked(DRect::from_points(lines).unwrap_or_default(), stroke);
			if let Kind::Arrow(a) = &shape.kind
				&& let Some(label) = arrow::label_box(a)
			{
				rect = rect.union(&label);
			}
			rect
		},
		Kind::Ink(i) => ink::bounds(i),
		Kind::Text(_) | Kind::Image(_) | Kind::Group => frame(shape),
	}
}

pub(super) fn outline(shape: &Shape, look: Look) -> Outline {
	let sketchy = look == Look::Sketch;
	let mut parts = Vec::new();
	let (mut alpha, mut blend) = (1.0, Blend::Normal);
	match &shape.kind {
		// Paper without an outline, clean in every look (its shadows are the
		// renderer's and exporter's: [`super::NOTE_LIFT`]).
		Kind::Geo(g) if g.form == Form::Note => {
			parts
				.push(Part { path: form_path(g.form, g.w, g.h), paint: Paint::Note(g.stroke.color) });
		},
		Kind::Geo(g) => {
			let clean = form_path(g.form, g.w, g.h);
			let rim = form_rim(g.form, g.w, g.h);
			let passes = sketchy.then(|| {
				let mut rng = Rng::new(sketch::seed(shape.id, Some(g.form as u8 as f64)));
				let vertices = form_vertices(g.form, g.w, g.h);
				let mut passes = match g.form {
					Form::Ellipse => sketch::ellipse(&mut rng, g.w, g.h, 1.0),
					Form::Cylinder | Form::Brace | Form::Pill => sketch::path(&mut rng, &clean, 1.0),
					Form::Bracket => sketch::polyline(&mut rng, &vertices, 1.0),
					_ => sketch::polygon(&mut rng, &vertices, 1.0),
				};
				if let Some(rim) = &rim {
					passes.extend(sketch::path(&mut rng, rim, 1.0));
				}
				(rng, passes, vertices)
			});
			let fill = g
				.fill
				.filter(|_| !g.form.is_open())
				.map(|c| (c, g.fill_style));
			let sketched = passes.is_some();
			closed_parts(&mut parts, clean, passes, &g.stroke, fill);
			if let Some(rim) = rim.filter(|_| !sketched) {
				parts.push(Part { path: rim, paint: stroke_paint(&g.stroke) });
			}
		},
		Kind::Polygon(p) => {
			let passes = sketchy.then(|| {
				let mut rng = Rng::new(sketch::seed(shape.id, None));
				let passes = sketch::polygon(&mut rng, &p.points, 1.0);
				(rng, passes, p.points.clone())
			});
			let fill = p.fill.map(|c| (c, p.fill_style));
			closed_parts(&mut parts, Path::polyline(&p.points, true), passes, &p.stroke, fill);
		},
		Kind::Curve(c) => {
			let path = curve_path(c);
			let fill = c
				.fill
				.filter(|_| c.closed && c.points.len() >= 3)
				.map(|color| (color, c.fill_style));
			let passes = sketchy.then(|| {
				let points = sample(&path);
				let mut rng = Rng::new(sketch::seed(shape.id, None));
				let passes = sketch::path(&mut rng, &path, 1.0);
				(rng, passes, points)
			});
			if fill.is_some() || passes.is_some() {
				closed_parts(&mut parts, path, passes, &c.stroke, fill);
			} else {
				parts.push(Part { path, paint: stroke_paint(&c.stroke) });
			}
		},
		Kind::Line(l) => {
			parts.push(open_part(shape, arrow::line_path(l), &l.stroke, sketchy));
			let size = arrow::head_size(&l.heads, l.stroke.width);
			parts.extend(
				arrow::heads(&arrow::line_line(l).points, &l.heads, size)
					.iter()
					.flatten()
					.map(|h| h.part(l.stroke.color, l.stroke.width)),
			);
		},
		Kind::Arrow(a) => {
			let points = route_line(a).points;
			parts.push(open_part(shape, arrow::route(a), &a.stroke, sketchy));
			let size = arrow::head_size(&a.heads, a.stroke.width);
			parts.extend(
				arrow::heads(&points, &a.heads, size)
					.iter()
					.flatten()
					.map(|h| h.part(a.stroke.color, a.stroke.width)),
			);
		},
		Kind::Ink(i) => {
			// A loop's fill lies under the stroke, inside its center line.
			if let (Some(color), Some(ring)) = (i.fill, ink::ring(i)) {
				let clean = Path::polyline(&ring, true);
				let mut rng =
					sketchy.then(|| Rng::new(sketch::seed(shape.id, Some(f64::from(i.size)))));
				let hand = rng
					.as_mut()
					.map(|rng| (rng, ring.as_slice(), (i.size * 0.5).max(0.5)));
				fill_parts(&mut parts, &clean, hand, color, i.fill_style);
			}
			parts.push(Part { path: ink::outline(i), paint: Paint::Fill(i.color) });
			if i.pen == Pen::Highlighter {
				(alpha, blend) = (HIGHLIGHTER_ALPHA, Blend::Multiply);
			}
		},
		Kind::Text(_) | Kind::Image(_) | Kind::Group => {},
	}
	Outline { parts, alpha, blend }
}

/// An open stroke: the clean path, or sketch passes along it.
fn open_part(shape: &Shape, clean: Path, stroke: &Stroke, sketchy: bool) -> Part {
	let path = if sketchy {
		let mut rng = Rng::new(sketch::seed(shape.id, None));
		passes_path(&sketch::path(&mut rng, &clean, 1.0))
	} else {
		clean
	};
	Part { path, paint: stroke_paint(stroke) }
}

/// One contour of a shape's hit geometry.
#[derive(Clone, Debug)]
struct Contour {
	/// The geometry.
	line:   Polyline,
	/// Whether it is painted as a stroke (hits within tolerance + `pad`).
	edge:   bool,
	/// What a point inside a closed contour hits, if anything.
	inside: Option<Hit>,
	/// Whether the eraser erases it from inside too (an ink loop's fill
	/// does not: ink is erased by its stroke).
	rubs:   bool,
}

/// A shape's geometry as hit tests, brushes and the eraser measure it.
///
/// Its contours (an ink stroke's centerline, a form's outline, arrowheads,
/// label chips) are built once from the [`Shape`], so repeated tests reuse
/// them. Built in the shape's local space; [`Skeleton::transformed`] moves it
/// into page space for brushes, which test many shapes against one area.
#[derive(Clone, Debug)]
pub struct Skeleton {
	contours: Vec<Contour>,
	/// Half the painted stroke width around edge contours.
	pad:      f64,
	/// The smallest and largest coordinates of every contour point; `None`
	/// without any.
	extent:   Option<(DVec2, DVec2)>,
}

impl Skeleton {
	/// The geometry of `shape`, local.
	#[must_use]
	pub fn new(shape: &Shape) -> Self {
		let (contours, pad) = contours(shape);
		Self::of(contours, pad)
	}

	/// A skeleton of `contours`, with their extent.
	fn of(contours: Vec<Contour>, pad: f64) -> Self {
		let extent = contours
			.iter()
			.flat_map(|c| &c.line.points)
			.fold(None, |e: Option<(DVec2, DVec2)>, &p| {
				Some(e.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
			});
		Self { contours, pad, extent }
	}

	/// The same geometry under the rigid (rotation and translation)
	/// transform `m`, such as the shape's page transform; stroke padding
	/// keeps its length.
	#[must_use]
	pub fn transformed(&self, m: &DAffine2) -> Self {
		let contours = self
			.contours
			.iter()
			.map(|c| Contour {
				line: Polyline {
					points: c
						.line
						.points
						.iter()
						.map(|&p| m.transform_point2(p))
						.collect(),
					closed: c.line.closed,
				},
				..*c
			})
			.collect();
		Self::of(contours, self.pad)
	}

	/// The box around its contours; `None` when it has none (groups).
	#[must_use]
	pub fn bounds(&self) -> Option<DRect> {
		self.extent.map(|(lo, hi)| DRect::from_corners(lo, hi))
	}

	/// Whether the box from `lo` to `hi` comes within `reach` of the
	/// contours' extent.
	fn near(&self, lo: DVec2, hi: DVec2, reach: f64) -> bool {
		self.extent.is_some_and(|(min, max)| {
			lo.x <= max.x + reach
				&& hi.x >= min.x - reach
				&& lo.y <= max.y + reach
				&& hi.y >= min.y - reach
		})
	}

	/// Whether point `p` hits the shape, with `tolerance` around strokes;
	/// `None` for a miss.
	///
	/// Strokes hit within `tolerance` plus half their width ([`Hit::Edge`]);
	/// ink within `size/2 + tolerance` of its centerline; lines and arrows
	/// along their route and heads (a filled head's inside counts as edge).
	/// The inside hits ([`Hit::Inside`]) only where the old engines counted
	/// it: filled or labelled geos and polygons, filled closed curves, text,
	/// images and arrow label chips. Hollow unlabelled shapes hit on their
	/// edge only.
	#[must_use]
	pub fn hit(&self, p: DVec2, tolerance: f64) -> Option<Hit> {
		if !self.near(p, p, tolerance + self.pad) {
			return None;
		}
		if self
			.contours
			.iter()
			.any(|c| c.edge && c.line.distance(p) <= tolerance + self.pad)
		{
			return Some(Hit::Edge);
		}
		let inside = |hit| {
			self
				.contours
				.iter()
				.any(|c| c.inside == Some(hit) && c.line.closed && polygon_contains(&c.line.points, p))
		};
		if inside(Hit::Edge) {
			return Some(Hit::Edge);
		}
		inside(Hit::Inside).then_some(Hit::Inside)
	}

	/// Whether `p` lies inside one of the closed contours, as if the shape
	/// were filled (arrow ends attach inside hollow shapes).
	#[must_use]
	pub fn within(&self, p: DVec2) -> bool {
		self.near(p, p, 0.0)
			&& self
				.contours
				.iter()
				.any(|c| c.line.closed && polygon_contains(&c.line.points, p))
	}

	/// Whether the geometry touches or lies inside `area` (a marquee or a
	/// lasso, in the same space).
	///
	/// Brush selection asks this: bounding boxes alone do not count. An area
	/// wholly inside a shape touches it only where [`Skeleton::hit`] would
	/// report [`Hit::Inside`] there.
	#[must_use]
	pub fn touches(&self, area: &Region) -> bool {
		let Some(bounds) = self.bounds() else {
			return false;
		};
		match area.cover(bounds) {
			Cover::Inside => return true,
			Cover::Outside => return false,
			Cover::Partly => {},
		}
		let first = area.points()[0];
		self.contours.iter().any(|c| {
			c.line.points.iter().any(|&p| area.contains(p))
				|| c.line.edges().any(|(a, b)| area.crosses(a, b))
				|| (c.inside.is_some() && c.line.closed && polygon_contains(&c.line.points, first))
		})
	}

	/// Whether `area` (a lasso, in the same space) holds most of the
	/// geometry, by length: what a lasso captures, so a loop that merely
	/// crosses a shape leaves it out. A dot weighs one unit.
	#[must_use]
	pub fn enclosed(&self, area: &Region) -> bool {
		let Some(bounds) = self.bounds() else {
			return false;
		};
		match area.cover(bounds) {
			Cover::Inside => return true,
			Cover::Outside => return false,
			Cover::Partly => {},
		}
		let (mut inside, mut total) = (0.0, 0.0);
		let mut cuts = Vec::new();
		for c in &self.contours {
			for (a, b) in c.line.edges() {
				let length = a.distance(b);
				if length < 1e-9 {
					// A dot (one point) weighs a unit.
					inside += f64::from(u8::from(area.contains(a)));
					total += 1.0;
				} else {
					inside += area.inside_length(a, b, &mut cuts);
					total += length;
				}
			}
		}
		total > 0.0 && inside >= ENCLOSED * total
	}

	/// Whether the segment `a`–`b` passes within `radius` of the painted
	/// geometry (the eraser).
	#[must_use]
	pub fn crossed(&self, a: DVec2, b: DVec2, radius: f64) -> bool {
		if !self.near(a.min(b), a.max(b), radius + self.pad) {
			return false;
		}
		self.contours.iter().any(|c| {
			let reach = radius + if c.edge { self.pad } else { 0.0 };
			c.line
				.edges()
				.any(|(p, q)| segment_segment_distance(a, b, p, q) <= reach)
				|| (c.rubs
					&& c.inside.is_some()
					&& c.line.closed
					&& polygon_contains(&c.line.points, a))
		})
	}
}

/// A shape's hit contours and the half stroke width around them.
fn contours(shape: &Shape) -> (Vec<Contour>, f64) {
	let edge =
		|line: Polyline, inside: Option<Hit>| Contour { line, edge: true, inside, rubs: true };
	let solid = |yes: bool| yes.then_some(Hit::Inside);
	let half = |s: &Stroke| f64::from(s.width) * 0.5;
	let heads = |points: &[DVec2], heads, stroke: &Stroke| {
		let size = arrow::head_size(heads, stroke.width);
		arrow::heads(points, heads, size)
			.into_iter()
			.flatten()
			.map(|h| {
				let filled = !matches!(h, HeadShape::Stroked(_));
				edge(h.polyline(), filled.then_some(Hit::Edge))
			})
			.collect::<Vec<_>>()
	};
	let rect = |w, h| Polyline { points: form_vertices(Form::Rect, w, h), closed: true };
	match &shape.kind {
		Kind::Geo(g) => {
			// A note is paper all over, empty or not.
			let inside = solid(
				!g.form.is_open()
					&& (g.fill.is_some() || !g.label.text.is_empty() || g.form == Form::Note),
			);
			let contours = form_contours(g.form, g.w, g.h)
				.into_iter()
				.map(|l| {
					let inside = inside.filter(|_| l.closed);
					edge(l, inside)
				})
				.collect();
			(contours, half(&g.stroke))
		},
		Kind::Polygon(p) => {
			let inside = solid(p.fill.is_some() || !p.label.text.is_empty());
			let line = Polyline { points: p.points.clone(), closed: true };
			(vec![edge(line, inside)], half(&p.stroke))
		},
		Kind::Curve(c) => {
			let inside = solid(c.closed && c.fill.is_some());
			let contours = flatten(&curve_path(c), TOLERANCE)
				.into_iter()
				.map(|l| edge(l, inside))
				.collect();
			(contours, half(&c.stroke))
		},
		Kind::Line(l) => {
			let line = arrow::line_line(l);
			let mut contours = heads(&line.points, &l.heads, &l.stroke);
			contours.push(edge(line, None));
			(contours, half(&l.stroke))
		},
		Kind::Arrow(a) => {
			let line = route_line(a);
			let mut contours = heads(&line.points, &a.heads, &a.stroke);
			contours.push(edge(line, None));
			if let Some(label) = arrow::label_box(a) {
				let line = Polyline { points: label.corners().to_vec(), closed: true };
				contours.push(Contour { line, edge: false, inside: Some(Hit::Inside), rubs: true });
			}
			(contours, half(&a.stroke))
		},
		Kind::Ink(i) => {
			let pad = f64::from(i.size) * 0.5;
			let Some(points) = ink::ring(i) else {
				let line = Polyline { points: ink::centerline(i), closed: false };
				return (vec![edge(line, None)], pad);
			};
			let line = Polyline { points, closed: true };
			let inside = solid(i.fill.is_some());
			(vec![Contour { line, edge: true, inside, rubs: false }], pad)
		},
		Kind::Text(t) => (vec![edge(rect(t.w, t.h), Some(Hit::Inside))], 0.0),
		Kind::Image(i) => (vec![edge(rect(i.w, i.h), Some(Hit::Inside))], 0.0),
		Kind::Group => (Vec::new(), 0.0),
	}
}

pub(super) fn perfect_aspect(form: Form) -> Option<f64> {
	use std::f64::consts::PI;
	match form {
		Form::Rect | Form::Ellipse | Form::Diamond | Form::Note => Some(1.0),
		// Equilateral: as tall as √3/2 of its width.
		Form::Triangle | Form::Hexagon => Some(2.0 / 3.0_f64.sqrt()),
		// A regular star's box: its width over its height.
		Form::Star => Some(2.0 * (0.1 * PI).cos() / (1.0 + (0.2 * PI).cos())),
		Form::Parallelogram | Form::Cylinder | Form::Pill | Form::Bracket | Form::Brace => None,
	}
}

/// Label padding inside a `w`×`h` box: `clamp(min(|w|, |h|)·0.08, 4, 12)`.
fn label_padding(rect: &DRect) -> f64 {
	(rect.w.min(rect.h) * 0.08).clamp(4.0, 12.0)
}

pub(super) fn text_box(shape: &Shape) -> Option<DRect> {
	match &shape.kind {
		Kind::Geo(g) if g.form.is_open() => None,
		Kind::Geo(g) => {
			let (w, h) = (g.w, g.h);
			// The part of the box the outline leaves roomy, as signed local
			// corners (a mirrored form mirrors it).
			let (a, b) = match g.form {
				Form::Hexagon => {
					let q = hexagon_point(w, h) * 0.5;
					(DVec2::new(q, 0.0), DVec2::new(w - q, h))
				},
				Form::Parallelogram => {
					let s = parallelogram_lean(w, h) * 0.5;
					(DVec2::new(s, 0.0), DVec2::new(w - s, h))
				},
				// Over the inner pentagon (0.38 of the width at its widest),
				// from the arms' line (0.38 of the height) down: the points are
				// too thin for text.
				Form::Star => (DVec2::new(w * 0.3, h * 0.38), DVec2::new(w * 0.7, h * 0.72)),
				Form::Cylinder => {
					let e = cylinder_cap(w, h);
					(DVec2::new(0.0, e * 2.0), DVec2::new(w, h - e))
				},
				// Inside the round ends' 45° points.
				Form::Pill => {
					let inset = 0.5 * w.abs().min(h.abs()) * (1.0 - std::f64::consts::FRAC_1_SQRT_2);
					let d = DVec2::new(signed(inset, w), signed(inset, h));
					(d, DVec2::new(w, h) - d)
				},
				_ => (DVec2::ZERO, DVec2::new(w, h)),
			};
			let f = DRect::from_points([a, b]).unwrap_or_default();
			let pad = if g.form == Form::Note {
				NOTE_PADDING.min(f.w.min(f.h) * 0.25)
			} else {
				label_padding(&f)
			};
			let c = f.center();
			let (w, h) = ((f.w - 2.0 * pad).max(0.0), (f.h - 2.0 * pad).max(0.0));
			Some(DRect::from_center_size(c, DSize::new(w, h)))
		},
		Kind::Polygon(p) => {
			let f = frame(shape);
			let f = polygon_label_span(&p.points, &f).unwrap_or(f);
			let pad = label_padding(&f);
			let c = f.center();
			let (w, h) = ((f.w - 2.0 * pad).max(0.0), (f.h - 2.0 * pad).max(0.0));
			Some(DRect::from_center_size(c, DSize::new(w, h)))
		},
		Kind::Text(_) => Some(frame(shape)),
		_ => None,
	}
}

/// The polygon's frame `f` narrowed to what lies inside its sides at a
/// quarter, half and three quarters of its height (a slanted side takes
/// its part of the width); `None` when no width is inside at all three.
fn polygon_label_span(points: &[DVec2], f: &DRect) -> Option<DRect> {
	let span = |t: f64| {
		let y = f.y + f.h * t;
		let n = points.len();
		let xs = (0..n).filter_map(|i| {
			let (a, b) = (points[i], points[(i + 1) % n]);
			((a.y <= y) != (b.y <= y)).then_some(a.x + (y - a.y) / (b.y - a.y) * (b.x - a.x))
		});
		xs.fold(None, |s: Option<(f64, f64)>, x| {
			Some(s.map_or((x, x), |(lo, hi)| (lo.min(x), hi.max(x))))
		})
	};
	let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
	for t in [0.25, 0.5, 0.75] {
		let (l, h) = span(t)?;
		lo = lo.max(l);
		hi = hi.min(h);
	}
	(hi > lo).then(|| DRect::new(lo, f.y, hi - lo, f.h))
}

/// A label box is at least this many font sizes wide.
const LABEL_MIN_EMS: f64 = 2.0;
/// A sticky note's label padding (tldraw's), page units: at most a quarter
/// of its shorter side.
const NOTE_PADDING: f64 = 16.0;
/// A label fits when the box is at most this short of its text (page
/// units).
const LABEL_SLACK: f64 = 0.01;

/// The label text and font size of a shape that wraps a label in its box.
fn label_of(shape: &Shape) -> Option<(&str, f32)> {
	match &shape.kind {
		Kind::Geo(g) if !g.form.is_open() => Some((&g.label.text, g.label.style.size)),
		Kind::Polygon(p) => Some((&p.label.text, p.label.style.size)),
		_ => None,
	}
}

/// The width and height a labelled form keeps in proportion as its label
/// grows it: the forms whose label box is a small part of their box (grown
/// one way only they would stretch thin around it). `None`: it grows down.
fn even_growth(shape: &Shape) -> Option<DSize> {
	match &shape.kind {
		Kind::Geo(g)
			if matches!(
				g.form,
				Form::Ellipse | Form::Diamond | Form::Triangle | Form::Hexagon | Form::Star
			) && g.w.abs() > f64::EPSILON
				&& g.h.abs() > f64::EPSILON =>
		{
			Some(DSize::new(g.w.abs(), g.h.abs()))
		},
		_ => None,
	}
}

/// Grows `shape` by `by` page units along its local `x` (or `y`) axis as
/// drawn: toward the far edge, or about the middle when `centered` (a
/// negative `by` shrinks it back the same way). A mirrored box moves its
/// origin so its drawn edges follow suit; a polygon stretches from its
/// top-left.
fn grow_axis(shape: &mut Shape, x: bool, by: f64, centered: bool) {
	if by == 0.0 {
		return;
	}
	let axis = usize::from(!x);
	let mut shift = DVec2::ZERO;
	match &mut shape.kind {
		Kind::Geo(g) => {
			let size = if x { &mut g.w } else { &mut g.h };
			let back = if centered { by * 0.5 } else { 0.0 };
			if *size < 0.0 {
				*size -= by;
				shift[axis] = by - back;
			} else {
				*size += by;
				shift[axis] = -back;
			}
		},
		Kind::Polygon(p) => {
			let Some(f) = DRect::from_points(p.points.iter().copied()) else {
				return;
			};
			let (lo, span) = if x { (f.x, f.w) } else { (f.y, f.h) };
			if span <= f64::EPSILON {
				return;
			}
			let k = (span + by) / span;
			for q in &mut p.points {
				q[axis] = lo + (q[axis] - lo) * k;
			}
		},
		_ => return,
	}
	let shift = DVec2::from_angle(shape.rotation).rotate(shift);
	shape.x += shift.x;
	shape.y += shift.y;
}

/// Grows `shape` by `by` along one axis; a form that keeps its proportion
/// ([`even_growth`]) grows the other axis to match, widening about its
/// middle and deepening downward.
fn grow(shape: &mut Shape, x: bool, by: f64) {
	match even_growth(shape) {
		Some(size) if x => {
			grow_axis(shape, true, by, true);
			grow_axis(shape, false, by * size.h / size.w, false);
		},
		Some(size) => {
			grow_axis(shape, false, by, false);
			grow_axis(shape, true, by * size.w / size.h, true);
		},
		None => grow_axis(shape, x, by, false),
	}
}

/// Grows the label box along one axis until `need(width)` fits it: secant
/// steps (the label box grows linearly with the shape between the
/// outline's breakpoints), at most a few dozen.
fn grow_label_axis(shape: &mut Shape, x: bool, need: &mut dyn FnMut(f64) -> f64) {
	let extent = |shape: &Shape| text_box(shape).map(|b| if x { b.w } else { b.h });
	let mut slope = 1.0;
	let mut width = f64::NAN;
	let mut wanted = 0.0;
	for _ in 0..32 {
		let Some(area) = text_box(shape) else {
			return;
		};
		if area.w != width {
			width = area.w;
			wanted = need(width);
		}
		let have = if x { area.w } else { area.h };
		let deficit = wanted - have;
		if deficit.is_nan() || deficit <= LABEL_SLACK {
			return;
		}
		let step = deficit / f64::clamp(slope, 0.05, 1.0);
		grow(shape, x, step);
		let Some(after) = extent(shape) else {
			return;
		};
		slope = (after - have) / step;
	}
}

/// A labelled shape's extent along its local axes: its box's `|w|`, `|h|`,
/// a polygon's frame.
fn extent(shape: &Shape) -> DVec2 {
	if let Kind::Geo(g) = &shape.kind {
		DVec2::new(g.w, g.h).abs()
	} else {
		DVec2::from(frame(shape).size())
	}
}

/// What a labelled shape's label added to its extent (`Geo::grown`,
/// `Polygon::grown`), to change.
const fn grown_mut(shape: &mut Shape) -> Option<&mut DVec2> {
	match &mut shape.kind {
		Kind::Geo(g) => Some(&mut g.grown),
		Kind::Polygon(p) => Some(&mut p.grown),
		_ => None,
	}
}

pub(super) fn fit_label(shape: &mut Shape, height: &mut dyn FnMut(f64) -> f64) -> bool {
	let Some((text, size)) = label_of(shape) else {
		return false;
	};
	let empty = text.trim().is_empty();
	let min_w = f64::from(size) * LABEL_MIN_EMS;
	let before = shape.clone();
	let had = extent(shape);
	let grown = grown_mut(shape)
		.map_or(DVec2::ZERO, |g| *g)
		.clamp(DVec2::ZERO, had);
	// Back to the size it was given, undoing each axis as `grow` grew it.
	let centered = even_growth(shape).is_some();
	grow_axis(shape, true, -grown.x, centered);
	grow_axis(shape, false, -grown.y, false);
	let base = had - grown;
	if !empty {
		grow_label_axis(shape, true, &mut |_| min_w);
		grow_label_axis(shape, false, height);
	}
	let grown = extent(shape) - base;
	// What stretching a polygon there and back leaves is rounding.
	let crumb = 1e-9 * base.max_element().max(1.0);
	let grown = DVec2::select(grown.cmple(DVec2::splat(crumb)), DVec2::ZERO, grown);
	if let Some(g) = grown_mut(shape) {
		*g = grown;
	}
	// Undone and redone to the same size: rounding only.
	let same = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0);
	let (now, was) = (extent(shape), extent(&before));
	if same(now.x, was.x) && same(now.y, was.y) && same(shape.x, before.x) && same(shape.y, before.y)
	{
		*shape = before;
		return false;
	}
	*shape != before
}

pub(super) const fn can_bind(shape: &Shape) -> bool {
	match &shape.kind {
		Kind::Geo(g) => !g.form.is_open(),
		Kind::Polygon(_) | Kind::Image(_) => true,
		_ => false,
	}
}

/// The closed outline a binding aims at.
fn bind_outline(shape: &Shape) -> Vec<DVec2> {
	match &shape.kind {
		Kind::Geo(g) => {
			flatten(&form_path(g.form, g.w, g.h), TOLERANCE)
				.into_iter()
				.next()
				.unwrap_or_default()
				.points
		},
		Kind::Polygon(p) => p.points.clone(),
		_ => frame(shape).corners().to_vec(),
	}
}

pub(super) fn anchor_at(target: &Shape, p: DVec2, zoom: f64) -> DVec2 {
	let f = frame(target);
	let zone = (0.15 * f.w.min(f.h)).clamp(4.0, 16.0) / zoom.max(f64::MIN_POSITIVE);
	if p.distance(f.center()) <= zone {
		return DVec2::splat(0.5);
	}
	let axis = |v: f64, lo: f64, size: f64| {
		if size > 0.0 {
			((v - lo) / size).clamp(0.0, 1.0)
		} else {
			0.5
		}
	};
	DVec2::new(axis(p.x, f.x, f.w), axis(p.y, f.y, f.h))
}

pub(super) fn bind_point(target: &Shape, bind: &Bind, toward: DVec2, gap: f64) -> DVec2 {
	let f = frame(target);
	let from = f.origin() + bind.anchor * DVec2::from(f.size());
	if bind.precise {
		return from;
	}
	let length = toward.distance(from);
	let Some(dir) = (toward - from).try_normalize() else {
		return from;
	};
	// Where the way in from `toward` first meets the outline; from inside
	// the shape there is none and the end stays on its anchor.
	let Some(edge) =
		ray_exit(toward, -dir, &bind_outline(target)).filter(|p| p.distance(toward) <= length + 1e-9)
	else {
		return from;
	};
	// Off the outline toward the other end, never past half the way there.
	let room = (toward - edge).dot(dir).max(0.0) * 0.5;
	edge + dir * gap.min(room)
}

pub(super) fn bind_gap(target: &Shape, width: f32) -> f64 {
	let border = match &target.kind {
		Kind::Geo(g) => g.stroke.width,
		Kind::Polygon(p) => p.stroke.width,
		_ => 0.0,
	};
	BIND_GAP + f64::from(border + width) * 0.5
}
