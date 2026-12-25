//! The phone's edit menu over text selected in a chat message.
//!
//! In the phone shell a finger held on a word of a message selects it with the
//! document's drag handles, inside that message (`omp-chat-touch.css`); this
//! module answers the document's [`TouchText`] moments with the terminal's
//! edit menu ([`term_select`]) over the selected lines. Page one is `Copy ·
//! Copy Response · Quote · ⋯ · ▸` (Copy Message on the user's own; once the
//! reply is done), then `Ask Aside · Paragraph · Message · Find · Share`. A
//! link puts Open and Copy Link in Quote's place, a code block Copy Block and
//! its page. What does not fit goes on to the next page from the right
//! ([`paginate`]); Copy, Copy Response and ⋯, which opens the hold menu a
//! press beside the text does, stay.
//!
//! The first tap beside the menu only drops the selection ([`press`]); with
//! the menu scrolled out of sight it also acts on what it lands on. A pan
//! keeps the selection, and so does a reply redrawn as it streams in
//! ([`restore`]), also under a dragged handle, which puts only the pill away
//! until it is let go. It goes with its text: changed, removed, in another
//! pane or its chat hidden or covered (by a subagent's, a page, a sheet, the
//! drawer: [`covered`]). Selecting other text ends the menu and leaves that
//! text selected ([`elsewhere`]). Another width lays the pages out again.
//!
//! A chat in a tmux pane drawn over its tmux client ([`super::tmux`]) has the
//! menu too: "pane" here is a pane's id or such a mirror's, whose host pane
//! has the keys.
//!
//! So has a chat the peek sheet shows ([`super::phone_peek`]), without the
//! keys. What types or searches brings it out of the sheet first
//! ([`bring_out`]), and closing the sheet ends the selection ([`left`]).

use stencil_i18n::tr;
use stencil_math::{Rect, Vec2};
use stencil_term::SurfaceId;
use stencil_ui::{
	Document, Event, EventKind, InlineStyle, Modifiers, NodeId, NodeKind, PointerButton, TextPos,
	TouchText, css::Property as P, input, ui,
};
use tern_icons::Icon;
use tern_surface::{
	notes::Selected,
	select::{self, Held},
};

use super::{
	Tern,
	term_select::{self, Menu},
	touch::{self, Haptic},
};

/// Room the menu needs above or below the selected lines (px): the pill, its
/// gap and the handle's dot.
const ROOM: f32 = 80.0;

/// The message text a menu is over.
#[derive(Clone, Debug)]
pub struct Over {
	/// `.tv-tsel` in the pane's grid, holding the menu.
	pub(super) layer: NodeId,
	/// `.tv-tsel-anchor`: the band of the selected lines the menu hangs from.
	anchor:           NodeId,
	/// The message.
	held:             Held,
	/// The transcript it is an item of, which keeps it mounted at any distance
	/// while the menu is there: a press clears the selection until its lift or
	/// pan decides, and a redraw leaves its ends stale until [`restore`].
	pub(super) main:  Option<NodeId>,
	/// The surface it is in.
	surface:          SurfaceId,
	/// Whether the pane's program had exited when `held` was read.
	ended:            bool,
	/// Width the menu's pages were laid out for (px).
	room:             f32,
	/// The selection's ends the menu was built for.
	selection:        (TextPos, TextPos),
	/// Its ends at the last layout: a finger still down extends it.
	seen:             (TextPos, TextPos),
	/// Where those are in the message.
	span:             Span,
}

/// Where a selection is in its message, to find it again once redrawn.
#[derive(Clone, Debug)]
struct Span {
	/// Its ends in the message's drawn text.
	ends:   (usize, usize),
	/// The drawn text between them.
	text:   String,
	/// The Markdown source it is drawn from, which stays in place as more
	/// streams in; empty when its ends are in none (a formula).
	source: Vec<Selected>,
}

/// A finger's press beside the menu while it shows: lifted where it landed,
/// it drops the selection.
#[derive(Clone, Copy, Debug)]
struct Outside {
	/// Where it landed.
	at:     Vec2,
	/// The selection's ends when it was out of sight: the press went on to
	/// what it landed on, which cleared it, and a pan selects it again.
	unseen: Option<(TextPos, TextPos)>,
}

/// The pane whose grid this state is on ([`listen`]).
#[derive(Clone, Copy, Debug)]
struct Source(u64);

/// Answers fingers selecting chat text in pane `id`'s grid `root`.
pub(in crate::view) fn listen(doc: &mut Document, root: NodeId, id: u64) {
	doc.set_state(root, Source(id));
	doc.receive_action::<TouchText>(root, |doc, root, what| touched(doc, root, *what));
}

/// Listens to the presses beside the menu.
pub(in crate::view) fn install(app: &mut Tern) {
	let body = app.ui.body();
	app.ui.on_capture(body, EventKind::PointerDown, press);
	app.ui.on_capture(body, EventKind::PointerMove, stray);
	app.ui.on_capture(body, EventKind::PointerUp, lift);
	app.ui
		.on_capture(body, EventKind::PointerCancel, |doc, _: &mut Event| {
			panned(doc);
		});
	app.ui
		.receive_action::<TouchText>(body, |doc, _, what| elsewhere(doc, *what));
}

