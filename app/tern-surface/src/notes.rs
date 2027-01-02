//! Text ranges in surface nodes, as hosts read and mark them.
//!
//! A range names a node by its id (the program's: it stays while the
//! program keeps the node, through redraws, resizes, folds and a window
//! reattaching) and its bytes in one of two texts ([`Of`]):
//! - [`Of::Source`]: an `md` node's Markdown source (its `text` prop), so a
//!   range over rendered Markdown names the Markdown that draws it, which a
//!   redraw at another width draws again; an `editor` or `input`'s `text`,
//!   without its prompt, ghost or what an IME composes. While the field draws a
//!   draft the program hasn't (its link is lost), such a range shows nothing.
//! - [`Of::Drawn`]: the text the node itself draws (its element's text without
//!   its child nodes' or the view's decorations, as the find counts it): a
//!   `text` node's spans, a `code` node's lines.
//!
//! Hosts read where the window's text selection lies in a view
//! ([`View::selection`]): a [`Selected`] per node whose own text it covers,
//! in document order, with the chat message the node is in (its `prompt` or
//! `reply`). And they mark ranges with [`Note`]s ([`View::set_notes`]),
//! which never touch the document or the DOM it draws: every
//! [`crate::View::fit`] while any are set measures their ranges' line
//! boxes anew when their node moved or laid out again (a wrap, a resize, a
//! streamed append, a block laid out lazily once in reach), and draws them
//! in an overlay where the node is (`div.sf-deco.sf-notes` at its origin,
//! [`Layer`]): the region holding it (`main`, `dock` or the overlay
//! `layer`), or for a field its own scroller, under its text, so the marks
//! scroll and clip with it. Each line box takes a `span.sf-note-mark`,
//! `data-look` its look (a highlight or an underline), `data-tone` its tone
//! and `.muted` its quiet variant, and its badge, a flat chip
//! (`button.sf-note-badge`) in the margin right of the node when there is
//! room there, else after the range's last line. The marks take no
//! pointer, so selecting and copying the text are as without them; a plain
//! click on a marked range (one that selected nothing) or its badge, and
//! the pointer coming onto or leaving them, queue [`Output::Note`] for the
//! host to hand the note's owner.

use stencil_term::{Kind, Node, Surface, surface::part};
use stencil_ui::{
	Document, Event, EventKind, InlineStyle, NodeId, Tag, TextPos,
	css::{Length, Property},
	gfx,
};

use crate::{
	find, kinds,
	view::{Cx, Mounted, Output, State},
};

/// Most ranges one note covers.
pub const RANGES_MAX: usize = 16;

/// Gap (window px) between a node and a badge in the margin right of it,
/// and between a range's last line and a badge after it.
const BADGE_GAP: f32 = 8.0;
/// A badge's height (CSS px, as `.sf-note-badge` sets it).
const BADGE_HEIGHT: f32 = 18.0;
/// Gap (CSS px) between badges stacked down out of each other's way.
const BADGE_STACK_GAP: f32 = 4.0;

/// What a range's byte offsets count (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Of {
	/// An `md` node's Markdown source, or the text a field holds.
	Source,
	/// The text the node draws.
	#[default]
	Drawn,
}

impl Of {
	/// Its word (`source`, `drawn`).
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Source => "source",
			Self::Drawn => "drawn",
		}
	}

	/// The [`Of`] word `word` names.
	#[must_use]
	pub fn parse(word: &str) -> Option<Self> {
		match word {
			"source" => Some(Self::Source),
			"drawn" => Some(Self::Drawn),
			_ => None,
		}
	}
}

/// Bytes `from..to` of node `node`'s text ([`Of`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextRange {
	/// The node's id.
	pub node: String,
	/// The first byte.
	pub from: usize,
	/// Past the last byte.
	pub to:   usize,
	/// Which text the offsets count.
	pub of:   Of,
}

