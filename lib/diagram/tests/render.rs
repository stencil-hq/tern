//! Every mermaid source the web prototype can render lays out in both kit
//! themes and draws (on the GPU, as the screen does); labels measure in their
//! own advances, and colors and link patterns follow the theme and the source.

use std::{
	path::Path,
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
};

use stencil_color::Rgba8;
use stencil_diagram::{Diagram, Fonts, Parsed, Theme, render};
use stencil_math::{Affine2, Size};
use stencil_media::Svg;
use stencil_svg::{
	Font, FontFamily, Group, Node, PathBuilder, PathSink, TextFlow, TypesetGlyph, TypesetMetrics,
	TypesetSpan, Typesetter,
};
use stencil_ui::{
	gfx,
	gfx::{Gpu, Renderer},
	picture::{Picture, PremulBitmap, render as draw_picture},
	text::FontSystem,
};

#[path = "../../gfx/tests/support/device.rs"]
mod test_gpu;

/// The kit's themes, named.
const THEMES: [(&str, Theme); 2] = [("light", Theme::LIGHT), ("dark", Theme::DARK)];

fn fixtures() -> Vec<(String, String)> {
	let dir = Path::new("tests/fixtures");
	let mut out: Vec<(String, String)> = std::fs::read_dir(dir)
		.expect("fixtures dir is readable")
		.map(|entry| entry.expect("fixture entry").path())
		.filter(|path| path.extension().is_some_and(|ext| ext == "mmd"))
		.map(|path| {
			let name = path
				.file_stem()
				.expect("fixture name")
				.to_string_lossy()
				.into_owned();
			let source = std::fs::read_to_string(&path).expect("fixture is UTF-8");
			(name, source)
		})
		.collect();
	out.sort();
	out
}

fn fonts_dir() -> &'static Path {
	Path::new("../text/tests/fixtures")
}

