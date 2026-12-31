//! Mermaid diagrams rendered natively: merman layout + retained SVG geometry,
//! with an explicit SVG export.
//!
//! [`render`] lays a diagram out and draws it in a [`Theme`]'s colors through
//! merman's portable SVG pipeline, so labels come out as plain SVG text
//! instead of `<foreignObject>` HTML: labels in the page's sans (Geist),
//! nodes in rounded hairline boxes, links in solid hairlines unless the
//! source dashes or thickens them. Text is measured in Geist's own advances
//! (`measure`), and the CSS that reshapes HTML labels is applied before
//! merman flattens them (`labels`). Colors a source writes itself are tamed
//! to the theme first: no pale box loses its label on a dark page (`colors`).
//! [`Parsed`] resolves that SVG to shared geometry with the page's fonts,
//! the document a host draws or exports.
//! Characters those fonts lack (Chinese labels) are measured and
//! drawn in the text stack's fallback faces, as elsewhere in the UI.
//! Diagrams mermaid rejects although their intent is plain (a `;` in a
//! sequence message, `(` in an unquoted flowchart label) render as their
//! author meant them (`lenient`).

mod colors;
mod config;
/// Graphviz DOT parser and Mermaid flowchart translator.
pub mod dot;
/// Translations for diagram rendering diagnostics and the example renderer.
pub mod i18n;
mod labels;
mod lenient;
mod measure;

use std::{
	fmt,
	ops::Range,
	path::Path,
	sync::{Arc, OnceLock},
};

pub use dot::{DiagramKind, dot_to_mermaid};
use merman::{
	Engine, MermaidConfig, OperationControl, RenderOutput, RenderRequest, Renderer, SvgRequest,
	svg::{SvgEnvironment, SvgPipeline, SvgRenderOptions},
};
use parking_lot::Mutex;
// Listed only for its features ("One build" in the workspace manifest).
use phf_shared_0_13 as _;
use skrifa::{FontRef, MetadataProvider, instance::Size as FontSize};
use stencil_color::{Rgb8, Rgba8};
use stencil_hash::HashMap;
use stencil_math::{DRect, DVec2, Rect, Size};
use stencil_media::{Error as SvgError, Options, Svg, SvgFonts, WriteOptions};
use stencil_text::{Family, FontRegistrations, FontSystem, TextStyle};
use stencil_xml::{self as xml, Node};

/// SVG id merman scopes the diagram's stylesheet under.
const DIAGRAM_ID: &str = "mmd";

/// Family name of the bundled Ioskeley Mono faces (`--mono`).
const MONO_FAMILY: &str = "Ioskeley Mono Term";

/// Family name of the bundled Geist variable font (`--sans`), the labels'.
const SANS_FAMILY: &str = "Geist";

/// Family name of the bundled Excalifont (`cursive`, as the UI maps it).
const CURSIVE_FAMILY: &str = "Excalifont";

/// The colors a diagram is drawn in, from its host's theme: the ground and
/// the few inks every mermaid theme variable derives from (`config`).
///
/// A host reads them from its theme tokens, so diagrams wear the theme around
/// them; [`Self::LIGHT`] and [`Self::DARK`] are the kit's, for drawing with no
/// host. Translucent inks are composited over the paper.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Theme {
	/// The ground: what the diagram is drawn on, behind edge labels, and a
	/// standalone copy's background.
	pub paper:   Rgb8,
	/// Text.
	pub fg:      Rgba8,
	/// Quiet text: edge and cluster labels, titles.
	pub muted:   Rgba8,
	/// Node fills.
	pub surface: Rgba8,
	/// Node, cluster and actor outlines.
	pub border:  Rgba8,
	/// The accent: activations, a source's accent class and links.
	pub accent:  Rgba8,
}

