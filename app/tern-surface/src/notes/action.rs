//! A program's action on text selected in its Markdown.
//!
//! An `md` node in `main` with `selection_action` (`{act, label, icon?}`)
//! offers it as a small badge at the end of a selection in its text:
//! `button.sf-select-act` in an overlay of `main` (`div.sf-offer`), showing
//! the icon, else the label. A click sends the node's `action` event, its
//! `value` the selected `text` as drawn and the bytes `from..to` of the
//! node's Markdown source it stands for.
//!
//! The badge shows once the selection has held still for [`STILL_MS`] with
//! nothing pressed, so never during a drag, and between the clicks of a
//! triple click only when the third comes later than that. Every
//! [`crate::View::fit`] compares the selection to the one seen last
//! ([`watch`]): another one takes the badge down, and so does a click on it,
//! for as long as that selection stays. A selection over several nodes acts
//! on the last of them with an action, with the part in it; one that held
//! still finds its node again when another starts offering.
//!
//! It never covers text: it stands beside the selection's end where nothing
//! follows, else above or below it, else after the end of the nearest line
//! with room there ([`clear_spots`]). With no such place in sight it is
//! hidden.

use std::{cell::RefCell, cmp::Ordering, rc::Rc};

use serde_json::{Map, json};
use stencil_hash::HashSet;
use stencil_term::{Kind, Node, surface::EpochId};
use stencil_ui::{
	Document, Event, EventKind, InlineStyle, NodeId, NodeKind, Tag, TextPos, TimerId,
	css::{Keyword, Property},
	gfx,
	input::Selection,
	ui,
};
use tern_icons::Icon;

use super::{Length, drawn_el};
use crate::{
	find, icons,
	kinds::{self, chips, doc::STILL_MS},
	props::Props,
	view::{self, Cx, Mounted, State},
};

/// Longest action name (bytes).
const ACT_MAX: usize = 64;
/// Longest label (characters); the rest is cut.
const LABEL_MAX: usize = 80;
/// Gap (CSS px) between the end of a line and the badge after it.
const GAP: f32 = 4.0;
/// Widest badge (CSS px); a longer label ends in an ellipsis.
const WIDTH_MAX: f32 = 240.0;
/// How far from the selection's end the badge may stand (lines).
const REACH: f32 = 5.0;

/// A node's `selection_action`.
struct Action<'a> {
	act:   &'a str,
	label: &'a str,
	icon:  Option<Icon>,
}

impl<'a> Action<'a> {
	/// The action `node` offers; `None` without one, or with an `act` or
	/// `label` that is none.
	fn of(node: &'a Node) -> Option<Self> {
		if node.kind() != Kind::Md {
			return None;
		}
		let p = Props(node.props()).obj("selection_action")?;
		// `=` parts an action's name from its value elsewhere.
		let act = p.str("act").filter(|act| {
			(1..=ACT_MAX).contains(&act.len())
				&& act.bytes().all(|b| b.is_ascii_graphic() && b != b'=')
		})?;
		let label = p.str("label")?.trim();
		let end = label
			.char_indices()
			.nth(LABEL_MAX)
			.map_or(label.len(), |(at, _)| at);
		(!label.is_empty()).then(|| Self {
			act,
			label: &label[..end],
			icon: p.str("icon").and_then(icons::named),
		})
	}
}

/// The action offered on the window's selection (the view state's).
#[derive(Default)]
pub(super) struct Offer {
	/// The mounted nodes with an action.
	nodes: HashSet<String>,
	/// A node joined them since the selection's was looked up.
	stale: bool,
	/// The selection as last seen.
	seen:  Option<Selection>,
	/// How far it came.
	phase: Phase,
	/// The overlay holding the badge, once made.
	layer: Option<NodeId>,
}

/// How far a selection came to its badge.
#[derive(Default)]
enum Phase {
	/// None to offer an action on.
	#[default]
	Idle,
	/// It must hold still until this timer fires.
	Still(TimerId),
	/// It held still, but its press goes on.
	Held,
	/// It held still: its badge, while a node offers an action on it.
	Settled(Option<Badge>),
	/// Its action ran.
	Ran,
}