/// The part of the window's selection in one node ([`View::selection`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selected {
	/// Where it is.
	pub range:   TextRange,
	/// The node's kind (`md`, `text`, …).
	pub kind:    &'static str,
	/// The text the range covers: the Markdown that draws it in an `md`
	/// node, else what it draws.
	pub text:    String,
	/// The id of the chat message the node is in (itself or its nearest
	/// `prompt` or `reply` ancestor), when it is in one.
	pub message: Option<String>,
	/// That message's part: [`part::Chat::Prompt`] (the user's) or
	/// [`part::Chat::Reply`] (the program's).
	pub part:    Option<part::Chat>,
	/// The node is inside a thought of its reply.
	pub thought: bool,
}

/// How a note marks its ranges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Look {
	/// A wash behind the text.
	#[default]
	Highlight,
	/// A line under the text.
	Underline,
}

impl Look {
	/// Its word (`highlight`, `underline`): the marks' `data-look`.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Highlight => "highlight",
			Self::Underline => "underline",
		}
	}

	/// The [`Look`] word `word` names.
	#[must_use]
	pub fn parse(word: &str) -> Option<Self> {
		match word {
			"highlight" => Some(Self::Highlight),
			"underline" => Some(Self::Underline),
			_ => None,
		}
	}
}

/// A host's mark over ranges of a view's text (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Note {
	/// Who set it (a plugin): [`Output::Note`] names it.
	pub owner:   String,
	/// Its id among its owner's.
	pub id:      String,
	/// The surface (its program's id) its nodes are in; `None`: any of the
	/// pane's.
	pub surface: Option<String>,
	/// What it marks, at most [`RANGES_MAX`]; a range whose node isn't
	/// drawn shows nothing.
	pub ranges:  Vec<TextRange>,
	/// How it marks them.
	pub look:    Look,
	/// Its tone (one of [`crate::tokens::TONES`]; `accent` when unset).
	pub tone:    Option<String>,
	/// The quiet variant of its tone.
	pub muted:   bool,
	/// The label of its badge (`Question`, `Edit comment`), when it has one.
	pub badge:   Option<String>,
	/// Its tooltip and accessible name.
	pub title:   Option<String>,
}

/// What happened to a note ([`Output::Note`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoteAct {
	/// A plain click on its range or its badge.
	Click,
	/// The pointer came onto it.
	Enter,
	/// The pointer left it.
	Leave,
}

impl NoteAct {
	/// Its word (`click`, `enter`, `leave`).
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Click => "click",
			Self::Enter => "enter",
			Self::Leave => "leave",
		}
	}
}

/// A view's notes and where they were drawn (the view state's).
#[derive(Default)]
pub(crate) struct Notes {
	/// The notes, as set.
	list:      Vec<Note>,
	/// Where each note was drawn.
	drawn:     Vec<Drawn>,
	/// What the boxes and badges were measured from, a stamp per range
	/// (`None` if its node isn't drawn); `None`: measure them again.
	stamps:    Option<Vec<Option<Stamp>>>,
	/// The overlays that hold some of them.
	layers:    Vec<Layer>,
	/// The note under the pointer.
	hovered:   Option<usize>,
	/// The regions hear the pointer for them.
	listening: bool,
}

/// An overlay painting notes over the text of one element.
struct Layer {
	/// What it lies in, scrolling along: a region or a field's scroller.
	host: NodeId,
	/// The `div.sf-notes`.
	el:   NodeId,
}

/// A note's last measurements and the overlay nodes that paint them. Places
/// are window px from the origin of what their layer's host scrolls.
#[derive(Default)]
struct Drawn {
	/// Its line boxes, each with its index in [`Notes::layers`].
	boxes:  Vec<(usize, gfx::Rect)>,
	/// Its badge's place, likewise.
	badge:  Option<(usize, gfx::Vec2)>,
	marks:  Vec<NodeId>,
	button: Option<NodeId>,
}