impl Theme {
	/// The kit's dark theme.
	pub const DARK: Self = Self {
		paper:   Rgb8([0x16, 0x16, 0x19]),
		fg:      Rgba8([0xed, 0xed, 0xed, 0xff]),
		muted:   Rgba8([0x8a, 0x8a, 0x92, 0xff]),
		surface: Rgba8([0x1d, 0x1d, 0x21, 0xff]),
		border:  Rgba8([255, 255, 255, 38]),
		accent:  Rgba8([0x5a, 0x8c, 0xff, 0xff]),
	};
	/// The kit's light theme (`--bg-4`, `--t1`, `--t3`, `--bg-5`, `--l3`,
	/// `--accent`).
	pub const LIGHT: Self = Self {
		paper:   Rgb8([0xff, 0xff, 0xff]),
		fg:      Rgba8([0x1b, 0x1c, 0x20, 0xff]),
		muted:   Rgba8([0x6a, 0x6c, 0x74, 0xff]),
		surface: Rgba8([0xf4, 0xf4, 0xf2, 0xff]),
		border:  Rgba8([24, 26, 44, 36]),
		accent:  Rgba8([0x3d, 0x6f, 0xff, 0xff]),
	};

	/// Whether the paper is dark (mermaid's `darkMode`, which turns the
	/// colors it derives).
	pub fn is_dark(&self) -> bool {
		self.paper.relative_luminance() < 0.18
	}
}

