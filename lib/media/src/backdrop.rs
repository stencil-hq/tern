//! [`Backdrop`]: what to show under an image's transparent pixels, for the
//! image viewer's stage and for the plate a chat draws under a picture.
//!
//! A transparent image reads against whatever shows through it, and no one
//! backdrop suits them all: light text on clear glass fights a dark
//! checkerboard's squares, a black icon vanishes on it. Composited over
//! black, a pixel's lightness is its premultiplied luma `u`; over white,
//! `1 − (a − u)`. The backdrop over which the image's lightness spreads wider
//! (the larger variance) shows its content in more contrast and replaces the
//! theme's checkerboard; when neither wins by [`SPREAD`] the checkerboard
//! stays. It stays too for an image at least [`OPAQUE`] covered (a photo
//! with a soft hole or clear corners): the backdrop shows only there, where
//! seeing the transparency is the point.
//!
//! The dominant color alone would mislead: a translucent dark panel carrying
//! light text is mostly dark, yet its text reads only over black.
//!
//! Area misleads too: a chart drawn for a light page pairs near-black labels
//! with pale bars, and by area the bars, which read over black, win, though
//! the labels are what must read. So a drawing's text decides first
//! ([`Backdrop::of_drawing`]), measured alone; the whole picture decides only
//! where the text reads alike over both or sits on the drawing's own fills.
//! An SVG is measured on a picture [`Backdrop::MEASURE_SIDE`] px on its
//! longer side ([`Backdrop::of_svg`]), so every view of it decides alike.

use std::convert::identity;

use stencil_color::PremulRgba8;
use stencil_image::{Bitmap, PremulBitmap};
use stencil_math::{Rect, Size};

use crate::Svg;

/// How many times the variance of an image's lightness over one solid
/// backdrop must exceed its variance over the other for that one to replace
/// the checkerboard.
const SPREAD: f64 = 1.5;
/// The mean coverage (alpha) from which an image keeps the checkerboard.
const OPAQUE: f64 = 2.0 / 3.0;
/// About how many pixels are measured: larger images are sampled on a grid.
const SAMPLES: u64 = 1 << 20;

/// What shows under an image's transparent pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backdrop {
	/// Nothing: no pixel is transparent.
	#[default]
	None,
	/// The theme's own ground (a checkerboard on the image viewer's stage):
	/// the image reads alike over dark and light.
	Checker,
	/// A solid dark ground: the image's content is light.
	Dark,
	/// A solid light ground: the image's content is dark.
	Light,
}

impl Backdrop {
	/// The longer side (px) of the picture an SVG's backdrop is measured on.
	pub const MEASURE_SIDE: f32 = 256.0;

	/// Px per SVG px of `svg`'s measuring picture: [`Self::MEASURE_SIDE`] on
	/// its longer side.
	pub fn measure_scale(svg: &Svg) -> f32 {
		let Size { w, h } = svg.size();
		Self::MEASURE_SIDE / w.max(h)
	}

	/// The backdrop `svg` reads on, `pixels` its picture at `scale` px per
	/// SVG px ([`Self::measure_scale`]): its text decides first
	/// ([`Self::of_drawing`]). Remembered for `svg` and its clones
	/// ([`Self::measured`]).
	pub fn of_svg(svg: &Svg, pixels: &PremulBitmap, scale: f32) -> Self {
		*svg.0.backdrop.get_or_init(|| {
			let mut text = Vec::new();
			svg.tree().root.for_each_text(&mut |node| {
				text.push(Rect::from_array(node.abs_bounding_box.to_array().map(|v| v * scale)));
			});
			Self::of_drawing(pixels, text)
		})
	}

	/// What `svg` (or a clone) was measured to read on ([`Self::of_svg`]);
	/// `None` before.
	pub fn measured(svg: &Svg) -> Option<Self> {
		svg.0.backdrop.get().copied()
	}

	/// The backdrop `bitmap` reads on, its pixels premultiplied by `premul`
	/// (`Rgba8::premultiply` for straight pixels, the identity for
	/// premultiplied ones). Only complete rows within the declared height
	/// count; without any, the image needs no backdrop.
	pub fn of<P: Copy>(bitmap: &Bitmap<P>, premul: impl Fn(P) -> PremulRgba8) -> Self {
		let Some((width, _, pixels)) = complete_rows(bitmap) else {
			return Self::None;
		};
		if pixels.iter().all(|&px| premul(px).0[3] == u8::MAX) {
			return Self::None;
		}
		let step = (pixels.len() as u64).div_ceil(SAMPLES).isqrt().max(1) as usize;
		let mut spread = Spread::default();
		for row in pixels.chunks_exact(width).step_by(step) {
			for &px in row.iter().step_by(step) {
				spread.add(premul(px));
			}
		}
		spread.backdrop()
	}

