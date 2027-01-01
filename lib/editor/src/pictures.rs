//! The pictures a rendered document shows (the rich Markdown editor's
//! images, a Word document's pictures), decoded off the UI thread.
//!
//! A source seen for the first time is a request ([`Pictures::picture`],
//! [`Pictures::take_requests`]) the host answers with its bytes
//! ([`Pictures::answer`]); a worker decodes them (rasters premultiplied at
//! their natural CSS size, `@2x`/`@3x` names and PNG densities counting as
//! dense, and halved until at most [`IMAGE_MAX_PX`] wide; SVGs parsed once
//! into retained vector commands, their `<text>` drawn with the document's
//! fonts as a badge's is), [`Pictures::land`] uploads the rasters
//! and [`Pictures::take_landed`] names the sources whose picture changed
//! ([`Picture::Loading`] → [`Picture::Ready`], [`Picture::Vector`] or
//! [`Picture::Missing`]). [`Pictures::release`] frees the uploads.

use std::sync::Arc;

use stencil_code::work;
use stencil_hash::{HashMap, HashSet};
use stencil_markdown_view::Picture;
use stencil_math::Size;
use stencil_media::{Svg, SvgFonts};
use stencil_thread::Wake;
use stencil_ui::{Document, ImageKey, NodeId, gfx, text::FontSystem};

/// Raster images wider than this (device px) are scaled down on decode:
/// the column never shows more. SVGs remain vector images.
const IMAGE_MAX_PX: u32 = 2048;

/// What the view shows of an image source.
enum Asset {
	/// Asked from the host.
	Requested,
	/// Being decoded (keeping the original bytes for full-size lightbox view).
	Decoding(Arc<[u8]>, work::Handle<Result<Decoded, String>>),
	/// Uploaded raster (and its original encoded bytes).
	Ready(ImageKey, Size, Arc<[u8]>),
	/// An SVG document with a prepared drawing (and its original bytes).
	Vector(Svg, Arc<[u8]>),
	/// Missing or undecodable.
	Missing,
}

/// A worker's decoded image, ready for upload or retained painting.
enum Decoded {
	/// Premultiplied pixels with their natural size in CSS px.
	Raster(stencil_image::PremulBitmap, Size),
	/// An SVG document with a scale-independent drawing.
	Vector(Svg),
}

/// The pictures of one view (see the module docs).
pub struct Pictures {
	/// Node whose lifetime owns uploaded raster images.
	owner:    NodeId,
	/// Images by source as written.
	by_src:   HashMap<String, Asset>,
	/// Sources to ask the host for.
	requests: Vec<String>,
	/// Sources whose state changed since the last [`Self::take_landed`].
	landed:   HashSet<String>,
	/// Wakes the window when a decode lands.
	waker:    Wake,
	/// The document's SVG fonts, including for decodes before the first frame.
	fonts:    SvgFonts,
}

impl Pictures {
	/// No pictures yet; `owner` owns uploaded raster images and `waker` wakes
	/// the window when a decode lands (then call [`Self::land`]).
	pub(crate) fn new(owner: NodeId, waker: Wake, fonts: &mut FontSystem) -> Self {
		Self {
			owner,
			by_src: HashMap::default(),
			requests: Vec::new(),
			landed: HashSet::default(),
			waker,
			fonts: SvgFonts::of(fonts),
		}
	}

	/// What image `src` shows now; a first sight asks the host for it.
	pub(crate) fn picture(&mut self, src: &str) -> Picture {
		match self.by_src.get(src) {
			Some(Asset::Ready(key, size, _)) => Picture::Ready { key: *key, size: *size },
			Some(Asset::Vector(svg, _)) => Picture::Vector { svg: svg.clone() },
			Some(Asset::Missing) => Picture::Missing,
			Some(Asset::Requested | Asset::Decoding(..)) => Picture::Loading { size: None },
			None => {
				self.by_src.insert(src.to_owned(), Asset::Requested);
				self.requests.push(src.to_owned());
				Picture::Loading { size: None }
			},
		}
	}

	/// The original encoded bytes of loaded image `src`, for full-size viewing.
	pub(crate) fn bytes(&self, src: &str) -> Option<Arc<[u8]>> {
		match self.by_src.get(src) {
			Some(Asset::Ready(_, _, bytes) | Asset::Vector(_, bytes)) => Some(Arc::clone(bytes)),
			_ => None,
		}
	}

	/// The sources seen for the first time since the last call: the host
	/// answers each with [`Self::answer`].
	pub(crate) fn take_requests(&mut self) -> Vec<String> {
		std::mem::take(&mut self.requests)
	}

	/// The host's answer for image `src`: its bytes, decoded on a worker
	/// (landed by [`Self::land`]), or why there are none (it shows its chip
	/// from the next [`Self::take_landed`]).
	pub(crate) fn answer(&mut self, src: &str, bytes: Result<Arc<[u8]>, String>) {
		let state = match bytes {
			Ok(bytes) => Asset::Decoding(
				Arc::clone(&bytes),
				work::spawn(
					DecodeTask { bytes, name: src.to_owned(), fonts: self.fonts.clone(), done: false },
					self.waker.clone(),
				),
			),
			Err(error) => {
				tracing::debug!(src, %error, "an image is unavailable");
				Asset::Missing
			},
		};
		let missing = matches!(state, Asset::Missing);
		self.by_src.insert(src.to_owned(), state);
		if missing {
			self.landed.insert(src.to_owned());
			self.waker.wake();
		}
	}

