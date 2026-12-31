//! What apps, effect crates and plugins register with what painting makes
//! of it: filter functions ([`register_filter_fn`]), image functions
//! ([`register_image_fn`]), the paint sources CSS `paint()` names
//! ([`register_paint_source`]) and analytic layer shapes
//! ([`register_layer_shape`]). Each function registers its grammar with css
//! and its paint half here, indexed by the css id.
//!
//! Every table is a static array whose rows are set once and never move, so
//! paint reads them by index without locks, and registration stays open:
//! a function is usable by sheets parsed after it registered, in every
//! document; a layer shape applies to styles derived after it registered
//! (each [`super::look::Look`] keeps the first shape accepting its style).

use std::sync::{
	OnceLock,
	atomic::{AtomicUsize, Ordering},
};

use parking_lot::Mutex;

use crate::{
	ComputedStyle, Document, NodeId, PaintCx,
	css::{
		self, FilterFnId, FilterIdentity, ImageFnId, MAX_REGISTERED_FUNCTIONS, PaintSourceId,
		ParseArgs, Property, Value,
	},
	gfx, text as txt,
};

/// Pushes the filters a registered filter function draws for its arguments
/// in `cx` onto the list (none leaves the content as is).
pub type FilterToGfx = fn(&mut FilterCx<'_>, &[Value], &mut Vec<gfx::Filter>);

/// Whether a registered filter function's arguments change anything for
/// an element styled so (an inactive one takes no layer).
pub type FilterActive = fn(&ComputedStyle, &[Value]) -> bool;

/// The bounds (border-box px) a registered filter function's output reaches
/// for an element styled so, of the size given, whose input reaches the
/// bounds given.
pub type FilterReach = fn(&ComputedStyle, &[Value], gfx::Size, gfx::Rect) -> gfx::Rect;

/// What a registered image function paints over a tile of a size (CSS px),
/// its geometry relative to the tile's top-left; `None` paints nothing.
pub type ImageToGfx = fn(&ComputedStyle, &[Value], gfx::Size) -> Option<gfx::Paint>;

/// A paint source: draws a `paint()` image into [`PaintCx::content`] (the
/// image's tile in the layer's positioning area, clipped to its painting
/// area) from `paint()`'s arguments.
pub type PaintSource = fn(&mut PaintCx<'_>, &[Value]);

/// A filter function to register ([`register_filter_fn`]).
#[derive(Clone, Copy, Debug)]
pub struct FilterFnDesc {
	/// The CSS name (lowercase): `filter` and `backdrop-filter` accept
	/// `name(…)`.
	pub name:     &'static str,
	/// Reads its arguments ([`css::register_filter_fn`]).
	pub parse:    ParseArgs,
	/// The arguments at which it changes nothing, given the other side's,
	/// so `none` and shorter lists ramp to it in transitions and keyframes
	/// ([`FilterIdentity`]); `None`: such pairs animate discretely.
	pub identity: Option<FilterIdentity>,
	/// What it draws.
	pub to_gfx:   FilterToGfx,
	/// Whether it changes anything; `None`: always.
	pub active:   Option<FilterActive>,
	/// Whether, when active, it works in the element's border-box space
	/// (its geometry relative to the box): the element's layer then draws in
	/// local coordinates, as a transformed one does.
	pub spatial:  bool,
	/// How far its output reaches past its input; `None`: not past it.
	pub reach:    Option<FilterReach>,
	/// Whether its output can land anywhere relative to the box, so paint
	/// culling keeps no bound on the element's ink.
	pub escapes:  bool,
}

/// The paint half of a registered filter function.
#[derive(Clone, Copy)]
pub struct FilterPaint {
	/// [`FilterFnDesc::to_gfx`].
	pub to_gfx:  FilterToGfx,
	/// [`FilterFnDesc::active`].
	pub active:  Option<FilterActive>,
	/// [`FilterFnDesc::spatial`].
	pub spatial: bool,
	/// [`FilterFnDesc::reach`].
	pub reach:   Option<FilterReach>,
	/// [`FilterFnDesc::escapes`].
	pub escapes: bool,
}

impl FilterPaint {
	/// Whether it changes anything for `style` with `args`.
	pub fn active(&self, style: &ComputedStyle, args: &[Value]) -> bool {
		self.active.is_none_or(|active| active(style, args))
	}
}

/// An element's analytic layer shape, from one registrant
/// ([`register_layer_shape`]): the element's content, backdrop and glass
/// clip to it.
#[derive(Clone, Copy, Debug)]
pub struct LayerShape {
	/// Whether a computed style has this shape; asked once per style, in
	/// registration order until a shape accepts it.
	pub has:    fn(&ComputedStyle) -> bool,
	/// The shape over a border box of the size given, in border-box px
	/// (asked only for styles [`Self::has`] accepts).
	pub shape:  fn(&ComputedStyle, gfx::Size) -> Option<gfx::ShapeSet>,
	/// Its extent over a border box of the size given, without building
	/// geometry.
	pub bounds: fn(&ComputedStyle, gfx::Size) -> Option<gfx::Rect>,
	/// Whether two styles declare the same shape (relative lengths aside),
	/// so a cached one built for the first still holds for the second.
	pub same:   fn(&ComputedStyle, &ComputedStyle) -> bool,
}

/// Where a registered filter function draws: the filtered element, its
/// layer, and the GPU resources a filter may keep for it.
pub struct FilterCx<'a> {
	/// The document.
	pub doc:             &'a Document,
	/// The filtered element.
	pub node:            NodeId,
	/// Its computed style.
	pub style:           &'a ComputedStyle,
	/// `filter` or `backdrop-filter`.
	pub property:        Property,
	/// The function's index in that list.
	pub index:           usize,
	/// The element's border-box size (CSS px).
	pub size:            gfx::Size,
	/// The bounds of what the filter takes, in border-box px.
	pub bounds:          gfx::Rect,
	/// Texels per CSS px of the layer's raster.
	pub scale:           f32,
	pub(super) function: FilterFnId,
	pub(super) scene:    &'a mut gfx::Scene,
	pub(super) fonts:    &'a mut txt::FontSystem,
	pub(super) gpu:      &'a gfx::Gpu,
	pub(super) renderer: &'a mut gfx::Renderer,
	pub(super) urls:     &'a mut super::url_image::UrlCache,
	pub(super) frame:    u64,
}

/// A texture a filter renders for its element ([`FilterCx::texture`]).
pub struct Texture {
	/// What it draws, in texture px over [`Self::scale`].
	pub scene: gfx::Scene,
	/// Its size in texels.
	pub size:  [u32; 2],
	/// Texels per px of `scene`.
	pub scale: f32,
}

impl FilterCx<'_> {
	/// Whether the document prefers reduced motion.
	pub const fn reduced_motion(&self) -> bool {
		self.doc.reduced_motion
	}

	/// The element's analytic layer shape ([`register_layer_shape`]), else
	/// its rounded border box as one; built once and kept while its style
	/// and size hold.
	pub fn shape(&self) -> gfx::ShapeSet {
		super::filters::cached_shape(self.doc, self.node, self.style, self.size.w, self.size.h)
	}

	/// The paint an `<image>` (a gradient or registered image function)
	/// makes over a box of `size`, its geometry relative to the box.
	pub fn image_paint(&self, image: &css::Image, size: gfx::Size) -> Option<gfx::Paint> {
		super::background::gradient_paint(image, size.w, size.h, self.style)
	}

	/// Draws URL image `url` (text-free `data:` SVG, or what the document's
	/// [`crate::UrlLoader`] loads) into `rect`
	/// of `scene`; false when it cannot load.
	pub fn draw_url(
		&mut self,
		url: &str,
		scene: &mut gfx::Scene,
		rect: gfx::Rect,
		sampling: gfx::Sampling,
	) -> bool {
		let Some(image) =
			self
				.urls
				.get(url, Some(self.node), self.fonts, self.gpu, self.renderer, self.frame)
		else {
			return false;
		};
		image.draw(scene, rect, sampling);
		true
	}

	/// A texture kept for this filter of the element while `key` holds:
	/// the one rendered for an equal key at an earlier paint, else the
	/// one `build` describes, rendered now (the old one released). Scenes
	/// drawing it retain it; the element's removal or a style that no longer
	/// has this function here releases it.
	pub fn texture<K: PartialEq + 'static>(
		&mut self,
		key: K,
		build: impl FnOnce(&mut Self) -> Option<Texture>,
	) -> Option<gfx::ImageId> {
		self.kept(key, |cx| {
			let texture = build(cx)?;
			Some(cx.renderer.render_to_texture(
				cx.gpu,
				&texture.scene,
				&mut *cx.fonts,
				texture.size[0],
				texture.size[1],
				texture.scale,
				stencil_color::Rgba::TRANSPARENT,
			))
		})
	}

	/// [`Self::texture`] for texels the filter works out itself (a ramp, a
	/// table): `build`'s pixels are uploaded as they are, without the render
	/// pass a scene costs.
	pub fn pixels<K: PartialEq + 'static>(
		&mut self,
		key: K,
		build: impl FnOnce(&mut Self) -> Option<gfx::ImageData>,
	) -> Option<gfx::ImageId> {
		self.kept(key, |cx| {
			let pixels = build(cx)?;
			Some(cx.renderer.upload_image(cx.gpu, &pixels))
		})
	}

	/// The image kept for this filter of the element while `key` holds, else
	/// the one `make` produces now, kept in its place.
	fn kept<K: PartialEq + 'static>(
		&mut self,
		key: K,
		make: impl FnOnce(&mut Self) -> Option<gfx::ImageId>,
	) -> Option<gfx::ImageId> {
		let (property, index, function) = (self.property, self.index, self.function);
		{
			let n = self.doc.node(self.node);
			if let Some(cache) = n.paint.rare.get().and_then(|rare| rare.native.get())
				&& let Some(id) = cache
					.borrow_mut()
					.texture(property, index, &key, self.scene)
			{
				return Some(id);
			}
		}
		let id = make(self)?;
		let lease = self.renderer.retire_image_on_drop(id);
		let id = lease.id();
		self.scene.retain_image(&lease);
		self
			.doc
			.node(self.node)
			.paint
			.rare()
			.native
			.get_or_init(Box::default)
			.borrow_mut()
			.keep(property, index, function, key, lease);
		Some(id)
	}
}

