//! mermaid's configuration for a [`Theme`]: layout spacing, labels in the
//! page's sans, every theme variable derived from the theme's few colors
//! ([`Inks`]), and the CSS that restyles what the variables cannot
//! ([`theme_css`], [`page_css`]).

use serde_json::{Map, Value, json};
use stencil_color::Rgb8;

use crate::{Theme, colors::Inks, measure::LETTER_SPACING_PX};

/// The mermaid `fontFamily` and `themeVariables.fontFamily`: the page's sans.
pub const FONT: &str = r#""Geist", ui-sans-serif, system-ui, sans-serif"#;

/// `themeVariables.fontSize`: the node label size.
pub const FONT_SIZE: &str = "13px";

/// Font size in px of edge and cluster labels ([`theme_css`]).
pub const SMALL_LABEL_PX: f64 = 11.5;

/// `flowchart.nodeSpacing`.
const NODE_SPACING: u32 = 34;

/// `flowchart.rankSpacing`.
const RANK_SPACING: u32 = 46;

/// Corner radius in px of a node's box.
pub const NODE_RADIUS: &str = "7";

/// Corner radius in px of a cluster's (subgraph's) box.
pub const CLUSTER_RADIUS: &str = "10";

/// Width of links and sequence messages.
const LINE_WIDTH: &str = "1.2px";

/// Keys a source's directives and front matter may not set: merman's own
/// hardened list, then the theme and the label font, so a diagram always
/// wears the host's theme and measures in the face it draws in.
const SECURE: [&str; 12] = [
	"secure",
	"securityLevel",
	"startOnLoad",
	"maxTextSize",
	"suppressErrorRendering",
	"maxEdges",
	"themeCSS",
	"theme",
	"themeVariables",
	"darkMode",
	"fontFamily",
	"fontSize",
];

/// The full `mermaid.initialize` object for `theme`, with [`theme_css`].
///
/// merman (since 0.8.0) defaults to mermaid 12's appearance (ELK layout,
/// `neo` look, 120px `wrappingWidth` and `minNodeWidth`); `layout`, `look` and
/// the flowchart/state `wrappingWidth`/`minNodeWidth` pin mermaid 11's
/// defaults instead.
pub fn site_config(theme: &Theme) -> Value {
	let inks = Inks::of(theme);
	json!({
		"secure": SECURE,
		"startOnLoad": false,
		"theme": "base",
		"layout": "dagre",
		"look": "classic",
		"securityLevel": "strict",
		"fontFamily": FONT,
		"flowchart": {
			"curve": "basis",
			"nodeSpacing": NODE_SPACING,
			"rankSpacing": RANK_SPACING,
			"padding": 10,
			"htmlLabels": true,
			"wrappingWidth": 200,
			"minNodeWidth": 0,
		},
		"sequence": {
			"mirrorActors": false,
			"actorMargin": 56,
			"messageMargin": 30,
			"boxMargin": 8,
			"noteMargin": 10,
		},
		// mermaid 11's dagre wrapper spaces every diagram it lays out with
		// `flowchart.nodeSpacing`/`rankSpacing`; merman reads the state
		// diagram's own keys, so they carry the same values.
		"state": {
			"padding": 8,
			"nodeSpacing": NODE_SPACING,
			"rankSpacing": RANK_SPACING,
			"wrappingWidth": 200,
			"minNodeWidth": 0,
		},
		"themeVariables": theme_variables(&inks, theme.is_dark()),
		"themeCSS": theme_css(&inks),
	})
}