/// A drawn range's element and its place and layout in its layer's host,
/// when measured. The room for badges (the host's width) can change even
/// when the marked nodes stay put.
#[derive(Clone, Copy, PartialEq)]
struct Stamp {
	el:     NodeId,
	host:   NodeId,
	layout: u64,
	text:   u64,
	/// A field's own draft is drawn, not the program's text: the program
	/// can catch up with it without a redraw.
	local:  bool,
	rect:   gfx::Rect,
	width:  f32,
	zoom:   f32,
}

impl Stamp {
	/// Node `id`'s, when it is drawn in the view. Needs layout.
	fn of(ui: &Document, st: &State, id: &str) -> Option<Self> {
		let m = st.nodes.get(id).filter(|m| ui.contains(m.el))?;
		let region = region_of(ui, st, m.el)?;
		let (host, el) = kinds::editor::flow(m).unwrap_or((region, m.el));
		Some(Self {
			el,
			host,
			layout: ui.layout_revision(el),
			text: ui.text_revision(el),
			local: kinds::editor::local(m),
			rect: ui.rect_now(el).raw() - origin(ui, host),
			width: ui.rect_now(host).raw().w,
			zoom: ui.node(host).style().computed.zoom().max(f32::EPSILON),
		})
	}
}

/// The view's region holding element `el`, when it is in the document.
fn region_of(ui: &Document, st: &State, el: NodeId) -> Option<NodeId> {
	ui.inclusive_ancestors(el)
		.find(|a| st.regions.contains(a))
		.filter(|&region| ui.is_attached(region))
}

/// The viewport point where the content `host` scrolls starts.
fn origin(ui: &Document, host: NodeId) -> gfx::Vec2 {
	ui.rect_now(host).raw().origin() - gfx::Vec2::from(ui.node(host).scroll)
}

/// Sets `notes` in place of the view's (the same ones again change
/// nothing); the next [`fit`] draws them. True when they changed: the view
/// must fit again even with nothing else moved.
pub(crate) fn set(ui: &mut Document, st: &mut State, notes: Vec<Note>) -> bool {
	let n = &mut st.chrome.notes;
	if n.list == notes {
		return false;
	}
	if let Some(old) = n.hovered.take().and_then(|i| n.list.get(i)) {
		let (owner, id) = (old.owner.clone(), old.id.clone());
		st.out.push(Output::Note { owner, id, act: NoteAct::Leave });
	}
	let n = &mut st.chrome.notes;
	n.list = notes;
	n.drawn.clear();
	n.stamps = None;
	for layer in n.layers.drain(..) {
		ui.remove(layer.el);
	}
	st.dirty = true;
	true
}

