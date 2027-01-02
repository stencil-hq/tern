//! The live DOM host for the shared SVG evaluator.
//!
//! SVG elements are ordinary document nodes. Use [`crate::Document::create`]
//! and [`crate::Document::set_attr`] or `ui!`. The DOM supplies animated
//! computed styles and retains paths across edits that don't affect their
//! geometry. Layout supplies the outer `svg` viewport; its descendants use
//! SVG user space rather than CSS boxes.
//!
//! The live scene sink draws the evaluator's resolved groups and resources
//! into the frame, without building a static SVG tree. Both hosts use the
//! same text layout. The live sink draws upright solid fills with the UI
//! glyph atlas, and uses outlines for strokes, paint servers, and transformed
//! or decorated runs. Hit testing and bounds use the evaluator's query sinks;
//! read-only text queries reuse the font shaping retained during paint.

mod host;
mod scene;
mod shaper;

use stencil_math::{Affine2, Mat4, Rect, Size, Vec2, Vec4};
use stencil_svg::{
	eval::{BoundsSink, Evaluator, HitTestSink, RootViewport},
	units::UnitsContext,
};

pub(super) use self::{
	host::Paths,
	scene::{
		Scratch, fragment_clip, fragment_clip_hit, fragment_filter, fragment_filter_bounds,
		fragment_mask,
	},
	shaper::Cache as TextCache,
};
use self::{
	host::{Dom, FrameImages},
	shaper::{Cursor, LiveShaper},
};
use super::{convert, emit::Emitter, geometry, url_image::UrlCache};
use crate::{Document, NodeId, Tag, font_metrics::FontSource, text::FontSystem};

/// Paints SVG content within the box painter's existing opacity, transform and
/// overflow.
pub(super) fn paint(e: &mut Emitter<'_>, node: NodeId, g: &geometry::BoxGeom) {
	use crate::tree::{FragmentReads, FragmentUse};

	let doc = e.doc;
	let reads = FragmentReads::default();
	if doc.children(node).is_empty() {
		doc.record_fragment_reads(node, FragmentUse::Content, reads);
		return;
	}
	let cursor = Cursor::default();
	let (viewport, units) = viewport(doc, node, g, Affine2::IDENTITY);
	let mut scratch = std::mem::take(e.svg_scratch);
	e.texts.prepare(e.fonts);
	let content = {
		let resources = FrameImages::new(e.fonts, e.urls, e.renderer, e.gpu, e.frame);
		let load = |href: &str| resources.get(href);
		let host = Dom::new(doc, node, e.svg_paths, &cursor, FontSource::Paint(&resources.fonts))
			.with_image_loader(&load)
			.with_fragment_reads(&reads);
		Evaluator::new(&host, node, units).and_then(|svg| {
			let mut shaper = LiveShaper {
				cache:  e.texts,
				cursor: &cursor,
				fonts:  Some(&resources.fonts),
				frame:  e.frame,
			};
			svg.evaluate(&mut scratch, viewport, Some(&mut shaper))
		})
	};
	doc.record_fragment_reads(node, FragmentUse::Content, reads);
	if let Ok(content) = content {
		let visible = (convert::overflow_clip(&doc.node(node).style.computed) == [true; 2])
			.then(|| g.content_box());
		scratch.draw(e, content, visible);
	}
	scratch.clear();
	*e.svg_scratch = scratch;
}

/// Returns the extent of SVG ink in its root border-box coordinates.
pub(super) fn ink(doc: &Document, node: NodeId) -> Option<Rect> {
	let caches = &doc.paint.caches;
	ink_cached(doc, node, &caches.svg_paths, &caches.texts, &caches.urls, &doc.fonts)
}

/// Measures SVG ink while the frame owns the document's paint caches.
pub(super) fn ink_cached(
	doc: &Document,
	node: NodeId,
	paths: &Paths,
	texts: &TextCache,
	urls: &UrlCache,
	fonts: &FontSystem,
) -> Option<Rect> {
	if doc.children(node).is_empty() {
		return None;
	}
	let g = geometry::BoxGeom::of(doc, node, Vec2::ZERO, Vec2::ZERO, doc.scale);
	let (viewport, units) = viewport(doc, node, &g, Affine2::IDENTITY);
	let cursor = Cursor::default();
	let host =
		Dom::new(doc, node, paths, &cursor, FontSource::Document(fonts)).with_cached_images(urls);
	let svg = Evaluator::new(&host, node, units).ok()?;
	let mut shaper = LiveShaper { cache: texts, cursor: &cursor, fonts: None, frame: 0 };
	let mut sink = BoundsSink::default();
	svg.evaluate(&mut sink, viewport, Some(&mut shaper))
		.ok()?
		.output()
		.ink
}

