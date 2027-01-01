//! Shapes merman's HTML labels like the page's CSS before SVG fallback, then
//! sets reading order and baselines on the generated SVG text.

use std::{borrow::Cow, sync::Arc};

use merman::svg::{RenderResult, SvgPostprocessContext, SvgPostprocessor};
use stencil_xml::{self as xml, Node};

use crate::{
	Edit, apply_edits, config, has_class,
	measure::{self, ASCENT_EM, Advances, DESCENT_EM},
	set_attribute,
};

/// `line-height:1.5` of mermaid's label `div`, which the `p` inherits.
const LABEL_LINE_HEIGHT: f64 = 1.5;

/// Applies the page CSS effects merman's SVG text fallback cannot derive from
/// the label markup, while the labels are still HTML:
///
/// - The root `#id{font-size}` / `#id svg{font-size}` rules take
///   `themeVariables.fontSize` verbatim, as mermaid serializes it (`12.5px`);
///   merman truncates fractional sizes (`12px`), which would shrink every node
///   label and change where wrapped labels break.
/// - Edge and cluster labels: mermaid sizes their `foreignObject` from text
///   measured at the diagram font size, but the theme CSS shrinks the text to
///   [`config::SMALL_LABEL_PX`]. The label `div` (`display:table-cell`) then
///   shrink-wraps the smaller text at the `foreignObject`'s top-left corner, so
///   the visible text (and the edge label's `labelBkg` box) is the small line
///   (`1.5` times its size tall), not the measured box. The `foreignObject` is
///   resized to that line so merman's fallback centers the text and sizes the
///   background on it (and clips it there, as the `foreignObject` viewport
///   does).
pub struct PageLabels {
	/// Advances of the source's characters, as layout measures them
	/// ([`crate::measure::policy`]).
	advances: Arc<Advances>,
}

impl PageLabels {
	/// The pass for a diagram whose characters advance as `advances` lists.
	pub const fn new(advances: Arc<Advances>) -> Self {
		Self { advances }
	}
}

impl SvgPostprocessor for PageLabels {
	fn name(&self) -> &'static str {
		"stencil-page-labels"
	}

	fn process<'a>(
		&self,
		svg: Cow<'a, str>,
		_ctx: &SvgPostprocessContext<'_>,
	) -> RenderResult<Cow<'a, str>> {
		let edits = {
			let Ok(doc) = xml::Document::parse(&svg) else {
				tracing::warn!("the diagram's SVG does not parse; labels keep merman's layout");
				return Ok(svg);
			};
			let mut edits = Vec::new();
			let root_id = doc.root_element().attribute("id").unwrap_or_default();
			for node in doc.descendants() {
				if node.has_tag_name("style") {
					for text in node.children().filter(Node::is_text) {
						fix_root_font_size(&svg, text, root_id, &mut edits);
					}
				} else if node.tag_name().name() == "foreignObject" {
					shrink_small_label(&svg, node, &self.advances, &mut edits);
				}
			}
			edits
		};
		if edits.is_empty() {
			return Ok(svg);
		}
		let mut svg = svg.into_owned();
		apply_edits(&mut svg, edits);
		Ok(Cow::Owned(svg))
	}
}

/// Rewrites the `font-size` of the stylesheet's root rules (`#id{…}` and
/// `#id svg{…}`) to the page's `themeVariables.fontSize`.
fn fix_root_font_size(svg: &str, text: Node, root_id: &str, edits: &mut Vec<Edit>) {
	if root_id.is_empty() {
		return;
	}
	let range = text.range();
	let css = &svg[range.clone()];
	let mut out = String::with_capacity(css.len());
	let mut rest = css;
	let mut changed = false;
	for selector in [format!("#{root_id}{{"), format!("#{root_id} svg{{")] {
		let Some(start) = rest.find(&selector) else {
			continue;
		};
		let body_start = start + selector.len();
		let Some(body_len) = rest[body_start..].find('}') else {
			continue;
		};
		let body = &rest[body_start..body_start + body_len];
		let Some(size_at) = body.find("font-size:") else {
			continue;
		};
		let value_start = size_at + "font-size:".len();
		let value_end = body[value_start..]
			.find(';')
			.map_or(body.len(), |end| value_start + end);
		out.push_str(&rest[..body_start + value_start]);
		out.push_str(config::FONT_SIZE);
		rest = &rest[body_start + value_end..];
		changed = true;
	}
	if changed {
		out.push_str(rest);
		edits.push(Edit { at: range, text: out });
	}
}

