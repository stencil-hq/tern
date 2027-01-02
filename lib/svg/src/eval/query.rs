//! Evaluation sinks for geometry queries instead of drawing.

use stencil_math::{Affine2, Rect, Vec2};
use stencil_path::{LineCap, LineJoin, PathBuilder, Polylines, StrokeStyle};

use super::{
	Bounds, ClipStep, GradientStep, GroupKind, GroupStep, Host, ImageStep, MaskStep, PatternStep,
	Placement, PointerEvents as Pointer, ResolvedFilter, Shape, ShapeStep, Shaper, Sink, StyleColor,
	TextCluster, TextStep, TransformReference, stroke_padding, walk::stroke_pad,
};
use crate::{
	ColorGlyph, FillRule, Font, FontFamily, PathSink,
	text::{TextFlow, TypesetGlyph, TypesetMetrics, TypesetSpan},
};

/// Borrows the caller's shaping backend for a geometry query without retaining
/// its drawing sink or requiring another font system.
pub(super) struct BorrowedShaper<'a, S: ?Sized>(pub(super) &'a mut S);

impl<S: Shaper + ?Sized> Shaper for BorrowedShaper<'_, S> {
	fn default_family(&self) -> Option<&FontFamily> {
		self.0.default_family()
	}

	fn typeset(
		&mut self,
		text: &str,
		spans: &[TypesetSpan<'_>],
		flow: TextFlow,
		out: &mut Vec<TypesetGlyph>,
	) {
		self.0.typeset(text, spans, flow, out);
	}

	fn metrics(&mut self, face: Option<u32>, font: &Font, size: f32) -> TypesetMetrics {
		self.0.metrics(face, font, size)
	}

	fn has_color(&mut self, face: u32) -> bool {
		self.0.has_color(face)
	}

	fn color_glyph(&mut self, face: u32, glyph: u16, size: f32) -> Option<ColorGlyph> {
		self.0.color_glyph(face, glyph, size)
	}

	fn outline(
		&mut self,
		face: u32,
		glyph: u16,
		size: f32,
		placement: Affine2,
		path: &mut dyn PathSink,
	) {
		self.0.outline(face, glyph, size, placement, path);
	}
}

/// Measures the root or a particular node without building a scene tree.
pub struct BoundsSink<N> {
	target:     Option<N>,
	client_box: bool,
	measured:   Bounds,
	outline:    PathBuilder,
	reference:  Option<TransformReference>,
}

impl<N> Default for BoundsSink<N> {
	fn default() -> Self {
		Self {
			target:     None,
			client_box: false,
			measured:   Bounds::default(),
			outline:    PathBuilder::default(),
			reference:  None,
		}
	}
}

impl<N> BoundsSink<N> {
	pub(super) fn reference(reference: TransformReference) -> Self {
		Self { reference: Some(reference), ..Self::default() }
	}

	fn measures_stroke_box(&self) -> bool {
		self.reference == Some(TransformReference::Stroke)
	}

	/// Measures the visible scene of the specified node, in output coordinates.
	pub fn for_node(node: N) -> Self {
		Self { target: Some(node), ..Self::default() }
	}

	/// Measures a DOM client rect: the element's local object bounding box
	/// projected into output space, not the tight bounds of its projected
	/// curves.
	pub fn client_rect(node: N) -> Self {
		Self { target: Some(node), client_box: true, ..Self::default() }
	}

	/// Returns the measured node's bounds after evaluation; absent components
	/// have no geometry.
	pub const fn measured(&self) -> Bounds {
		self.measured
	}
}

/// The local and output-space extents accumulated by a bounds evaluation.
#[derive(Default)]
pub struct BoundsContent {
	local:  Bounds,
	world:  Bounds,
	target: Bounds,
}

impl BoundsContent {
	/// Returns the union of the measured content in the evaluator's output
	/// coordinates.
	pub const fn output(&self) -> Bounds {
		self.world
	}
}

impl<H: Host> Sink<H> for BoundsSink<H::Node> {
	type Clip = Option<Rect>;
	type Content = BoundsContent;
	type Filter = Rect;
	type Mask = Rect;
	type Paint = ();
	type Shaping<'fonts> = dyn Shaper + 'fonts;