/// Measures and draws the notes when what they mark moved or laid out
/// again since they were drawn; true when the DOM changed. The end of
/// [`crate::View::fit`].
pub(crate) fn fit(cx: &mut Cx<'_>) -> bool {
	if cx.st.chrome.notes.list.is_empty() {
		return false;
	}
	if !cx.st.chrome.notes.listening {
		cx.st.chrome.notes.listening = true;
		for region in cx.st.regions {
			cx.on(region, EventKind::Click, clicked);
			cx.on(region, EventKind::PointerMove, moved);
			cx.on(region, EventKind::PointerLeave, |st, _, _| hover(st, None));
		}
	}
	// Lays out what changed, for the stamps to read.
	cx.ui.rect(cx.st.regions[0]);
	let surface = cx.surface.id();
	let mut stamps = Vec::new();
	for note in &cx.st.chrome.notes.list {
		let shown = note.surface.as_deref().is_none_or(|s| s == surface);
		for range in &note.ranges {
			stamps.push(
				shown
					.then(|| Stamp::of(cx.ui, cx.st, &range.node))
					.flatten(),
			);
		}
	}
	if cx.st.chrome.notes.stamps.as_ref() == Some(&stamps) {
		return false;
	}
	let notes = &mut cx.st.chrome.notes;
	notes.layers.retain(|layer| {
		let used = stamps.iter().flatten().any(|s| s.host == layer.host);
		if !used && cx.ui.contains(layer.el) {
			cx.ui.remove(layer.el);
		}
		used
	});
	notes.drawn.resize_with(notes.list.len(), Drawn::default);
	let mut badges = Vec::<(usize, gfx::Rect)>::new();
	let mut ranges = stamps.iter();
	for (note, drawn) in notes.list.iter().zip(&mut notes.drawn) {
		let boxes = &mut drawn.boxes;
		boxes.clear();
		// Where the badge goes: the first range drawn's layer, and the right
		// edge of the nodes marked there.
		let mut seat: Option<(usize, Stamp, f32)> = None;
		for (range, stamp) in note.ranges.iter().zip(ranges.by_ref()) {
			let Some((s, m)) = stamp.zip(cx.st.nodes.get(&range.node)) else {
				continue;
			};
			let lines = boxes_of(cx.ui, m, range);
			if lines.is_empty() {
				continue;
			}
			let layer = layer_in(cx.ui, &mut notes.layers, s.host);
			let (at, _, right) = seat.get_or_insert((layer, s, 0.0));
			if *at == layer {
				*right = right.max(s.rect.right());
			}
			let origin = origin(cx.ui, s.host);
			boxes.extend(lines.into_iter().map(|b| (layer, b - origin)));
		}
		drawn.badge = note.badge.as_deref().and_then(|label| {
			let (layer, Stamp { width: room, zoom, .. }, right) = seat?;
			let mut lines = boxes.iter().filter(|(at, _)| *at == layer).map(|(_, b)| b);
			let first = lines.next()?;
			let last = lines.next_back().unwrap_or(first);
			// A flat chip of 11 px text: about 6.5 px a character, padded.
			let width = (label.chars().count() as f32 * 6.5 + 12.0) * zoom;
			let margin = right + BADGE_GAP;
			let (x, y) = if margin + width <= room {
				(margin, first.y)
			} else {
				let x = (last.right() + BADGE_GAP).min((room - width).max(0.0));
				(x, last.y)
			};
			let mut rect = gfx::Rect::new(x, y, width, BADGE_HEIGHT * zoom);
			for (_, other) in badges.iter().filter(|(at, _)| *at == layer) {
				if rect.intersects(other) {
					rect.y = other.bottom() + BADGE_STACK_GAP * zoom;
				}
			}
			let slot = badges.partition_point(|(_, other)| other.y <= rect.y);
			badges.insert(slot, (layer, rect));
			Some((layer, rect.origin()))
		});
	}
	notes.stamps = Some(stamps);
	draw(cx.ui, notes);
	true
}

/// The index in `layers` of the overlay in `host`, made when it has none:
/// over a region's blocks, under a field's text.
fn layer_in(ui: &mut Document, layers: &mut Vec<Layer>, host: NodeId) -> usize {
	if let Some(at) = layers.iter().position(|layer| layer.host == host) {
		return at;
	}
	let el = ui.create(Tag::Div);
	ui.add_class(el, "sf-deco");
	ui.add_class(el, "sf-notes");
	let under = ui
		.has_class(host, "sf-ed-scroll")
		.then(|| ui.children(host).first().copied())
		.flatten();
	ui.insert_before(host, el, under);
	layers.push(Layer { host, el });
	layers.len() - 1
}

/// The viewport boxes of the lines `range` takes in drawn node `m`; empty
/// when none of it is laid out.
fn boxes_of(ui: &Document, m: &Mounted, range: &TextRange) -> Vec<gfx::Rect> {
	let ends = match (m.kind, range.of) {
		(Kind::Md, Of::Source) => kinds::md::text_span(ui, m, range.from, range.to),
		(Kind::Editor | Kind::Input, Of::Source) => {
			kinds::editor::text_span(ui, m, range.from, range.to)
		},
		_ => drawn_span(ui, m.el, range.from, range.to),
	};
	ends
		.filter(|(from, to)| from != to)
		.map_or_default(|(from, to)| ui.text_rects(from, to).into_vec())
}