/// Errors from rendering or parsing a diagram.
#[derive(Debug, thiserror::Error)]
pub enum Error {
	/// merman could not parse, lay out or emit the source.
	Render(#[from] merman::RenderError),
	/// The source holds no mermaid diagram.
	NoDiagram,
	/// merman's SVG did not parse as XML.
	Xml(#[from] xml::Error),
	/// The SVG root lacks a positive, finite `viewBox`.
	ViewBox,
	/// The SVG could not be parsed.
	Svg(#[from] SvgError),
	/// Graphviz DOT source could not be parsed.
	Dot(String),
}

impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		use stencil_i18n::{Arg, tr};

		match self {
			Self::Render(error) => f.write_str(&tr!("error.render", reason = Arg::display(error))),
			Self::NoDiagram => f.write_str(&tr!("error.no_diagram")),
			Self::Xml(error) => f.write_str(&tr!("error.xml", reason = Arg::display(error))),
			Self::ViewBox => f.write_str(&tr!("error.view_box", attribute = "viewBox")),
			Self::Svg(error) => {
				f.write_str(&tr!("error.svg", library = "stencil-media", reason = Arg::display(error)))
			},
			Self::Dot(reason) => f.write_str(&tr!("error.dot", reason = reason.as_str())),
		}
	}
}

/// A rendered diagram: self-contained SVG plus its intrinsic size.
#[derive(Clone, Debug)]
pub struct Diagram {
	/// Self-contained SVG document (no `<foreignObject>`, root sized to the
	/// viewBox).
	pub svg:    String,
	/// viewBox width in CSS px.
	pub width:  f32,
	/// viewBox height in CSS px.
	pub height: f32,
}

impl Diagram {
	/// Box (top-left and size) in viewBox px of the first node (`g.node`) whose
	/// `id` satisfies `matches`: the union of its `rect`/`circle`/`ellipse`/
	/// `polygon`/`polyline` shapes under the `translate()`s of the node and its
	/// ancestors (other transforms and `path` shapes are not evaluated). The
	/// page's `getBoundingClientRect` of a rendered node, which review mode's
	/// `placeAnn` reads to pin a note under the `limiter` node. `None` when no
	/// node matches or it has no measurable shape.
	pub fn node_box(&self, matches: impl Fn(&str) -> bool) -> Option<Rect> {
		let doc = xml::Document::parse(&self.svg).ok()?;
		let node = doc.descendants().find(|n| {
			n.has_tag_name("g") && has_class(*n, "node") && n.attribute("id").is_some_and(&matches)
		})?;
		let mut origin = DVec2::ZERO;
		for a in node.ancestors().skip(1) {
			origin += translation(a);
		}
		let mut bounds: Option<DRect> = None;
		let mut add = |lo: DVec2, hi: DVec2| {
			let rect = DRect::from_corners(lo, hi);
			bounds = Some(bounds.map_or(rect, |cur| cur.union(&rect)));
		};
		for shape in node.descendants().filter(Node::is_element) {
			let mut at = origin;
			for a in shape.ancestors() {
				at += translation(a);
				if a == node {
					break;
				}
			}
			let num = |name: &str| {
				shape
					.attribute(name)
					.and_then(|v| v.trim().parse::<f64>().ok())
					.unwrap_or(0.0)
			};
			match shape.tag_name().name() {
				"rect" => {
					let (x, y) = (at.x + num("x"), at.y + num("y"));
					add(DVec2::new(x, y), DVec2::new(x + num("width"), y + num("height")));
				},
				"circle" => {
					let (cx, cy, r) = (at.x + num("cx"), at.y + num("cy"), num("r"));
					add(DVec2::new(cx - r, cy - r), DVec2::new(cx + r, cy + r));
				},
				"ellipse" => {
					let (cx, cy, rx, ry) = (at.x + num("cx"), at.y + num("cy"), num("rx"), num("ry"));
					add(DVec2::new(cx - rx, cy - ry), DVec2::new(cx + rx, cy + ry));
				},
				"polygon" | "polyline" => {
					let nums: Vec<f64> = shape
						.attribute("points")
						.unwrap_or_default()
						.split(|c: char| c == ',' || c.is_ascii_whitespace())
						.filter_map(|v| v.parse().ok())
						.collect();
					for &[x, y] in nums.as_chunks::<2>().0 {
						let p = at + DVec2::new(x, y);
						add(p, p);
					}
				},
				_ => {},
			}
		}
		Some(bounds?.as_rect())
	}
}

/// The `translate(x[, y])` of `node`'s `transform` attribute; [`DVec2::ZERO`]
/// when it has none (other transform functions are ignored).
fn translation(node: Node) -> DVec2 {
	let Some(t) = node.attribute("transform") else {
		return DVec2::ZERO;
	};
	let Some(args) = t
		.split_once("translate(")
		.and_then(|(_, rest)| rest.split_once(')'))
		.map(|(args, _)| args)
	else {
		return DVec2::ZERO;
	};
	let mut it = args
		.split(|c: char| c == ',' || c.is_ascii_whitespace())
		.filter(|v| !v.is_empty())
		.map(|v| v.parse::<f64>().unwrap_or(0.0));
	let x = it.next().unwrap_or(0.0);
	DVec2::new(x, it.next().unwrap_or(0.0))
}

/// The page's fonts, shared by diagram label measurement and SVG typesetting.
pub struct Fonts {
	/// The original page faces, shared with the measuring registry.
	registrations: FontRegistrations,
	/// The measuring registry, not needed by users that only typeset SVG.
	labels:        OnceLock<Arc<Mutex<LabelFonts>>>,
	/// The page fonts and generic mappings used to lay out SVG text.
	svg:           SvgFonts,
}

struct LabelFonts {
	fonts:   FontSystem,
	regular: LabelFace,
	bold:    LabelFace,
}

impl LabelFonts {
	fn new(fonts: FontSystem) -> Self {
		let regular =
			TextStyle { families: vec![Family::Named(SANS_FAMILY.to_owned())], ..Default::default() };
		let bold = TextStyle { weight: 700.0, ..regular.clone() };
		Self { fonts, regular: LabelFace::new(regular), bold: LabelFace::new(bold) }
	}

	fn bold_advances(&mut self, chars: impl Iterator<Item = char>) -> measure::Advances {
		self.bold.advances(&mut self.fonts, chars)
	}
}

struct LabelFace {
	style: TextStyle,
	cache: HashMap<char, Option<f64>>,
}

impl LabelFace {
	fn new(style: TextStyle) -> Self {
		Self { style, cache: HashMap::default() }
	}