/// The chat selection's [`Over::layer`] and [`Over::anchor`], on the body
/// while its menu shows and nobody let go of the selection.
#[derive(Clone, Copy, Debug)]
struct Shown {
	layer:  NodeId,
	anchor: NodeId,
}

/// A press while the menu shows. A finger beside it on the chat neither moves
/// the keys nor clicks what it lands on, unless the menu is out of sight; one
/// on anything else (a toast, a banner, a bar) does. Either drops the
/// selection only as it lifts, so a pan keeps it; a hold on no text opens the
/// hold menu in its place.
fn press(doc: &mut Document, ev: &mut Event) {
	let body = doc.body();
	let Some(&Shown { layer, anchor }) = doc.state::<Shown>(body) else {
		return;
	};
	if !doc.contains(layer) || doc.inclusive_ancestors(ev.target).any(|n| n == layer) {
		return;
	}
	if ev.button == PointerButton::Secondary {
		drop_selection(doc);
	} else if doc.direct(ev.pointer) && ev.button == PointerButton::Primary {
		let at = Vec2::new(ev.x, ev.y);
		// On the chat itself: in its pane's grid, and in no layer over it.
		let layer_of = |n| doc.inclusive_ancestors(n).find(|&n| doc.layer_root(n));
		let on_chat = doc
			.parent(layer)
			.is_some_and(|grid| doc.inclusive_ancestors(ev.target).any(|n| n == grid))
			&& layer_of(ev.target) == layer_of(layer);
		if on_chat && !doc.has_class(anchor, "gone") {
			doc.preserve_press_focus();
			doc.deny_click();
			doc.set_state(body, Outside { at, unseen: None });
		} else if let Some(s) = doc.input().selection() {
			doc.set_state(body, Outside { at, unseen: Some((s.anchor, s.focus)) });
		}
	} else {
		doc.take_state::<Shown>(body);
	}
}

/// The finger [`press`] noted left its place: it pans, and stays no tap when
/// it comes back.
fn stray(doc: &mut Document, ev: &mut Event) {
	let body = doc.body();
	if let Some(&Outside { at, .. }) = doc.state::<Outside>(body)
		&& Vec2::new(ev.x, ev.y).distance(at) > doc.host_config().tuning.touch_slop
	{
		panned(doc);
	}
}

/// The finger [`press`] noted is no tap: the selection stays.
fn panned(doc: &mut Document) {
	let body = doc.body();
	if let Some(Outside { unseen: Some((anchor, focus)), .. }) = doc.take_state::<Outside>(body) {
		doc.select_text(anchor, focus);
	}
}

/// The finger [`press`] noted lifted: a tap when it stayed in place and
/// selected nothing. The transcript pans by moves of its own, so a pan ends
/// here too.
fn lift(doc: &mut Document, ev: &mut Event) {
	stray(doc, ev);
	let body = doc.body();
	if ev.button == PointerButton::Primary && doc.take_state::<Outside>(body).is_some() {
		drop_selection(doc);
	}
}

/// The selection ends, whatever a finger still down does.
fn drop_selection(doc: &mut Document) {
	let body = doc.body();
	doc.take_state::<Outside>(body);
	doc.take_state::<Shown>(body);
	doc.clear_selection();
}

/// A finger did `what` to text no chat menu is for: selecting it lets go of
/// the chat's, and the finger's lift leaves it selected.
fn elsewhere(doc: &mut Document, what: TouchText) -> bool {
	if what == TouchText::Selected {
		let body = doc.body();
		doc.take_state::<Outside>(body);
		doc.take_state::<Shown>(body);
	}
	false
}

/// A finger did `what` to the text selection starting in pane grid `root`.
/// Taken when that is a chat message's in the phone shell; the document's own
/// menus answer the rest.
fn touched(doc: &mut Document, root: NodeId, what: TouchText) -> bool {
	let Some(&Source(id)) = doc.state::<Source>(root) else {
		return false;
	};
	let ours = doc.has_class(doc.root(), "tn-phone")
		&& doc
			.input()
			.selection()
			.and_then(|s| select::message(doc, s.anchor.node))
			// One in a program's overlay is none of the transcript's.
			.is_some_and(|message| doc.closest(message, ".sf-main").is_some());
	if !ours {
		return false;
	}
	if what == TouchText::Selected {
		let body = doc.body();
		doc.take_state::<Outside>(body);
	}
	super::defer(doc, move |app| match what {
		TouchText::Selected => {
			touch::haptic(app, Haptic::Light);
			show(app, id);
		},
		TouchText::Grabbed => grabbed(app),
		TouchText::Offered => {
			let same = app.phone_ui.term_select.menu().is_some_and(|menu| {
				app.ui.contains(menu.root)
					&& menu.chat.as_ref().map(|over| over.selection) == ends(&app.ui)
			});
			if !same {
				show(app, id);
			}
		},
	});
	true
}

/// A handle of the selection was taken: its pill goes until the finger lifts.
fn grabbed(app: &mut Tern) {
	let Some(pill) = app
		.phone_ui
		.term_select
		.menu()
		.filter(|menu| menu.chat.is_some())
		.map(|menu| menu.root)
	else {
		return;
	};
	if app.ui.contains(pill) {
		app.ui.remove(pill);
	}
	// Taking it can have turned the selection around.
	if let Some(now) = ends(&app.ui) {
		saw(app, now);
	}
}

