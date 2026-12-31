//! Filter lists and analytic layer shapes in painting: registered filter
//! functions ([`super::functions::register_filter_fn`]) convert in
//! declaration order between the built-in ones, with the element's size,
//! layer bounds and the GPU resources they keep for it; the registered
//! layer shape a style takes ([`super::functions::register_layer_shape`],
//! kept in its [`Look`]) clips an element's content and backdrop.
//!
//! Coordinates are the border box's. Shapes and filter textures are owned by
//! the node and retained by recorded scenes; a style without them, or the
//! node's removal, releases them.

use std::{any::Any, rc::Rc};

use super::{
	convert,
	emit::Emitter,
	functions::{self, FilterCx, LayerShapeId},
	look::Look,
};
use crate::{
	ComputedStyle, Document, Node, NodeId,
	css::{self, FilterFnId, Property},
	gfx,
};

/// Native resources one node's filters and shape keep across paints.
/// Ordinary styles allocate nothing.
#[derive(Clone, Debug, Default)]
pub struct FilterCache {
	/// The shape built last: for the style, size and registered shape it
	/// was built for.
	shape:    Option<BuiltShape>,
	/// Textures registered filters keep ([`FilterCx::texture`]).
	textures: Vec<Kept>,
}

/// A built shape with the style, size and registered shape it was built for.
type BuiltShape = (Rc<ComputedStyle>, gfx::Size, Option<LayerShapeId>, gfx::ShapeSet);

/// A texture a registered filter keeps for the node.
#[derive(Clone)]
struct Kept {
	/// The filter list it belongs to.
	property: Property,
	/// The filter's index in it.
	index:    usize,
	/// The function at that index.
	function: FilterFnId,
	/// What it was rendered for.
	key:      Rc<dyn Any>,
	/// The texture.
	lease:    gfx::ImageLease,
}

impl std::fmt::Debug for Kept {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Kept")
			.field("property", &self.property)
			.field("index", &self.index)
			.field("function", &self.function)
			.field("lease", &self.lease)
			.finish_non_exhaustive()
	}
}

impl FilterCache {
	/// Retires resources as soon as a class/style stops selecting them;
	/// `shaped`: the style takes a layer shape ([`Look::shape`]).
	pub(crate) fn refresh(&mut self, style: &ComputedStyle, shaped: bool) {
		if self.shape.is_some() && !shaped && !has_registered(style) {
			self.shape = None;
		}
		self.textures.retain(|kept| {
			matches!(
				convert::filter_list(style, kept.property).get(kept.index),
				Some(css::FilterFn::Registered { id, .. }) if *id == kept.function
			)
		});
	}

	/// The texture kept for filter `index` of `property` when it was
	/// rendered for `key`, retained by `scene`; else drops what is kept
	/// there.
	pub(super) fn texture<K: PartialEq + 'static>(
		&mut self,
		property: Property,
		index: usize,
		key: &K,
		scene: &mut gfx::Scene,
	) -> Option<gfx::ImageId> {
		let at = self
			.textures
			.iter()
			.position(|k| k.property == property && k.index == index)?;
		let kept = &self.textures[at];
		if kept.key.downcast_ref::<K>() == Some(key) {
			scene.retain_image(&kept.lease);
			return Some(kept.lease.id());
		}
		self.textures.swap_remove(at);
		None
	}

	/// Keeps `lease`, rendered for `key`, for filter `index` (function
	/// `function`) of `property`.
	pub(super) fn keep(
		&mut self,
		property: Property,
		index: usize,
		function: FilterFnId,
		key: impl Any + 'static,
		lease: gfx::ImageLease,
	) {
		self
			.textures
			.push(Kept { property, index, function, key: Rc::new(key), lease });
	}
}

/// Whether `style` has a registered filter function in either filter list.
fn has_registered(style: &ComputedStyle) -> bool {
	[Property::Filter, Property::BackdropFilter]
		.into_iter()
		.any(|p| {
			convert::filter_list(style, p)
				.iter()
				.any(|f| matches!(f, css::FilterFn::Registered { .. }))
		})
}

/// Whether an active registered filter or `glass()` of `style` works in
/// border-box coordinates, or it takes a layer shape (`shaped`,
/// [`Look::shape`]): the
/// element's layer then draws in local space even without a transform.
pub fn local_space(style: &ComputedStyle, shaped: bool) -> bool {
	shaped
		|| [Property::Filter, Property::BackdropFilter]
			.into_iter()
			.any(|p| {
				convert::filter_list(style, p).iter().any(|f| match f {
					css::FilterFn::Registered { id, args } => functions::filter(*id)
						.is_some_and(|paint| paint.spatial && paint.active(style, args)),
					css::FilterFn::Glass(glass) => glass.formed > 0.0,
					_ => false,
				})
			})
}

/// Whether restyling `n` to `new` changes what the paint order reads of it
/// ([`Look::order`]). Registered hooks (a filter's activity, the layer
/// shape) may read registered paint-only longhands, so animating
/// `-stencil-time` can turn a spatial filter on and the element's layer
/// into local space.
pub fn reorders(n: &Node, new: &ComputedStyle) -> bool {
	Look::of_node(n).order() != Look::of(new).order()
}

