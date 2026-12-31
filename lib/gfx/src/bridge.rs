//! Rounded-box bridges leave the boxes' convex outlines alone. Each side
//! extends the inset box's edge to a concave fillet on the other box.

mod neck;

use stencil_math::Affine2;

use crate::{FillRule, Paint, Path, PathBuilder, Radii, Rect, Scene, Vec2};

/// The axis along which two boxes face one another, in document coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeAxis {
	/// The first box is to the left of the second.
	Horizontal,
	/// The first box is above the second.
	Vertical,
}

/// Retained ink between two facing rounded boxes of the same opaque fill.
/// The contour laps into the facing edges so antialiasing cannot leave a seam.
pub struct BoxBridge {
	path:   Path,
	bounds: Rect,
}

impl BoxBridge {
	/// Bridges `first` to `second` along `axis` when their facing edges are
	/// within `reach` px and their perpendicular spans overlap. Up to 1px of
	/// overlap along the join axis is allowed for independently rounded boxes.
	/// `fillet` is the concave radius; zero makes a square join.
	pub fn new(
		first: (Rect, Radii),
		second: (Rect, Radii),
		axis: BridgeAxis,
		fillet: f32,
		reach: f32,
	) -> Option<Self> {
		if !fillet.is_finite()
			|| !reach.is_finite()
			|| reach < 0.0
			|| [first.0, second.0].into_iter().any(|r| {
				![r.x, r.y, r.right(), r.bottom()]
					.into_iter()
					.all(f32::is_finite)
			}) {
			return None;
		}
		let vertical = axis == BridgeAxis::Vertical;
		let [(a, ar), (b, br)] = [first, second].map(|(r, radii)| {
			let radii = radii.clamped(&r).round_equivalent();
			if vertical {
				(r, [radii.bl, radii.br, radii.tl, radii.tr])
			} else {
				let swap = |v: Vec2| Vec2::new(v.y, v.x);
				(Rect::new(r.y, r.x, r.h, r.w), [radii.tr, radii.br, radii.tl, radii.bl].map(swap))
			}
		});
		let gap = b.y - a.bottom();
		if a.is_empty()
			|| b.is_empty()
			|| !(-1.0..=reach).contains(&gap)
			// Their facing flat runs must at least meet. Otherwise the two
			// sides of the bridge can cross rather than span an edge.
			|| a.x + ar[0].x >= b.right() - br[3].x
			|| b.x + br[2].x >= a.right() - ar[1].x
			|| a.y >= b.y
			|| a.bottom() >= b.bottom()
		{
			return None;
		}
		// Trace the facing edges just inside their own fills. On an overlap,
		// trace at opposite ends of it so the contour never crosses itself.
		let top = a.bottom().min(b.y) - 1.0_f32.min(a.h * 0.25);
		let bottom = b.y.max(a.bottom()) + 1.0_f32.min(b.h * 0.25);
		let r = fillet.max(0.0).min(a.h.min(b.h) * 0.5);
		let left = Side::new([a.x, b.x], top, bottom, ar[0], br[2], r);
		let right = Side::new([-a.right(), -b.right()], top, bottom, ar[1], br[3], r);
		let mut builder = PathBuilder::with_capacity(12);
		let mut min = Vec2::splat(f32::INFINITY);
		let mut max = Vec2::splat(f32::NEG_INFINITY);
		for (right, side) in [(false, left), (true, right)] {
			let mut map = |mut p: Vec2| {
				if right {
					p.x = -p.x;
				}
				if side.flipped {
					p.y = -p.y;
				}
				if !vertical {
					p = Vec2::new(p.y, p.x);
				}
				min = min.min(p);
				max = max.max(p);
				p
			};
			let reverse = side.flipped ^ right;
			for (i, step) in side.steps.into_iter().enumerate() {
				let (from, to, controls) = if reverse {
					let step = side.steps[side.steps.len() - 1 - i];
					(step.to, step.from, step.controls.map(|[a, b]| [b, a]))
				} else {
					(step.from, step.to, step.controls)
				};
				if i == 0 {
					let p = map(from);
					if right {
						builder.line_to(p);
					} else {
						builder.move_to(p);
					}
				}
				let p = map(to);
				if let Some([a, b]) = controls {
					let a = map(a);
					let b = map(b);
					builder.cubic_to(a, b, p);
				} else if from != to {
					builder.line_to(p);
				}
			}
		}
		builder.close();
		Some(Self {
			path:   builder.finish()?,
			bounds: Rect::new(min.x, min.y, max.x - min.x, max.y - min.y),
		})
	}

	/// Conservative ink bounds in the boxes' coordinate space.
	pub const fn bounds(&self) -> Rect {
		self.bounds
	}