	fn advances(
		&mut self,
		fonts: &mut FontSystem,
		chars: impl Iterator<Item = char>,
	) -> measure::Advances {
		chars
			.filter_map(|ch| {
				self
					.cache
					.entry(ch)
					.or_insert_with(|| advance(fonts, &self.style, ch))
					.map(|em| (ch, em))
			})
			.collect()
	}
}

impl Fonts {
	/// Loads the readable fonts in `dir` and its subdirectories as page faces.
	pub fn load(dir: &Path) -> Self {
		let mut fonts = FontSystem::new();
		fonts.load_dir(dir);
		let registrations = fonts.registrations();
		Self::new(registrations, OnceLock::from(Arc::new(Mutex::new(LabelFonts::new(fonts)))))
	}

	/// Uses a document's registered faces, including its private-use fallback.
	pub fn from_registrations(fonts: &FontRegistrations) -> Self {
		Self::new(fonts.clone(), OnceLock::new())
	}

	/// Maps SVG generic names to their page faces for text in figures and
	/// diagrams.
	fn new(registrations: FontRegistrations, labels: OnceLock<Arc<Mutex<LabelFonts>>>) -> Self {
		let svg = Self::svg_fonts(registrations.font_system());
		Self { registrations, labels, svg }
	}

	/// A figure typesetter using a live font system, including any
	/// missing-character callback installed by the embedding page.
	pub fn from_svg_system(fonts: FontSystem) -> Self {
		Self {
			registrations: fonts.registrations(),
			labels:        OnceLock::new(),
			svg:           Self::svg_fonts(fonts),
		}
	}

	fn svg_fonts(fonts: FontSystem) -> SvgFonts {
		SvgFonts::from_system(fonts)
			.with_generic("sans-serif", SANS_FAMILY)
			.with_generic("system-ui", SANS_FAMILY)
			.with_generic("monospace", MONO_FAMILY)
			.with_generic("ui-monospace", MONO_FAMILY)
			.with_generic("cursive", CURSIVE_FAMILY)
			.with_generic("serif", SANS_FAMILY)
			.with_generic("ui-serif", SANS_FAMILY)
			.with_generic("fantasy", SANS_FAMILY)
			.with_fallback(SANS_FAMILY)
	}

	fn label_fonts(&self) -> &Arc<Mutex<LabelFonts>> {
		self
			.labels
			.get_or_init(|| Arc::new(Mutex::new(LabelFonts::new(self.registrations.font_system()))))
	}

	/// SVG parse options that draw text with the page's fonts and sans default.
	pub fn options(&self) -> Options<'static> {
		Options {
			font_family: SANS_FAMILY.to_owned(),
			typesetter: Some(self.svg.typesetter()),
			..Options::default()
		}
	}
}

/// The advance of `ch` in em, in the label face or its layout fallback.
fn advance(fonts: &mut FontSystem, style: &TextStyle, ch: char) -> Option<f64> {
	let (_, face) = fonts.face_for_char(style, ch)?;
	let font = FontRef::from_index(&face.data, face.index).ok()?;
	let glyph = font.charmap().map(ch)?;
	let variation;
	let coords = if style.weight != 400.0 {
		variation = font.axes().location([("wght", style.weight)]);
		variation.coords()
	} else {
		&[]
	};
	let advance = font
		.glyph_metrics(FontSize::unscaled(), coords)
		.advance_width(glyph)?;
	Some(f64::from(advance) / f64::from(face.upem))
}