/// A drawn badge.
#[derive(Default)]
struct Badge {
	/// The node it acts on.
	node:   String,
	/// The action drawn.
	act:    String,
	/// The node's revision the action was read from.
	epoch:  Option<EpochId>,
	/// What `spots` were measured from.
	placed: Option<Placed>,
	/// The places clear of text in `main` (window px from its origin), best
	/// first.
	spots:  Vec<gfx::Vec2>,
	/// The one it stands at; `None` while it is hidden.
	at:     Option<gfx::Vec2>,
}

/// What a badge's places were measured from.
#[derive(PartialEq)]
struct Placed {
	/// The layout and text revisions of `main`.
	layout: u64,
	text:   u64,
	width:  f32,
	zoom:   f32,
	size:   gfx::Size,
	/// The boxes in `main` it keeps clear of besides text.
	taken:  Vec<gfx::Rect>,
}

/// The part of the selection in a node.
struct Covered {
	start: TextPos,
	end:   TextPos,
	from:  usize,
	to:    usize,
}

/// The part of the selection in drawn `md` node `m`; `None` when it covers
/// none of its source.
fn covered(ui: &Document, m: &Mounted) -> Option<Covered> {
	let texts = find::drawn_nodes(ui, m.el);
	let (start, end) = stencil_ui::input::selection_ends(ui, &texts)?;
	let (from, to) = kinds::md::source_span(ui, m, start, end)?;
	(from < to).then_some(Covered { start, end, from, to })
}

/// Keeps whether `node`, being drawn, has an action.
pub(crate) fn drawn(st: &mut State, node: &Node) {
	let offer = &mut st.chrome.notes.offer;
	if Action::of(node).is_none() {
		offer.nodes.remove(node.id());
	} else if !offer.nodes.contains(node.id()) {
		offer.nodes.insert(node.id().to_owned());
		offer.stale = true;
	}
}

/// Forgets node `id` as it unmounts.
pub(crate) fn unmounted(st: &mut State, id: &str) {
	st.chrome.notes.offer.nodes.remove(id);
}

/// Whether a node here has an action and its program listens.
fn offering(st: &State) -> bool {
	let offer = &st.chrome.notes.offer;
	// A badge outlives its node scrolled out of what `main` mounts.
	st.host.listens && (!offer.nodes.is_empty() || matches!(offer.phase, Phase::Settled(Some(_))))
}

/// The window's selection, when it holds anything.
fn selection(ui: &Document) -> Option<Selection> {
	ui.input().selection().filter(|s| s.anchor != s.focus)
}

/// Whether [`watch`] or [`fit`] has something to do.
pub(crate) fn due(ui: &Document, st: &State) -> bool {
	let offer = &st.chrome.notes.offer;
	if !offering(st) {
		return !matches!(offer.phase, Phase::Idle | Phase::Ran);
	}
	offer.seen != selection(ui)
		|| match offer.phase {
			Phase::Held => !ui.input().selection_held(),
			Phase::Settled(_) => offer.stale,
			_ => false,
		}
}

/// Follows the window's selection: one that changed loses its badge, and
/// one in this view's `main` starts holding still for the next.
pub(crate) fn watch(ui: &mut Document, st: &mut State, rc: &Rc<RefCell<State>>) {
	if !offering(st) {
		// Seen anew once a node offers, unless its action ran.
		if !matches!(st.chrome.notes.offer.phase, Phase::Ran) {
			hide(ui, st, Phase::Idle);
			st.chrome.notes.offer.seen = None;
		}
		return;
	}
	let now = selection(ui);
	let offer = &mut st.chrome.notes.offer;
	if offer.seen == now {
		if matches!(offer.phase, Phase::Held) && !ui.input().selection_held() {
			settle(offer);
		}
		return;
	}
	offer.seen = now;
	hide(ui, st, Phase::Idle);
	let main = st.regions[0];
	if now.is_none_or(|s| {
		[s.anchor, s.focus]
			.iter()
			.all(|at| !ui.inclusive_ancestors(at.node).any(|n| n == main))
	}) {
		return;
	}
	let timer = view::after(ui, main, rc, STILL_MS, |st, ui| {
		if ui.input().selection_held() {
			st.chrome.notes.offer.phase = Phase::Held;
			return;
		}
		// The host fits the view in the next frame.
		settle(&mut st.chrome.notes.offer);
		st.dirty = true;
		let now = ui.now;
		ui.wake_at(now);
	});
	st.chrome.notes.offer.phase = Phase::Still(timer);
}

