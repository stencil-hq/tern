//! The `text` kind (`docs/src/elements/text.md`).
//!
//! Styled spans that wrap by word or character, or stay on one line
//! (`wrap:"none"`), clamped to `lines` and truncated at the end, the start or
//! the middle (path-aware).
//!
//! DOM: `div.sf-text[.nowrap|.char][.prose]` holding the spans
//! ([`crate::text::append`]). Wrapping is CSS; truncation and clamping are
//! computed in [`fit`] from the element's width in cells, since CSS can only
//! cut at the end of one line. A cut is measured with the full text shown
//! ([`unfit`]); once a measurement confirmed it, it stands, undrawn and
//! unmeasured, for as long as its row lays out the same ([`row`]): a text
//! only carried along by what streams above it costs no fit.
//!
//! Citations: `cite` picks how cited spans look (`.cite-chip`, `.cite-pill`,
//! `.cite-note` on the element, `styles/cite.css`) and which part hosts the
//! sources' hover card: a chip each, the pill, or the cited run. `sources`
//! (on by default for `note`) appends `div.sf-cite-list`, the numbered
//! sources, under an unfitted text.

use std::hash::{Hash, Hasher};

use stencil_term::Node;
use stencil_ui::{Document, NodeId};

use crate::{
	hovercard::Hover,
	props::Props,
	text::{self, Span, Truncate, Wrap},
	view::{self, Cx, FitWhen, Mounted, Pass},
};

/// How cited spans look (`cite`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Look {
	/// A numbered accent chip after the run, a card on hover.
	#[default]
	Chip,
	/// The source's domain in a pill, `+N` for more.
	Pill,
	/// The run underlined with a superscript number.
	Note,
}

impl Look {
	/// The look `p` asks for; unknown values read as `Chip`.
	fn of(p: Props<'_>) -> Self {
		match p.str("cite") {
			Some("pill") => Self::Pill,
			Some("note") => Self::Note,
			_ => Self::Chip,
		}
	}

	/// The element's class.
	const fn class(self) -> &'static str {
		match self {
			Self::Chip => "cite-chip",
			Self::Pill => "cite-pill",
			Self::Note => "cite-note",
		}
	}
}

/// What a text node shows.
#[derive(Default)]
struct TextState {
	/// The node's full spans.
	full:   Vec<Span>,
	/// The spans in the DOM (cut or full).
	shown:  Vec<Span>,
	/// The elements hosting citation cards.
	hosts:  Vec<NodeId>,
	/// The citation look drawn.
	look:   Look,
	/// Whether the sources list is drawn.
	list:   bool,
	/// The row geometry ([`row`]) under which a measurement last confirmed
	/// the cut in `shown`: while the row lays out the same, the cut stands.
	/// `None` for a full text, after a draw from new props ([`render`]) and
	/// after a fit that changed the cut.
	row:    Option<u64>,
	/// The cut [`unfit`] undid for this pass's measurement, with the row
	/// geometry it stood in; [`fit`] takes it.
	undone: Option<(u64, Vec<Span>)>,
	/// [`unfit`] found the cut standing: [`fit`] leaves it.
	stands: bool,
}

/// What decides the room `el` gets across its row, as laid out: the inner
/// widths of its parent and of the box around that, and where each of the
/// parent's children (`el` among them) sits and how wide. Carried up or down
/// with its row, a text keeps it; a sibling growing, shrinking, coming or
/// going, or the row resizing, changes it.
fn row(ui: &Document, el: NodeId) -> u64 {
	let mut h = stencil_hash::hasher();
	if let Some(parent) = ui.parent(el) {
		ui.client_size(parent).w.to_bits().hash(&mut h);
		if let Some(outer) = ui.parent(parent) {
			ui.client_size(outer).w.to_bits().hash(&mut h);
		}
		for &child in ui.children(parent) {
			let l = ui.node(child).layout();
			(l.x.to_bits(), l.width.to_bits()).hash(&mut h);
		}
	}
	h.finish()
}