	/// Fills the bridge translated by `origin`, without redrawing either box.
	pub fn draw(&self, scene: &mut Scene, origin: Vec2, paint: &Paint) {
		scene.fill_path(&self.path, FillRule::NonZero, Affine2::from_translation(origin), paint);
	}
}

struct Side {
	steps:   [Step; 4],
	flipped: bool,
}

impl Side {
	/// Trace the left side, with the inset box above. Mirroring handles the
	/// right side and the case where the inset box is below instead.
	fn new(x: [f32; 2], top: f32, bottom: f32, a: Vec2, b: Vec2, r: f32) -> Self {
		let (inner, outer, ar, br, flipped) = if x[0] >= x[1] {
			(Vec2::new(x[0], top), Vec2::new(x[1], bottom), a, b, false)
		} else {
			(Vec2::new(x[1], -bottom), Vec2::new(x[0], -top), b, a, true)
		};
		let ar = corner(ar);
		let br = corner(br);
		let c = outer + br;
		let cx = inner.x - r;
		let (contact, fillet) = if br == Vec2::ZERO || cx >= c.x {
			let r = r.min(inner.x - outer.x);
			(
				Step::point(Vec2::new(inner.x - r, outer.y)),
				Step::arc(Vec2::new(inner.x - r, outer.y - r), Vec2::splat(r), Vec2::X, Vec2::Y),
			)
		} else {
			// The disc tangent to the inset side touches the offset ellipse
			// where its center has x = cx. Use the circle's closed form.
			let dir = if br.x == br.y {
				let x = ((cx - c.x) / (br.x + r)).clamp(-1.0, 0.0);
				Vec2::new(x, -(1.0 - x * x).sqrt())
			} else {
				ellipse_contact(c.x - cx, br, r)
			};
			let n = Vec2::new(dir.x * br.y, dir.y * br.x).normalize();
			let q = c + br * dir;
			let center = Vec2::new(cx, q.y + r * n.y);
			(Step::arc(c, br, dir, -Vec2::Y), Step::arc(center, Vec2::splat(r), Vec2::X, -n))
		};
		let cap = Step::arc(inner + Vec2::new(ar.x, -ar.y), ar, Vec2::Y, -Vec2::X);
		Self { steps: [cap, Step::line(cap.to, fillet.from), fillet, contact], flipped }
	}
}

fn corner(r: Vec2) -> Vec2 {
	if r.x > 0.0 && r.y > 0.0 {
		r
	} else {
		Vec2::ZERO
	}
}

fn ellipse_contact(distance: f32, radii: Vec2, r: f32) -> Vec2 {
	let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
	for _ in 0..18 {
		let x = f32::midpoint(lo, hi);
		let normal = Vec2::new(x * radii.y, (1.0 - x * x).sqrt() * radii.x);
		if x * radii.x + r * normal.x / normal.length() < distance {
			lo = x;
		} else {
			hi = x;
		}
	}
	let x = f32::midpoint(lo, hi);
	Vec2::new(-x, -(1.0 - x * x).sqrt())
}

#[derive(Clone, Copy)]
struct Step {
	from:     Vec2,
	to:       Vec2,
	controls: Option<[Vec2; 2]>,
}

impl Step {
	const fn line(from: Vec2, to: Vec2) -> Self {
		Self { from, to, controls: None }
	}

	const fn point(at: Vec2) -> Self {
		Self::line(at, at)
	}

	/// Cubic arc between unit directions at most a quarter turn apart.
	fn arc(center: Vec2, radii: Vec2, a: Vec2, b: Vec2) -> Self {
		let (from, to) = (center + radii * a, center + radii * b);
		if from == to {
			return Self::point(from);
		}
		let dot = a.dot(b);
		let t = (4.0 / 3.0) * (a.x * b.y - a.y * b.x) / (1.0 + dot + (2.0 + 2.0 * dot).sqrt());
		let tangent = |v: Vec2| radii * Vec2::new(-v.y, v.x) * t;
		Self { from, to, controls: Some([from + tangent(a), to - tangent(b)]) }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn covers(bridge: &BoxBridge, x: f32, y: f32) -> bool {
		crate::path::path_edges(&bridge.path, 2.0, None)
			.iter()
			.filter(|[a, b]| (a.y > y) != (b.y > y) && a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y) > x)
			.count()
			% 2
			== 1
	}