/// Registered filter functions' paint halves, by css id.
static FILTERS: [OnceLock<FilterPaint>; MAX_REGISTERED_FUNCTIONS] =
	[const { OnceLock::new() }; MAX_REGISTERED_FUNCTIONS];
/// Registered image functions' paint halves, by css id.
static IMAGES: [OnceLock<ImageToGfx>; MAX_REGISTERED_FUNCTIONS] =
	[const { OnceLock::new() }; MAX_REGISTERED_FUNCTIONS];
/// Registered paint sources, by css id.
static PAINTS: [OnceLock<PaintSource>; MAX_REGISTERED_FUNCTIONS] =
	[const { OnceLock::new() }; MAX_REGISTERED_FUNCTIONS];

/// How many layer shapes a process can register.
pub const MAX_LAYER_SHAPES: usize = 32;

/// A registered layer shape ([`register_layer_shape`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerShapeId(u8);

impl LayerShapeId {
	/// Its index in registration order.
	pub const fn index(self) -> usize {
		self.0 as usize
	}
}

/// Registered layer shapes, by [`LayerShapeId`], each set once.
static SHAPES: [OnceLock<LayerShape>; MAX_LAYER_SHAPES] =
	[const { OnceLock::new() }; MAX_LAYER_SHAPES];
/// How many rows of [`SHAPES`] are set: stored (release) after the row, so
/// a reader that loads it (acquire) finds every row below it.
static SHAPE_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Serializes [`register_layer_shape`].
static SHAPE_REGISTER: Mutex<()> = Mutex::new(());