/// Whether a filter of `style` can put its output anywhere relative to the
/// box ([`functions::FilterFnDesc::escapes`]).
pub fn escapes(style: &ComputedStyle) -> bool {
	convert::filter_list(style, Property::Filter)
		.iter()
		.any(|f| match f {
			css::FilterFn::Registered { id, .. } => functions::filter(*id).is_some_and(|p| p.escapes),
			_ => false,
		})
}

/// The node's layer shape over a `w` × `h` border box (`style` is its
/// computed style), when its style takes one; clones only its Arc on
/// unchanged frames.
pub fn layer_shape(
	doc: &Document,
	node: NodeId,
	style: &ComputedStyle,
	w: f32,
	h: f32,
) -> Option<gfx::ShapeSet> {
	Look::of_node(doc.node(node)).shape?;
	Some(cached_shape(doc, node, style, w, h))
}

/// The node's layer shape, else its rounded border box as one, cached for
/// its style (`style`, its computed style) and size.
pub(super) fn cached_shape(
	doc: &Document,
	node: NodeId,
	style: &ComputedStyle,
	w: f32,
	h: f32,
) -> gfx::ShapeSet {
	let n = doc.node(node);
	let id = Look::of_node(n).shape;
	let registered = id.map(functions::layer_shape);
	let mut cache = n.paint.rare().native.get_or_init(Box::default).borrow_mut();
	if let Some((old, size, kind, shape)) = &cache.shape
		&& *size == gfx::Size::new(w, h)
		&& (Rc::ptr_eq(old, &n.style.computed)
			|| (*kind == id
				&& old.length_context(w) == style.length_context(w)
				&& match registered {
					Some(r) => (r.same)(old, style),
					None => convert::radii(old, w, h) == convert::radii(style, w, h),
				}))
	{
		return shape.clone();
	}
	let shape = registered
		.and_then(|r| (r.shape)(style, gfx::Size::new(w, h)))
		.unwrap_or_else(|| {
			let radii = convert::radii(style, w, h);
			gfx::ShapeSet::new(
				vec![gfx::Shape {
					rect: gfx::Rect::new(0.0, 0.0, w, h),
					radii,
					exponent: radii.exponent,
				}],
				0.0,
			)
		});
	cache.shape = Some((Rc::clone(&n.style.computed), gfx::Size::new(w, h), id, shape.clone()));
	shape
}

/// The extent of `n`'s layer shape over a `w` × `h` border box, without
/// building geometry.
pub fn source_bounds(n: &Node, w: f32, h: f32) -> Option<gfx::Rect> {
	let shape = functions::layer_shape(Look::of_node(n).shape?);
	(shape.bounds)(&n.style.computed, gfx::Size::new(w, h))
}

/// Foreground output extent: `bounds` grown by what `filter`'s functions
/// reach past their input.
pub fn filter_bounds(style: &ComputedStyle, w: f32, h: f32, mut bounds: gfx::Rect) -> gfx::Rect {
	let filters = convert::filter_list(style, Property::Filter);
	if filters.is_empty() {
		return bounds;
	}
	let cx = style.length_context(w.min(h));
	for f in filters {
		let margin = match f {
			css::FilterFn::Blur(r) => r.resolve(&cx).max(0.0) * 3.0,
			css::FilterFn::DropShadow(s) => {
				let s = convert::shadow(style, s);
				s.blur * 3.0 + s.offset[0].abs().max(s.offset[1].abs())
			},
			css::FilterFn::Registered { id, args } => {
				if let Some(reach) = functions::filter(*id).and_then(|p| p.reach) {
					bounds = reach(style, args, gfx::Size::new(w, h), bounds);
				}
				0.0
			},
			_ => 0.0,
		};
		if margin > 0.0 {
			bounds = bounds.outset(margin);
		}
	}
	bounds
}

/// Converts every filter of `property` in declaration order, preserving
/// intermediate clamps.
#[expect(clippy::too_many_arguments, reason = "node-local CSS filter conversion")]
pub fn filters(
	e: &mut Emitter<'_>,
	node: NodeId,
	style: &ComputedStyle,
	property: Property,
	w: f32,
	h: f32,
	bounds: gfx::Rect,
	out: &mut Vec<gfx::Filter>,
) {
	let filters = convert::filter_list(style, property);
	if filters.is_empty() {
		return;
	}
	for (index, f) in filters.iter().enumerate() {
		let css::FilterFn::Registered { id, args } = f else {
			out.extend(match f {
				css::FilterFn::Glass(glass) => (property == Property::BackdropFilter)
					.then(|| convert::glass(style, glass, e.doc.increased_contrast)),
				_ => convert::filter(style, f),
			});
			continue;
		};
		let Some(paint) = functions::filter(*id) else {
			continue;
		};
		let mut cx = FilterCx {
			doc: e.doc,
			node,
			style,
			property,
			index,
			size: gfx::Size::new(w, h),
			bounds,
			scale: e.scale,
			function: *id,
			scene: &mut *e.scene,
			fonts: &mut *e.fonts,
			gpu: e.gpu,
			renderer: &mut *e.renderer,
			urls: &mut *e.urls,
			frame: e.frame,
		};
		(paint.to_gfx)(&mut cx, args, out);
	}
}