	fn has_content(&self, content: &BoundsContent) -> bool {
		content.local.object.is_some() || content.local.ink.is_some()
	}

	fn append(&mut self, parent: &mut BoundsContent, child: BoundsContent) {
		merge(&mut parent.local, child.local);
		merge(&mut parent.world, child.world);
		merge(&mut parent.target, child.target);
	}

	fn bounds(&mut self, content: &mut BoundsContent, _placement: Placement) -> Bounds {
		content.local
	}

	fn group(
		&mut self,
		_host: &H,
		parent: &mut BoundsContent,
		node: H::Node,
		step: GroupStep<Self::Clip, Rect, Rect>,
		mut content: BoundsContent,
	) {
		let world = &step.placement.world;
		if let Some(rect) = step.filters.into_iter().reduce(union) {
			content.local.ink = Some(rect);
			content.world.ink = Some(rect.transform(world));
		}
		if self.reference.is_none() {
			for clip in [step.clip, step.viewport_clip.map(Some), step.mask.map(Some)]
				.into_iter()
				.flatten()
			{
				content.local.ink = intersection(content.local.ink, clip);
				content.world.ink =
					intersection(content.world.ink, clip.map(|rect| rect.transform(world)));
			}
		}
		if matches!(step.kind, GroupKind::Resource | GroupKind::Instance) {
			content.target = Bounds::default();
		}
		if self.target == Some(node)
			&& !matches!(step.kind, GroupKind::Anonymous | GroupKind::Resource)
		{
			content.target = content.world;
			if self.client_box {
				content.target.object = content.local.object.map(|rect| rect.transform(world));
			}
		}
		if step.kind == GroupKind::Root {
			self.measured = if self.target.is_none() {
				content.world
			} else {
				content.target
			};
		}
		if step.kind == GroupKind::Resource {
			content.local.object = None;
			content.world.object = None;
		}
		merge(&mut parent.local, transform(content.local, step.placement.local));
		merge(&mut parent.world, content.world);
		merge(&mut parent.target, content.target);
	}

	fn shape(
		&mut self,
		_host: &H,
		content: &mut BoundsContent,
		_node: H::Node,
		step: ShapeStep<()>,
	) {
		let local = shape_bounds(&step);
		let map = step.placement.world;
		let object = if self.client_box {
			None
		} else if map == Affine2::IDENTITY {
			Some(step.bounds)
		} else if map.matrix2.x_axis.y == 0.0 && map.matrix2.y_axis.x == 0.0 {
			Some(step.bounds.transform(&map))
		} else {
			self.outline.clear();
			self.outline.segs.extend_from_slice(step.path.segs());
			self.outline.transform(&map);
			self.outline.tight_bounds()
		};
		let ink = if self.measures_stroke_box() {
			step
				.pen
				.as_ref()
				.and_then(|pen| step.path.stroke_bounds(pen, map))
		} else if !step.visible {
			None
		} else if let Some(stroke) = &step.stroke {
			let pad = stroke_pad(step.kind, &stroke.style);
			let hull = step.path.bounds();
			Some(if stroke.viewport_space {
				hull.transform(&map).outset(pad)
			} else {
				hull.outset(pad).transform(&map)
			})
		} else if step.fill.is_some() && step.kind != Shape::Line {
			Some(step.path.bounds().transform(&map))
		} else {
			None
		};
		merge(&mut content.local, local);
		merge(&mut content.world, Bounds { object, ink });
	}

	fn image(
		&mut self,
		_host: &H,
		content: &mut BoundsContent,
		_node: H::Node,
		step: ImageStep<H::Image>,
	) {
		let rect = Rect::new(0.0, 0.0, step.size.w, step.size.h);
		let bounds = Bounds {
			object: Some(if self.reference.is_some() {
				step.object_box
			} else {
				rect
			}),
			ink:    (step.visible && self.reference.is_none()).then_some(rect),
		};
		merge(&mut content.local, transform(bounds, step.placement.local));
		merge(&mut content.world, transform(bounds, step.placement.world));
	}

	fn solid(&mut self, _color: StyleColor) {}

	fn place_paint(&mut self, (): (), _map: Affine2) -> Option<()> {
		Some(())
	}

	fn gradient(&mut self, _host: &H, _node: H::Node, _step: GradientStep) {}