/// Notes the selection's ends `now`, for [`restore`].
fn saw(app: &mut Tern, now: (TextPos, TextPos)) {
	let Some((pane, over)) = app
		.phone_ui
		.term_select
		.menu()
		.and_then(|m| Some((m.pane, m.chat.as_ref()?)))
	else {
		return;
	};
	if now == over.seen {
		return;
	}
	let span = span(app, pane, over.surface, &over.held, now);
	if let Some(over) = app.phone_ui.term_select.over_mut() {
		over.seen = now;
		over.span = span;
	}
}

/// What the menu showing is over, when that is a chat message.
fn over(app: &Tern) -> Option<&Over> {
	app.phone_ui.term_select.menu()?.chat.as_ref()
}

/// Whether the menu shows over a chat message and nobody let go of its
/// selection.
pub(in crate::view) fn shown(app: &Tern) -> bool {
	over(app).is_some() && app.ui.state::<Shown>(app.ui.body()).is_some()
}

/// The ends of the document's selection while its text stands.
fn ends(ui: &Document) -> Option<(TextPos, TextPos)> {
	let s = ui.input().selection()?;
	(s.anchor != s.focus && s.anchor.is_current(ui) && s.focus.is_current(ui))
		.then_some((s.anchor, s.focus))
}

/// Closes the menu and drops the selection.
fn end(app: &mut Tern) {
	term_select::close(app);
	drop_selection(&mut app.ui);
}

/// The pane showing `pane`: itself, or a tmux pane mirror's host.
fn host(app: &Tern, pane: u64) -> u64 {
	app.session.mirror_host(pane).unwrap_or(pane)
}

/// Whether the peek sheet shows pane `pane`.
fn peeked(app: &Tern, pane: u64) -> bool {
	super::phone_peek::peeked(app) == Some(host(app, pane))
}

/// Shows pane `pane` in place of the chat it is peeked from, for what needs
/// the keys there.
fn bring_out(app: &mut Tern, pane: u64) {
	if peeked(app, pane) {
		super::phone_peek::switch(app);
	}
}

/// The peek sheet closed on pane `id`: the selection in it ends.
pub(in crate::view) fn left(app: &mut Tern, id: u64) {
	let menu = app.phone_ui.term_select.menu();
	if menu.is_some_and(|m| m.chat.is_some() && host(app, m.pane) == id) {
		end(app);
	}
}

/// The text nodes under `root` in order, and the formulas among them as the
/// text they copy ([`Document::atom_text`]).
fn texts(ui: &Document, root: NodeId) -> Vec<(NodeId, &str)> {
	let mut out = Vec::new();
	let mut stack = vec![root];
	while let Some(n) = stack.pop() {
		let text = match &ui.node(n).kind {
			NodeKind::Text(text) => Some(text.as_str()),
			NodeKind::Element(_) => ui.atom_text(n),
		};
		if let Some(text) = text {
			out.push((n, text));
		} else {
			stack.extend(ui.children(n).iter().rev());
		}
	}
	out
}

/// Where `ends` are in the drawn text of `message`, and that text.
fn drawn(ui: &Document, message: NodeId, ends: (TextPos, TextPos)) -> ((usize, usize), String) {
	let mut all = String::new();
	let (mut a, mut b) = (0, 0);
	for (n, text) in texts(ui, message) {
		for (end, at) in [(ends.0, &mut a), (ends.1, &mut b)] {
			if end.node == n {
				let after = end.offset > 0 && ui.atom_text(n).is_some();
				*at = all.len() + if after { text.len() } else { end.offset };
			}
		}
		all.push_str(text);
	}
	((a, b), all)
}

/// Where the selection, between `ends`, is in message `held` of `surface`.
fn span(app: &Tern, pane: u64, surface: SurfaceId, held: &Held, ends: (TextPos, TextPos)) -> Span {
	let ui = &app.ui;
	let ((a, b), all) = drawn(ui, held.el, ends);
	let (from, to) = (a.min(b), a.max(b));
	let source = || {
		let view = app.stage.surfaces(pane)?.view(surface)?;
		let term = terminal(app, pane)?;
		let source = view.held_source(ui, term.screen().surfaces().get(surface)?, &held.id);
		// Only when it leads back to the same text.
		let back = drawn(ui, held.el, view.drawn_from(ui, &source)?).0;
		(back == (from, to)).then_some(source)
	};
	Span {
		ends:   (a, b),
		text:   all.get(from..to).unwrap_or_default().to_owned(),
		source: source().unwrap_or_default(),
	}
}

/// Selects again what the menu's selection had after its message was redrawn:
/// what its Markdown source draws now, else the same text in the same place.
fn restore(app: &mut Tern) -> Option<(TextPos, TextPos)> {
	let menu = app.phone_ui.term_select.menu()?;
	let over = menu.chat.as_ref()?;
	let Span { ends: (a, b), text, source } = &over.span;
	let (from, to) = app
		.stage
		.surfaces(menu.pane)
		.and_then(|views| views.view(over.surface)?.drawn_from(&app.ui, source))
		.or_else(|| same_text(&app.ui, over.held.el, *a.min(b), text))?;
	// A drag goes on from the anchor.
	let (anchor, focus) = if a > b { (to, from) } else { (from, to) };
	app.ui.select_text(anchor, focus);
	ends(&app.ui)
}