/// Registers a CSS filter function (`filter`, `backdrop-filter`).
///
/// `name(…)` parses with its grammar ([`css::register_filter_fn`]) and paints
/// as the filters it draws, which also size the element's layer and damage
/// ([`gfx::filter_margin`], [`FilterFnDesc::reach`]). Apps and plugins call
/// this at any time, before parsing the sheets that use it.
///
/// # Panics
/// As [`css::register_filter_fn`].
pub fn register_filter_fn(desc: FilterFnDesc) -> FilterFnId {
	let FilterFnDesc { name, parse, identity, to_gfx, active, spatial, reach, escapes } = desc;
	let id = css::register_filter_fn(name, parse, identity);
	if FILTERS[id.index()]
		.set(FilterPaint { to_gfx, active, spatial, reach, escapes })
		.is_err()
	{
		unreachable!("css hands out each filter function id once");
	}
	id
}

/// Registers a CSS image function (`background-image` layers and the like).
///
/// `name(…)` parses with `parse` ([`css::register_image_fn`]) and
/// paints each tile as the paint `to_gfx` makes of it. Apps and plugins call
/// this at any time, before parsing the sheets that use it.
///
/// # Panics
/// As [`css::register_image_fn`].
pub fn register_image_fn(name: &'static str, parse: ParseArgs, to_gfx: ImageToGfx) -> ImageFnId {
	let id = css::register_image_fn(name, parse);
	if IMAGES[id.index()].set(to_gfx).is_err() {
		unreachable!("css hands out each image function id once");
	}
	id
}