	fn pattern(&mut self, _host: &H, _node: H::Node, _step: PatternStep, _content: BoundsContent) {}

	fn clip(
		&mut self,
		_host: &H,
		_node: H::Node,
		step: ClipStep<Self::Clip>,
		content: BoundsContent,
	) -> Self::Clip {
		let bounds = content.local.ink.map(|r| r.transform(&step.transform));
		step
			.nested
			.map_or(bounds, |nested| intersection(bounds, nested))
	}

	fn mask(
		&mut self,
		_host: &H,
		_node: H::Node,
		step: MaskStep<Rect>,
		_content: BoundsContent,
	) -> Rect {
		step
			.nested
			.map_or(step.rect, |nested| step.rect.intersect(&nested))
	}

	fn filter(
		&mut self,
		_host: &H,
		filter: ResolvedFilter<H::Node, H::Image, BoundsContent>,
	) -> Rect {
		filter.rect
	}

	fn text_clusters(&self) -> bool {
		true
	}

	fn reference_strokes(&self) -> bool {
		self.measures_stroke_box()
	}

	fn text(
		&mut self,
		host: &H,
		content: &mut BoundsContent,
		node: H::Node,
		step: &TextStep<'_, H::Node, ()>,
		_shaping: &mut Self::Shaping<'_>,
	) {
		let mut span_box = Bounds::default();
		for cluster in step.clusters() {
			let local = text_cluster_bounds(&cluster, step.placement.local, false, true);
			let world = if self.measures_stroke_box() {
				let frame = step.placement.world * cluster.placement;
				let bounds = cluster.bounds();
				Bounds {
					object: Some(bounds.transform(&frame)),
					ink:    cluster
						.span
						.stroke
						.as_ref()
						.map(|stroke| bounds.outset(stroke.style.width * 0.5).transform(&frame)),
				}
			} else {
				text_cluster_bounds(&cluster, step.placement.world, true, true)
			};
			merge(&mut content.local, local);
			merge(&mut content.world, world);
			if let Some(target) = self.target
				&& target != node
				&& contains_span(host, node, target, cluster.source.node)
			{
				if self.client_box {
					merge(&mut span_box, Bounds { ink: None, ..local });
					merge(&mut content.target, Bounds { object: None, ..world });
				} else {
					merge(&mut content.target, world);
				}
			}
		}
		if self.client_box {
			// A text descendant has no group of its own. Project its union
			// of local cells once, just as for the outer <text> element.
			merge(&mut content.target, transform(span_box, step.placement.world));
		}
	}
}

/// A hit query for one point in the evaluator's output coordinates, or for
/// where any point may hit ([`HitTestSink::reach`]).
pub struct HitTestSink {
	/// `None` measures the reach of every hit instead.
	point: Option<Vec2>,
	lines: Polylines,
}

impl HitTestSink {
	/// Creates a hit query in the same coordinate system as the root placement.
	pub fn new(point: Vec2) -> Self {
		Self { point: Some(point), lines: Polylines::default() }
	}

	/// Creates a query hitting nothing that measures [`HitContent::reach`].
	pub fn reach() -> Self {
		Self { point: None, lines: Polylines::default() }
	}
}

/// Result produced by evaluating into a [`HitTestSink`].
pub struct HitContent<N> {
	bounds: Bounds,
	node:   Option<N>,
	reach:  Option<Rect>,
}

impl<N> Default for HitContent<N> {
	fn default() -> Self {
		Self { bounds: Bounds::default(), node: None, reach: None }
	}
}

impl<N: Copy> HitContent<N> {
	/// Returns the deepest element on top at the query point, if there was a
	/// hit.
	pub const fn node(&self) -> Option<N> {
		self.node
	}

	/// Returns bounds holding every point that hits the content, in output
	/// coordinates, when measured by [`HitTestSink::reach`]; `None` when no
	/// point does. Clips only narrow what is hit and are left out.
	pub const fn reach(&self) -> Option<Rect> {
		self.reach
	}
}

impl<H: Host> Sink<H> for HitTestSink {
	type Clip = bool;
	type Content = HitContent<H::Node>;
	type Filter = ();
	type Mask = ();
	type Paint = ();
	type Shaping<'fonts> = dyn Shaper + 'fonts;

	fn has_content(&self, content: &Self::Content) -> bool {
		content.bounds.object.is_some()
	}