/// The ends of `was` at byte `start` of the drawn text of `message`, while it
/// is there.
fn same_text(
	ui: &Document,
	message: NodeId,
	start: usize,
	was: &str,
) -> Option<(TextPos, TextPos)> {
	let end = start + was.len();
	// Before or after a formula, which is one character to the selection.
	let pos = |n: NodeId, byte: usize| {
		let atom = ui.atom_text(n).is_some();
		TextPos::new(ui, n, if atom { byte.min(1) } else { byte })
	};
	let mut left = was;
	let mut at = 0;
	let (mut from, mut to) = (None, None);
	for (n, text) in texts(ui, message) {
		let (lo, hi) = (start.max(at) - at, end.max(at) - at);
		if lo < text.len() && hi > 0 {
			let hi = hi.min(text.len());
			left = left.strip_prefix(text.get(lo..hi)?)?;
			from.get_or_insert_with(|| pos(n, lo));
			to = Some(pos(n, hi));
		}
		at += text.len();
	}
	left.is_empty().then_some((from?, to?))
}

/// Pane `pane`'s terminal; a program that exited leaves its transcript.
fn terminal(app: &Tern, pane: u64) -> Option<&stencil_term::Terminal> {
	match app.session.pane(pane) {
		Some(pane) => pane.term.as_ref().or(pane.ended.as_ref()),
		None => app.session.mirror_term(pane),
	}
}

/// Message `at` is in, in pane `pane`.
fn held(app: &Tern, pane: u64, at: NodeId) -> Option<(SurfaceId, Held)> {
	let term = terminal(app, pane)?;
	app.stage.surfaces(pane)?.held(&app.ui, term, at)
}

/// Whether pane `pane`'s program has exited.
fn ended(app: &Tern, pane: u64) -> bool {
	app.session.pane(pane).is_some_and(|p| p.ended.is_some())
}

/// Keeps the menu at its text after each layout; drops both once the text is
/// gone or out of reach. A reply that finished gets its Copy Response.
pub(in crate::view) fn follow(app: &mut Tern) {
	let Some((pane, pill, over)) = app
		.phone_ui
		.term_select
		.menu()
		.and_then(|m| Some((m.pane, m.root, m.chat.as_ref()?)))
	else {
		return;
	};
	let (anchor, seen, room) = (over.anchor, over.seen, over.room);
	let now = ends(&app.ui);
	if let Some((at, _)) = now
		&& !app
			.ui
			.inclusive_ancestors(at.node)
			.any(|n| n == over.held.el)
	{
		// Other text was selected, which stays.
		term_select::close(app);
		let body = app.ui.body();
		app.ui.take_state::<Shown>(body);
		return;
	}
	let there = super::phone::on(app)
		&& (app.session.focus_id() == Some(host(app, pane)) || peeked(app, pane))
		&& app.ui.contains(over.layer)
		&& app.ui.contains(over.held.el)
		// Not under a chat standing in for it, a page or a full-screen program,
		// nor in a tmux pane whose client scrolled back or was resized.
		&& over
			.main
			.is_some_and(|main| {
				app.ui.contains(main)
					&& app.ui.visible(main)
					&& !view(app, pane).is_some_and(|view| {
						let area = view.intersect(&app.ui.rect_now(main).raw());
						covered(&app.ui, main, over.layer, area)
					})
			});
	if !there {
		end(app);
		return;
	}
	if let Some(now) = now {
		saw(app, now);
	} else {
		let body = app.ui.body();
		let pressed = app.ui.state::<Outside>(body);
		if pressed.is_some_and(|outside| outside.unseen.is_some()) {
			// The finger's lift or pan decides.
			return;
		}
		// Cleared while its text stands, something else took its place (the
		// composer's own selection, a copy); a redraw leaves an end stale.
		let redrawn = app.ui.state::<Shown>(body).is_some()
			&& !(seen.0.is_current(&app.ui) && seen.1.is_current(&app.ui));
		let Some(now) = redrawn.then(|| restore(app)).flatten() else {
			end(app);
			return;
		};
		if let Some(over) = app.phone_ui.term_select.over_mut()
			&& over.selection == seen
		{
			over.selection = now;
		}
		saw(app, now);
	}
	if !app.ui.contains(pill) {
		// Let go while its text was being redrawn, nothing offered the menu.
		if !app.ui.input().dragging_handle() {
			show(app, pane);
		}
		return;
	}
	// None while the selected lines are out of sight.
	let wide = app.ui.box_size(pill).w;
	if (wide > 0.0 && wide != room) || copies_anew(app, pane) {
		show(app, pane);
		return;
	}
	place(app, pane, anchor);
}

/// Whether something is over all of `area` (window px) of transcript `main`:
/// of the points tried there none is the transcript's, whatever covers it (a
/// sheet or its scrim, the drawer's). The menu's own `layer` covers nothing.
fn covered(ui: &Document, main: NodeId, layer: NodeId, area: Rect) -> bool {
	if area.is_empty() {
		return false;
	}
	let mut over = false;
	for y in [0.5, 0.1, 0.9, 0.3, 0.7] {
		for x in [0.5, 0.2, 0.8] {
			let Some(hit) = ui.hit_test(area.x + area.w * x, area.y + area.h * y) else {
				continue;
			};
			if ui.inclusive_ancestors(hit).any(|n| n == main) {
				return false;
			}
			over |= !ui.inclusive_ancestors(hit).any(|n| n == layer)
				&& !ui.ancestors(main).any(|n| n == hit);
		}
	}
	over
}