/// Projects the SVG element's local object bounding box into viewport pixels,
/// as `getBoundingClientRect` does. Stroke does not affect that box.
pub(super) fn client_rect(doc: &Document, node: NodeId) -> Rect {
	let Some(root) = doc
		.ancestors(node)
		.find(|&n| doc.node(n).tag() == Some(Tag::Svg) && !doc.is_svg_content(n))
	else {
		return Rect::ZERO;
	};
	if !doc.node(root).layout.has_box {
		return Rect::ZERO;
	}
	let g = geometry::BoxGeom::of(doc, root, Vec2::ZERO, Vec2::ZERO, doc.scale);
	let projection = geometry::to_viewport(doc, root);
	let affine = affine(projection);
	let (viewport, units) = viewport(doc, root, &g, affine.unwrap_or(Affine2::IDENTITY));
	let cursor = Cursor::default();
	let host = queries(doc, root, &cursor);
	let Ok(svg) = Evaluator::new(&host, root, units) else {
		return Rect::ZERO;
	};
	let mut shaper = query_shaper(doc, &cursor);
	let mut sink = BoundsSink::client_rect(node);
	if svg
		.evaluate(&mut sink, viewport, Some(&mut shaper))
		.is_err()
	{
		return Rect::ZERO;
	}
	sink.measured().object.map_or(Rect::ZERO, |r| {
		if affine.is_some() {
			r
		} else {
			geometry::map_rect(&projection, &r)
		}
	})
}

/// Returns the topmost element in the SVG that accepts this point.
pub(super) fn hit(doc: &Document, node: NodeId, g: &geometry::BoxGeom, p: Vec2) -> Option<NodeId> {
	if doc.children(node).is_empty() {
		return None;
	}
	let (viewport, units) = viewport(doc, node, g, Affine2::IDENTITY);
	let cursor = Cursor::default();
	let host = queries(doc, node, &cursor);
	let svg = Evaluator::new(&host, node, units).ok()?;
	let mut shaper = query_shaper(doc, &cursor);
	svg.evaluate(&mut HitTestSink::new(p), viewport, Some(&mut shaper))
		.ok()?
		.node()
}

/// Returns bounds holding every point [`hit`] finds an element at, in the
/// SVG's root border-box coordinates. They hold until the SVG or a node of its
/// content changes. `None` when nothing bounds the hits for that long: what a
/// reference names changes on its own, and queries shape text as the last
/// paint did.
pub(super) fn hit_reach(doc: &Document, node: NodeId) -> Option<Rect> {
	if doc.children(node).is_empty() {
		return Some(Rect::ZERO);
	}
	let g = geometry::BoxGeom::of(doc, node, Vec2::ZERO, Vec2::ZERO, doc.scale);
	let (viewport, units) = viewport(doc, node, &g, Affine2::IDENTITY);
	let cursor = Cursor::default();
	let reads = crate::tree::FragmentReads::default();
	let host = queries(doc, node, &cursor).with_fragment_reads(&reads);
	let mut shaper = query_shaper(doc, &cursor);
	let reach = Evaluator::new(&host, node, units)
		.and_then(|svg| svg.evaluate(&mut HitTestSink::reach(), viewport, Some(&mut shaper)))
		.ok()
		.and_then(|content| content.reach())
		.unwrap_or(Rect::ZERO);
	let finite = reach.origin().is_finite() && reach.max().is_finite();
	(finite && reads.is_empty() && !cursor.began()).then_some(reach)
}

fn queries<'a>(doc: &'a Document, root: NodeId, text: &'a Cursor) -> Dom<'a> {
	Dom::new(doc, root, &doc.paint.caches.svg_paths, text, FontSource::Document(&doc.fonts))
}

const fn query_shaper<'a>(doc: &'a Document, cursor: &'a Cursor) -> LiveShaper<'a> {
	LiveShaper { cache: &doc.paint.caches.texts, cursor, fonts: None, frame: 0 }
}

// Snap the origin but not the size: a fractional move of a box must not
// stretch its viewBox while the two opposite edges snap to different pixels.
fn viewport(
	doc: &Document,
	root: NodeId,
	g: &geometry::BoxGeom,
	world: Affine2,
) -> (RootViewport, UnitsContext<'static>) {
	let n = doc.node(root);
	let l = &n.layout;
	let size = Size::new(
		(l.width - l.border.left - l.border.right - l.padding.left - l.padding.right).max(0.0),
		(l.height - l.border.top - l.border.bottom - l.padding.top - l.padding.bottom).max(0.0),
	);
	let zoom = n.style.computed.zoom();
	let font_size = n.style.computed.font_size() / zoom;
	let rect = Rect::from_origin_size(g.content_box().origin(), size);
	let units = units(Size::new(size.w / zoom, size.h / zoom), font_size);
	(RootViewport { rect, zoom, world, transform_root: false, clip_root: false }, units)
}

fn units(viewport: Size, font_size: f32) -> UnitsContext<'static> {
	UnitsContext {
		viewport,
		dpi: 96.0,
		font_size,
		root_font_size: font_size,
		x_height: font_size * 0.5,
		font_style: None,
		root_style: None,
	}
}

fn affine(m: Mat4) -> Option<Affine2> {
	let w = m.w_axis.w;
	if m.x_axis.w != 0.0 || m.y_axis.w != 0.0 || w.abs() < 1e-6 {
		return None;
	}
	let m = Affine2::from_cols(
		m.x_axis.truncate().truncate() / w,
		m.y_axis.truncate().truncate() / w,
		m.w_axis.truncate().truncate() / w,
	);
	m.is_finite().then_some(m)
}

const fn mat4(m: &Affine2) -> Mat4 {
	Mat4::from_cols(
		Vec4::new(m.matrix2.x_axis.x, m.matrix2.x_axis.y, 0.0, 0.0),
		Vec4::new(m.matrix2.y_axis.x, m.matrix2.y_axis.y, 0.0, 0.0),
		Vec4::Z,
		Vec4::new(m.translation.x, m.translation.y, 0.0, 1.0),
	)
}