/// Draws `spans` into node `id`'s element `el`, the sources list under them
/// when `list`, and hosts the citation cards by `look`.
fn draw(
	cx: &mut Cx<'_>,
	id: &str,
	el: NodeId,
	spans: &[Span],
	look: Look,
	list: bool,
	hosts: &mut Vec<NodeId>,
) {
	for host in hosts.drain(..) {
		cx.st.chrome.hover.forget(host);
	}
	for c in text::render_cited(cx.ui, el, spans, list) {
		match look {
			Look::Chip => {
				for (chip, cite) in c.chips {
					cx.st
						.chrome
						.hover
						.host_cite(chip, id, std::slice::from_ref(&cite));
					hosts.push(chip);
				}
			},
			Look::Pill => {
				cx.st.chrome.hover.host_cite(c.pill, id, &c.cites);
				hosts.push(c.pill);
			},
			Look::Note => {
				cx.st.chrome.hover.host_cite(c.el, id, &c.cites);
				hosts.push(c.el);
			},
		}
	}
}

/// Lets go of the card hosts among node `m`'s cited spans as it goes.
pub(crate) fn unhost(hover: &mut Hover, m: &Mounted) {
	if let Some(s) = m.get::<TextState>() {
		for &host in &s.hosts {
			hover.forget(host);
		}
	}
}

/// Whether `p` asks for the sources list: `sources`, by default on for the
/// `note` look; never under fitting (the list would be cut with the text).
fn lists(p: Props<'_>, look: Look) -> bool {
	Fitting::of(p).is_none() && p.bool("sources").unwrap_or(look == Look::Note)
}

/// The fitting a text node asks for.
struct Fitting {
	/// How lines wrap.
	wrap:     Wrap,
	/// How overflow is cut.
	truncate: Truncate,
	/// Most lines shown.
	lines:    Option<usize>,
}

impl Fitting {
	/// The fitting `p` asks for; `None` when CSS wrapping is all it needs.
	fn of(p: Props<'_>) -> Option<Self> {
		let wrap = wrap_of(p);
		let lines = p.count("lines").filter(|&n| n > 0);
		(wrap == Wrap::None || lines.is_some() || p.str("truncate").is_some()).then(|| Self {
			wrap,
			truncate: Truncate::parse(p.str("truncate")),
			lines,
		})
	}
}

/// How `p` wraps: a `truncate` without `wrap` or `lines` keeps one line (a
/// wrapping text never overflows its width, so it would never be cut).
fn wrap_of(p: Props<'_>) -> Wrap {
	match p.str("wrap") {
		None if p.str("truncate").is_some() && p.count("lines").is_none_or(|n| n == 0) => Wrap::None,
		wrap => Wrap::parse(wrap),
	}
}

/// Builds or patches a text node.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let p = Props(node.props());
	let mut spans = p.spans_or_text();
	// Tool file rows send the directory and linked name separately. Fit and
	// decorate them as one path; the line range stays outside the link.
	if let [dir, name, ..] = spans.as_slice()
		&& dir.s == "dim"
		&& dir.href.is_none()
		&& dir.t.ends_with(['/', '\\'])
		&& name.has("strong")
		&& name.href.as_deref().is_some_and(crate::files::names_path)
		&& node
			.parent()
			.and_then(|id| cx.doc().get(id))
			.is_some_and(|row| Props(row.props()).str("role") == Some("omp.tool.file"))
	{
		let mut path = spans.remove(0).t;
		let name = &mut spans[0];
		path.push_str(&name.t);
		name.t = path;
		name.s.push_str(" path");
	}
	let wrap = wrap_of(p);
	let el = m.el;
	cx.ui
		.toggle_class(el, "nowrap", wrap == Wrap::None || p.count("lines") == Some(1));
	cx.ui.toggle_class(el, "char", wrap == Wrap::Char);
	cx.ui
		.toggle_class(el, "prose", p.str("measure") == Some("prose"));
	let look = Look::of(p);
	// Only a text citing something carries a look class.
	let cited = spans.iter().any(|s| !s.cite.is_empty());
	for l in [Look::Chip, Look::Pill, Look::Note] {
		cx.ui.toggle_class(el, l.class(), cited && l == look);
	}
	let list = lists(p, look);
	let s = m.state::<TextState>();
	// A change of look moves the card hosts; of `sources`, the list.
	if pass.first || s.full != spans || s.shown != spans || s.look != look || s.list != list {
		let mut hosts = std::mem::take(&mut s.hosts);
		draw(cx, node.id(), el, &spans, look, list, &mut hosts);
		let s = m.state::<TextState>();
		s.hosts = hosts;
		s.shown.clone_from(&spans);
		s.look = look;
		s.list = list;
	}
	let s = m.state::<TextState>();
	s.full = spans;
	// New props may cut anew whatever the row does.
	s.row = None;
	m.fit = Fitting::of(p).map(|_| FitWhen { resize: true, ..FitWhen::default() });
}