/// Lays mermaid `source` out and draws it to SVG in `theme`'s colors,
/// measuring its labels in `fonts` (characters Geist lacks in their fallback
/// faces).
///
/// More lenient than mermaid: sources it fails to parse although their intent
/// is plain render repaired. Sequence diagrams keep `;` and line breaks in
/// message and note text as text and rename participant ids that start with a
/// keyword (`Box`, `End User`, `Note`); flowcharts quote labels holding
/// reserved characters (`A[f(x)]`, `-->|a@b|`). The error stays the original
/// source's when the repair does not help either.
pub fn render(source: &str, theme: &Theme, fonts: &Fonts) -> Result<Diagram, Error> {
	let _render =
		tracing::debug_span!("diagram", kind = source.split_whitespace().next().unwrap_or("diagram"))
			.entered();
	match render_source(source, theme, fonts) {
		Err(error @ Error::Render(merman::RenderError::Parse(_))) => lenient::repair(source)
			.and_then(|repaired| render_source(&repaired, theme, fonts).ok())
			.ok_or(error),
		rendered => rendered,
	}
}

/// Parses Graphviz DOT `source`, translates it into a Mermaid flowchart, and
/// lays it out to SVG in `theme`'s colors, measuring its labels in `fonts`.
pub fn render_dot(source: &str, theme: &Theme, fonts: &Fonts) -> Result<Diagram, Error> {
	let mermaid = dot::dot_to_mermaid(source).map_err(Error::Dot)?;
	render(&mermaid, theme, fonts)
}

/// Renders diagram `source` of `kind` (Mermaid or Graphviz DOT) to SVG in
/// `theme`'s colors, measuring its labels in `fonts`.
pub fn render_kind(
	kind: DiagramKind,
	source: &str,
	theme: &Theme,
	fonts: &Fonts,
) -> Result<Diagram, Error> {
	match kind {
		DiagramKind::Mermaid => render(source, theme, fonts),
		DiagramKind::Dot => render_dot(source, theme, fonts),
	}
}

/// [`render`] for `source` exactly as mermaid parses it.
fn render_source(source: &str, theme: &Theme, fonts: &Fonts) -> Result<Diagram, Error> {
	let label_fonts = fonts.label_fonts();
	let advances = {
		let LabelFonts { fonts, regular, .. } = &mut *label_fonts.lock();
		Arc::new(regular.advances(fonts, (' '..='~').chain(source.chars())))
	};
	let policy = measure::policy(Arc::clone(&advances), Arc::clone(label_fonts));
	let pipeline = SvgPipeline::resvg_safe().with_postprocessor(labels::PageLabels::new(advances));
	let inks = colors::Inks::of(theme);
	let source = colors::tame(source, &inks);
	let engine =
		Engine::new().with_site_config(MermaidConfig::from_value(config::site_config(theme)));
	let request = SvgRequest {
		environment: SvgEnvironment::deterministic().with_text_measurement_policy(policy),
		options: SvgRenderOptions { diagram_id: Some(DIAGRAM_ID.to_owned()), ..Default::default() },
		pipeline: Some(pipeline),
		..Default::default()
	};
	let output = Renderer::new()
		.with_engine(engine)
		.render(RenderRequest::svg(&source, OperationControl::new(), request))?;
	let RenderOutput::Svg(Some(svg)) = output else {
		return Err(Error::NoDiagram);
	};
	restyle(svg.into_parts().0, &inks)
}

/// A diagram parsed for retained drawing or explicit export.
///
/// Its shared SVG tree has text already converted to outlines in the page's
/// fonts. Keep one per diagram, independent of the final drawing scale.
#[derive(Clone, Debug)]
pub struct Parsed {
	svg: Svg,
}

impl Parsed {
	/// Parses `diagram`'s SVG with the page's `fonts`, characters they lack
	/// in their fallback faces.
	pub fn new(diagram: &Diagram, fonts: &Fonts) -> Result<Self, Error> {
		Ok(Self { svg: Svg::parse_with(diagram.svg.as_bytes(), fonts.options())? })
	}

	/// The shared SVG document, with text resolved to outlines.
	pub const fn svg(&self) -> &Svg {
		&self.svg
	}