/// The selection held still: the next fit finds its node.
fn settle(offer: &mut Offer) {
	offer.phase = Phase::Settled(None);
	offer.stale = true;
}

/// Takes the badge down, or stops waiting to show one, into phase `next`.
fn hide(ui: &mut Document, st: &mut State, next: Phase) {
	let offer = &mut st.chrome.notes.offer;
	match std::mem::replace(&mut offer.phase, next) {
		Phase::Still(timer) => ui.cancel_timer_for(st.regions[0], timer),
		Phase::Settled(Some(_)) => {
			if let Some(layer) = offer.layer {
				draw(ui, layer, None);
			}
		},
		_ => {},
	}
}

/// The last node of `main` with an action the selection covers some of.
fn target(ui: &Document, st: &State) -> Option<String> {
	let main = st.regions[0];
	let mut last: Option<(&String, NodeId)> = None;
	for id in &st.chrome.notes.offer.nodes {
		if let Some(el) = drawn_el(ui, st, id)
			&& last.is_none_or(|(_, after)| ui.compare_tree_order(el, after) == Ordering::Greater)
			&& ui.inclusive_ancestors(el).any(|n| n == main)
			&& st.nodes.get(id).is_some_and(|m| covered(ui, m).is_some())
		{
			last = Some((id, el));
		}
	}
	last.map(|(id, _)| id.clone())
}

/// Draws the badge of a selection that held still, and keeps a drawn one at
/// the end of its selection as the text lays out again; true when the DOM
/// changed.
pub(super) fn fit(cx: &mut Cx<'_>) -> bool {
	let offer = &mut cx.st.chrome.notes.offer;
	let Phase::Settled(badge) = &mut offer.phase else {
		return false;
	};
	// Lent out, so that the notes and nodes can be read beside it.
	let mut badge = badge.take();
	if std::mem::take(&mut offer.stale) {
		let node = target(cx.ui, cx.st);
		if badge.as_ref().map(|b| &b.node) != node.as_ref() {
			badge = node.map(|node| Badge { node, ..Badge::default() });
		}
	}
	let mut changed = false;
	let badge = badge.and_then(|mut badge| {
		changed = place(cx, &mut badge)?;
		Some(badge)
	});
	let offer = &mut cx.st.chrome.notes.offer;
	if badge.is_none()
		&& let Some(layer) = offer.layer
		&& !cx.ui.children(layer).is_empty()
	{
		draw(cx.ui, layer, None);
		changed = true;
	}
	offer.phase = Phase::Settled(badge);
	changed
}