	fn append(&mut self, parent: &mut Self::Content, child: Self::Content) {
		merge(&mut parent.bounds, child.bounds);
		extend(&mut parent.reach, child.reach);
		if child.node.is_some() {
			parent.node = child.node;
		}
	}

	fn bounds(&mut self, content: &mut Self::Content, _placement: Placement) -> Bounds {
		content.bounds
	}

	fn group(
		&mut self,
		_host: &H,
		parent: &mut Self::Content,
		node: H::Node,
		step: GroupStep<bool, (), ()>,
		mut content: Self::Content,
	) {
		if step.kind == GroupKind::Resource {
			content.bounds.object = None;
			content.node = None;
			content.reach = None;
		}
		if let Some(point) = self.point
			&& content.node.is_some()
		{
			if !step.clip.unwrap_or(true)
				|| step.viewport_clip.is_some_and(|rect| {
					let inverse = step.placement.world.inverse();
					!inverse.is_finite() || !rect.contains(inverse.transform_point2(point))
				}) {
				content.node = None;
			} else if step.kind == GroupKind::Instance {
				content.node = (step.clip_only
					|| step.pointer_events != Pointer::None
						&& (step.visible || !step.pointer_events.visible_only()))
				.then_some(node);
			}
		}
		merge(&mut parent.bounds, transform(content.bounds, step.placement.local));
		extend(&mut parent.reach, content.reach);
		if content.node.is_some() {
			parent.node = content.node;
		}
	}

	fn shape(&mut self, _host: &H, content: &mut Self::Content, node: H::Node, step: ShapeStep<()>) {
		merge(&mut content.bounds, shape_bounds(&step));
		let mode = step.pointer_events;
		if !step.clip_only && (mode == Pointer::None || !step.visible && mode.visible_only()) {
			return;
		}
		let fill = step.kind != Shape::Line
			&& (step.clip_only
				|| match mode {
					Pointer::VisiblePainted | Pointer::Painted => step.fill.is_some(),
					Pointer::VisibleFill | Pointer::Visible | Pointer::Fill | Pointer::All => true,
					_ => false,
				});
		let pen = if step.clip_only {
			None
		} else if mode.unpainted_stroke() {
			step
				.stroke
				.as_ref()
				.map(|stroke| &stroke.style)
				.or(step.pen.as_ref())
		} else if matches!(mode, Pointer::VisiblePainted | Pointer::Painted) {
			step.stroke.as_ref().map(|stroke| &stroke.style)
		} else {
			None
		};
		let hit_box = mode == Pointer::BoundingBox && !step.clip_only;
		if !fill && pen.is_none() && !hit_box {
			return;
		}
		let m = step.placement.world;
		let inverse = m.inverse();
		if !inverse.is_finite() {
			return;
		}
		let Some(point) = self.point else {
			let pad = pen.map_or(0.0, |pen| {
				let miter =
					matches!(pen.join, LineJoin::Miter | LineJoin::MiterClip).then_some(pen.miter_limit);
				stroke_padding(pen.width, pen.cap == LineCap::Square, miter)
			});
			let reach = if step.viewport_stroke {
				step.bounds.transform(&m).outset(pad)
			} else {
				step.bounds.outset(pad).transform(&m)
			};
			extend(&mut content.reach, Some(reach));
			return;
		};
		let local = inverse.transform_point2(point);
		if hit_box {
			if step.bounds.contains(local) {
				content.node = Some(node);
			}
			return;
		}
		let scale = m.matrix2.x_axis.length().max(m.matrix2.y_axis.length());
		step.path.flatten(0.25 / scale.max(1e-6), &mut self.lines);
		if fill && self.lines.contains(local, step.rule == FillRule::EvenOdd) {
			content.node = Some(node);
			return;
		}
		if let Some(pen) = pen {
			let p = if step.viewport_stroke {
				for at in &mut self.lines.points {
					*at = m.transform_point2(*at);
				}
				point
			} else {
				local
			};
			if stroke_contains(&self.lines, pen, p) {
				content.node = Some(node);
			}
		}
	}