	/// The diagram as a standalone SVG over opaque `background`: text as
	/// outlines, so it draws without the page fonts (a viewer's copy).
	pub fn to_svg(&self, background: Rgba8) -> String {
		self
			.svg
			.to_svg_string(&WriteOptions { background: Some(background), ..WriteOptions::default() })
	}
}

/// One pending byte-range replacement in the SVG ([`restyle`]) or a mermaid
/// source (`lenient`).
struct Edit {
	/// Bytes to replace (empty for an insertion).
	at:   Range<usize>,
	/// Replacement text, already escaped for its target (XML-safe in the SVG).
	text: String,
}

/// Applies page-specific overrides and sizes the root to its viewBox.
///
/// - The unscoped rules ([`config::page_css`]) go in first, so every
///   `#id`-scoped mermaid rule outranks them as in the browser.
/// - Corner radii are written as `rx`/`ry` attributes: [`config::NODE_RADIUS`]
///   on node boxes, [`config::CLUSTER_RADIUS`] on clusters (mermaid's own
///   `.statediagram-state rect.basic{rx:5px}` outranks both).
/// - State end markers take mermaid's `stateEnd` colors (ring `lineColor` on
///   `mainBkg`, dot `stateBorder`); merman draws an older `specialStateColor`
///   design.
/// - Fallback label lines move onto the HTML baseline
///   ([`labels::snap_fallback_baseline`]).
fn restyle(mut svg: String, inks: &colors::Inks) -> Result<Diagram, Error> {
	let mut edits = Vec::new();
	let size = {
		let doc = xml::Document::parse(&svg)?;
		let root = doc.root_element();
		let size = view_box_size(root)?;
		set_attribute(&svg, root, "width", &size.w.to_string(), &mut edits);
		set_attribute(&svg, root, "height", &size.h.to_string(), &mut edits);
		if let Some(first) = root.first_child() {
			let at = first.range().start;
			edits.push(Edit { at: at..at, text: format!("<style>{}</style>", config::page_css()) });
		}
		for node in doc.descendants().filter(Node::is_element) {
			match node.tag_name().name() {
				"rect" => {
					if let Some(radius) = corner_radius(node) {
						set_attribute(&svg, node, "rx", radius, &mut edits);
						set_attribute(&svg, node, "ry", radius, &mut edits);
					}
				},
				"g" if is_state_end(node) => recolor_state_end(&svg, node, inks, &mut edits),
				"text" if has_class(node, labels::FALLBACK_TEXT_CLASS) => {
					labels::snap_fallback_baseline(&svg, node, &mut edits);
				},
				_ => {},
			}
		}
		size
	};
	apply_edits(&mut svg, edits);
	Ok(Diagram { svg, width: size.w, height: size.h })
}

/// Applies non-overlapping `edits` to `text`, back to front so earlier byte
/// offsets stay valid. An insertion where a replaced range starts goes before
/// the replacement.
fn apply_edits(text: &mut String, mut edits: Vec<Edit>) {
	edits.sort_by_key(|edit| std::cmp::Reverse((edit.at.start, edit.at.end)));
	for edit in edits {
		text.replace_range(edit.at, &edit.text);
	}
}

/// The width and height of the root `viewBox`, in CSS px.
fn view_box_size(root: Node) -> Result<Size, Error> {
	let view_box = root.attribute("viewBox").ok_or(Error::ViewBox)?;
	let mut numbers = view_box
		.split(|c: char| c == ',' || c.is_ascii_whitespace())
		.filter(|part| !part.is_empty())
		.map(str::parse::<f32>);
	let (Some(Ok(_)), Some(Ok(_)), Some(Ok(width)), Some(Ok(height))) =
		(numbers.next(), numbers.next(), numbers.next(), numbers.next())
	else {
		return Err(Error::ViewBox);
	};
	if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
		Ok(Size::new(width, height))
	} else {
		Err(Error::ViewBox)
	}
}