/// Every theme variable a diagram reads, from `inks`: nodes on the surface
/// in outlines, text in the ink, links between outline and quiet text, the
/// paper behind labels. mermaid derives the rest (pie slices, git branches)
/// from these.
fn theme_variables(inks: &Inks, dark: bool) -> Value {
	let Inks { paper, fg, muted, surface, border, line, accent, well, wash } = *inks;
	let pairs: [(&str, Rgb8); 47] = [
		("background", paper),
		("primaryColor", surface),
		("primaryTextColor", fg),
		("primaryBorderColor", border),
		("secondaryColor", well),
		("secondaryBorderColor", border),
		("secondaryTextColor", fg),
		("tertiaryColor", well),
		("tertiaryBorderColor", border),
		("tertiaryTextColor", fg),
		("lineColor", line),
		("textColor", fg),
		("mainBkg", surface),
		("nodeBorder", border),
		("clusterBkg", well),
		("clusterBorder", border),
		("titleColor", muted),
		("edgeLabelBackground", paper),
		("actorBkg", surface),
		("actorBorder", border),
		("actorTextColor", fg),
		("actorLineColor", border),
		("signalColor", line),
		("signalTextColor", fg),
		("labelBoxBkgColor", well),
		("labelBoxBorderColor", border),
		("labelTextColor", muted),
		("loopTextColor", muted),
		("noteBkgColor", well),
		("noteBorderColor", border),
		("noteTextColor", fg),
		("activationBkgColor", wash),
		("activationBorderColor", accent),
		("sequenceNumberColor", paper),
		("stateBkg", surface),
		("stateBorder", border),
		("transitionColor", line),
		("transitionLabelColor", muted),
		("specialStateColor", fg),
		("compositeBackground", well),
		("altBackground", well),
		// Variables mermaid would derive with its own color math.
		("stateLabelColor", fg),
		("innerEndBackground", surface),
		("compositeTitleBackground", surface),
		("labelBackgroundColor", paper),
		("arrowheadColor", line),
		("border2", border),
	];
	let mut map = Map::with_capacity(pairs.len() + 3);
	map.insert("fontFamily".to_owned(), FONT.into());
	map.insert("fontSize".to_owned(), FONT_SIZE.into());
	map.insert("darkMode".to_owned(), dark.into());
	for (key, color) in pairs {
		map.insert(key.to_owned(), color.to_string().into());
	}
	Value::Object(map)
}

/// The theme CSS that outranks mermaid's own rules (`!important`): labels in
/// the page's sans, edge and cluster labels small and quiet on the paper,
/// hairline outlines and lines. merman scopes it under the diagram id like
/// mermaid does, and its `<foreignObject>` fallback reads it to style label
/// text and backgrounds.
///
/// Links keep the pattern their source gives them: mermaid's
/// `.edge-pattern-dotted` dashes `-.->`, `.edge-thickness-thick` widens `==>`.
fn theme_css(inks: &Inks) -> String {
	let (muted, paper) = (inks.muted, inks.paper);
	let small = SMALL_LABEL_PX;
	format!(
		"text,.nodeLabel,.edgeLabel,.label,span,p{{font-family:{FONT}!important}}.\
		 markdown-node-label strong{{font-weight:700}}.markdown-node-label \
		 em{{font-style:italic}}.node rect,.node polygon,.node path,.node \
		 circle{{stroke-width:1px!important}}.edge-thickness-normal{{stroke-width:{LINE_WIDTH}!\
		 important}}.edgeLabel{{color:{muted}!important}}.edgeLabel p,.edgeLabel \
		 span{{font-size:{small}px!important;background:{paper}!important;color:{muted}!important}}.\
		 edgeLabel rect,.labelBkg{{fill:{paper}!important;background:{paper}!important;opacity:1!\
		 important}}.cluster rect{{stroke-width:1px!important}}.cluster-label \
		 .nodeLabel,.cluster-label \
		 span{{color:{muted}!important;font-size:{small}px!important}}.messageLine0,.\
		 messageLine1{{stroke-width:{LINE_WIDTH}!important}}.actor{{stroke-width:1px!important}}.\
		 loopLine{{stroke-width:1px!important}}.transition{{stroke-width:{LINE_WIDTH}!important}}"
	)
}

/// Rules injected unscoped into the SVG, so every `#id`-scoped mermaid rule
/// outranks them: arrowheads unstroked, labels in the page body's letter
/// spacing. `restyle` sets the themed corner radii as geometry attributes.
pub fn page_css() -> String {
	format!("marker path{{stroke:none}}text{{letter-spacing:{LETTER_SPACING_PX}px}}")
}