#[cfg_attr(not(target_os = "macos"), test)]
fn every_fixture_renders_and_draws_in_both_themes() {
	let fixtures = fixtures();
	assert!(!fixtures.is_empty(), "no fixtures found");
	let fonts = Fonts::load(fonts_dir());
	let mut gpu = Painter::new();
	let mut failures = Vec::new();
	for (name, source) in &fixtures {
		for (theme_name, theme) in &THEMES {
			let label = format!("{name} ({theme_name})");
			let diagram = match render(source, theme, &fonts) {
				Ok(diagram) => diagram,
				Err(err) => {
					failures.push(format!("{label}: render: {err}"));
					continue;
				},
			};
			if diagram.width <= 0.0 || diagram.height <= 0.0 {
				failures.push(format!("{label}: size {}x{}", diagram.width, diagram.height));
				continue;
			}
			if diagram.svg.contains("<foreignObject") {
				failures.push(format!("{label}: SVG still contains <foreignObject>"));
			}
			match Parsed::new(&diagram, &fonts) {
				Ok(parsed) => {
					let raster = gpu.draw(&at_2x(parsed.svg()));
					let expected = raster.width as usize * raster.height as usize;
					if raster.width == 0 || raster.height == 0 || raster.pixels.len() != expected {
						failures.push(format!(
							"{label}: raster {}x{} with {} pixels",
							raster.width,
							raster.height,
							raster.pixels.len()
						));
					} else if raster.pixels.iter().all(|px| px.0[3] == 0) {
						failures.push(format!("{label}: raster is fully transparent"));
					} else if raster.pixels[0].0[3] != 0 {
						// The page's card shows through outside the diagram's shapes.
						failures.push(format!("{label}: background is not transparent"));
					}
				},
				Err(err) => failures.push(format!("{label}: parse: {err}")),
			}
		}
	}
	assert!(failures.is_empty(), "diagram failures:\n{}", failures.join("\n"));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn pictures_on_a_background_are_opaque_in_the_theme_background() {
	let fonts = Fonts::load(fonts_dir());
	for (name, theme) in &THEMES {
		let diagram = render("graph LR\n  A --> B", theme, &fonts).expect("renders");
		let parsed = Parsed::new(&diagram, &fonts).expect("parses");
		let paper = Rgba8::from(theme.paper);
		let picture = Picture { background: Some(paper), ..at_2x(parsed.svg()) };
		let raster = Painter::new().draw(&picture);
		let bg = paper.premultiply();
		assert_eq!(raster.pixels[0], bg, "{name}: the corner shows the background");
		assert!(raster.pixels.iter().all(|px| px.0[3] == 255), "{name}: every pixel is opaque");
		assert!(raster.pixels.iter().any(|&px| px != bg), "{name}: the diagram is drawn");
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn standalone_svgs_draw_their_labels_without_fonts() {
	let fonts = Fonts::load(fonts_dir());
	let diagram = render("graph LR\n  Alpha --> Beta", &Theme::DARK, &fonts).expect("renders");
	let parsed = Parsed::new(&diagram, &fonts).expect("parses");
	let paper = Rgba8::from(Theme::DARK.paper);
	let svg = parsed.to_svg(paper);
	assert!(!svg.contains("<text"), "labels are outlines");
	let drawn = Svg::parse(svg.as_bytes(), None).expect("standalone SVG parses");
	assert_eq!(drawn.size(), Size::new(diagram.width, diagram.height));
	let picture = Picture::at_scale(drawn, 1.0).expect("a drawable size");
	let raster = Painter::new().draw(&picture);
	let bg = paper.premultiply();
	assert_eq!(raster.pixels[0], bg, "the backdrop fills the corner");
	assert!(raster.pixels.iter().all(|px| px.0[3] == 255), "opaque");
	assert!(raster.pixels.iter().any(|&px| px != bg), "the diagram is drawn");
}

/// A source's light accent class and its accent links (`classDef accent`,
/// `linkStyle … stroke:#3b6cff`) draw in the theme's accent, whatever it is.
#[test]
fn the_accent_class_and_links_take_the_theme_accent() {
	let source = std::fs::read_to_string("tests/fixtures/review-auth-flow-excerpt.mmd")
		.expect("review fixture");
	let fonts = Fonts::load(fonts_dir());
	let theme = Theme { accent: Rgba8([0xff, 0x00, 0x88, 0xff]), ..Theme::LIGHT };
	let diagram = render(&source, &theme, &fonts).expect("renders");
	assert!(!diagram.svg.contains("#eef3ff"), "the source's light accent fill is themed");
	let accent_links = diagram
		.svg
		.split("<path")
		.skip(1)
		.map(|path| &path[..path.find('>').unwrap_or(path.len())])
		.filter(|tag| tag.contains("flowchart-link") && tag.contains("stroke:#ff0088"))
		.count();
	assert_eq!(accent_links, 3, "links 1, 2 and 4 are the source's accent links");
}

/// A source's theme directive cannot recolor the diagram: it wears the
/// host's theme.
#[test]
fn theme_directives_do_not_recolor() {
	let fonts = Fonts::load(fonts_dir());
	let source = "%%{init: {\"theme\": \"forest\", \"themeVariables\": {\"primaryColor\": \
	              \"#ff0000\", \"lineColor\": \"#00ff00\"}}}%%\nflowchart LR\n  A --> B";
	let diagram = render(source, &Theme::DARK, &fonts).expect("renders");
	for color in ["#ff0000", "#00ff00"] {
		assert!(!diagram.svg.to_ascii_lowercase().contains(color), "{color} leaked in");
	}
}

/// Links draw solid unless the source dashes them (`-.->`).
#[test]
fn links_keep_the_pattern_their_source_gives_them() {
	let fonts = Fonts::load(fonts_dir());
	let diagram = render("flowchart LR\n  A --> B\n  B -.-> C\n  C --> D", &Theme::LIGHT, &fonts)
		.expect("renders");
	let parsed = Parsed::new(&diagram, &fonts).expect("parses");
	fn dashed(group: &Group) -> usize {
		group
			.children
			.iter()
			.map(|node| match node {
				Node::Group(group) => dashed(group),
				Node::Path(path) => usize::from(
					path
						.stroke
						.as_ref()
						.is_some_and(|stroke| stroke.style.dash.is_some()),
				),
				_ => 0,
			})
			.sum()
	}
	assert_eq!(dashed(parsed.svg().tree().root()), 1, "only the dotted link is dashed");
}

/// Reads the SVG weight that will be inherited by a label's text leaf.
fn label_weight<'a>(node: stencil_xml::Node<'a, '_>) -> &'a str {
	node
		.ancestors()
		.filter_map(|node| node.attribute("style"))
		.flat_map(|style| style.split(';'))
		.filter_map(|decl| decl.split_once(':'))
		.find_map(|(name, value)| (name.trim() == "font-weight").then(|| value.trim()))
		.unwrap_or("normal")
}

#[test]
fn markdown_flowchart_titles_keep_their_weight_and_fit_their_nodes() {
	let fonts = Fonts::load(fonts_dir());
	let source = include_str!("fixtures/markdown-flowchart-labels.mmd");
	for (name, theme) in &THEMES {
		let diagram = render(source, theme, &fonts).expect("renders");
		let doc = stencil_xml::Document::parse(&diagram.svg).expect("SVG");
		let mut previous_bottom = None;
		for (id, diamond, expected) in [
			(
				"-A-",
				false,
				&[
					("Read input", "700"),
					("Load the selected file", "normal"),
					("Check the required fields", "normal"),
				][..],
			),
			("-B-", true, &[("Valid input?", "700"), ("All required fields present", "normal")][..]),
			("-C-", false, &[("Continue", "normal")][..]),
		] {
			let node = doc
				.descendants()
				.find(|node| {
					node.attribute("class").is_some_and(|classes| {
						classes.split_ascii_whitespace().any(|name| name == "node")
					}) && node.attribute("id").is_some_and(|value| value.contains(id))
				})
				.expect("flowchart node");
			let label = node
				.descendants()
				.filter(|node| node.has_tag_name("use"))
				.filter_map(|node| node.attribute("href")?.strip_prefix('#'))
				.find_map(|id| {
					doc.descendants()
						.find(|node| node.attribute("id") == Some(id))
				})
				.expect("label instance");
			let viewport = label
				.children()
				.find(|node| node.has_tag_name("svg"))
				.expect("label viewport");
			let rows: Vec<_> = viewport
				.children()
				.filter(|node| node.has_tag_name("text"))
				.map(|row| {
					let leaf = row
						.descendants()
						.find(stencil_xml::Node::is_text)
						.expect("label text");
					(leaf.text().expect("text leaf"), label_weight(leaf))
				})
				.collect();
			assert_eq!(rows, expected, "{name} {id}");
			let dimension = |attr| viewport.attribute(attr).unwrap().parse::<f32>().unwrap();
			let bounds = diagram
				.node_box(|value| value.contains(id))
				.expect("node bounds");
			let (width, height) = (dimension("width"), dimension("height"));
			if diamond {
				assert!(
					width + height < bounds.w.min(bounds.h),
					"{name}: label crosses the diamond's sides"
				);
			} else {
				assert!(
					width < bounds.w && height < bounds.h,
					"{name} {id}: label exceeds its rectangle"
				);
			}
			assert!(
				previous_bottom.is_none_or(|bottom| bottom < bounds.y),
				"{name} {id}: no space between nodes for the connector"
			);
			previous_bottom = Some(bounds.y + bounds.h);
		}
	}
}

#[test]
fn bold_flowchart_runs_widen_nodes_and_survive_wrapping() {
	let fonts = Fonts::load(fonts_dir());
	let bold = "flowchart TD\n  A[\"`**MMMMMMMM**`\"]";
	let plain = "flowchart TD\n  A[\"MMMMMMMM\"]";
	let width = |source| {
		render(source, &Theme::LIGHT, &fonts)
			.expect("renders")
			.node_box(|id| id.contains("-A-"))
			.expect("node A")
			.w
	};
	assert!(width(bold) > width(plain), "layout measured the bold label as regular");

	let diagram = render(
		"flowchart TD\n  A[\"`**Wide label wraps over several bold words in this title** and ends \
		 in regular weight`\"]",
		&Theme::LIGHT,
		&fonts,
	)
	.expect("renders");
	let doc = stencil_xml::Document::parse(&diagram.svg).expect("SVG");
	let rows: Vec<_> = doc
		.descendants()
		.filter(|node| node.has_tag_name("text"))
		.collect();
	assert!(rows.len() > 1, "long label should wrap");
	let leaves: Vec<_> = rows
		.iter()
		.flat_map(|row| row.descendants().filter(stencil_xml::Node::is_text))
		.collect();
	let words = |weight| {
		leaves
			.iter()
			.filter(|&&node| label_weight(node) == weight)
			.filter_map(|node| node.text())
			.flat_map(str::split_whitespace)
			.collect::<Vec<_>>()
			.join(" ")
	};
	assert_eq!(words("700"), "Wide label wraps over several bold words in this title");
	assert_eq!(words("normal"), "and ends in regular weight");
}

/// A node's box fits its label in its own advances: eight wide letters make a
/// wider box than eight narrow ones.
#[test]
fn node_boxes_fit_proportional_labels() {
	let fonts = Fonts::load(fonts_dir());
	let width = |label: &str| {
		render(&format!("flowchart LR\n  A[{label}]"), &Theme::LIGHT, &fonts)
			.expect("renders")
			.node_box(|id| id.contains("-A-"))
			.expect("node A")
			.w
	};
	let (wide, narrow) = (width("WWWWWWWW"), width("iiiiiiii"));
	// Geist's W is 0.945em and its i 0.244em: 5.6em apart at the 13px label
	// size.
	assert!((60.0..85.0).contains(&(wide - narrow)), "{wide} vs {narrow}");
}

/// Chinese labels draw in the fallback face instead of Geist's `.notdef`
/// or nothing, and node boxes fit that face's advances. The test needs an
/// installed CJK font.
#[cfg_attr(not(target_os = "macos"), test)]
fn cjk_labels_draw_and_measure_in_the_fallback_face() {
	let style = stencil_text::TextStyle::default();
	if stencil_text::FontSystem::new()
		.face_for_char(&style, '客')
		.is_none()
	{
		return;
	}
	let fonts = Fonts::load(fonts_dir());
	let diagram = |label: &str| {
		render(&format!("flowchart LR\n  A[{label}]"), &Theme::LIGHT, &fonts).expect("renders")
	};
	let width = |label: &str| {
		diagram(label)
			.node_box(|id| id.contains("-A-"))
			.expect("node A")
			.w
	};
	// Six ideographs about an em wide where Geist's lowercase takes about
	// 0.55em, at the 13px label size.
	let wider = width("客户端/浏览器") - width("abcdef/");
	assert!((25.0..50.0).contains(&wider), "CJK labels widen their box by {wider}px");
	// Equally wide labels of different ideographs: only drawn glyphs differ
	// (tofu boxes all look alike).
	let mut gpu = Painter::new();
	let mut pixels = |label: &'static str| {
		let (svg, fallbacks) = RecordingTypesetter::parse(&diagram(label), &fonts, label);
		assert_eq!(fallbacks, label.chars().count(), "every ideograph uses the fallback");
		gpu.draw(&at_2x(&svg)).pixels
	};
	assert!(pixels("客户端") != pixels("浏览器"), "ideographs draw as tofu");
}

/// A label character Geist lacks draws in a fallback face while the rest of
/// the label stays in Geist, also when that face maps the whole label (`✓` in
/// Lucida Grande on macOS) or shapes it into another glyph count than Geist
/// (whose `tt` ligature left a `✗` after it a `.notdef` box).
#[test]
fn fallback_characters_draw_in_their_face_alone() {
	let fonts = Fonts::load(fonts_dir());
	let diagram = render(
		"sequenceDiagram\n  A->>B: attach ✓\n  A->>B: attach ✗ attached",
		&Theme::LIGHT,
		&fonts,
	)
	.expect("renders");
	let (_, fallbacks) = RecordingTypesetter::parse(&diagram, &fonts, "attach");
	assert_eq!(fallbacks, 2, "both marks draw");
}

/// Observes fallback glyphs for text containing a label fragment.
struct RecordingTypesetter {
	inner:     Arc<dyn Typesetter>,
	fragment:  &'static str,
	fallbacks: AtomicUsize,
}

impl Typesetter for RecordingTypesetter {
	fn typeset(
		&self,
		text: &str,
		spans: &[TypesetSpan<'_>],
		flow: TextFlow,
		out: &mut Vec<TypesetGlyph>,
	) {
		let start = out.len();
		self.inner.typeset(text, spans, flow, out);
		if !text.contains(self.fragment) {
			return;
		}
		let mut label_faces = vec![None; spans.len()];
		for glyph in &out[start..] {
			let ch = text[glyph.cluster as usize..]
				.chars()
				.next()
				.expect("cluster starts at a character");
			assert_ne!(glyph.glyph, 0, "{ch:?} draws as .notdef");
			let at = glyph.span as usize;
			let face = *label_faces[at].get_or_insert_with(|| self.label_face(&spans[at]));
			if ch.is_ascii() {
				assert_eq!(glyph.face, face, "{ch:?} left Geist");
			} else {
				assert_ne!(glyph.face, face, "{ch:?} did not use a fallback");
				let mut path = PathBuilder::default();
				self.inner.outline(
					glyph.face,
					glyph.glyph,
					spans[at].size,
					Affine2::IDENTITY,
					&mut path,
				);
				assert!(!path.segs.is_empty(), "{ch:?} has no outline");
				self.fallbacks.fetch_add(1, Ordering::Relaxed);
			}
		}
	}

	fn metrics(&self, face: Option<u32>, font: &Font, size: f32) -> TypesetMetrics {
		self.inner.metrics(face, font, size)
	}

	fn outline(
		&self,
		face: u32,
		glyph: u16,
		size: f32,
		placement: Affine2,
		path: &mut dyn PathSink,
	) {
		self.inner.outline(face, glyph, size, placement, path);
	}
}

impl RecordingTypesetter {
	/// Parses a diagram while recording the fallback glyphs in the chosen label.
	fn parse(diagram: &Diagram, fonts: &Fonts, fragment: &'static str) -> (Svg, usize) {
		let mut options = fonts.options();
		let recording = Arc::new(Self {
			inner: options.typesetter.take().expect("diagram has text"),
			fragment,
			fallbacks: AtomicUsize::new(0),
		});
		options.typesetter = Some(recording.clone());
		let svg = Svg::parse_with(diagram.svg.as_bytes(), options).expect("parses");
		(svg, recording.fallbacks.load(Ordering::Relaxed))
	}

	/// The opaque face handle Geist uses in this span's weight and size.
	fn label_face(&self, span: &TypesetSpan<'_>) -> u32 {
		let font = Font { families: vec![FontFamily::Named("Geist".into())], ..(*span.font).clone() };
		let mut glyphs = Vec::new();
		self.inner.typeset(
			"A",
			&[TypesetSpan {
				range:          0..1,
				font:           &font,
				size:           span.size,
				letter_spacing: span.letter_spacing,
				word_spacing:   span.word_spacing,
				small_caps:     span.small_caps,
			}],
			TextFlow::default(),
			&mut glyphs,
		);
		glyphs.first().expect("Geist probe draws").face
	}
}

/// Mermaid reads participant ids such as `Box` or `End User` (`end`) as
/// keywords outside their declaration and rejects the diagram; it draws as if
/// they had keyword-free ids, under their own names and in their order.
#[cfg_attr(not(target_os = "macos"), test)]
fn sequence_participants_named_like_keywords_draw_as_if_renamed() {
	let fonts = Fonts::load(fonts_dir());
	let keywords = pixels(
		&fonts,
		"sequenceDiagram
  User->>End User: sign in
  participant Box as cloud box
  End User->>Box: poll
  Note over End User,Box: polling
  Box-->>User: done",
	);
	let renamed = pixels(
		&fonts,
		"sequenceDiagram
  participant User
  participant EU as End User
  User->>EU: sign in
  participant B as cloud box
  EU->>B: poll
  Note over EU,B: polling
  B-->>User: done",
	);
	assert!(keywords == renamed, "keyword-named participants draw differently");
}

/// Draws `source` at 1x in the light theme on the GPU.
fn pixels(fonts: &Fonts, source: &str) -> PremulBitmap {
	let diagram = render(source, &Theme::LIGHT, fonts).expect("renders");
	let parsed = Parsed::new(&diagram, fonts).expect("parses");
	let picture = Picture::at_scale(parsed.svg().clone(), 1.0).expect("a drawable size");
	Painter::new().draw(&picture)
}

/// `svg` at 2 device px per CSS px over a transparent background.
fn at_2x(svg: &Svg) -> Picture {
	Picture::at_scale(svg.clone(), 2.0).expect("a drawable size")
}

/// A GPU that draws pictures as the screen does.
struct Painter {
	gpu:      Gpu,
	renderer: Renderer,
	fonts:    FontSystem,
}

impl Painter {
	fn new() -> Self {
		let gpu = test_gpu::device().expect("GPU");
		let renderer = Renderer::new(&gpu);
		Self { gpu, renderer, fonts: FontSystem::new() }
	}

	/// `picture`'s premultiplied pixels.
	fn draw(&mut self, picture: &Picture) -> PremulBitmap {
		draw_picture(&self.gpu, &mut self.renderer, &mut self.fonts, picture).expect("draws")
	}
}

/// Mermaid ends a sequence statement at `;` and at a line break, so it
/// rejects message text holding one; the text draws whole, while a `;`
/// before another message still separates the two.
#[cfg_attr(not(target_os = "macos"), test)]
fn sequence_text_with_semicolons_and_wrapped_lines_draws_whole() {
	let fonts = Fonts::load(fonts_dir());
	let lenient = pixels(
		&fonts,
		"sequenceDiagram
  A->>B: BEGIN; write row; COMMIT
  Note over B: parse; validate
  B-->>A: wrapped
      <input>…</input>
  A->>B: hi; B->>A: yo",
	);
	let escaped = pixels(
		&fonts,
		"sequenceDiagram
  A->>B: BEGIN#59; write row#59; COMMIT
  Note over B: parse#59; validate
  B-->>A: wrapped<br/><input>…</input>
  A->>B: hi
  B->>A: yo",
	);
	assert!(lenient == escaped, "sequence text draws differently from its escaped form");
}

/// Mermaid rejects flowchart labels holding reserved characters unquoted,
/// inline edge labels holding their link's stroke, and links to subgraph ids
/// with spaces; they draw as their quoted and joined forms.
#[cfg_attr(not(target_os = "macos"), test)]
fn flowchart_labels_with_reserved_characters_draw_quoted() {
	let fonts = Fonts::load(fonts_dir());
	let lenient = pixels(
		&fonts,
		"flowchart LR
  subgraph Remote Host [Host (Linux)]
    A[locals() & \"quotes\"] -->|_client()| B[(name@rev)]
  end
  B -. via agent.py .-> C{e^{iπ}}
  C --> Remote Host",
	);
	let quoted = pixels(
		&fonts,
		"flowchart LR
  subgraph Remote_Host [\"Host (Linux)\"]
    A[\"locals() & #quot;quotes#quot;\"] -->|\"_client()\"| B[(\"name@rev\")]
  end
  B -.->|\"via agent.py\"| C{\"e^{iπ}\"}
  C --> Remote_Host",
	);
	assert!(lenient == quoted, "flowchart labels draw differently from their quoted form");
}

test_gpu::batch!(shared_device_regressions:
	every_fixture_renders_and_draws_in_both_themes,
	pictures_on_a_background_are_opaque_in_the_theme_background,
	standalone_svgs_draw_their_labels_without_fonts,
	cjk_labels_draw_and_measure_in_the_fallback_face,
	sequence_participants_named_like_keywords_draw_as_if_renamed,
	sequence_text_with_semicolons_and_wrapped_lines_draws_whole,
	flowchart_labels_with_reserved_characters_draw_quoted
);