	/// Lands finished decodes, uploading rasters; true while some are still
	/// decoding.
	pub(crate) fn land(&mut self, doc: &mut Document) -> bool {
		let mut busy = false;
		for (src, asset) in &mut self.by_src {
			let Asset::Decoding(bytes, handle) = asset else {
				continue;
			};
			let mut out = None;
			let done = handle.drain(|d| out = Some(d));
			let bytes = Arc::clone(bytes);
			*asset = match out {
				Some(Ok(Decoded::Raster(bitmap, size))) => {
					let key = doc.add_mipmapped_image_for(self.owner, gfx::ImageData {
						width:  bitmap.width,
						height: bitmap.height,
						format: gfx::ImageFormat::Rgba8Premul,
						bytes:  bytemuck::allocation::cast_vec(bitmap.pixels),
					});
					Asset::Ready(key, size, bytes)
				},
				Some(Ok(Decoded::Vector(svg))) => Asset::Vector(svg, bytes),
				Some(Err(error)) => {
					tracing::warn!(%error, "cannot decode an image");
					Asset::Missing
				},
				None if done => Asset::Missing,
				None => {
					busy = true;
					continue;
				},
			};
			self.landed.insert(src.clone());
		}
		#[cfg(wasm)]
		if busy {
			work::drive(doc);
		}
		busy
	}

	/// The sources whose picture changed since the last call.
	pub(crate) fn take_landed(&mut self) -> HashSet<String> {
		std::mem::take(&mut self.landed)
	}

	/// Frees the uploaded images (call before dropping the view).
	pub(crate) fn release(&mut self, doc: &mut Document) {
		for (_, asset) in self.by_src.drain() {
			if let Asset::Ready(key, ..) = asset {
				doc.release_image_for(self.owner, key);
			}
		}
		self.requests.clear();
		self.landed.clear();
	}
}

/// Decodes an image on a worker; only rasters are scaled down.
struct DecodeTask {
	/// The file's bytes.
	bytes: Arc<[u8]>,
	/// Its name as written (`@2x` names are dense).
	name:  String,
	/// The fonts an SVG's `<text>` draws with.
	fonts: SvgFonts,
	/// Published.
	done:  bool,
}

impl work::Task for DecodeTask {
	type Out = Result<Decoded, String>;

	fn run(&mut self, _budget: &work::Budget, out: &mut Vec<Self::Out>) -> bool {
		if !self.done {
			self.done = true;
			out.push(decode(&self.bytes, &self.name, &self.fonts));
		}
		true
	}
}

/// Decodes raster `bytes` premultiplied, at most [`IMAGE_MAX_PX`] wide,
/// preserving their natural CSS size (`@2x` names and PNG densities count
/// as dense). SVGs are parsed once into scale-independent retained commands,
/// their `<text>` drawn with `fonts`.
fn decode(bytes: &[u8], name: &str, fonts: &SvgFonts) -> Result<Decoded, String> {
	let _span = tracing::debug_span!("decode_picture", bytes = bytes.len()).entered();
	let limits = stencil_image::Limits { side: 32_768, pixels: 100_000_000 };
	let path = name.split(['?', '#']).next().unwrap_or(name);
	let format = stencil_image::Format::sniff(bytes).or_else(|| {
		std::path::Path::new(path)
			.extension()
			.and_then(|e| e.to_str())
			.and_then(stencil_image::Format::from_extension)
			.filter(|f| f.extension_only())
	});
	if let Some(format) = format {
		let bitmap = stencil_image::decode(format, bytes, limits).map_err(|e| e.to_string())?;
		let density = if name.contains("@2x.") {
			2.0
		} else if name.contains("@3x.") {
			3.0
		} else {
			// Only a PNG's whole-screen density (144 dpi → 2) means retina;
			// any other stored dpi is print metadata, as browsers treat it.
			stencil_image::read_info(format, bytes)
				.ok()
				.filter(|i| i.format == stencil_image::Format::Png)
				.map_or(1.0, |i| i.screen_scale())
		};
		let size = Size::new(bitmap.width as f32 / density, bitmap.height as f32 / density);
		let mut bitmap = bitmap.premultiply();
		while bitmap.width > IMAGE_MAX_PX {
			bitmap = stencil_image::halve(&bitmap);
		}
		return Ok(Decoded::Raster(bitmap, size));
	}
	let svg = Svg::parse(bytes, Some(fonts)).map_err(|e| e.to_string())?;
	svg.drawing();
	Ok(Decoded::Vector(svg))
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgba8;
	use stencil_ui::text::FontSystem;

	use super::*;

	fn size_at(scale: f64) -> Size {
		let mut png = Vec::new();
		stencil_image::encode_png_at_scale(
			40,
			20,
			&[Rgba8::new(255, 0, 0, 255); 800],
			scale,
			&mut png,
		)
		.unwrap();
		match decode(&png, "plot.png", &SvgFonts::from_system(FontSystem::new())).unwrap() {
			Decoded::Raster(_, size) => size,
			Decoded::Vector(_) => panic!("decoded a PNG as a vector"),
		}
	}

	#[test]
	fn print_dpi_keeps_natural_size_and_retina_png_halves() {
		// 300 dpi (a Matplotlib figure) is print metadata: one pixel per point.
		assert_eq!(size_at(300.0 / 72.0), Size::new(40.0, 20.0));
		// 144 dpi is a 2× screenshot.
		assert_eq!(size_at(2.0), Size::new(20.0, 10.0));
	}
}
