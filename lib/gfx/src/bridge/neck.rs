use super::{BoxBridge, PathBuilder, Radii, Rect, Vec2};

impl BoxBridge {
	/// Joins the bottom of `panel` to the top of `dock` at independently moving
	/// x coordinates. `span` is the panel contact's width; the dock contact is
	/// no wider than a square control. Both contacts use the boxes' coordinates.
	/// `fillet` sets the inward turn at the shoulders, `reach` the maximum gap.
	/// A nonfinite corner radius on either box prevents a join.
	pub fn top_neck(
		panel: (Rect, Radii),
		dock: (Rect, Radii),
		centers: [f32; 2],
		span: f32,
		fillet: f32,
		reach: f32,
	) -> Option<Self> {
		let (p, d) = (panel.0, dock.0);
		if [centers[0], centers[1], span, fillet, reach]
			.into_iter()
			.any(|n| !n.is_finite())
			|| [p, d].into_iter().any(|r| {
				r.is_empty()
					|| ![r.x, r.y, r.right(), r.bottom()]
						.into_iter()
						.all(f32::is_finite)
			})
			|| span <= 0.0
			|| reach < 0.0
			|| d.y - p.bottom() > reach
			|| p.right() <= d.x
			|| d.right() <= p.x
			|| p.y >= d.y
			|| p.bottom() > d.bottom()
		{
			return None;
		}
		// When the bud is still embedded, end its visible neck at the dock's
		// surface, not at the bud's hidden foot in the row of controls.
		let a = Contact::new(panel, centers[0], span, p.bottom().min(d.y), false)?;
		let b = Contact::new(dock, centers[1], span.min(d.h), d.y, true)?;
		let turn = |c: &Contact| fillet.max(0.0).min((c.right - c.left) * 0.35);
		let (ta, tb) = (turn(&a), turn(&b));
		// The rails share their Bézier y coordinates and their left controls
		// stay left of their right controls. They cannot cross at any lean.
		let mut path = PathBuilder::with_capacity(9);
		let v = Vec2::new;
		path.move_to(v(a.left, a.back));
		path.line_to(v(a.left, a.edge));
		path.cubic_to(v(a.left + ta, a.edge), v(b.left + tb, b.edge), v(b.left, b.edge));
		path.line_to(v(b.left, b.back));
		path.line_to(v(b.right, b.back));
		path.line_to(v(b.right, b.edge));
		path.cubic_to(v(b.right - tb, b.edge), v(a.right - ta, a.edge), v(a.right, a.edge));
		path.line_to(v(a.right, a.back));
		path.close();
		let x = a.left.min(b.left);
		Some(Self {
			path:   path.finish()?,
			bounds: Rect::new(x, a.back, a.right.max(b.right) - x, b.back - a.back),
		})
	}
}

struct Contact {
	left:  f32,
	right: f32,
	edge:  f32,
	back:  f32,
}

impl Contact {
	fn new((rect, radii): (Rect, Radii), x: f32, span: f32, edge: f32, top: bool) -> Option<Self> {
		// CSS clamping scales every corner together. An infinite radius would
		// scale by zero and leave the contact's chord undefined.
		if [radii.tl, radii.tr, radii.br, radii.bl]
			.into_iter()
			.any(|corner| !corner.is_finite())
		{
			return None;
		}
		let r = radii.clamped(&rect).round_equivalent();
		let back = if top {
			edge + 1.0_f32.min((rect.bottom() - edge) * 0.25)
		} else {
			edge - 1.0_f32.min((edge - rect.y) * 0.25)
		};
		// Clip the contact to a chord *inside the actual rounded box*. A pill's
		// extreme corners have no ink at its top/bottom bounding-box ordinate.
		let inset = |upper: stencil_math::Vec2, lower: stencil_math::Vec2| {
			ellipse_inset(upper.x, upper.y, back - rect.y).max(ellipse_inset(
				lower.x,
				lower.y,
				rect.bottom() - back,
			))
		};
		let lo = rect.x + inset(r.tl, r.bl);
		let hi = rect.right() - inset(r.tr, r.br);
		if lo >= hi {
			return None;
		}
		let x = x.clamp(lo, hi);
		let left = (x - span * 0.5).max(lo);
		let right = (x + span * 0.5).min(hi);
		let (l, r) = if top { (r.tl, r.tr) } else { (r.bl, r.br) };
		let depth =
			ellipse_inset(l.y, l.x, left - rect.x).max(ellipse_inset(r.y, r.x, rect.right() - right));
		// Start/end tangent to the facing edge. The chord behind it laps into
		// the fill for antialiasing without exposing an end cap in the gap.
		let edge = if top {
			(rect.y + depth).min(back)
		} else {
			edge.min(rect.bottom() - depth).max(back)
		};
		Some(Self { left, right, edge, back })
	}
}

/// Inset from the bounding box on one axis of a corner ellipse, given depth
/// from its extreme on the other. Beyond the corner the edge is straight.
fn ellipse_inset(radius: f32, other: f32, depth: f32) -> f32 {
	if depth >= other || other <= 0.0 {
		return 0.0;
	}
	let t = (depth / other).max(0.0);
	radius * (1.0 - (t * (2.0 - t)).sqrt())
}