	fn image(
		&mut self,
		_host: &H,
		content: &mut Self::Content,
		node: H::Node,
		step: ImageStep<H::Image>,
	) {
		let rect = Rect::new(0.0, 0.0, step.size.w, step.size.h);
		merge(
			&mut content.bounds,
			transform(
				Bounds { object: Some(rect), ink: step.visible.then_some(rect) },
				step.placement.local,
			),
		);
		if !matches!(step.pointer_events, Pointer::None | Pointer::Stroke | Pointer::VisibleStroke)
			&& (step.visible || !step.pointer_events.visible_only())
		{
			let Some(point) = self.point else {
				extend(&mut content.reach, Some(rect.transform(&step.placement.world)));
				return;
			};
			let inverse = step.placement.world.inverse();
			if inverse.is_finite() && rect.contains(inverse.transform_point2(point)) {
				content.node = Some(node);
			}
		}
	}

	fn solid(&mut self, _color: StyleColor) {}

	fn place_paint(&mut self, (): (), _map: Affine2) -> Option<()> {
		Some(())
	}

	fn gradient(&mut self, _host: &H, _node: H::Node, _step: GradientStep) {}

	fn pattern(&mut self, _host: &H, _node: H::Node, _step: PatternStep, _content: Self::Content) {}

	fn clip(
		&mut self,
		_host: &H,
		_node: H::Node,
		step: ClipStep<bool>,
		content: Self::Content,
	) -> bool {
		content.node.is_some() && step.nested.unwrap_or(true)
	}

	fn mask(&mut self, _host: &H, _node: H::Node, _step: MaskStep<()>, _content: Self::Content) {}

	fn filter(&mut self, _host: &H, _filter: ResolvedFilter<H::Node, H::Image, Self::Content>) {}

	fn unpainted_strokes(&self) -> bool {
		true
	}

	fn text_clusters(&self) -> bool {
		true
	}

	fn text(
		&mut self,
		_host: &H,
		content: &mut Self::Content,
		_node: H::Node,
		step: &TextStep<'_, H::Node, ()>,
		_shaping: &mut Self::Shaping<'_>,
	) {
		for cluster in step.clusters() {
			merge(
				&mut content.bounds,
				text_cluster_bounds(&cluster, step.placement.local, false, false),
			);
			let mode = cluster.source.pointer_events;
			let visible = cluster.span.visible;
			if step.clip_only && !visible
				|| !step.clip_only && (mode == Pointer::None || mode.visible_only() && !visible)
			{
				continue;
			}
			if !step.clip_only
				&& matches!(mode, Pointer::VisiblePainted | Pointer::Painted)
				&& cluster.span.fill.is_none()
				&& cluster.span.stroke.is_none()
				&& cluster.span.ink.stroke.is_none()
			{
				continue;
			}
			// SVG text hit regions are typographic character cells, not glyph
			// contours.
			let map = step.placement.world * cluster.placement;
			let Some(point) = self.point else {
				extend(&mut content.reach, Some(cluster.bounds().transform(&map)));
				continue;
			};
			let inverse = map.inverse();
			if inverse.is_finite() && cluster.bounds().contains(inverse.transform_point2(point)) {
				content.node = Some(cluster.source.node);
			}
		}
	}
}

fn contains_span<H: Host>(host: &H, text: H::Node, target: H::Node, mut span: H::Node) -> bool {
	while span != text {
		if span == target {
			return true;
		}
		let Some(parent) = host.parent(span) else {
			break;
		};
		span = parent;
	}
	false
}