/// The part of pane `pane`'s grid in the window and above the composer, which
/// covers the end of the view.
fn view(app: &Tern, pane: u64) -> Option<Rect> {
	let grid = app.stage.grid(&app.ui, pane)?;
	let ui = &app.ui;
	let mut view = ui.rect_now(grid.root()).raw();
	let dock = ui.rect_now(grid.dock()).raw();
	if dock.h > 0.0 {
		view.h = view.h.min(dock.y - view.y);
	}
	Some(view.intersect(&Rect::from_origin_size(Vec2::ZERO, ui.viewport)))
}

/// Whether the message under the menu copies whole another way than it
/// offers: a turn that ends brings its copy; the program's own goes with it.
fn copies_anew(app: &mut Tern, pane: u64) -> bool {
	let ended = ended(app, pane);
	let Some(over) = over(app) else {
		return false;
	};
	if over.held.copy.is_some() && over.ended == ended {
		return false;
	}
	let anew =
		held(app, pane, over.seen.0.node).is_some_and(|(_, held)| held.copy != over.held.copy);
	if let Some(over) = app.phone_ui.term_select.over_mut() {
		over.ended = ended;
	}
	anew
}

/// Puts the menu's band over the selected lines in sight: the menu goes above
/// them, below where there is no room, else at the top of them.
fn place(app: &mut Tern, pane: u64, anchor: NodeId) {
	let Some((root, dock)) = app
		.stage
		.grid(&app.ui, pane)
		.map(|grid| (grid.root(), grid.dock()))
	else {
		return;
	};
	let mut rects = input::selection_rects(&app.ui);
	// Only text is highlighted: a formula at an end is past those.
	if let Some((a, b)) = ends(&app.ui) {
		let beside = [a, b]
			.into_iter()
			.filter(|at| app.ui.atom_text(at.node).is_some());
		rects.extend(beside.filter_map(|at| app.ui.caret_rect(at)));
	}
	let Some(lines) = rects.iter().copied().reduce(|a, b| a.union(&b)) else {
		app.ui.add_class(anchor, "gone");
		return;
	};
	// Under a layer over part of the chat (a toast) no menu shows either.
	let main = ends(&app.ui)
		.and_then(|(at, _)| app.ui.parent(at.node))
		.and_then(|el| app.ui.closest(el, ".sf-main"));
	let hidden = main
		.zip(app.ui.parent(anchor))
		.zip(view(app, pane))
		.is_some_and(|((main, layer), view)| covered(&app.ui, main, layer, view.intersect(&lines)));
	let ui = &mut app.ui;
	let view = ui.rect_now(root).raw();
	let dock = ui.rect_now(dock).raw();
	// The composer covers the end of the view.
	let floor = if dock.h > 0.0 {
		dock.y.min(view.bottom())
	} else {
		view.bottom()
	};
	let (mut top, bottom) = (lines.y.max(view.y), lines.bottom().min(floor));
	let out = hidden || top >= bottom;
	ui.toggle_class(anchor, "gone", out);
	if out {
		return;
	}
	let above = lines.y - view.y >= ROOM;
	let below = !above && floor - lines.bottom() >= ROOM;
	ui.toggle_class(anchor, "below", below);
	ui.toggle_class(anchor, "inside", !above && !below);
	if !above && !below && lines.y >= view.y {
		// Under the first line, clear of the start's handle.
		top = (top + rects[0].h).min(bottom);
	}
	let zoom = ui.zoom_of(root).at_least(0.01).factor();
	ui.set_style(
		anchor,
		InlineStyle::new()
			.with(P::Top, (top - view.y) / zoom)
			.with(P::Height, (bottom - top) / zoom),
	);
}

/// Shows the menu's first page over the text selected in pane `pane`.
fn show(app: &mut Tern, pane: u64) {
	term_select::close(app);
	let Some(selection) = ends(&app.ui) else {
		return;
	};
	let (from, to) = (selection.0.node, selection.1.node);
	let Some((surface, held)) = held(app, pane, from) else {
		return;
	};
	let Some(root) = app
		.stage
		.grid(&app.ui, pane)
		.map(stencil_termview::Grid::root)
	else {
		return;
	};
	let mut anchor = NodeId::default();
	// Presses on it leave the selection and the keys where they are.
	let layer = ui!(retain &mut app.ui, root =>
		<div class="tv-tsel chat on" data-preserve-focus=""
			on:pointerdown={|_, ev| {
				ev.stop();
				if ev.button == PointerButton::Secondary {
					ev.prevent();
				}
			}}>
			<div ref={&mut anchor} class="tv-tsel-anchor"/>
		</div>
	);
	let (menu, pill) = term_select::mount(&mut app.ui, anchor);
	let page = term_select::add_page(&mut app.ui, pill);
	let link = stencil_termview::link_at(&app.ui, from)
		.filter(|url| stencil_termview::link_at(&app.ui, to).as_ref() == Some(url));
	let code =
		select::code(&app.ui, from).is_some_and(|code| select::code(&app.ui, to) == Some(code));
	let items = Items {
		first: first_items(app, pane, page, surface, &held),
		lead:  if let Some(url) = link {
			link_items(app, pane, page, url)
		} else if code {
			code_items(app, pane, page, surface)
		} else {
			Vec::new()
		},
		more:  more_item(app, pane, page, surface),
		quote: quote_item(app, pane, page),
		rest:  rest_items(app, pane, page, held.el),
	};
	let pages = paginate(app, menu, pill, page, items);
	let main = app.ui.closest(held.el, ".sf-main");
	if let Some(main) = main {
		let item = app.ui.item_index(main, held.el);
		app.ui.pin_item(main, item);
	}
	let over = Over {
		main,
		layer,
		anchor,
		surface,
		ended: ended(app, pane),
		room: app.ui.box_size(menu).w,
		selection,
		seen: selection,
		span: span(app, pane, surface, &held, selection),
		held,
	};
	place(app, pane, anchor);
	let body = app.ui.body();
	app.ui.set_state(body, Shown { layer, anchor });
	app.phone_ui
		.term_select
		.set(Menu { pane, root: menu, pages, page: 1, chat: Some(over) });
}