/// Resizes an edge or cluster label's `foreignObject` to its small text line
/// (see [`PageLabels`]).
fn shrink_small_label(svg: &str, object: Node, advances: &Advances, edits: &mut Vec<Edit>) {
	let small = object
		.ancestors()
		.skip(1)
		.any(|ancestor| has_class(ancestor, "edgeLabel") || has_class(ancestor, "cluster-label"));
	if !small {
		return;
	}
	// Authored rows: the label's text split at `<br>`.
	let mut rows = vec![String::new()];
	for node in object.descendants() {
		if node.tag_name().name() == "br" {
			rows.push(String::new());
		} else if let (true, Some(text), Some(row)) = (node.is_text(), node.text(), rows.last_mut()) {
			row.push_str(text);
		}
	}
	let rows: Vec<&str> = rows.iter().map(|row| row.trim()).collect();
	if rows.iter().all(|row| row.is_empty()) {
		return;
	}
	// mermaid pins labels that overflowed its wrapping width to a fixed-width
	// `display:table` div; those keep the width and re-wrap the smaller text.
	let fixed_width = object
		.descendants()
		.find(|node| node.tag_name().name() == "div")
		.and_then(|div| div.attribute("style"))
		.and_then(|style| css_px(style, "width"));
	let (width, lines) = if let Some(width) = fixed_width {
		(
			width,
			rows
				.iter()
				.map(|row| wrapped_lines(row, width, advances))
				.sum(),
		)
	} else {
		let width = rows
			.iter()
			.map(|row| measure::width_px(advances, row, config::SMALL_LABEL_PX))
			.fold(0.0, f64::max);
		(width, rows.len())
	};
	#[expect(clippy::cast_precision_loss, reason = "line counts are far below 2^52")]
	let height = lines as f64 * config::SMALL_LABEL_PX * LABEL_LINE_HEIGHT;
	set_attribute(svg, object, "width", &width.to_string(), edits);
	set_attribute(svg, object, "height", &height.to_string(), edits);
}

/// Lines `row` takes at the small label size when its words wrap greedily at
/// `width` px.
fn wrapped_lines(row: &str, width: f64, advances: &Advances) -> usize {
	let size = config::SMALL_LABEL_PX;
	let space = measure::width_px(advances, " ", size);
	let mut lines = 1;
	let mut used = 0.0;
	for word in row.split(' ').filter(|word| !word.is_empty()) {
		let len = measure::width_px(advances, word, size);
		if used > 0.0 && used + space + len > width {
			lines += 1;
			used = len;
		} else if used > 0.0 {
			used += space + len;
		} else {
			used = len;
		}
	}
	lines
}

/// Isolate the *contents* of a mixed label rather than setting `direction`
/// on its box: changing direction also swaps SVG's start and end anchors.
pub(super) fn set_label_bidi(text: Node, edits: &mut Vec<Edit>) {
	if text
		.descendants()
		.filter(Node::is_text)
		.all(|node| node.text().is_none_or(str::is_ascii))
	{
		return;
	}
	let explicit = |node: Node| {
		node.attribute("direction").is_some()
			|| node.attribute("unicode-bidi").is_some()
			|| node.attribute("style").is_some_and(|style| {
				style
					.split(';')
					.filter_map(|decl| decl.split_once(':'))
					.any(|(name, _)| {
						let name = name.trim();
						name.eq_ignore_ascii_case("direction")
							|| name.eq_ignore_ascii_case("unicode-bidi")
					})
			})
	};
	if text
		.ancestors()
		.chain(text.descendants().skip(1))
		.any(explicit)
	{
		return;
	}
	// A positioned tspan starts a new SVG text chunk. Keep inline styling
	// spans in one isolate, but do not carry its controls across chunks.
	let positioned = |node: &Node| node.attribute("x").is_some() || node.attribute("y").is_some();
	let mut nodes = text.descendants().skip(1).peekable();
	while nodes.peek().is_some() {
		let mut parts = nodes
			.by_ref()
			.take_while(|node| !positioned(node))
			.filter(|node| node.is_text() && node.text().is_some_and(|s| !s.trim().is_empty()));
		let Some(first) = parts.next() else { continue };
		let mut last = first;
		let mut depth = 0usize;
		let mut direction = None;
		for part in std::iter::once(first).chain(parts) {
			last = part;
			// UAX #9 P2 skips the contents of explicit isolates, even when
			// the isolate and its terminator fall in different style spans.
			if direction.is_none() {
				direction = part.text().unwrap_or_default().chars().find_map(|c| {
					match c {
						'\u{2066}'..='\u{2068}' => depth += 1,
						'\u{2069}' => depth = depth.saturating_sub(1),
						_ if depth == 0 => return stencil_text::strong(c),
						_ => {},
					}
					None
				});
			}
		}
		if direction == Some(stencil_text::Direction::Rtl) {
			let start = first.range().start;
			let end = last.range().end;
			// First Strong Isolate and Pop Directional Isolate; the label's
			// original characters and markup stay in logical order.
			edits.push(Edit { at: start..start, text: "&#x2068;".into() });
			edits.push(Edit { at: end..end, text: "&#x2069;".into() });
		}
	}
}