	/// The backdrop a drawing reads on: `bitmap` is its picture, `text` the
	/// boxes its text covers, in `bitmap` px, clipped to the complete rows.
	///
	/// The pixels in those boxes decide when they read better over one solid
	/// backdrop; the whole picture ([`Backdrop::of`]) decides otherwise.
	pub fn of_drawing(bitmap: &PremulBitmap, text: impl IntoIterator<Item = Rect>) -> Self {
		let Some((width, height, pixels)) = complete_rows(bitmap) else {
			return Self::None;
		};
		// Outward to whole pixels, so text drawn smaller than one still counts.
		let span = |from: f32, len: f32, max: usize| {
			let start = (from.floor().max(0.0) as usize).min(max);
			start..((from + len).ceil().max(0.0) as usize).clamp(start, max)
		};
		let mut inked = vec![false; pixels.len()];
		for b in text {
			let xs = span(b.x, b.w, width);
			for y in span(b.y, b.h, height) {
				inked[y * width..][xs.clone()].fill(true);
			}
		}
		let mut spread = Spread::default();
		for (&px, _) in pixels.iter().zip(&inked).filter(|&(_, &on)| on) {
			spread.add(px);
		}
		match spread.backdrop() {
			solid @ (Self::Dark | Self::Light) => solid,
			_ => Self::of(bitmap, identity),
		}
	}
}

/// The same extent for the opacity check, sampling grid and text mask.
fn complete_rows<P>(bitmap: &Bitmap<P>) -> Option<(usize, usize, &[P])> {
	let width = bitmap.width as usize;
	let height = (bitmap.height as usize).min(bitmap.pixels.len().checked_div(width)?);
	(height != 0).then(|| (width, height, &bitmap.pixels[..width * height]))
}

/// The lightness of measured pixels over black (`u`, the premultiplied luma)
/// and their darkness over white (`a − u`, whose variance is their lightness's
/// there).
#[derive(Default)]
struct Spread {
	/// Σx and Σx² of `u`, then of `a − u`.
	sums:  [[u64; 2]; 2],
	/// Σ alpha.
	cover: u64,
	/// Pixels measured.
	n:     u64,
}