/// The menu's items as built.
struct Items {
	/// Copy and Copy Response: always page one's first.
	first: Vec<NodeId>,
	/// What the held link or code block adds, after them.
	lead:  Vec<NodeId>,
	/// ⋯: page one's last.
	more:  NodeId,
	/// Quote.
	quote: Option<NodeId>,
	/// What starts on page two.
	rest:  Vec<NodeId>,
}

fn first_items(
	app: &mut Tern,
	pane: u64,
	page: NodeId,
	surface: SurfaceId,
	message: &Held,
) -> Vec<NodeId> {
	let copy = tr!("phone.term_select.copy");
	let mut out = vec![term_select::item(app, page, &copy, "ts-copy", None, move |app| {
		if super::keys::copy(app, pane) {
			touch::haptic(app, Haptic::Success);
		}
		end(app);
	})];
	if let Some(copy) = message.copy.clone() {
		let label = if message.user {
			tr!("phone.chat_select.copy_message")
		} else {
			tr!("phone.chat_select.copy_response")
		};
		out.push(term_select::item(app, page, &label, "ts-whole", None, move |app| {
			// As it reads now: it can have gone on under the menu.
			let now = over(app)
				.and_then(|over| held(app, pane, over.seen.0.node))
				.and_then(|(_, held)| held.copy);
			end(app);
			let Tern { ui, stage, .. } = app;
			if let Some(view) = stage
				.surfaces_only_mut(pane)
				.and_then(|views| views.view_mut(surface))
			{
				view.copy_held(ui, now.unwrap_or_else(|| copy.clone()));
			}
			app.render();
		}));
	}
	out
}

fn link_items(app: &mut Tern, pane: u64, page: NodeId, url: String) -> Vec<NodeId> {
	let to = url.clone();
	let open =
		term_select::item(app, page, &tr!("phone.chat_select.open"), "ts-open", None, move |app| {
			end(app);
			super::open_url(app, pane, &to, Modifiers::default());
		});
	let label = tr!("phone.chat_select.copy_link");
	let copy = term_select::item(app, page, &label, "ts-link", None, move |app| {
		copied(app, url.clone());
	});
	vec![open, copy]
}

fn code_items(app: &mut Tern, pane: u64, page: NodeId, surface: SurfaceId) -> Vec<NodeId> {
	// As it is drawn when tapped: a reply streaming in redraws it.
	let held = |app: &Tern| select::code(&app.ui, over(app)?.selection.0.node);
	let label = tr!("phone.chat_select.copy_block");
	let copy = term_select::item(app, page, &label, "ts-code", None, move |app| {
		if let Some(text) = held(app).and_then(|c| tern_surface::View::code_text(&app.ui, c)) {
			copied(app, text);
		}
	});
	let label = tr!("phone.chat_select.full_screen");
	let icon = Some(Icon::Expand);
	let full = term_select::item(app, page, &label, "ts-full", icon, move |app| {
		let code = held(app);
		end(app);
		let Tern { ui, stage, .. } = app;
		if let Some(code) = code
			&& let Some(view) = stage
				.surfaces_only_mut(pane)
				.and_then(|views| views.view_mut(surface))
		{
			view.open_code(ui, code);
		}
		app.render();
	});
	vec![copy, full]
}

/// Copies `text` and drops the selection.
fn copied(app: &mut Tern, text: String) {
	end(app);
	app.ui.copy(text);
	touch::haptic(app, Haptic::Success);
}

/// ⋯: the message's hold menu, lined up with the block the selection is in.
fn more_item(app: &mut Tern, pane: u64, page: NodeId, surface: SurfaceId) -> NodeId {
	let label = tr!("phone.term_select.more_actions");
	term_select::item(app, page, &label, "ts-more", Some(Icon::More), move |app| {
		let over = over(app).cloned();
		end(app);
		if let Some(over) = over
			&& let Some(view) = app
				.stage
				.surfaces_only_mut(pane)
				.and_then(|views| views.view_mut(surface))
		{
			view.hold_message(&over.held, over.selection.0.node);
		}
		app.render();
	})
}

fn quote_item(app: &mut Tern, pane: u64, page: NodeId) -> Option<NodeId> {
	super::composer::reply_quote(app, pane)?;
	let label = tr!("phone.term_select.quote");
	Some(term_select::item(app, page, &label, "ts-quote", None, move |app| {
		let quoted = super::composer::reply_quote(app, pane);
		end(app);
		if let Some(quoted) = quoted {
			bring_out(app, pane);
			super::composer::reply(app, pane, &quoted);
			type_in(app);
		}
	}))
}