/// Class merman gives the SVG `<text>` standing in for a `<foreignObject>`
/// label line.
pub const FALLBACK_TEXT_CLASS: &str = "merman-foreignobject-fallback-text";

/// Properties merman centers a fallback label line with, as attributes and in
/// its inline `style`.
const BASELINES: [&str; 2] = ["dominant-baseline", "alignment-baseline"];

/// Moves a fallback label line (merman centers it on its line box with
/// `dominant-baseline:central`) onto the baseline Chrome gives the HTML line:
/// ascent and descent rounded to whole px, the half-leading floored, so the
/// baseline sits `floor((line-height − A − D) / 2) + A` below the line top.
pub fn snap_fallback_baseline(svg: &str, text: Node, edits: &mut Vec<Edit>) {
	let style = text.attribute("style").unwrap_or_default();
	let (Some(size), Some(line_height), Some(y)) = (
		css_px(style, "font-size"),
		css_px(style, "line-height"),
		text
			.attribute("y")
			.and_then(|y| y.trim().parse::<f64>().ok()),
	) else {
		return;
	};
	let ascent = (ASCENT_EM * size).round();
	let descent = (DESCENT_EM * size).round();
	let baseline = ((line_height - ascent - descent) / 2.0).floor() + ascent;
	set_attribute(svg, text, "y", &(y - line_height / 2.0 + baseline).to_string(), edits);
	for name in BASELINES {
		if let Some(attr) = text.attribute_node(name) {
			// Drop ` name="value"` including the separating space.
			let range = attr.range();
			edits.push(Edit { at: range.start - 1..range.end, text: String::new() });
		}
	}
	// merman repeats both in the inline style, which outranks the attributes.
	// The raw (escaped) value splits at entities' `;` too; rejoining keeps them.
	if let Some(attr) = text.attribute_node("style") {
		let range = attr.range_value();
		let kept: Vec<&str> = svg[range.clone()]
			.split(';')
			.filter(|decl| {
				let property = decl.split(':').next().unwrap_or_default().trim();
				!BASELINES.contains(&property)
			})
			.collect();
		edits.push(Edit { at: range, text: kept.join(";") });
	}
}

/// The px value of declaration `property` in an inline `style`.
fn css_px(style: &str, property: &str) -> Option<f64> {
	style.split(';').find_map(|decl| {
		let (name, value) = decl.split_once(':')?;
		(name.trim() == property)
			.then(|| value.trim().strip_suffix("px")?.trim().parse().ok())
			.flatten()
	})
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use crate::{Fonts, Parsed, Theme, colors::Inks, restyle};

	#[test]
	fn mixed_labels_draw_in_reading_order_at_the_original_anchor() {
		let fonts = Fonts::load(Path::new("../text/tests/fixtures"));
		let inks = Inks::of(&Theme::LIGHT);
		let dot_x = |anchor: &str, attrs: &str, parent: &str, label: &str| {
			let svg = format!(
				r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 48"><g {parent}><text id="label" x="200" y="24" text-anchor="{anchor}" {attrs}>{label}<tspan stroke="black">.</tspan></text></g></svg>"#
			);
			let diagram = restyle(svg, &inks).expect("diagram SVG");
			let parsed = Parsed::new(&diagram, &fonts).expect("shaped label");
			let Some(stencil_svg::Node::Text(label)) = parsed.svg().tree().node_by_id("label") else {
				panic!("missing label");
			};
			label
				.flattened
				.children
				.iter()
				.find_map(|node| match node {
					stencil_svg::Node::Path(path) if path.stroke.is_some() => Some(path.bounding_box.x),
					_ => None,
				})
				.expect("outlined final period")
		};
		let rtl = "<tspan>۱۲: </tspan>فایل <tspan>src/main.ts</tspan> را باز کنید";
		let rows = format!(r#"<tspan>English first</tspan><tspan x="200" y="40">{rtl}</tspan>"#);
		for (anchor, opposite) in [("start", "end"), ("middle", "middle"), ("end", "start")] {
			for label in [rtl, rows.as_str()] {
				let expected = dot_x(opposite, r#"direction="rtl""#, "", label);
				assert!((dot_x(anchor, "", "", label) - expected).abs() < 0.5, "RTL at {anchor}");
			}
			let inherited = r#"style="direction:ltr""#;
			for (label, parent) in [("Open فایل now", ""), ("۱۲۳.۴۵", ""), (rtl, inherited)] {
				let expected = dot_x(anchor, r#"direction="ltr""#, "", label);
				assert!((dot_x(anchor, "", parent, label) - expected).abs() < 0.5, "LTR at {anchor}");
			}
		}
	}
}