/// The fitting `node` gets now: `None` without one or before the cell is
/// measured.
fn fitting(cx: &Cx<'_>, node: &Node) -> Option<Fitting> {
	Fitting::of(Props(node.props())).filter(|_| cx.env.cell.w > 0.0)
}

/// Shows the full spans again where [`fit`] cut them.
///
/// The next layout then measures the width the full text gets, not the cut
/// text's. A cut whose
/// row lays out as it did when a measurement last confirmed it stands
/// instead ([`row`]): nothing is drawn, and [`fit`] leaves it.
pub fn unfit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	if fitting(cx, node).is_none() {
		return;
	}
	let el = m.el;
	let p = Props(node.props());
	let look = Look::of(p);
	let s = m.state::<TextState>();
	s.undone = None;
	s.stands = false;
	if s.shown == s.full {
		return;
	}
	let at = row(cx.ui, el);
	// The composer bar measures its facts whole on its own, with no fit of
	// theirs to follow ([`crate::bar`]): there the text is always undone.
	let barred =
		view::composer_bar(cx.st, cx.doc()).is_some_and(|bar| node.parent() == Some(bar.id()));
	if s.row == Some(at) && !barred {
		s.stands = true;
		return;
	}
	let (full, mut hosts) = (s.full.clone(), std::mem::take(&mut s.hosts));
	draw(cx, node.id(), el, &full, look, false, &mut hosts);
	let s = m.state::<TextState>();
	s.hosts = hosts;
	s.undone = Some((at, std::mem::replace(&mut s.shown, full)));
}

/// How much of text `el`'s width, as laid out, its letters don't get while
/// decoration `decor` ([`Mounted::decor`]) leads them: up to where they
/// start, and the padding after them. 0 without one in `el`.
fn reserved(ui: &Document, el: NodeId, decor: Option<NodeId>) -> f32 {
	let kids = ui.children(el);
	let decor = decor.filter(|decor| kids.contains(decor));
	let Some(run) = decor.and_then(|decor| kids.iter().find(|&&kid| kid != decor)) else {
		return 0.0;
	};
	let lead = ui.rect_now(*run).raw().x - ui.rect_now(el).raw().x;
	lead + ui.node(el).layout().padding.right
}