/// What Find looks for: the first line selected in pane `pane`, as the node
/// it is in has it. Markdown is searched by its source, which differs from
/// the text drawn where the selection crosses markup.
fn find_query(app: &Tern, pane: u64) -> Option<String> {
	let term = terminal(app, pane)?;
	let (_, parts) = app.stage.surfaces(pane)?.selection(&app.ui, term)?;
	parts
		.iter()
		.flat_map(|part| part.text.lines())
		.find(|line| !line.trim().is_empty())
		.map(str::to_owned)
}

fn rest_items(app: &mut Tern, pane: u64, page: NodeId, message: NodeId) -> Vec<NodeId> {
	let mut out = Vec::new();
	if takes_aside(app, pane) {
		let label = tr!("phone.chat_select.ask_aside");
		out.push(term_select::item(app, page, &label, "ts-aside", None, move |app| {
			let text = super::read::selection(app, pane).unwrap_or_default();
			end(app);
			bring_out(app, pane);
			ask_aside(app, pane, &text);
		}));
	}
	let label = tr!("phone.chat_select.paragraph");
	let paragraph = term_select::item(app, page, &label, "ts-paragraph", None, move |app| {
		app.ui.select_paragraphs();
		show(app, pane);
	});
	app.ui
		.set_attr(paragraph, "aria-label", tr!("phone.chat_select.select_paragraph"));
	let label = tr!("phone.chat_select.message");
	let whole = term_select::item(app, page, &label, "ts-message", None, move |app| {
		app.ui.select_all_in(message);
		show(app, pane);
	});
	app.ui
		.set_attr(whole, "aria-label", tr!("phone.chat_select.select_message"));
	out.extend([paragraph, whole]);
	// Find searches a running program's own pane only, no tmux pane's overlay.
	if app.session.pane(pane).is_some_and(|p| p.ended.is_none()) {
		let label = tr!("phone.term_actions.find");
		out.push(term_select::item(app, page, &label, "ts-find", None, move |app| {
			let query = find_query(app, pane).unwrap_or_default();
			end(app);
			bring_out(app, pane);
			super::find::open(app);
			super::find::set_query(app, &query);
		}));
	}
	if term_select::SHARES {
		let label = tr!("phone.chat_select.share");
		out.push(term_select::item(app, page, &label, "ts-share", None, move |app| {
			if let Some(text) = super::read::selection(app, pane) {
				term_select::share(app, text);
				app.ui.clear_selection();
			}
		}));
	}
	out
}

/// Whether pane `pane`'s program answers `/btw` (omp's) and its composer takes
/// a draft from here.
fn takes_aside(app: &Tern, pane: u64) -> bool {
	app.session
		.term_or_mirror(pane)
		.and_then(|term| term.screen().surfaces().active_inline())
		.is_some_and(stencil_term::Surface::speaks_omp)
		&& super::draft::draft(app, pane).is_some()
}

/// Turns pane `pane`'s draft into a `/btw` question about `text`, unsent: the
/// quote goes ahead of what was typed, which stays, caret included.
fn ask_aside(app: &mut Tern, pane: u64, text: &str) {
	let Some(draft) = super::draft::draft(app, pane) else {
		return;
	};
	let (text, cursor) = aside(&draft.text, draft.cursor, &super::composer::quote(text));
	let Tern { ui, session, stage, .. } = app;
	let told = session
		.term_or_mirror_mut(pane)
		.zip(stage.surfaces_only_mut(pane))
		.is_some_and(|(term, views)| views.redraft(ui, term, &draft.node, &text, cursor));
	if told {
		let wake = app.session.settings.hibernate.wake_on_type;
		super::composer::keep_draft(app, pane, wake);
	}
	type_in(app);
}

/// Draft `typed` with its caret at byte `cursor` as a `/btw` question under
/// `quoted`; one that is a `/btw` already takes the quote after the command.
fn aside(typed: &str, cursor: usize, quoted: &str) -> (String, usize) {
	let question = typed
		.strip_prefix("/btw")
		.filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
		.map_or(typed, str::trim_start);
	let kept = cursor.saturating_sub(typed.len() - question.len());
	let text = format!("/btw {quoted}{question}");
	let cursor = text.len() - question.len() + kept;
	(text, cursor)
}

/// Unfolds the composer over the keyboard.
fn type_in(app: &mut Tern) {
	super::softkeys::resume(app, true);
	super::stage::focus_grid(app);
	app.render();
}