/// The text positions of bytes `from..to` of element `el`'s drawn text
/// ([`find::drawn_text`]), clamped to it.
fn drawn_span(ui: &Document, el: NodeId, from: usize, to: usize) -> Option<(TextPos, TextPos)> {
	let (text, runs) = find::drawn_text(ui, el);
	if runs.is_empty() {
		return None;
	}
	let to = text.floor_char_boundary(to.min(text.len()));
	let from = text.floor_char_boundary(from.min(to));
	// A start in the run starting at or before it, an end in the run
	// starting before it.
	let pos = |at: usize, end: bool| {
		let i = runs
			.partition_point(|&(start, ..)| if end { start < at } else { start <= at })
			.saturating_sub(1);
		let (start, node, len) = runs[i];
		TextPos::new(ui, node, at.saturating_sub(start).min(len))
	};
	Some((pos(from, false), pos(to, true)))
}

/// Each note owns its marks followed by its badge in a layer. Keep the
/// buttons attached across reflows so they retain keyboard focus and pointer
/// state.
fn draw(ui: &mut Document, notes: &mut Notes) {
	// Each layer with the factor from window px into its host's px and the
	// first node of the next note visible there, which anchors newly wrapped
	// lines.
	let mut layers: Vec<(NodeId, f32, Option<NodeId>)> = notes
		.layers
		.iter()
		.map(|layer| {
			let zoom = ui.node(layer.host).style().computed.zoom();
			(layer.el, zoom.max(f32::EPSILON), None)
		})
		.collect();
	for (i, (note, drawn)) in notes.list.iter().zip(&mut notes.drawn).enumerate().rev() {
		// A layer gone took its nodes along.
		drawn.marks.retain(|&mark| ui.contains(mark));
		drawn.button = drawn.button.filter(|&badge| ui.contains(badge));
		let tone = note.tone.as_deref().unwrap_or("accent");
		let hovered = notes.hovered == Some(i);
		if drawn.marks.len() > drawn.boxes.len() {
			for mark in drawn.marks.drain(drawn.boxes.len()..) {
				ui.remove(mark);
			}
		}
		drawn.marks.resize_with(drawn.boxes.len(), || {
			let mark = ui.create(Tag::Span);
			ui.add_class(mark, "sf-note-mark");
			ui.set_attr(mark, "aria-hidden", "true");
			ui.set_attr(mark, "data-note", i.to_string());
			ui.set_attr(mark, "data-look", note.look.name());
			ui.set_attr(mark, "data-tone", tone.to_owned());
			ui.toggle_class(mark, "muted", note.muted);
			mark
		});
		for (&mark, &(layer, b)) in drawn.marks.iter().zip(&drawn.boxes) {
			let (el, zoom, next) = layers[layer];
			if ui.parent(mark) != Some(el) {
				let badge = drawn.button.filter(|&badge| ui.parent(badge) == Some(el));
				ui.insert_before(el, mark, badge.or(next));
			}
			let px = |v: f32| Length::Px(v / zoom);
			ui.toggle_class(mark, "on", hovered);
			ui.set_style(
				mark,
				InlineStyle::new()
					.with(Property::Left, px(b.x))
					.with(Property::Top, px(b.y))
					.with(Property::Width, px(b.w))
					.with(Property::Height, px(b.h)),
			);
		}
		if let (Some(label), Some((layer, at))) = (note.badge.as_deref(), drawn.badge) {
			let (el, zoom, next) = layers[layer];
			let badge = *drawn.button.get_or_insert_with(|| {
				let badge = ui.create(Tag::Button);
				ui.add_class(badge, "sf-note-badge");
				ui.set_attr(badge, "type", "button");
				ui.set_attr(badge, "data-note", i.to_string());
				ui.set_attr(badge, "data-tone", tone.to_owned());
				ui.toggle_class(badge, "muted", note.muted);
				if let Some(title) = note.title.as_deref() {
					ui.set_attr(badge, "aria-label", format!("{label}: {title}"));
				}
				ui.set_text(badge, label);
				badge
			});
			if ui.parent(badge) != Some(el) {
				ui.insert_before(el, badge, next);
			}
			ui.toggle_class(badge, "on", hovered);
			ui.set_style(
				badge,
				InlineStyle::new()
					.with(Property::Left, Length::Px(at.x / zoom))
					.with(Property::Top, Length::Px(at.y / zoom)),
			);
		} else if let Some(badge) = drawn.button.take() {
			ui.remove(badge);
		}
		for (&mark, &(layer, _)) in drawn.marks.iter().zip(&drawn.boxes).rev() {
			layers[layer].2 = Some(mark);
		}
	}
}