/// Draws `badge` as its node's action, at the best of its places in sight:
/// whether that changed anything, or `None` when its node or the node's
/// action or selection is gone.
fn place(cx: &mut Cx<'_>, badge: &mut Badge) -> Option<bool> {
	let main = cx.st.regions[0];
	let doc = cx.surface.doc();
	let node = doc.get(&badge.node)?;
	let epoch = doc.node_epoch(node);
	let layer = overlay(cx, main);
	let mut changed = false;
	let zoom = cx.ui.current_zoom(main).max(f32::EPSILON);
	let region = cx.ui.rect(main).raw();
	let width = (region.w / zoom).min(WIDTH_MAX);
	if badge.epoch != Some(epoch) {
		let action = Action::of(node)?;
		draw(cx.ui, layer, Some(&action));
		if badge.epoch.replace(epoch).is_none() {
			// Hidden until its size is known.
			show(cx.ui, layer, None, zoom, width);
		}
		action.act.clone_into(&mut badge.act);
		changed = true;
	}
	let button = *cx.ui.children(layer).first()?;
	let mut at = None;
	// Its node may be scrolled out of what `main` mounts, between the nodes
	// holding the selection's ends.
	if cx.ui.node(button).layout().has_box
		&& let Some(m) = cx.st.nodes.get(&badge.node)
		&& drawn_el(cx.ui, cx.st, &badge.node).is_some()
	{
		let mut taken = cx.st.chrome.notes.badges(cx.ui);
		let handles = cx.ui.selection_handles();
		taken.extend(handles.iter().map(|&r| r - region.origin()));
		let placed = Placed {
			layout: cx.ui.layout_revision(main),
			text: cx.ui.text_revision(main),
			width: region.w,
			zoom,
			size: cx.ui.rect(button).raw().size(),
			taken,
		};
		if badge.placed.as_ref() != Some(&placed) {
			let part = covered(cx.ui, m)?;
			badge.spots = clear_spots(cx.ui, main, &part, &placed);
			badge.placed = Some(placed);
		}
		let h = badge.placed.as_ref()?.size.h;
		let [top, bottom] = cx.ui.visible_part(main).unwrap_or_default();
		at = badge
			.spots
			.iter()
			.copied()
			.find(|at| at.y >= top && at.y + h <= bottom);
	}
	if badge.at != at {
		badge.at = at;
		show(cx.ui, layer, at, zoom, width);
		changed = true;
	}
	Some(changed)
}

/// The badge's overlay at `main`'s origin, made when there is none yet.
fn overlay(cx: &mut Cx<'_>, main: NodeId) -> NodeId {
	let layer = cx.st.chrome.notes.offer.layer.unwrap_or_else(|| {
		let el = cx.ui.create(Tag::Div);
		cx.ui.add_class(el, "sf-deco");
		cx.ui.add_class(el, "sf-offer");
		cx.on(el, EventKind::Click, clicked);
		el
	});
	cx.st.chrome.notes.offer.layer = Some(layer);
	if cx.ui.parent(layer) != Some(main) {
		cx.ui.append(main, layer);
	}
	layer
}

/// Draws the badge of `action` in the overlay `layer`: the icon with the
/// label as its tooltip, else the label. `None` takes it down.
fn draw(ui: &mut Document, layer: NodeId, action: Option<&Action<'_>>) {
	let mut iconed = None;
	// A press leaves the selection and the keyboard where they are.
	ui!(patch ui, layer =>
		<div>
			if let Some(action) = action {
				if action.icon.is_some() {
					<button ref={&mut iconed} class="sf-select-act icon" type="button"
						data-preserve-focus="" aria-label={action.label.to_owned()}
						title={action.label.to_owned()}/>
				} else {
					<button class="sf-select-act" type="button" data-preserve-focus="">
						{action.label}
					</button>
				}
			}
		</div>
	);
	if let Some(button) = iconed {
		chips::set_icon(ui, button, action.and_then(|a| a.icon));
	}
}

/// Moves the badge in `layer` to `at` (window px in `main`), or hides it.
fn show(ui: &mut Document, layer: NodeId, at: Option<gfx::Vec2>, zoom: f32, width: f32) {
	let Some(&button) = ui.children(layer).first() else {
		return;
	};
	// Hidden, it keeps the box its next place is measured with.
	let style = match at {
		Some(at) => InlineStyle::new()
			.with(Property::Left, Length::Px(at.x / zoom))
			.with(Property::Top, Length::Px(at.y / zoom)),
		None => InlineStyle::new().with(Property::Visibility, Keyword::Hidden),
	};
	ui.set_style(button, style.with(Property::MaxWidth, Length::Px(width)));
}