/// Lays `items`, all built in page `one`, out over pages no wider than the
/// menu ([`plan`]), with the arrows between them. Returns the pages.
fn paginate(app: &mut Tern, menu: NodeId, pill: NodeId, one: NodeId, items: Items) -> Vec<NodeId> {
	let next = term_select::arrow(app, one, true, 2);
	// Layout sizes: the pill's entrance scales what `rect` measures.
	let room = app.ui.rect(menu).raw().w;
	let ui = &app.ui;
	let sized = |n: NodeId| (n, ui.box_size(n).w);
	let Items { first, lead, more, quote, rest } = items;
	let arrow = sized(next).1;
	let more = sized(more);
	let first: Vec<_> = first.into_iter().map(sized).collect();
	let mut rest: Vec<_> = rest.into_iter().map(sized).collect();
	let mut lead: Vec<_> = lead.into_iter().map(sized).collect();
	if let Some(quote) = quote.map(sized) {
		if lead.is_empty() {
			lead.push(quote);
		} else {
			rest.insert(0, quote);
		}
	}
	let fixed: f32 = first.iter().map(|i| i.1).sum::<f32>() + more.1 + arrow;
	// A long translation or large text: the copies give way, in sight, as does
	// an item that leaves the arrows beside it no room.
	let copies = first.iter().filter(|_| fixed > room);
	let wide = lead
		.iter()
		.chain(&rest)
		.filter(|i| i.1 > room - 2.0 * arrow);
	for &(n, _) in copies.chain(wide) {
		app.ui.add_class(n, "ts-tight");
	}
	let plan = plan(room, arrow, first, lead, more, rest);
	let last = plan.len();
	let mut pages = Vec::with_capacity(last);
	for (i, nodes) in plan.into_iter().enumerate() {
		let page = if i == 0 {
			one
		} else {
			let page = term_select::add_page(&mut app.ui, pill);
			term_select::arrow(app, page, false, i);
			app.ui.set_attr(page, "hidden", true);
			page
		};
		for n in nodes {
			app.ui.append(page, n);
		}
		if i == 0 {
			app.ui.append(page, next);
		} else if i + 1 < last {
			term_select::arrow(app, page, true, i + 2);
		}
		pages.push(page);
	}
	pages
}

/// Which items each page shows, `room` px wide with arrows of `arrow` px, items
/// given with their widths. Page one is `first`, what fits of `lead`, `more`
/// and the arrow on; the rest of `lead` and `rest` fill the pages after it in
/// order, at least one item each.
fn plan<T: Copy>(
	room: f32,
	arrow: f32,
	first: Vec<(T, f32)>,
	lead: Vec<(T, f32)>,
	more: (T, f32),
	rest: Vec<(T, f32)>,
) -> Vec<Vec<T>> {
	let mut used = first.iter().map(|i| i.1).sum::<f32>() + more.1 + arrow;
	let mut one: Vec<T> = first.into_iter().map(|i| i.0).collect();
	let mut fits = 0;
	for &(item, w) in &lead {
		if used + w > room {
			break;
		}
		used += w;
		one.push(item);
		fits += 1;
	}
	one.push(more.0);
	let mut pages = vec![one];
	let left: Vec<(T, f32)> = lead.into_iter().skip(fits).chain(rest).collect();
	let mut left = left.as_slice();
	while !left.is_empty() {
		let whole = arrow + left.iter().map(|i| i.1).sum::<f32>();
		let take = if whole <= room {
			left.len()
		} else {
			let mut used = 2.0 * arrow;
			left
				.iter()
				.take_while(|i| {
					used += i.1;
					used <= room
				})
				.count()
				.clamp(1, left.len())
		};
		let (page, after) = left.split_at(take);
		pages.push(page.iter().map(|i| i.0).collect());
		left = after;
	}
	pages
}

#[cfg(test)]
mod tests {
	use super::*;

	fn items(list: &[(&'static str, f32)]) -> Vec<(&'static str, f32)> {
		list.to_vec()
	}

	#[test]
	fn what_does_not_fit_moves_on_from_the_right_and_the_copies_stay_first() {
		let pages = |room, scale: f32| {
			let wide = |list: &[(&'static str, f32)]| -> Vec<(&'static str, f32)> {
				list.iter().map(|&(l, w)| (l, w * scale)).collect()
			};
			plan(
				room,
				40.0,
				wide(&[("copy", 50.0), ("whole", 120.0)]),
				wide(&[("open", 50.0), ("link", 80.0)]),
				("more", 40.0),
				wide(&[("quote", 60.0), ("aside", 80.0), ("share", 60.0)]),
			)
		};
		assert_eq!(pages(420.0, 1.0), [vec!["copy", "whole", "open", "link", "more"], vec![
			"quote", "aside", "share"
		]]);
		assert_eq!(pages(374.0, 1.0), [vec!["copy", "whole", "open", "more"], vec![
			"link", "quote", "aside", "share"
		]]);
		// Text twice as large: one more page, the copies still first.
		assert_eq!(pages(374.0, 2.0), [
			vec!["copy", "whole", "more"],
			vec!["open", "link"],
			vec!["quote", "aside"],
			vec!["share"]
		]);
		assert_eq!(
			plan(
				100.0,
				40.0,
				items(&[("copy", 90.0)]),
				Vec::new(),
				("more", 40.0),
				items(&[("wide", 300.0)])
			),
			[vec!["copy", "more"], vec!["wide"]]
		);
	}

	#[test]
	fn an_aside_keeps_the_typed_draft_and_caret_after_the_quote() {
		let quoted = super::super::composer::quote("one\ntwo");
		let at = |typed: &str, cursor| {
			let (text, cursor) = aside(typed, cursor, &quoted);
			(text[..cursor].to_owned(), text[cursor..].to_owned())
		};
		let head = "/btw > one\n> two\n\n";
		assert_eq!(at("", 0), (head.to_owned(), String::new()));
		assert_eq!(at("fix this", 3), (format!("{head}fix"), String::from(" this")));
		assert_eq!(at("/btw why", 8), (format!("{head}why"), String::new()));
		assert_eq!(at("/btw why", 2), (head.to_owned(), String::from("why")));
		assert_eq!(at("/btwx", 5), (format!("{head}/btwx"), String::new()));
	}
}