/// The note at viewport point (`x`, `y`) over `target`: the one whose badge
/// is `target` or holds it, else the last one set with a box there in
/// `target`'s region.
fn note_at(ui: &Document, st: &State, target: NodeId, x: f32, y: f32) -> Option<usize> {
	let notes = &st.chrome.notes;
	if let Some(i) = ui
		.closest(target, ".sf-note-badge")
		.and_then(|badge| ui.attr(badge, "data-note"))
		.and_then(|v| v.text().and_then(|v| v.parse::<usize>().ok()))
		.filter(|&i| i < notes.list.len())
	{
		return Some(i);
	}
	let region = region_of(ui, st, target)?;
	let at = gfx::Vec2::new(x, y);
	// The point in each layer it can reach: a field's text scrolled out of
	// it shows no marks there.
	let points: Vec<Option<gfx::Vec2>> = notes
		.layers
		.iter()
		.map(|&Layer { host, .. }| {
			(region_of(ui, st, host) == Some(region) && ui.rect_now(host).raw().contains(at))
				.then(|| at - origin(ui, host))
		})
		.collect();
	notes.drawn.iter().rposition(|d| {
		d.boxes
			.iter()
			.any(|&(layer, b)| points[layer].is_some_and(|p| b.contains(p)))
	})
}

/// A click in a region: on a note's badge, or a plain one on its range.
fn clicked(st: &mut State, ui: &mut Document, ev: &mut Event) {
	let on_badge = ui.closest(ev.target, ".sf-note-badge").is_some();
	// A field keeps a selection of its own.
	if !on_badge
		&& (crate::view::click_selected(ui) || ui.closest(ev.target, ".selecting").is_some())
	{
		return;
	}
	let Some(i) = note_at(ui, st, ev.target, ev.x, ev.y) else {
		return;
	};
	if on_badge {
		ev.stop();
	}
	let note = &st.chrome.notes.list[i];
	let (owner, id) = (note.owner.clone(), note.id.clone());
	st.out.push(Output::Note { owner, id, act: NoteAct::Click });
	st.dirty = true;
}

/// The pointer moving over a region: onto a note, off one.
fn moved(st: &mut State, ui: &mut Document, ev: &mut Event) {
	let at = note_at(ui, st, ev.target, ev.x, ev.y);
	hover(st, at);
	// The hovered note's marks and badge stand out.
	for (i, drawn) in st.chrome.notes.drawn.iter().enumerate() {
		for child in drawn.marks.iter().copied().chain(drawn.button) {
			if ui.contains(child) {
				ui.toggle_class(child, "on", at == Some(i));
			}
		}
	}
}