/// Registers a paint source.
///
/// A `background-image` layer `paint(name[, <arg>]*)` runs `paint` for the
/// boxes that use it, and only those
/// ([`css::register_paint_name`]). Apps and plugins call this at any time,
/// before parsing the sheets that use it.
///
/// # Panics
/// As [`css::register_paint_name`].
pub fn register_paint_source(name: &'static str, paint: PaintSource) -> PaintSourceId {
	let id = css::register_paint_name(name);
	if PAINTS[id.index()].set(paint).is_err() {
		unreachable!("css hands out each paint source id once");
	}
	id
}

/// Registers an analytic layer shape elements may clip to, returning its
/// id. Effect crates and plugins call this at any time: a style takes the
/// first registered shape whose [`LayerShape::has`] accepts it.
///
/// # Panics
/// When [`MAX_LAYER_SHAPES`] are registered.
pub fn register_layer_shape(shape: LayerShape) -> LayerShapeId {
	let _register = SHAPE_REGISTER.lock();
	let count = SHAPE_COUNT.load(Ordering::Relaxed);
	assert!(count < MAX_LAYER_SHAPES, "all {MAX_LAYER_SHAPES} layer shape ids are taken");
	if SHAPES[count].set(shape).is_err() {
		unreachable!("layer shape ids are handed out once, under the lock");
	}
	SHAPE_COUNT.store(count + 1, Ordering::Release);
	LayerShapeId(count as u8)
}

/// The paint half of registered filter function `id`.
pub fn filter(id: FilterFnId) -> Option<&'static FilterPaint> {
	FILTERS[id.index()].get()
}

/// The paint registered image function `id` makes of `args` over a tile of
/// `size`.
pub fn image(
	style: &ComputedStyle,
	id: ImageFnId,
	args: &[Value],
	size: gfx::Size,
) -> Option<gfx::Paint> {
	IMAGES[id.index()].get()?(style, args, size)
}

/// The painter of paint source `id`.
pub fn paint_source(id: PaintSourceId) -> Option<PaintSource> {
	PAINTS[id.index()].get().copied()
}

/// The first registered layer shape whose [`LayerShape::has`] accepts
/// `style`: one call per registered shape until one does, so the paint look
/// keeps the answer per computed style.
pub fn shape_of(style: &ComputedStyle) -> Option<LayerShapeId> {
	SHAPES[..SHAPE_COUNT.load(Ordering::Acquire)]
		.iter()
		.position(|shape| shape.get().is_some_and(|shape| (shape.has)(style)))
		.map(|i| LayerShapeId(i as u8))
}

/// Registered layer shape `id`.
pub fn layer_shape(id: LayerShapeId) -> &'static LayerShape {
	match SHAPES[id.index()].get() {
		Some(shape) => shape,
		None => unreachable!("layer shape ids come from registration"),
	}
}