/// Whether `node` is a state diagram end marker (`state-<parent>_end-<n>` with
/// a drawn outline).
fn is_state_end(node: Node) -> bool {
	has_class(node, "node")
		&& node
			.attribute("id")
			.is_some_and(|id| id.contains("-state-") && id.contains("_end"))
		&& node.children().any(|child| has_class(child, "outer-path"))
}

/// Paints a state end marker like mermaid's `stateEnd`: a `lineColor` ring
/// filled with `mainBkg` around a `stateBorder` dot. merman splits each
/// circle into a fill path and an outline path (`fill="none"`).
fn recolor_state_end(svg: &str, node: Node, inks: &colors::Inks, edits: &mut Vec<Edit>) {
	let Some(outer) = node
		.children()
		.find(|child| has_class(*child, "outer-path"))
	else {
		return;
	};
	let (fill, ring, dot) =
		(inks.surface.to_string(), inks.line.to_string(), inks.border.to_string());
	for child in outer.children().filter(Node::is_element) {
		match child.tag_name().name() {
			"path" => paint_circle_part(svg, child, &fill, &ring, edits),
			"g" => {
				for path in child
					.children()
					.filter(|part| part.tag_name().name() == "path")
				{
					paint_circle_part(svg, path, &dot, &dot, edits);
				}
			},
			_ => {},
		}
	}
}

/// Sets `stroke` on an outline path (`fill="none"`), `fill` on a fill path.
fn paint_circle_part(svg: &str, path: Node, fill: &str, stroke: &str, edits: &mut Vec<Edit>) {
	if path.attribute("fill") == Some("none") {
		set_attribute(svg, path, "stroke", stroke, edits);
	} else {
		set_attribute(svg, path, "fill", fill, edits);
	}
}

/// Corner radius for a `rect`: mermaid's `.statediagram-state rect.basic` /
/// `.title-state` 5 px (outranks ours), inside `.cluster`
/// [`config::CLUSTER_RADIUS`], a sequence actor's or inside `.node`
/// [`config::NODE_RADIUS`].
fn corner_radius(rect: Node) -> Option<&'static str> {
	if has_class(rect, "actor") {
		return Some(config::NODE_RADIUS);
	}
	let state_shape = has_class(rect, "basic") || has_class(rect, "title-state");
	if state_shape
		&& rect
			.ancestors()
			.skip(1)
			.any(|ancestor| has_class(ancestor, "statediagram-state"))
	{
		return Some("5");
	}
	let mut in_node = false;
	for ancestor in rect.ancestors().skip(1) {
		if has_class(ancestor, "cluster") {
			return Some(config::CLUSTER_RADIUS);
		}
		in_node |= has_class(ancestor, "node");
	}
	in_node.then_some(config::NODE_RADIUS)
}

/// Sets attribute `name` on `node` to `value` (XML-safe), replacing or
/// inserting it.
fn set_attribute(svg: &str, node: Node, name: &str, value: &str, edits: &mut Vec<Edit>) {
	if let Some(attr) = node.attribute_node(name) {
		edits.push(Edit { at: attr.range_value(), text: value.to_owned() });
	} else {
		let at = tag_name_end(svg, node);
		edits.push(Edit { at: at..at, text: format!(" {name}=\"{value}\"") });
	}
}

/// Byte offset just past an element's tag name, where a new attribute can be
/// inserted.
fn tag_name_end(svg: &str, node: Node) -> usize {
	let start = node.range().start + 1;
	svg.as_bytes()[start..]
		.iter()
		.position(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))
		.map_or(svg.len(), |offset| start + offset)
}

/// Whether `node`'s `class` attribute lists `class`.
fn has_class(node: Node, class: &str) -> bool {
	node
		.attribute("class")
		.is_some_and(|classes| classes.split_ascii_whitespace().any(|name| name == class))
}