fn text_cluster_bounds<N>(
	cluster: &TextCluster<'_, N, ()>,
	map: Affine2,
	world: bool,
	include_css_ink: bool,
) -> Bounds {
	let cell = cluster.bounds();
	let transform = map * cluster.placement;
	let object = cell.transform(&transform);
	let span = cluster.span;
	let mut ink = (span.visible && span.fill.is_some()).then_some(object);
	if span.visible {
		let pen_pad = |pen: &StrokeStyle| {
			let miter =
				matches!(pen.join, LineJoin::Miter | LineJoin::MiterClip).then_some(pen.miter_limit);
			stroke_padding(pen.width, pen.cap == LineCap::Square, miter)
		};
		if let Some(stroke) = &span.stroke {
			let padding = pen_pad(&stroke.style);
			let bounds = if world && stroke.viewport_space {
				object.outset(padding)
			} else {
				cell.outset(padding).transform(&transform)
			};
			ink = Some(ink.map_or(bounds, |previous| union(previous, bounds)));
		}
		if include_css_ink
			&& (span.ink.stroke.is_some() || !span.ink.shadows.is_empty() && ink.is_some())
		{
			let source = cell
				.outset(span.font_size + span.ink.stroke_pad())
				.transform(&transform);
			ink = Some(ink.map_or(source, |previous| union(previous, source)));
		}
		for decoration in cluster.decorations() {
			let (decoration_fill, decoration_stroke) = span.decoration_paint(decoration.line);
			if decoration_fill.is_some() || decoration_stroke.is_some() {
				let mut bounds = decoration.bounds(map);
				if let Some(stroke) = decoration_stroke {
					let scale = if world && stroke.viewport_space {
						1.0
					} else {
						map.matrix2.x_axis.length().max(map.matrix2.y_axis.length())
					};
					bounds = bounds.outset(pen_pad(&stroke.style) * scale);
				}
				ink = Some(ink.map_or(bounds, |previous| union(previous, bounds)));
			}
		}
	}
	let ink = ink.map(|rect| {
		if include_css_ink {
			span.ink.shadow_bounds_in(rect, map)
		} else {
			rect
		}
	});
	Bounds { object: Some(object), ink }
}

pub(super) fn shape_bounds<P>(step: &ShapeStep<P>) -> Bounds {
	let object = step.bounds;
	let stroke = step
		.visible
		.then_some(step.stroke.as_ref())
		.flatten()
		.map(|stroke| {
			let pad = stroke_pad(step.kind, &stroke.style);
			if !stroke.viewport_space {
				return object.outset(pad);
			}
			let m = step.placement.world.inverse().matrix2;
			let x = pad * m.x_axis.x.hypot(m.y_axis.x);
			let y = pad * m.x_axis.y.hypot(m.y_axis.y);
			if x.is_finite() && y.is_finite() {
				Rect::new(object.x - x, object.y - y, object.w + 2.0 * x, object.h + 2.0 * y)
			} else {
				object
			}
		});
	let fill = (step.visible && step.fill.is_some() && step.kind != Shape::Line).then_some(object);
	transform(Bounds { object: Some(object), ink: stroke.or(fill) }, step.placement.local)
}

fn intersection(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
	let rect = a?.intersect(&b?);
	(!rect.is_empty()).then_some(rect)
}

fn union(a: Rect, b: Rect) -> Rect {
	Rect::from_corners(a.origin().min(b.origin()), a.max().max(b.max()))
}

fn merge(bounds: &mut Bounds, next: Bounds) {
	extend(&mut bounds.object, next.object);
	extend(&mut bounds.ink, next.ink);
}

fn extend(rect: &mut Option<Rect>, next: Option<Rect>) {
	if let Some(b) = next {
		*rect = Some(rect.map_or(b, |a| union(a, b)));
	}
}

fn transform(bounds: Bounds, map: Affine2) -> Bounds {
	if map == Affine2::IDENTITY {
		return bounds;
	}
	Bounds {
		object: bounds.object.map(|rect| rect.transform(&map)),
		ink:    bounds.ink.map(|rect| rect.transform(&map)),
	}
}