impl Spread {
	fn add(&mut self, px: PremulRgba8) {
		let [r, g, b, a] = px.0;
		// BT.601 luma (`Rgb8::luma`): at most `a`, as no channel exceeds it.
		let u = (77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)) >> 8;
		for (sum, x) in self.sums.iter_mut().zip([u, u32::from(a) - u]) {
			sum[0] += u64::from(x);
			sum[1] += u64::from(x * x);
		}
		self.cover += u64::from(a);
		self.n += 1;
	}

	/// The backdrop the measured pixels read on: the checkerboard when none
	/// were measured, they are mostly covered or neither backdrop wins.
	fn backdrop(&self) -> Backdrop {
		if self.n == 0 {
			return Backdrop::Checker;
		}
		let n = self.n as f64;
		if self.cover as f64 / n >= OPAQUE * 255.0 {
			return Backdrop::Checker;
		}
		let variance = |[s, s2]: [u64; 2]| {
			let mean = s as f64 / n;
			s2 as f64 / n - mean * mean
		};
		let (dark, light) = (variance(self.sums[0]), variance(self.sums[1]));
		if dark > light * SPREAD {
			Backdrop::Dark
		} else if light > dark * SPREAD {
			Backdrop::Light
		} else {
			Backdrop::Checker
		}
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgba8;

	use super::*;

	/// A 10×10 straight bitmap: `ground` with an `ink` stripe over its top
	/// `rows` rows.
	fn bitmap(ground: Rgba8, ink: Rgba8, rows: usize) -> Bitmap {
		let mut pixels = vec![ground; 100];
		pixels[..rows * 10].fill(ink);
		Bitmap { width: 10, height: 10, pixels }
	}

	fn of(bitmap: &Bitmap) -> Backdrop {
		Backdrop::of(bitmap, Rgba8::premultiply)
	}

	#[test]
	fn ink_on_clear_ground_gets_the_opposite_backdrop() {
		let clear = Rgba8::TRANSPARENT;
		assert_eq!(of(&bitmap(clear, Rgba8::new(240, 240, 240, 255), 2)), Backdrop::Dark);
		assert_eq!(of(&bitmap(clear, Rgba8::new(10, 10, 10, 255), 2)), Backdrop::Light);
	}

	#[test]
	fn no_complete_row_needs_no_backdrop() {
		for (width, height, len) in [(0, 1, 1), (1, 0, 1), (10, 10, 0), (2, 1, 1)] {
			let image = Bitmap { width, height, pixels: vec![Rgba8::TRANSPARENT; len] };
			assert_eq!(of(&image), Backdrop::None);
			let text = Rect::new(0.0, 0.0, 10.0, 10.0);
			assert_eq!(Backdrop::of_drawing(&image.premultiply(), [text]), Backdrop::None);
		}
	}

	#[test]
	fn backdrop_measures_only_complete_rows_inside_the_picture() {
		let clear = Rgba8::TRANSPARENT;
		let black = Rgba8::new(0, 0, 0, 255);
		let mut image = Bitmap { width: 2, height: 1, pixels: vec![black, black, clear, clear] };
		assert_eq!(of(&image), Backdrop::None);
		image.height = u32::MAX;
		image.pixels = vec![black, clear, black];
		// Counting the trailing ink would make the picture two thirds opaque.
		assert_eq!(of(&image), Backdrop::Light);
		let text = Rect::new(-0.5, 0.0, 3.0, 10.0);
		assert_eq!(Backdrop::of_drawing(&image.premultiply(), [text]), Backdrop::Light);
	}

	#[test]
	fn light_text_on_a_translucent_dark_panel_reads_over_dark() {
		// Mostly dark by area, as a dominant color would say; its text still
		// needs black under it.
		let panel = Rgba8::new(20, 24, 32, 150);
		assert_eq!(of(&bitmap(panel, Rgba8::new(220, 220, 225, 255), 1)), Backdrop::Dark);
		// Dark text on a translucent light card is the mirror case.
		let card = Rgba8::new(250, 250, 250, 150);
		assert_eq!(of(&bitmap(card, Rgba8::new(30, 30, 30, 255), 1)), Backdrop::Light);
	}

	#[test]
	fn an_image_reading_alike_on_both_keeps_the_checkerboard() {
		let opaque = bitmap(Rgba8::new(90, 90, 90, 255), Rgba8::new(160, 160, 160, 255), 5);
		assert_eq!(of(&opaque), Backdrop::None);
		// One clear corner pixel in a mid-gray picture.
		let mut corner = opaque;
		corner.pixels[0] = Rgba8::TRANSPARENT;
		assert_eq!(of(&corner), Backdrop::Checker);
		// A light picture with a clear band: light over black, yet mostly
		// covered, so its hole shows as one.
		let band = bitmap(Rgba8::new(240, 240, 240, 255), Rgba8::TRANSPARENT, 2);
		assert_eq!(of(&band), Backdrop::Checker);
		// Nothing drawn at all.
		assert_eq!(of(&bitmap(Rgba8::TRANSPARENT, Rgba8::TRANSPARENT, 0)), Backdrop::Checker);
	}

	/// A 40×20 premultiplied chart on clear ground, drawn for a page of the
	/// opposite lightness to `ink`: `fill` bars over its lower half, a row
	/// of one-pixel `ink` label strokes along its top. Returns it and the
	/// label's box.
	fn chart(fill: Rgba8, ink: Rgba8) -> (PremulBitmap, Rect) {
		let mut pixels = vec![Rgba8::TRANSPARENT; 800];
		pixels[400..].fill(fill);
		for x in (2..38).step_by(2) {
			pixels[40 + x] = ink;
			pixels[80 + x] = ink;
		}
		let pixels = pixels.into_iter().map(Rgba8::premultiply).collect();
		(Bitmap { width: 40, height: 20, pixels }, Rect::new(2.0, 1.0, 36.0, 2.0))
	}

	#[test]
	fn a_drawings_text_outweighs_its_fills() {
		// Pale bars and near-black labels, drawn for a light page: by area
		// the bars read over black, but the labels need white.
		let (light_page, label) = chart(Rgba8::new(224, 227, 231, 255), Rgba8::new(23, 25, 28, 255));
		assert_eq!(Backdrop::of(&light_page, identity), Backdrop::Dark);
		assert_eq!(Backdrop::of_drawing(&light_page, [label]), Backdrop::Light);
		// The dark page's chart: deep bars, near-white labels.
		let (dark_page, label) = chart(Rgba8::new(54, 59, 67, 255), Rgba8::new(232, 234, 237, 255));
		assert_eq!(Backdrop::of(&dark_page, identity), Backdrop::Light);
		assert_eq!(Backdrop::of_drawing(&dark_page, [label]), Backdrop::Dark);
	}

	#[test]
	fn text_clipped_to_available_rows_still_outweighs_the_picture() {
		let (mut image, label) = chart(Rgba8::new(224, 227, 231, 255), Rgba8::new(23, 25, 28, 255));
		image.height += 1;
		// The second box is below the available rows.
		let text = [label, Rect::new(0.0, 20.0, 40.0, 1.0)];
		assert_eq!(Backdrop::of(&image, identity), Backdrop::Dark);
		assert_eq!(Backdrop::of_drawing(&image, text), Backdrop::Light);
	}

	#[test]
	fn text_on_its_own_fill_leaves_the_choice_to_the_picture() {
		// A label inside an opaque bar reads alike over both; the pale bar,
		// over black, decides.
		let (mut bitmap, _) = chart(Rgba8::new(224, 227, 231, 255), Rgba8::new(23, 25, 28, 255));
		let ink = Rgba8::new(23, 25, 28, 255).premultiply();
		bitmap.pixels[12 * 40 + 4..12 * 40 + 24]
			.iter_mut()
			.step_by(2)
			.for_each(|px| *px = ink);
		let in_bar = Rect::new(4.0, 12.0, 20.0, 1.0);
		assert_eq!(Backdrop::of_drawing(&bitmap, [in_bar]), Backdrop::Dark);
		// No text at all.
		assert_eq!(Backdrop::of_drawing(&bitmap, []), Backdrop::Dark);
	}
}