	#[test]
	fn neck_has_a_waist_and_tracks_two_independent_contacts() {
		let panel = (Rect::new(0.0, 0.0, 240.0, 80.0), Radii::all(18.0));
		let dock = (Rect::new(0.0, 89.0, 240.0, 44.0), Radii::all(22.0));
		let neck = |centers| BoxBridge::top_neck(panel, dock, centers, 50.0, 22.0, 12.0).unwrap();
		let rest = neck([120.0, 120.0]);
		assert_eq!(rest.bounds(), Rect::new(95.0, 79.0, 50.0, 11.0));
		assert!(covers(&rest, 105.0, 80.25) && covers(&rest, 105.0, 88.75));
		assert!(!covers(&rest, 105.0, 84.5) && covers(&rest, 120.0, 84.5));

		let moving = neck([60.0, 165.0]);
		assert!(covers(&moving, 60.0, 80.25));
		assert!(covers(&moving, 112.5, 84.5));
		assert!(covers(&moving, 165.0, 88.75));
		assert!(!covers(&moving, 60.0, 84.5) && !covers(&moving, 165.0, 84.5));
	}

	#[test]
	fn neck_requires_finite_corner_radii_on_both_boxes() {
		let panel = Rect::new(0.0, 0.0, 240.0, 80.0);
		let dock = Rect::new(0.0, 85.0, 240.0, 40.0);
		let neck = |a, b| BoxBridge::top_neck((panel, a), (dock, b), [120.0; 2], 50.0, 22.0, 12.0);
		let rounded = Radii::all(120.0);
		assert!(covers(&neck(rounded, rounded).unwrap(), 120.0, 82.5));
		for invalid in
			[Radii::all(f32::INFINITY), Radii { tl: Vec2::new(f32::NAN, 8.0), ..rounded }, Radii {
				br: Vec2::new(8.0, f32::NEG_INFINITY),
				..rounded
			}] {
			assert!(neck(invalid, rounded).is_none());
			assert!(neck(rounded, invalid).is_none());
		}
	}

	#[test]
	fn neck_laps_rounded_corners_but_never_reaches_into_the_dock_controls() {
		let dock = (Rect::new(0.0, 89.0, 240.0, 44.0), Radii::all(22.0));
		let panel = (Rect::new(-8.0, 60.0, 45.0, 32.0), Radii::all(18.0));
		let neck = |panel| BoxBridge::top_neck(panel, dock, [12.0, 10.0], 40.0, 22.0, 12.0);
		let embedded = neck(panel).unwrap();
		assert!(covers(&embedded, 24.0, 89.5));
		assert!(!covers(&embedded, 2.0, 89.5));
		assert!(embedded.bounds().bottom() <= dock.0.y + 1.0);
		assert!(neck((panel.0.translate(0.0, -20.0), panel.1)).is_none(), "too high");
		assert!(neck((panel.0.translate(-60.0, 0.0), panel.1)).is_none(), "beside the dock");
	}

	#[test]
	fn flush_sides_are_straight_across_the_gap() {
		let a = (Rect::new(0.0, 0.0, 100.0, 48.0), Radii::all(20.0));
		let b = (Rect::new(0.0, 52.0, 100.0, 48.0), Radii::all(20.0));
		let bridge = BoxBridge::new(a, b, BridgeAxis::Vertical, 16.0, 8.0).unwrap();
		assert!(covers(&bridge, 0.5, 48.5));
		assert!(covers(&bridge, 99.5, 51.5));
		assert!(!covers(&bridge, -0.5, 50.0));
		assert!(!covers(&bridge, 100.5, 50.0));
		assert!(BoxBridge::new(a, b, BridgeAxis::Vertical, 16.0, 3.0).is_none());
	}

	#[test]
	fn a_small_offset_meets_an_elliptical_corner_without_a_bulge() {
		let corner = Vec2::new(18.0, 12.0);
		let radii = Radii {
			tl:       corner,
			tr:       corner,
			br:       corner,
			bl:       corner,
			exponent: 2.0,
		};
		let a = (Rect::new(4.0, 0.0, 92.0, 40.0), radii);
		let b = (Rect::new(0.0, 44.0, 100.0, 40.0), radii);
		let bridge = BoxBridge::new(a, b, BridgeAxis::Vertical, 16.0, 8.0).unwrap();
		assert!(covers(&bridge, 5.0, 44.0));
		assert!(!covers(&bridge, 3.0, 41.0), "the inset edge keeps its line");
		assert!(!covers(&bridge, -0.5, 54.0), "the outer edge does not swell");
	}

	#[test]
	fn inside_and_outside_shoulders_fillet_on_horizontal_joins() {
		let a = (Rect::new(0.0, 0.0, 50.0, 80.0), Radii::all(5.0));
		let b = (Rect::new(54.0, 30.0, 50.0, 80.0), Radii::all(5.0));
		let bridge = BoxBridge::new(a, b, BridgeAxis::Horizontal, 10.0, 8.0).unwrap();
		assert!(covers(&bridge, 51.0, 28.0));
		assert!(covers(&bridge, 53.0, 82.0));
		assert!(!covers(&bridge, 55.0, 20.0));
		assert!(!covers(&bridge, 49.0, 90.0));
	}
}