/// Where in `main` (window px from its origin) a badge clears its text and
/// the boxes taken: beside the end of `part`, above it, below it, then after
/// the ends of the lines within [`REACH`], the nearest first.
fn clear_spots(ui: &Document, main: NodeId, part: &Covered, placed: &Placed) -> Vec<gfx::Vec2> {
	let Some(&line) = ui.text_rects(part.start, part.end).last() else {
		return Vec::new();
	};
	let (size, gap) = (placed.size, GAP * placed.zoom);
	let region = ui.rect_now(main).raw();
	let end = ui
		.caret_rect(part.end)
		.filter(|caret| caret.y < line.bottom() && caret.bottom() > line.y)
		.map_or_else(|| line.right(), |caret| caret.x);
	let far = REACH * line.h;
	let near = gfx::Rect::new(region.x, line.y - far, region.w, line.h + 2.0 * far);
	// The lines a badge by the farthest of them could touch.
	let mut texts = text_boxes(ui, main, near.y - size.h, near.bottom() + size.h);
	let after = |b: &gfx::Rect| gfx::Vec2::new(b.right() + gap, b.center().y - size.h / 2.0);
	let x = (end - size.w / 2.0)
		.min(region.right() - size.w)
		.max(region.x);
	let mut spots =
		vec![after(&line), gfx::Vec2::new(x, line.y - size.h), gfx::Vec2::new(x, line.bottom())];
	let away = |b: &gfx::Rect| {
		let lines = ((b.center().y - line.center().y) / line.h).abs().round();
		(lines, (b.right() - end).abs())
	};
	texts.sort_by(|a, b| {
		let (a, b) = (away(a), away(b));
		a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
	});
	spots.extend(texts.iter().filter(|b| b.intersects(&near)).map(after));
	texts.extend(placed.taken.iter().map(|&b| b + region.origin()));
	spots.retain(|&at| {
		// Boxes of adjoining lines meet but for rounding.
		let badge = gfx::Rect::from_origin_size(at, size).outset(-0.25);
		at.x >= region.x
			&& at.x + size.w <= region.right()
			&& !texts.iter().any(|b| b.intersects(&badge))
	});
	for at in &mut spots {
		*at = *at - region.origin();
	}
	spots
}

/// The boxes (window px) of the lines of text drawn in `main` that reach
/// into `top..bottom`.
fn text_boxes(ui: &Document, main: NodeId, top: f32, bottom: f32) -> Vec<gfx::Rect> {
	let within = |b: &gfx::Rect| b.y < bottom && b.bottom() > top;
	let mut boxes = Vec::new();
	let mut stack = vec![main];
	while let Some(n) = stack.pop() {
		let node = ui.node(n);
		if let NodeKind::Text(text) = &node.kind {
			let (from, to) = (TextPos::new(ui, n, 0), TextPos::new(ui, n, text.len()));
			boxes.extend(
				ui.text_rects(from, to)
					.into_iter()
					.filter(|b| b.w > 0.0 && within(b)),
			);
		} else if !ui.has_class(n, "sf-notes")
			&& !ui.has_class(n, "sf-offer")
			&& (!node.layout().has_box
				|| node.style().computed.is(Property::Display, Keyword::Inline)
				|| within(&ui.rect_now(n).raw()))
		{
			stack.extend(&node.children);
		}
	}
	boxes
}

/// A click on the badge: the program hears what is selected, and the badge
/// goes.
fn clicked(st: &mut State, ui: &mut Document, ev: &mut Event) {
	ev.stop();
	let Phase::Settled(Some(badge)) = &st.chrome.notes.offer.phase else {
		return;
	};
	let (id, act) = (badge.node.clone(), badge.act.clone());
	let part = st.nodes.get(&id).and_then(|m| covered(ui, m));
	hide(ui, st, Phase::Ran);
	if let Some(Covered { start, end, from, to }) = part {
		let text = stencil_ui::input::text_between(ui, start, end);
		let mut fields = Map::new();
		fields.insert("value".into(), json!({ "text": text, "from": from, "to": to }));
		view::queue_fields(st, ui, &id, &act, fields, ev.mods);
	}
}