/// Truncates or clamps the spans to the element's width, as laid out after
/// [`unfit`].
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	let p = Props(node.props());
	let Some(fitting) = fitting(cx, node) else {
		return;
	};
	let cell = cx.env.cell.w;
	let (el, decor) = (m.el, m.decor);
	let s = m.state::<TextState>();
	if std::mem::take(&mut s.stands) {
		return;
	}
	let undone = s.undone.take();
	let stencil_ui::gfx::Size { w: width, h: _ } = cx.ui.client_size(el);
	let cut = match (fitting.wrap, fitting.lines) {
		// Unwrapped lines under `lines` clamp below: each logical line stays
		// one line, its overflow clipped.
		(Wrap::None, None) | (_, Some(1)) => {
			// One line: cut only what really overflows, measured in the face
			// the text is set in (sans labels are narrower than terminal cells).
			let natural = cx.ui.scroll_size(el).w;
			if natural <= width + 0.5 {
				s.full.clone()
			} else {
				let total = text::width(&s.full).max(1);
				let reserved = reserved(cx.ui, el, decor);
				#[expect(
					clippy::cast_possible_truncation,
					clippy::cast_sign_loss,
					clippy::cast_precision_loss,
					reason = "a small positive character count"
				)]
				let cols = ((total as f32) * (width - reserved) / (natural - reserved))
					.floor()
					.max(1.0) as usize;
				// In sans the estimate is an average: "…" is about two
				// letters wide, and the letters kept may run wider than the
				// text's mean. Two cells fewer keep a cut inside the edge.
				let cols = if cx.st.sans {
					cols.saturating_sub(2).max(1)
				} else {
					cols
				};
				text::truncate(&s.full, cols, fitting.truncate)
			}
		},
		(wrap, Some(lines)) if cx.st.sans => {
			// Sans text has no cell: what the full text takes as laid out
			// says whether it fits, and its characters per line where to cut.
			let line = cx.st.text_line();
			let full = cx.ui.scroll_size(el).h;
			#[expect(clippy::cast_precision_loss, reason = "a small line count")]
			let room = lines as f32 * line;
			if full <= room + 0.5 {
				s.full.clone()
			} else {
				#[expect(
					clippy::cast_possible_truncation,
					clippy::cast_sign_loss,
					clippy::cast_precision_loss,
					reason = "a small positive character count"
				)]
				let cols = (text::width(&s.full) as f32 * line / full).floor().max(1.0) as usize;
				text::clamp_lines(&s.full, cols, lines, wrap)
			}
		},
		(wrap, Some(lines)) => {
			#[expect(
				clippy::cast_possible_truncation,
				clippy::cast_sign_loss,
				reason = "a small positive cell count"
			)]
			let cols = ((width + 0.5) / cell).floor().max(1.0) as usize;
			text::clamp_lines(&s.full, cols, lines, wrap)
		},
		(_, None) => s.full.clone(),
	};
	if cut != s.shown {
		let mut hosts = std::mem::take(&mut s.hosts);
		draw(cx, node.id(), el, &cut, Look::of(p), false, &mut hosts);
		let s = m.state::<TextState>();
		s.hosts = hosts;
		// A cut text shows its whole value as the tooltip (unless the program
		// gave one).
		if p.str("title").is_none() {
			if cut == s.full {
				cx.ui.remove_attr(el, "title");
			} else {
				cx.ui.set_attr(el, "title", text::plain(&s.full));
			}
		}
		s.shown = cut;
	}
	// The measurement gave the cut it undid: that cut stands while the row
	// it stood in lays out the same.
	let s = m.state::<TextState>();
	s.row = undone
		.filter(|(_, was)| *was == s.shown)
		.map(|(row, _)| row);
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};
	use stencil_ui::{
		Tag,
		css::{Keyword, Property},
	};

	use super::*;

	#[test]
	fn a_row_reads_the_same_carried_down_and_anew_once_a_sibling_resizes() {
		let mut ui = Document::new();
		let body = ui.body();
		let [above, parent] = [(); 2].map(|()| {
			let el = ui.create(Tag::Div);
			ui.append(body, el);
			el
		});
		let [text, sibling] = [(); 2].map(|()| {
			let el = ui.create(Tag::Div);
			ui.append(parent, el);
			el
		});
		ui.style(sibling).set(Property::Width, 40.0);
		ui.update(ui.now);
		let before = row(&ui, text);
		ui.style(above).set(Property::Height, 30.0);
		ui.update(ui.now);
		assert_eq!(row(&ui, text), before, "carried down with its row");
		ui.style(sibling).set(Property::Width, 60.0);
		ui.update(ui.now);
		assert_ne!(row(&ui, text), before, "a sibling took another width");
	}

	/// Any owner's decoration takes its room from the letters, for as long as
	/// it is in the text.
	#[test]
	fn a_leading_decoration_takes_its_room_from_the_letters() {
		let mut ui = Document::new();
		let body = ui.body();
		let el = ui.create(Tag::Div);
		ui.append(body, el);
		ui.style(el)
			.set(Property::Display, Keyword::Flex)
			.set(Property::Width, 200.0)
			.set(Property::PaddingLeft, 5.0)
			.set(Property::PaddingRight, 8.0);
		let [decor, run] = [20.0, 40.0].map(|width| {
			let kid = ui.create(Tag::Div);
			ui.style(kid)
				.set(Property::Width, width)
				.set(Property::Height, 10.0);
			ui.append(el, kid);
			kid
		});
		ui.update(ui.now);
		assert_eq!(reserved(&ui, el, Some(decor)), 5.0 + 20.0 + 8.0);
		assert_eq!(reserved(&ui, el, None), 0.0, "a text without one is measured as ever");
		ui.remove(decor);
		ui.update(ui.now);
		assert_eq!(reserved(&ui, el, Some(decor)), 0.0, "gone with its element");
		assert_eq!(ui.children(el), [run]);
	}

	fn wrap(props: &Value) -> Wrap {
		wrap_of(Props(props.as_object().expect("props are an object")))
	}

	#[test]
	fn truncate_alone_keeps_one_line() {
		assert_eq!(wrap(&json!({"truncate": "end"})), Wrap::None);
		assert_eq!(wrap(&json!({"truncate": "middle", "lines": 0})), Wrap::None);
		assert_eq!(wrap(&json!({})), Wrap::Word);
	}

	#[test]
	fn explicit_wrap_or_lines_keep_wrapping_under_truncate() {
		assert_eq!(wrap(&json!({"truncate": "end", "wrap": "word"})), Wrap::Word);
		assert_eq!(wrap(&json!({"truncate": "end", "wrap": "char"})), Wrap::Char);
		assert_eq!(wrap(&json!({"truncate": "end", "lines": 3})), Wrap::Word);
	}
}