fn stroke_contains(lines: &Polylines, style: &StrokeStyle, p: Vec2) -> bool {
	let radius = style.width * 0.5;
	if !radius.is_finite() || radius <= 0.0 {
		return false;
	}
	let dash = style.dash.as_ref().and_then(|(dashes, offset)| {
		let period: f32 = dashes.iter().sum();
		(period > 0.0 && period.is_finite()).then_some((dashes.as_ref(), *offset, period))
	});
	for &range in &lines.ranges {
		let points = lines.points(range);
		let mut start = 0.0;
		let mut previous = None;
		let mut first = None;
		for &[a, b] in points.array_windows() {
			let delta = b - a;
			let len = delta.length();
			if len == 0.0 {
				continue;
			}
			let dir = delta / len;
			let axis = (p - a).dot(dir);
			let side = cross(dir, p - a).abs();
			let [on, inside] = if let Some((pattern, offset, period)) = dash {
				let distance = axis.clamp(0.0, len);
				let (draw, back, ahead) =
					dash_at(pattern, (start + distance + offset).rem_euclid(period));
				let on = draw && axis >= 0.0 && axis <= len && side <= radius;
				let cap = if draw {
					false
				} else {
					(distance >= back && end_cap(axis - distance + back, side, radius, style.cap))
						|| (len - distance >= ahead
							&& end_cap(distance + ahead - axis, side, radius, style.cap))
				};
				let (at_start, before, _) = dash_at(pattern, (start + offset).rem_euclid(period));
				[on || cap, at_start && before > 0.0]
			} else {
				[axis >= 0.0 && axis <= len && side <= radius, true]
			};
			if on {
				return true;
			}
			if inside
				&& let Some(before) = previous
				&& join_contains(p - a, before, dir, style, radius)
			{
				return true;
			}
			if first.is_none() {
				first = Some((a, dir));
			}
			previous = Some(dir);
			start += len;
		}
		if let (Some((a, first)), Some(last)) = (first, previous) {
			if range.2 && dash.is_none() && join_contains(p - a, last, first, style, radius) {
				return true;
			}
			if !range.2 {
				let b = *points.last().expect("a drawable contour");
				let [starts, ends] = dash.map_or([true; 2], |(pattern, offset, period)| {
					[
						dash_at(pattern, offset.rem_euclid(period)).0,
						dash_at(pattern, (start + offset).rem_euclid(period)).0,
					]
				});
				if starts && end_cap((a - p).dot(first), cross(first, p - a).abs(), radius, style.cap)
					|| ends && end_cap((p - b).dot(last), cross(last, p - b).abs(), radius, style.cap)
				{
					return true;
				}
			}
		} else if !range.2 && !points.is_empty() {
			let q = p - points[0];
			if match style.cap {
				LineCap::Round => q.length_squared() <= radius * radius,
				LineCap::Square => q.abs().max_element() <= radius,
				LineCap::Butt => false,
			} {
				return true;
			}
		}
	}
	false
}

fn dash_at(pattern: &[f32], mut phase: f32) -> (bool, f32, f32) {
	for (i, &length) in pattern.iter().enumerate() {
		if phase < length {
			return (i % 2 == 0, phase, length - phase);
		}
		phase -= length;
	}
	(true, 0.0, pattern.first().copied().unwrap_or_default())
}

fn cross(u: Vec2, v: Vec2) -> f32 {
	u.x * v.y - u.y * v.x
}

fn end_cap(axis: f32, side: f32, radius: f32, cap: LineCap) -> bool {
	axis >= 0.0
		&& match cap {
			LineCap::Butt => false,
			LineCap::Square => axis <= radius && side <= radius,
			LineCap::Round => axis * axis + side * side <= radius * radius,
		}
}

fn join_contains(p: Vec2, u: Vec2, v: Vec2, style: &StrokeStyle, r: f32) -> bool {
	if style.join == LineJoin::Round {
		return p.length_squared() <= r * r;
	}
	let turn = cross(u, v);
	if turn == 0.0 {
		return false;
	}
	let direction = turn.signum();
	let normal = |d: Vec2| Vec2::new(d.y, -d.x) * direction;
	let (a, b) = (normal(u) * r, normal(v) * r);
	if triangle(Vec2::ZERO, a, b, p) {
		return true;
	}
	if style.join == LineJoin::Bevel {
		return false;
	}
	let m = (a + b) / (1.0 + u.dot(v));
	let length = m.length();
	let limit = style.miter_limit * r;
	if length <= limit {
		return triangle(a, b, m, p);
	}
	if style.join != LineJoin::MiterClip || !length.is_finite() {
		return false;
	}
	let n = m / length;
	let cut = |edge: Vec2| {
		let d = (m - edge).dot(n);
		edge + (m - edge) * ((limit - edge.dot(n)) / d).clamp(0.0, 1.0)
	};
	let (ca, cb) = (cut(a), cut(b));
	triangle(a, b, ca, p) || triangle(b, ca, cb, p)
}

fn triangle(a: Vec2, b: Vec2, c: Vec2, p: Vec2) -> bool {
	let area = cross(b - a, c - a);
	if area == 0.0 {
		return false;
	}
	let sign = area.signum();
	cross(b - a, p - a) * sign >= 0.0
		&& cross(c - b, p - b) * sign >= 0.0
		&& cross(a - c, p - c) * sign >= 0.0
}
