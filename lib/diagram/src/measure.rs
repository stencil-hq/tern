//! Layout text metrics for labels in the page's sans (Geist): each character
//! advances its own width in the face it draws in ([`Advances`]), plus the
//! page's letter spacing.

use std::sync::{Arc, OnceLock};

use merman::svg::{
	DeterministicTextMeasurer, MeasurementProfileId, TextMeasurementPolicy, TextMeasurementProfile,
	TextMeasurementProfileIdentity, TextMeasurer, TextMetrics, TextStyle, WrapMode,
};
use parking_lot::Mutex;
use stencil_hash::HashMap;

use crate::LabelFonts;

/// Letter spacing every label inherits from the page's `body`
/// (`letter-spacing:-.003em` at `font-size:14px`), in px. mermaid measures
/// labels in a scratch node appended to `body`, so layout sees it too; CSS
/// inherits the computed length, so it does not scale with the label's size.
pub const LETTER_SPACING_PX: f64 = -0.042;

/// Geist's ascent in em: the hhea ascender, 1005 per 1000 (the OS/2 typo
/// ascender is the same, and the font sets `USE_TYPO_METRICS`).
pub const ASCENT_EM: f64 = 1.005;

/// Geist's descent in em: the hhea descender, 295 per 1000, no line gap.
pub const DESCENT_EM: f64 = 0.295;

/// Height of an SVG `<text>` bounding box in em: ascent + descent.
const BBOX_HEIGHT_EM: f64 = ASCENT_EM + DESCENT_EM;

/// Advance in em of a character no face maps (it draws as a missing glyph).
const UNMAPPED_EM: f64 = 0.5;

/// Advances in em of the characters of a diagram's source, each in the face
/// it draws in: Geist, or the face the text stack falls back to for a
/// character Geist lacks ([`crate::Fonts`]).
pub type Advances = HashMap<char, f64>;

/// The advance in em of `ch`, as `advances` lists it.
pub fn advance_em(advances: &Advances, ch: char) -> f64 {
	advances.get(&ch).copied().unwrap_or(UNMAPPED_EM)
}

/// The width in px of `text` at `size` px: its characters' advances plus the
/// inherited letter spacing after each.
pub fn width_px(advances: &Advances, text: &str, size: f64) -> f64 {
	text
		.chars()
		.filter(|&ch| ch != '\u{00ad}')
		.map(|ch| advance_em(advances, ch) * size + LETTER_SPACING_PX)
		.sum::<f64>()
		.max(0.0)
}

/// The measurement policy for [`render`](crate::render): a character
/// advances its own width in `advances` plus the inherited letter spacing;
/// SVG text boxes are Geist's ascent + descent tall.
pub(super) fn policy(
	advances: Arc<Advances>,
	fonts: Arc<Mutex<LabelFonts>>,
) -> TextMeasurementPolicy {
	let id = MeasurementProfileId::new("stencil.sans").expect("static profile id is valid");
	let identity =
		TextMeasurementProfileIdentity::new(id, "2").expect("static profile version is valid");
	TextMeasurementPolicy::uniform(TextMeasurementProfile::new(
		identity,
		Arc::new(Sans { advances, fonts, bold: OnceLock::new() }),
	))
}

/// Geist metrics on top of merman's fixed-width measurer: no uniform advance
/// but the letter spacing, each character's own advance added to it.
struct Sans {
	/// Advances of the source's characters in regular weight.
	advances: Arc<Advances>,
	fonts:    Arc<Mutex<LabelFonts>>,
	/// Only populated if the diagram actually measures bold text.
	bold:     OnceLock<Advances>,
}

impl Sans {
	fn advances(&self, style: &TextStyle) -> &Advances {
		let bold = style.font_weight.as_deref().is_some_and(|weight| {
			weight.eq_ignore_ascii_case("bold")
				|| weight.eq_ignore_ascii_case("bolder")
				|| weight.parse::<f64>().is_ok_and(|weight| weight >= 600.0)
		});
		if bold {
			self.bold.get_or_init(|| {
				self
					.fonts
					.lock()
					.bold_advances(self.advances.keys().copied())
			})
		} else {
			&self.advances
		}
	}

	/// The measurer for `style`'s size: the letter spacing is its only
	/// uniform advance, a constant length, so per em it depends on the size.
	fn at(style: &TextStyle) -> DeterministicTextMeasurer {
		DeterministicTextMeasurer {
			char_width_factor:  LETTER_SPACING_PX / style.font_size.max(1.0),
			line_height_factor: 0.0,
		}
	}

	/// `getBBox().height` of a one-line SVG `<text>` in `style` (zero for blank
	/// text, which has no box).
	fn bbox_height(text: &str, style: &TextStyle) -> f64 {
		if text.trim().is_empty() {
			0.0
		} else {
			BBOX_HEIGHT_EM * style.font_size.max(1.0)
		}
	}
}

impl TextMeasurer for Sans {
	fn measure(&self, text: &str, style: &TextStyle) -> TextMetrics {
		self.measure_wrapped(text, style, None, WrapMode::SvgLike)
	}

	fn measure_wrapped(
		&self,
		text: &str,
		style: &TextStyle,
		max_width: Option<f64>,
		wrap_mode: WrapMode,
	) -> TextMetrics {
		self
			.measure_wrapped_with_raw_width(text, style, max_width, wrap_mode)
			.0
	}

	fn measure_wrapped_with_raw_width(
		&self,
		text: &str,
		style: &TextStyle,
		max_width: Option<f64>,
		wrap_mode: WrapMode,
	) -> (TextMetrics, Option<f64>) {
		let advances = self.advances(style);
		Self::at(style).measure_wrapped_with_advances(text, style, max_width, wrap_mode, &|ch| {
			Some(advance_em(advances, ch))
		})
	}

	/// One decoded line of an HTML label, as its wrapping measures candidate
	/// lines: no markup or line breaks left to read, and soft hyphens
	/// (U+00AD) the line did not break at have no advance.
	fn measure_html_line_width_px(&self, text: &str, style: &TextStyle) -> f64 {
		width_px(self.advances(style), text, style.font_size.max(1.0))
	}

	/// mermaid's `calculateTextDimensions` measures the whitespace-collapsed
	/// text and rounds the SVG text box.
	fn measure_mermaid_calculate_text_dimensions(
		&self,
		text: &str,
		style: &TextStyle,
	) -> TextMetrics {
		let collapsed = text
			.split([' ', '\t', '\r', '\n'])
			.filter(|word| !word.is_empty());
		let collapsed = collapsed.collect::<Vec<_>>().join(" ");
		TextMetrics {
			width:      self.measure_svg_simple_text_bbox_width_for_wrap_px(&collapsed, style),
			height:     Self::bbox_height(&collapsed, style).round(),
			line_count: 1,
		}
	}

	fn measure_svg_simple_text_bbox_height_px(&self, text: &str, style: &TextStyle) -> f64 {
		Self::bbox_height(text, style)
	}

	fn measure_svg_tspan_text_bbox_height_px(&self, text: &str, style: &TextStyle) -> f64 {
		Self::bbox_height(text, style)
	}
}