/// Notes the pointer is on note `at` (`None`: none), queuing a leave of the
/// one it was on and an enter of the new one.
fn hover(st: &mut State, at: Option<usize>) {
	let notes = &mut st.chrome.notes;
	if notes.hovered == at {
		return;
	}
	let mut out = Vec::new();
	if let Some(old) = notes.hovered.and_then(|i| notes.list.get(i)) {
		out.push(Output::Note {
			owner: old.owner.clone(),
			id:    old.id.clone(),
			act:   NoteAct::Leave,
		});
	}
	if let Some(new) = at.and_then(|i| notes.list.get(i)) {
		out.push(Output::Note {
			owner: new.owner.clone(),
			id:    new.id.clone(),
			act:   NoteAct::Enter,
		});
	}
	notes.hovered = at;
	st.out.extend(out);
	st.dirty = true;
}

/// The part of the selection in drawn node `node` (`m`), when it covers
/// some of the node's own text (see [`View::selection`]).
pub(crate) fn selected(
	ui: &Document,
	doc: &stencil_term::Document,
	node: &Node,
	m: &Mounted,
) -> Option<Selected> {
	let (text, runs) = find::drawn_text(ui, m.el);
	let mut first = None;
	let mut last = None;
	for &(at, text_node, _) in &runs {
		let Some((from, to)) = stencil_ui::input::selection_range(ui, text_node) else {
			continue;
		};
		if first.is_none() {
			first = Some((at + from, TextPos::new(ui, text_node, from)));
		}
		last = Some((at + to, TextPos::new(ui, text_node, to)));
	}
	let ((from, start), (to, end)) = (first?, last?);
	let id = node.id().to_owned();
	let source = (m.kind == Kind::Md)
		.then(|| {
			let (from, to) = kinds::md::source_span(ui, m, start, end)?;
			let text = kinds::md::source(m)?.get(from..to)?.to_owned();
			Some((TextRange { node: id.clone(), from, to, of: Of::Source }, text))
		})
		.flatten();
	let (range, text) = match source {
		Some(found) => found,
		None => (TextRange { node: id, from, to, of: Of::Drawn }, text.get(from..to)?.to_owned()),
	};
	let (message, part, thought) = message_of(doc, node);
	Some(Selected { range, kind: node.kind().as_str(), text, message, part, thought })
}

/// The chat message `node` is in (itself or its nearest `prompt` or
/// `reply` ancestor) and its part, and whether a thought holds the node.
fn message_of(
	doc: &stencil_term::Document,
	node: &Node,
) -> (Option<String>, Option<part::Chat>, bool) {
	let mut thought = false;
	let mut at = Some(node);
	while let Some(n) = at {
		match part::chat(n) {
			Some(part::Chat::Thought) => thought = true,
			Some(p @ (part::Chat::Prompt | part::Chat::Reply)) => {
				return (Some(n.id().to_owned()), Some(p), thought);
			},
			_ => {},
		}
		at = n.parent().and_then(|p| doc.get(p));
	}
	(None, None, thought)
}

/// Where the window's text selection lies in view state `st` drawing
/// `surface` ([`crate::View::selection`]).
pub(crate) fn selection(ui: &Document, st: &State, surface: &Surface) -> Vec<Selected> {
	let Some(sel) = ui.input().selection() else {
		return Vec::new();
	};
	let inside = |n: NodeId| ui.inclusive_ancestors(n).any(|a| st.regions.contains(&a));
	if !inside(sel.anchor.node) && !inside(sel.focus.node) {
		return Vec::new();
	}
	let doc = surface.doc();
	let mut out = Vec::new();
	let mut stack = vec![doc.root()];
	while let Some(node) = stack.pop() {
		let children: Vec<&Node> = doc.children(node).collect();
		stack.extend(children.into_iter().rev());
		let Some(m) = st.nodes.get(node.id()) else {
			continue;
		};
		if !ui.contains(m.el) || !ui.is_attached(m.el) {
			continue;
		}
		out.extend(selected(ui, doc, node, m));
	}
	out
}
