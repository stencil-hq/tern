//! The fit pass and what follows layout: reveals, scroll requests, focus,
//! clip fades and the fits of measured kinds (see the module docs).

use std::hash::{Hash, Hasher};

use super::*;

/// Limit list viewports, not their data. Measure the pane before Summon's clip:
/// opening a menu must not itself switch the menu to a different row budget.
pub(super) fn fit_popup_rows(cx: &mut Cx<'_>) -> bool {
	let layer = cx.st.regions[2];
	let rows = if cx.env.phone || cx.st.look.skin.is_none() || cx.ui.children(layer).is_empty() {
		None
	} else {
		let pane = if cx.env.compact {
			cx.ui.closest(layer, ".tv").unwrap_or(layer)
		} else {
			layer
		};
		let size = cx.ui.box_size(pane) / cx.st.zoom;
		if size.h <= 420.0 || size.w <= 480.0 {
			Some(2)
		} else if cx.env.compact || size.w <= 800.0 || size.h <= 540.0 {
			Some(3)
		} else {
			None
		}
	};
	if rows == cx.st.popup_rows {
		return false;
	}
	cx.st.popup_rows = rows;
	cx.ui.toggle_class(layer, "sf-short-list", rows.is_some());
	if let Some(rows) = rows {
		cx.ui.style(layer).var("--sf-popup-rows", f32::from(rows));
	} else {
		cx.ui.style(layer).clear_var("--sf-popup-rows");
	}
	true
}

/// Redraws the nodes whose focus changed (editors show their caret).
pub(super) fn refocus(cx: &mut Cx<'_>) -> bool {
	let focus = cx.doc().focus().map(str::to_owned);
	if focus == cx.st.editing.focus {
		return false;
	}
	let old = std::mem::replace(&mut cx.st.editing.focus, focus.clone());
	cx.st.editing.focus_moved = focus.is_some();
	for id in [old, focus].into_iter().flatten() {
		let Some(node) = cx.doc().get(&id) else {
			continue;
		};
		let Some((key, mut m)) = cx.st.nodes.remove_entry(&id) else {
			continue;
		};
		if matches!(cx.ui.node(m.el).tag(), Some(stencil_ui::Tag::Input | stencil_ui::Tag::Textarea))
		{
			if cx.st.editing.focus.as_deref() == Some(id.as_str()) {
				cx.ui.focus(m.el);
			} else if cx.ui.focused() == Some(m.el) {
				cx.ui.blur();
			}
		}
		kinds::render(cx, node, &mut m, Pass::REDRAW);
		cx.st.nodes.insert(key, m);
	}
	true
}

/// Sends the program, once its link is back, the drafts its editors kept
/// while it was lost ([`View::set_offline`], [`kinds::editor::resend`]),
/// and has those it now shows draw its text again.
pub(super) fn send_unsent(cx: &mut Cx<'_>) {
	if cx.st.host.offline {
		return;
	}
	let mut fields = Vec::new();
	for kind in [Kind::Editor, Kind::Input] {
		fields.extend(
			cx.st
				.nodes
				.entries_of_kind(kind)
				.filter(|&(_, m)| kinds::editor::unsent(m))
				.map(|(id, _)| id.clone()),
		);
	}
	let now = cx.env.now;
	for id in fields {
		let Some(program) = cx.doc().get(&id).map(Node::text) else {
			continue;
		};
		let Some(m) = cx.st.nodes.get_mut(&id) else {
			continue;
		};
		if let Some(Value::Object(mut event)) = kinds::editor::resend(m, &id, program, now) {
			event.insert("sf".into(), Value::String(cx.st.sf.clone()));
			cx.st.out.push(Output::Event(Value::Object(event)));
		}
		if !kinds::editor::unsent(m) {
			cx.st.editing.redraw.push(id);
		}
	}
	cx.st.editing.waiting = [Kind::Editor, Kind::Input]
		.into_iter()
		.any(|kind| cx.st.nodes.of_kind(kind).any(kinds::editor::unsent));
}

/// Draws again the editors whose drawing changed here since the last sync
/// ([`Editing::redraw`]); true when any did.
pub(super) fn redraw_edited(cx: &mut Cx<'_>) -> bool {
	let ids = std::mem::take(&mut cx.st.editing.redraw);
	let mut changed = false;
	for id in ids {
		let Some(node) = cx.doc().get(&id) else {
			continue;
		};
		let Some((key, mut m)) = cx.st.nodes.remove_entry(&id) else {
			continue;
		};
		kinds::render(cx, node, &mut m, Pass::REDRAW);
		cx.st.nodes.insert(key, m);
		changed = true;
	}
	changed
}

/// Handles a new `reveal` request: lists scroll their own item; for a
/// node in `main`, the work fold first shows the step holding it
/// ([`fold::open`]), then a page scrolls its own `main` and the host scrolls
/// the pane for the others; a node in `dock` or `layer` (a sheet's section)
/// scrolls the containers it sits in, the pane staying put. True when the
/// fold changed the DOM.
pub(super) fn reveal(cx: &mut Cx<'_>) -> bool {
	let surface = cx.surface;
	let Some(r) = surface.reveal() else {
		return false;
	};
	let instance = surface.doc().epoch().instance();
	match cx.st.scrolling.revealed.replace((instance, r.serial)) {
		// Handled in this instance.
		Some((at, serial)) if at == instance && r.serial <= serial => return false,
		// A document read anew (a restore, a reconnect): its request was made
		// before this view saw it, whatever its serial.
		Some((at, _)) if at != instance => return false,
		_ => {},
	}
	let doc = cx.doc();
	let (mut listed, mut in_main) = (false, false);
	// The node and its ancestors under `main`.
	let mut chain = vec![r.id.as_str()];
	let mut at = doc.get(&r.id).and_then(Node::parent);
	while let Some(parent) = at {
		let Some(node) = doc.get(parent) else { break };
		if !listed
			&& node.kind() == Kind::List
			&& let Some((key, mut m)) = cx.st.nodes.remove_entry(parent)
		{
			kinds::list::reveal(cx, node, &mut m, &r.id, r.at);
			cx.st.nodes.insert(key, m);
			listed = true;
		}
		in_main |= parent == "main";
		if !in_main {
			chain.push(parent);
		}
		at = node.parent();
	}
	let unfolded = in_main && fold::open(cx.ui, cx.st, &chain);
	let block = match r.at {
		RevealAt::Start => ScrollBlock::Start,
		RevealAt::End => ScrollBlock::End,
		RevealAt::Nearest => ScrollBlock::Nearest,
	};
	if !in_main {
		if let Some(el) = cx.st.nodes.get(&r.id).map(|m| m.el) {
			cx.ui.scroll_into_view(el, block);
		}
		return false;
	}
	if cx.env.surfaces.covers(surface) {
		cx.st.scrolling.pin = Some(Pin::Node(r.id.clone(), block));
	} else {
		cx.st
			.out
			.push(Output::Reveal { id: r.id.clone(), span: None, at: r.at });
	}
	unfolded
}

/// Brings the node the focus moved to into view, after the fits so heights
/// are current, as a `reveal` to `nearest` would: a field the program
/// focuses below the fold of a form or a sheet scrolls into it. Only inside
/// a scroll view of `dock` or `layer`, so the composer and what sits beside
/// it never move, and the pane stays put; a node in `main` is the host's to
/// scroll.
///
/// On a phone the field typed in then stays in view: the keyboard opening,
/// the phone turning, or the field, what is over it or the dock growing brings
/// it back when that hid it ([`lost_sight`]); a field the user scrolled away
/// comes back only as they type. Of a field taller than its room it is
/// the line of the caret that stays, or the one tapped, until the room grows
/// to hold it whole ([`FocusSight::regained`]). A field tapped is followed
/// from the tap on ([`follow_tapped`]).
pub(super) fn reveal_focus(cx: &mut Cx<'_>) {
	let moved = std::mem::take(&mut cx.st.editing.focus_moved);
	if !moved && !cx.env.phone {
		return;
	}
	let page = cx.env.surfaces.covers(cx.surface);
	cx.st.host.page = page;
	// The program's answer, the field tapped or another, ends the wait.
	let editing = &mut cx.st.editing;
	let tapped = editing
		.tapped
		.take_if(|_| moved)
		.filter(|tap| editing.focus.as_ref() == Some(&tap.id));
	let waiting = follow_tapped(cx);
	let focused = cx
		.st
		.editing
		.focus
		.as_ref()
		.and_then(|id| cx.st.nodes.get(id));
	let Some(m) = focused else {
		cx.st.editing.focus_sight = None;
		return;
	};
	let (el, version) = (m.el, m.version);
	let field = matches!(m.kind, Kind::Editor | Kind::Input);
	let caret = m.caret.filter(|_| field);
	let regions = cx.st.regions;
	let (views, in_main) = scroll_views(cx.ui, el, regions, page);
	if !cx.env.phone {
		if !in_main && views.iter().any(|&at| cx.ui.user_scrollable(at)[1]) {
			cx.ui.scroll_into_view(el, ScrollBlock::Nearest);
		}
		return;
	}
	let before = cx.st.editing.focus_sight.take();
	let line = tapped
		.iter()
		.map(|tap| &tap.sight)
		.chain(&before)
		.find_map(|was| was.tapped_line(cx.ui, el, version))
		.or_else(|| caret_line(cx.ui, el, caret?));
	let sight = |ui: &stencil_ui::Document| sight_of(ui, el, version, line, regions, page);
	let Some(mut now) = sight(cx.ui) else { return };
	// Any prop moves the version, a placeholder or a ghost too; only text and
	// caret are typing.
	now.entry = match before {
		Some(was) if was.el == el && was.version == version => was.entry,
		_ => entry(cx),
	};
	let typed = before.is_some_and(|was| was.el == el && was.entry != now.entry);
	let regained = before.is_some_and(|was| now.regained(&was));
	if in_main {
		// Also the next field, from one in view; not one the user tapped and
		// then scrolled away before the program's answer.
		let next = before.is_some_and(|was| moved && was.el != el && was.showed(was.tall))
			&& tapped.as_ref().is_none_or(|tap| {
				now.shown(now.tall).hidden <= tap.first.shown(now.tall).hidden + SLACK
			});
		// While a tapped field waits, it is the one to keep in sight, not the
		// one it leaves.
		let mut lost = false;
		if !waiting {
			for was in before.iter().chain(tapped.as_ref().map(|tap| &tap.sight)) {
				lost |= now.follow(was);
			}
		}
		// The host shows the caret of a block's field as keys go to the program,
		// but not as text goes over a selection here; a page has only its own
		// scrolling.
		let typed = typed
			&& (page
				|| now
					.line
					.map_or(now.whole.part <= 0.0, |(_, line)| line.hidden > SLACK));
		if field
			&& (next || lost || typed || regained)
			&& let Some(id) = cx.st.editing.focus.clone()
		{
			now = show_in_main(cx, id, now);
		}
		cx.st.editing.focus_sight = Some(now);
		return;
	}
	if moved || typed || regained || before.is_some_and(|was| was.el != el || lost_sight(&was, &now))
	{
		show_field(cx.ui, el, line, &views);
		cx.st.editing.focus_sight =
			sight(cx.ui).map(|at| FocusSight { entry: now.entry, cut: at.tall, ..at });
	} else {
		cx.st.editing.focus_sight = Some(now);
	}
}

/// What can scroll around `el` that is the view's to scroll, innermost first,
/// overflowing yet or not, a `page`'s `main` included; and whether `el` is in
/// `main`.
fn scroll_views(
	ui: &stencil_ui::Document,
	el: NodeId,
	regions: [NodeId; 3],
	page: bool,
) -> (Vec<NodeId>, bool) {
	let mut views = Vec::new();
	let region = ui.inclusive_ancestors(el).skip(1).find(|&at| {
		if regions.contains(&at) {
			return true;
		}
		if matches!(
			ui.node(at).style().computed.keyword(Property::OverflowY),
			Some(Keyword::Auto | Keyword::Scroll)
		) {
			views.push(at);
		}
		false
	});
	if page && region == Some(regions[0]) {
		views.push(regions[0]);
	}
	(views, region.is_none_or(|region| region == regions[0]))
}

/// How node `el`, and its `line`, show in what scrolls them: the pane for a
/// node in the `main` of a surface that is no `page`.
fn sight_of(
	ui: &stencil_ui::Document,
	el: NodeId,
	version: Option<EpochId>,
	line: Option<FieldLine>,
	regions: [NodeId; 3],
	page: bool,
) -> Option<FocusSight> {
	let (views, in_main) = scroll_views(ui, el, regions, page);
	if in_main && !page {
		sight_in_pane(ui, el, version, line, regions)
	} else {
		sight_in_views(ui, el, version, line, &views)
	}
}

/// Shows field `id` of `main`, which shows as `now` has it, or its line when
/// it is taller than its room: a page scrolls its own `main`, the host the
/// pane for the others. Returns how it shows then.
fn show_in_main(cx: &mut Cx<'_>, id: String, mut now: FocusSight) -> FocusSight {
	let line = now.line.map(|(line, _)| line);
	if !cx.st.host.page {
		now.asked = true;
		let span = line.filter(|_| now.tall).map(|line| (line.top, line.h));
		cx.st
			.out
			.push(Output::Reveal { id, span, at: RevealAt::Nearest });
		return now;
	}
	let regions = cx.st.regions;
	let (views, _) = scroll_views(cx.ui, now.el, regions, true);
	show_field(cx.ui, now.el, line, &views);
	sight_of(cx.ui, now.el, now.version, line, regions, true).map_or(now, |at| FocusSight {
		entry: now.entry,
		cut: at.tall,
		..at
	})
}

/// A hash of the focused field's text and caret.
fn entry(cx: &Cx<'_>) -> u64 {
	let mut hash = stencil_hash::hasher();
	if let Some(node) = cx.st.editing.focus.as_ref().and_then(|id| cx.doc().get(id)) {
		node.prop("text").and_then(Value::as_str).hash(&mut hash);
		node.prop("cursor").and_then(Value::as_u64).hash(&mut hash);
	}
	hash.finish()
}

/// Notes field `id`, which the user tapped at window `at` and the program is
/// asked to focus: on a phone its keyboard may open before the answer is here
/// ([`follow_tapped`]). Only in `main`: a field elsewhere is shown once
/// focused ([`reveal_focus`]).
pub fn tap_field(st: &mut State, ui: &stencil_ui::Document, id: &str, at: Vec2) {
	let (regions, page) = (st.regions, st.host.page);
	st.editing.tapped = st
		.nodes
		.get(id)
		.filter(|m| st.host.phone && ui.ancestors(m.el).any(|at| at == regions[0]))
		.and_then(|m| {
			let line = line_at(ui, m.el, m.caret?, at);
			sight_of(ui, m.el, m.version, line, regions, page)
		})
		.map(|sight| Tapped { id: id.to_owned(), at: ui.now, first: sight, sight });
}

/// Keeps the field tapped in sight as the focused one is ([`reveal_focus`])
/// until the program focuses it, for as long as the keyboard may take to
/// open. True while it waits.
fn follow_tapped(cx: &mut Cx<'_>) -> bool {
	const WAIT_MS: f64 = 5_000.0;
	let Some(mut tap) = cx.st.editing.tapped.take() else {
		return false;
	};
	if cx.ui.now - tap.at > WAIT_MS {
		return false;
	}
	let (regions, page) = (cx.st.regions, cx.st.host.page);
	let now = cx.st.nodes.get(&tap.id).and_then(|m| {
		let line = tap
			.sight
			.tapped_line(cx.ui, m.el, m.version)
			.or_else(|| caret_line(cx.ui, m.el, m.caret?));
		sight_of(cx.ui, m.el, m.version, line, regions, page)
	});
	let Some(mut now) = now else { return false };
	if now.follow(&tap.sight) {
		now = show_in_main(cx, tap.id.clone(), now);
	}
	tap.sight = now;
	cx.st.editing.tapped = Some(tap);
	true
}

/// Less than this (px) is no change in how a node shows.
const SLACK: f32 = 0.5;

impl InSight {
	/// How `top..top + h` shows in `view` (its top and foot).
	fn within(top: f32, h: f32, view: (f32, f32)) -> Self {
		let part = ((top + h).min(view.1) - top.max(view.0)).clamp(0.0, h);
		Self { part, hidden: h - part }
	}
}

impl FocusSight {
	/// How the line to keep in sight shows (`line`), or the whole node.
	fn shown(&self, line: bool) -> InSight {
		self
			.line
			.filter(|_| line)
			.map_or(self.whole, |(_, shown)| shown)
	}

	/// Whether that showed, or is about to.
	fn showed(&self, line: bool) -> bool {
		self.shown(line).part > 0.0 || self.asked
	}

	/// The line tapped in field `el`, until the program draws it anew (its
	/// caret then tells the line) or its lines break elsewhere.
	fn tapped_line(
		&self,
		ui: &stencil_ui::Document,
		el: NodeId,
		version: Option<EpochId>,
	) -> Option<FieldLine> {
		let (line, _) = self.line?;
		(line.tapped && self.el == el && self.version == version && line.w == ui.box_size(el).w)
			.then_some(line)
	}

	/// Whether the host is to show the node again, which showed as `was`
	/// ([`lost_sight`]). The host scrolls after the frame's last fit, and the
	/// window may shrink again before the next one: until it shows, or is
	/// scrolled elsewhere, it stays asked for.
	fn follow(&mut self, was: &Self) -> bool {
		let lost = lost_sight(was, self);
		self.asked |= lost
			|| (self.shown(self.tall).part <= 0.0
				&& was.asked
				&& was.el == self.el
				&& !self.scrolled(was));
		// The host lifts the end in a layout after the one that took the room.
		let pending = was.lifts || (was.under <= SLACK && self.room_lost(was) > SLACK);
		self.lifts |= was.el == self.el
			&& self.under > SLACK
			&& pending
			&& (!differs(self.scroll, was.scroll) || self.lifted(was));
		lost
	}

	/// Whether the user's scrolling moved the node since `was`: not the content
	/// around it alone, nor the host ([`Self::lifted`]).
	fn scrolled(&self, was: &Self) -> bool {
		differs(self.scroll, was.scroll) && differs(self.head, was.head) && !self.lifted(was)
	}

	/// Whether the room, which was too short for the node, now holds the whole
	/// of it; else notes whether it still waits for that (`cut`). Not once the
	/// user scrolled: only a scroll back to where the grown room ends is not
	/// theirs.
	fn regained(&mut self, was: &Self) -> bool {
		let clamped = self.scroll < was.scroll && self.limit - self.scroll <= SLACK;
		let waits = was.cut && was.el == self.el && (clamped || !self.scrolled(was));
		self.cut = waits && self.tall;
		waits && !self.tall
	}

	/// Whether the host lifted the transcript's end over the keyboard or the
	/// dock since `was`, and the node with it. The end may still lack the room
	/// lost since.
	fn lifted(&self, was: &Self) -> bool {
		let lost = self.room_lost(was);
		(was.lifts || (was.under <= SLACK && lost > SLACK))
			&& differs(self.scroll, was.scroll)
			&& self.under - lost.max(0.0) <= SLACK
	}

	/// How much height it lost to the keyboard and the dock since `was`.
	fn room_lost(&self, was: &Self) -> f32 {
		(was.room.h - was.covered) - (self.room.h - self.covered)
	}

	/// How it would show where it is now, as tall as it `was` and with the
	/// room it had then.
	fn in_room_of(&self, was: &Self) -> InSight {
		let (top, h) = self
			.line
			.filter(|_| self.tall)
			.map_or((0.0, was.place.1), |(line, _)| (line.top, line.h));
		InSight::within(self.head + top, h, (0.0, self.foot + self.room_lost(was)))
	}
}

/// Whether `a` and `b` (px) are apart by more than [`SLACK`].
fn differs(a: f32, b: f32) -> bool {
	(a - b).abs() > SLACK
}

/// Whether what changed since `was`, other than the user's scrolling, took
/// the focused node out of view, or of one taller than its room the line to
/// keep in sight: it showed then, and its room got shorter or turned, or the
/// dock over it grew, so that less of it shows, or nothing, there or once the
/// host lifted the transcript's end over them. Lifted with the end, or moved or
/// grown in the content, it is lost only when all of it showed.
///
/// Scrolled in the same frame, only what the rest hid where it is now counts:
/// the user may be scrolling away from it while the dock grows or a reply
/// streams in over it. A phone that turned laid everything out anew, which
/// tells nothing of their scrolling.
fn lost_sight(was: &FocusSight, now: &FocusSight) -> bool {
	let turned = differs(now.room.w, was.room.w);
	let scrolled = !turned && now.scrolled(was);
	let before = if scrolled {
		now.in_room_of(was)
	} else {
		was.shown(now.tall)
	};
	let shown = now.shown(now.tall);
	let whole = before.hidden <= SLACK || (was.asked && !scrolled);
	// The lift moves the end by all the room lost: a field cut before it was
	// the user's to cut.
	let covered = now.room_lost(was) > SLACK && !now.lifted(was);
	was.el == now.el
		&& was.showed(now.tall)
		&& (shown.hidden > before.hidden + SLACK || (!scrolled && shown.part <= 0.0))
		&& (turned
			|| covered
			|| (whole
				&& (now.lifted(was)
					|| differs(now.place.0, was.place.0)
					|| differs(now.place.1, was.place.1))))
}

/// The line of `caret` in field `el`; `None` while the field does not draw
/// it.
fn caret_line(ui: &stencil_ui::Document, el: NodeId, caret: NodeId) -> Option<FieldLine> {
	if !ui.ancestors(caret).any(|at| at == el) {
		return None;
	}
	let at = ui.rect_now(caret).raw();
	line_in(ui, el, at.y, at.h, false)
}

/// The line of field `el` under a finger at window `at`: its text's, else one
/// as tall as its `caret` there.
fn line_at(ui: &stencil_ui::Document, el: NodeId, caret: NodeId, at: Vec2) -> Option<FieldLine> {
	let text = ui
		.text_position_at(at)
		.and_then(|pos| ui.caret_rect(pos))
		.filter(|line| line.h > 0.0 && line.y <= at.y && at.y <= line.bottom());
	let (y, h) = text.map_or_else(
		|| {
			let h = ui.box_size(caret).h;
			(at.y - h / 2.0, h)
		},
		|line| (line.y, line.h),
	);
	line_in(ui, el, y, h, true)
}

/// The line of field `el` at window `y`, `h` tall there, in the field's own
/// px.
fn line_in(
	ui: &stencil_ui::Document,
	el: NodeId,
	y: f32,
	h: f32,
	tapped: bool,
) -> Option<FieldLine> {
	let (drawn, size) = (ui.rect_now(el).raw(), ui.box_size(el));
	let scale = drawn.h / size.h;
	scale.is_normal().then_some(FieldLine {
		top: (y - drawn.y) / scale,
		h: h / scale,
		w: size.w,
		tapped,
	})
}

/// How node `el` of `main`, and its `line`, show in the pane, over the dock.
/// The pane is what clips them both: on a phone it starts under the top bar
/// and ends over the key row, which rises before the keyboard shrinks the
/// window.
///
/// All in the pane's own px: the phone's drawer slides the pane aside and
/// scales it down, which takes no room from it. `None` while the pane has no
/// box.
fn sight_in_pane(
	ui: &stencil_ui::Document,
	el: NodeId,
	version: Option<EpochId>,
	line: Option<FieldLine>,
	[main, dock, _]: [NodeId; 3],
) -> Option<FocusSight> {
	let pane = ui.ancestors(dock).find(|&at| {
		!ui.node(at)
			.style()
			.computed
			.is(Property::OverflowY, Keyword::Visible)
			&& ui.ancestors(el).any(|a| a == at)
	});
	let (top, room, scale) = match pane {
		Some(pane) => {
			let (drawn, room) = (ui.rect_now(pane).raw(), ui.box_size(pane));
			(drawn.y, room, drawn.h / room.h)
		},
		None => (0.0, ui.viewport, 1.0),
	};
	if !scale.is_normal() {
		return None;
	}
	let span = |node: NodeId| {
		let r = ui.rect_now(node).raw();
		((r.y - top) / scale, (r.bottom() - top) / scale)
	};
	let ((head, foot), (dock, dock_foot), (start, end)) = (span(el), span(dock), span(main));
	let covered = if dock_foot > dock {
		(room.h - dock).max(0.0)
	} else {
		0.0
	};
	let h = foot - head;
	let view = (0.0, room.h - covered);
	Some(FocusSight {
		el,
		version,
		entry: 0,
		room,
		covered,
		// Where it is in the transcript is the host's to follow.
		place: (0.0, h),
		scroll: -start,
		limit: f32::INFINITY,
		head,
		foot: view.1,
		under: end - view.1,
		lifts: false,
		whole: InSight::within(head, h, view),
		line: line.map(|line| (line, InSight::within(head + line.top, line.h, view))),
		tall: h > view.1,
		cut: false,
		asked: false,
	})
}

/// How node `el`, and its `line`, show in the scroll `views` around it
/// (innermost first). `None` with nothing to scroll it in.
fn sight_in_views(
	ui: &stencil_ui::Document,
	el: NodeId,
	version: Option<EpochId>,
	line: Option<FieldLine>,
	views: &[NodeId],
) -> Option<FocusSight> {
	let &outer = views.last()?;
	let (drawn, h) = (ui.rect_now(el).raw(), ui.box_size(el).h);
	let mut view = (f32::NEG_INFINITY, f32::INFINITY);
	let mut room = Size::new(f32::INFINITY, f32::INFINITY);
	for &at in views {
		let (r, client) = (ui.rect_now(at).raw(), ui.client_size(at));
		view = (view.0.max(r.y), view.1.min(r.bottom()));
		room = Size::new(room.w.min(client.w), room.h.min(client.h));
	}
	let scale = Some(drawn.h / h).filter(|scale| scale.is_normal());
	let line = line.filter(|_| scale.is_some());
	let scale = scale.unwrap_or(1.0);
	// In the node's own px, down from the top of what shows.
	let (head, foot) = ((drawn.y - view.0) / scale, (view.1 - view.0) / scale);
	let view = (0.0, foot);
	Some(FocusSight {
		el,
		version,
		entry: 0,
		room,
		covered: 0.0,
		place: (ui.offset_in(el, outer)[1], h),
		scroll: views.iter().map(|&at| ui.node(at).scroll.y).sum(),
		limit: views.iter().map(|&at| ui.max_scroll(at)[1]).sum(),
		head,
		foot,
		under: f32::INFINITY,
		lifts: false,
		whole: InSight::within(head, h, view),
		line: line.map(|line| (line, InSight::within(head + line.top, line.h, view))),
		tall: !fits(ui, el, views, false),
		cut: false,
		asked: false,
	})
}

/// Whether `el` fits each of `views` whole, `clear` of their scroll padding
/// too.
fn fits(ui: &stencil_ui::Document, el: NodeId, views: &[NodeId], clear: bool) -> bool {
	let h = ui.box_size(el).h;
	views.iter().all(|&at| {
		let (style, room) = (&ui.node(at).style().computed, ui.client_size(at).h);
		let pad = if clear {
			style.px(Property::ScrollPaddingTop, room) + style.px(Property::ScrollPaddingBottom, room)
		} else {
			0.0
		};
		h <= room - pad
	})
}

/// Scrolls `views` (innermost first) by as little as shows `el`: clear of
/// their scroll padding where there is room for it, and of a field too tall
/// for them its `line`.
fn show_field(
	ui: &mut stencil_ui::Document,
	el: NodeId,
	line: Option<FieldLine>,
	views: &[NodeId],
) {
	if !views.iter().any(|&at| ui.user_scrollable(at)[1]) {
		return;
	}
	if line.is_none() || fits(ui, el, views, true) {
		ui.scroll_into_view(el, ScrollBlock::Nearest);
		return;
	}
	let line = line.filter(|_| !fits(ui, el, views, false));
	for &at in views {
		if !ui.user_scrollable(at)[1] {
			continue;
		}
		// Where the views inside this one left it.
		let (field, view) = (ui.rect(el).raw(), ui.rect(at).raw());
		let (y, h) = line.map_or((field.y, field.h), |line| (field.y + line.top, line.h));
		let current = ui.node(at).scroll;
		let (top, room) = (y - view.y + current.y, ui.client_size(at).h);
		let to = kinds::list::reveal_offset(top, h, current.y, room, RevealAt::Nearest);
		if (to - current.y).abs() > 0.5 {
			ui.scroll_to(at, current.x, to, ScrollBehavior::Instant);
		}
	}
}

/// Handles a new `scroll` request, after the fits so heights are current:
/// moves the nearest scroll container at or above the node (an `ansi`
/// block that scrolls itself, a list, a picker pane, a screen surface's
/// `main`) by a line, a page less a line, or to an end. The scroll event it
/// queues lets a following `ansi` block unpin or, at the end, follow again.
/// An inline surface's `main` scrolls with the pane, which the program
/// doesn't drive.
pub(super) fn scroll(cx: &mut Cx<'_>) {
	let request = cx.surface.scroll();
	let serial = request.map_or_default(|s| s.serial);
	let instance = cx.surface.doc().epoch().instance();
	let Some((at, handled)) = cx.st.scrolling.scrolled.replace((instance, serial)) else {
		return;
	};
	// A document read anew: its requests were made before this view saw it.
	if at != instance {
		return;
	}
	let Some(s) = request.filter(|s| s.serial > handled) else {
		return;
	};
	// Key repeat between two syncs: every step since the last one handled.
	let steps = (s.serial - handled).min(s.steps);
	let (id, by) = (s.id.clone(), s.by);
	// From the node's slot: a `scroll` node scrolls the view inside it.
	let Some(mut at) = cx.st.nodes.get(&id).map(|m| m.slot.unwrap_or(m.el)) else {
		return;
	};
	let scroller = loop {
		let scrolls = matches!(
			cx.ui.node(at).style().computed.keyword(Property::OverflowY),
			Some(Keyword::Auto | Keyword::Scroll)
		);
		if scrolls && cx.ui.max_scroll(at)[1] > 0.5 {
			break at;
		}
		if cx.st.regions.contains(&at) {
			return;
		}
		match cx.ui.parent(at) {
			Some(parent) => at = parent,
			None => return,
		}
	};
	let (left, top) = {
		let s = cx.ui.node(scroller).scroll;
		(s.x, s.y)
	};
	let line = cx.st.line_css().max(1.0);
	let page = (cx.ui.client_size(scroller).h - line).max(line);
	#[expect(clippy::cast_precision_loss, reason = "a handful of key presses")]
	let steps = steps as f32;
	let to = match by {
		ScrollBy::LineUp => top - line * steps,
		ScrollBy::LineDown => top + line * steps,
		ScrollBy::PageUp => top - page * steps,
		ScrollBy::PageDown => top + page * steps,
		ScrollBy::Start => 0.0,
		ScrollBy::End => cx.ui.max_scroll(scroller)[1],
	};
	if scroller == cx.st.regions[0] {
		cx.st.scrolling.pin = None;
	}
	// A `scroll` node's view that moves shows no thumb for it: it flashes
	// for the user's scrolling only.
	if to.clamp(0.0, cx.ui.max_scroll(scroller)[1]) != top
		&& let Some(m) = cx.st.nodes.values_mut().find(|m| m.slot == Some(scroller))
	{
		crate::kinds::scroll::program_scrolled(m);
	}
	cx.ui.scroll_to(scroller, left, to, ScrollBehavior::Instant);
}

/// Scrolls a screen surface's `main` to its pinned `reveal` node once it
/// is drawn, after the fits, and lets it go: scroll anchoring holds it in
/// view as blocks above it settle to their heights.
///
/// Until then, while `main`'s window leaves out the unit holding the
/// node's block ([`Blocks`]), scrolls to the unit's place as the engine
/// holds it ([`stencil_ui::Document::reveal_item`]) for the next layout to
/// mount, again after every fit: the blocks a seek mounts trade their
/// estimated heights for measured ones while anchoring holds the line above
/// them, moving the block away from where it was sought (on a long session,
/// past the window). While the units are about to change (a step the fold
/// just opened takes units of its own) it waits for them. A node gone from
/// the document, or not drawn by its mounted unit, lets go.
pub(super) fn repin(cx: &mut Cx<'_>) {
	let Some(pin) = cx.st.scrolling.pin.take() else {
		return;
	};
	let (id, block) = match &pin {
		Pin::Node(id, block) => (id.as_str(), *block),
		Pin::RewindPick => {
			let Some(id) = cx.st.chrome.rewind.picked.as_deref() else {
				return;
			};
			(id, ScrollBlock::Nearest)
		},
	};
	if let Some(el) = cx.st.nodes.get(id).map(|m| m.el) {
		cx.ui.scroll_into_view(el, block);
		return;
	}
	let main = cx.st.regions[0];
	let blocks = &cx.st.transcript.blocks;
	if blocks.regroup {
		cx.st.scrolling.pin = Some(pin);
		return;
	}
	let Some(unit) = State::block_index(cx.doc(), id).and_then(|index| blocks.unit(index)) else {
		return;
	};
	if cx.ui.mounted_items(main).contains(&unit) {
		return;
	}
	cx.ui.reveal_item(main, unit, block);
	cx.st.scrolling.pin = Some(pin);
}

/// Takes `main`'s spacing ([`spacing`]) and width from the layout as it
/// is; true when either changed since its extents were taken (a reflow:
/// [`blocks`] estimates the blocks never laid out again).
pub(super) fn respace(cx: &mut Cx<'_>) -> bool {
	let main = cx.st.regions[0];
	let spacing = spacing(cx.ui, main);
	let width = cx.ui.node(main).layout().width;
	let reflow = cx.st.transcript.spacing != spacing || cx.st.transcript.flow != width;
	cx.st.transcript.spacing = spacing;
	cx.st.transcript.flow = width;
	reflow
}

/// `main`'s resolved row gap and content top (px), after layout.
pub(super) fn spacing(ui: &stencil_ui::Document, main: NodeId) -> (f32, f32) {
	let main = ui.node(main);
	(
		main.style().computed.px(Property::RowGap, 0.0),
		main.layout().border.top + main.layout().padding.top,
	)
}

/// Collect the triggers once, on the host's layout of the new blocks, bar
/// and reveal. Intermediate natural widths must not retrigger this pass.
fn due_fits(cx: &mut Cx<'_>) -> Vec<String> {
	let widths = cx.st.regions.map(|el| cx.ui.box_size(el).w);
	let resized = widths != cx.st.fit.widths;
	cx.st.fit.widths = widths;
	let regions = cx.st.regions;
	let layout = regions.map(|el| cx.ui.layout_revision(el));
	let placement = cx.ui.placement_epoch();
	// No box in any region moved since the last pass left the fitters
	// fitted: only those watching their box, scrolling, rows or every pass
	// can be due (a box size is compared with the one the last check took).
	let still = !resized && cx.st.fit.layout == Some(layout);
	// No layout pass, scroll or viewport change since the last pass: no
	// box's visible interval or box size moved, so skip ancestor walks.
	let same_placement = still && cx.st.fit.placement == Some(placement);
	// A fitter registered while the fits run clears it again.
	cx.st.fit.layout = Some(layout);
	cx.st.fit.placement = Some(placement);
	let mut due = std::mem::take(&mut cx.st.refit);
	due.append(&mut cx.st.fit.due);
	let ui = &*cx.ui;
	for (id, when) in &cx.st.fit.fitters {
		if same_placement && !when.always && when.items.is_none() {
			continue;
		}
		if still && !when.box_size && !when.scroll && !when.always && when.items.is_none() {
			continue;
		}
		let mut m = cx.st.nodes.get_mut(id);
		let laid_out = m
			.as_ref()
			.is_some_and(|m| ui.layout_revision(m.el) != m.layout);
		let region_moved = when.regions
			&& m
				.as_ref()
				.is_some_and(|m| [layout[1], layout[2]] != m.region_rev);
		// Taken on every pass, so a size is compared with the last one seen
		// even when another trigger runs the fit.
		let boxed = !same_placement
			&& when.box_size
			&& m.as_mut().is_some_and(|m| {
				let size = ui.box_size(m.el);
				std::mem::replace(&mut m.size, size) != size
			});
		let scrolled = !same_placement
			&& when.scroll
			&& m.as_mut().is_some_and(|m| {
				let sight = ui.visible_part(m.el);
				std::mem::replace(&mut m.sight, sight) != sight
			});
		let windowed = when.items.is_some_and(|c| {
			let revision = ui.items_revision(c);
			let moved = m
				.as_mut()
				.is_some_and(|m| std::mem::replace(&mut m.items, revision) != revision);
			moved || ui.items_pending(c)
		});
		if laid_out
			|| region_moved
			|| boxed
			|| scrolled
			|| windowed
			|| (resized && when.resize)
			|| when.always
		{
			due.push(id.clone());
		}
	}
	due
}

/// One depth at a time: siblings share their natural layout and the layout
/// of their fitted contents. Only the last of these snapshots is recorded.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
	Restore,
	Fit,
	Settle,
	Record,
}

struct Target {
	id:    String,
	el:    NodeId,
	kind:  Kind,
	depth: usize,
}

/// Resumes at the first unread measurement, not at the beginning of a
/// trial. The host owns layout and the bound on layouts in one frame.
pub(super) struct FitBatch {
	doc:     EpochId,
	targets: Vec<Target>,
	stage:   Stage,
}

impl Fits {
	/// A sync can replace a node under its old id. Carry only the request
	/// across it, never a phase or a measurement from the earlier tree.
	pub(super) fn restart(&mut self) {
		if let Some(batch) = self.pending.take() {
			self.due.extend(batch.targets.into_iter().map(|t| t.id));
			self.layout = None;
			self.placement = None;
		}
	}
}

/// Runs as many levels as this layout permits. The next host pass resumes
/// only after the writes of the last stage have been laid out.
pub(super) fn fit_pass(cx: &mut Cx<'_>) -> bool {
	let before = cx.ui.generation();
	// A batch resumed on a new layout finishes what it began; the fitters
	// that layout made due (a list whose wanted rows moved, an `always`
	// fitter) run after it in this pass, not a frame later.
	let mut resumed = cx.st.fit.pending.is_some();
	let mut batch = cx.st.fit.pending.take().unwrap_or_else(|| {
		let due = due_fits(cx);
		FitBatch { doc: cx.doc().epoch(), targets: targets(cx, due), stage: Stage::Restore }
	});
	// Rounds this call has run: a batch resumed on a new layout spent its
	// earlier rounds on earlier layouts, which the host bounds.
	let mut round = 0;
	loop {
		if !batch.run(cx) {
			cx.st.fit.pending = Some(batch);
			break;
		}
		// A fit can expose skipped descendants. Drain their new revisions
		// before considering the pass settled, even at unchanged widths.
		let now = cx.st.regions.map(|el| cx.ui.layout_revision(el));
		if cx.st.fit.layout != Some(now) {
			cx.st.fit.placement = None;
			for (id, when) in &cx.st.fit.fitters {
				if cx.st.nodes.get(id).is_some_and(|m| {
					cx.ui.layout_revision(m.el) != m.layout
						|| (when.regions && [now[1], now[2]] != m.region_rev)
				}) {
					cx.st.refit.push(id.clone());
				}
			}
			if cx.st.fit.layout.is_some() {
				cx.st.fit.layout = Some(now);
			}
		}
		// A virtual row mounted during a fit can register new descendants
		// after the initial trigger scan. They need the same next snapshot.
		cx.st.refit.append(&mut cx.st.fit.due);
		if std::mem::take(&mut resumed) {
			let due = due_fits(cx);
			cx.st.refit.extend(due);
		}
		if cx.st.refit.is_empty() || round + 1 == FIT_ROUNDS {
			break;
		}
		let due = std::mem::take(&mut cx.st.refit);
		batch.targets = targets(cx, due);
		round += 1;
	}
	cx.ui.generation() != before
}

/// Marks each `max.h`-bounded node whose content runs past its bound
/// `sf-clipped`, which fades its last lines out (`surface.css`): a cut then
/// reads as more below, not as a broken view. Forgets nodes no longer drawn.
pub(super) fn clip_fades(cx: &mut Cx<'_>) {
	if cx.st.fit.clips.is_empty() {
		return;
	}
	let (ui, st) = (&mut *cx.ui, &mut *cx.st);
	st.fit.clips.retain(|id| {
		let Some(m) = st.nodes.get(id) else {
			return false;
		};
		let cut = ui.max_scroll(m.el)[1] > 0.5;
		ui.toggle_class(m.el, "sf-clipped", cut);
		true
	});
}

/// Fit rounds one [`fit_pass`] runs at most.
const FIT_ROUNDS: usize = 3;

/// Whether `kind` restores natural geometry in [`kinds::unfit`].
const fn has_unfit(kind: Kind) -> bool {
	matches!(kind, Kind::Text | Kind::Status | Kind::Breadcrumb)
}

/// Whether `kind` runs layout-dependent work in [`kinds::fit`].
const fn has_fit(kind: Kind) -> bool {
	matches!(
		kind,
		Kind::Card
			| Kind::Text
			| Kind::Diff
			| Kind::Code
			| Kind::Shell
			| Kind::Ansi
			| Kind::Rows
			| Kind::Kv
			| Kind::Table
			| Kind::Tree
			| Kind::Json
			| Kind::Md
			| Kind::Doc
			| Kind::Editor
			| Kind::Input
			| Kind::Status
			| Kind::Overlay
			| Kind::Picker
			| Kind::Effort
			| Kind::Prefs
			| Kind::Tool
			| Kind::Checklist
			| Kind::Chart
			| Kind::Breadcrumb
			| Kind::Nav
			| Kind::Skeleton
			| Kind::Select
			| Kind::Web
			| Kind::Col
			| Kind::Menu
			| Kind::Menubar
	)
}

/// Whether `kind` runs post-fit settling in [`kinds::settle`].
const fn has_settle(kind: Kind) -> bool {
	matches!(
		kind,
		Kind::Ansi
			| Kind::Rows
			| Kind::Editor
			| Kind::Input
			| Kind::Code
			| Kind::List
			| Kind::Tabs
			| Kind::Md
			| Kind::Scroll
	)
}

/// Preserve queue order among siblings; consume levels from the end.
fn targets(cx: &mut Cx<'_>, due: Vec<String>) -> Vec<Target> {
	let doc = cx.doc();
	let mut seen = HashSet::default();
	let dedup = due.len() > 1;
	let mut items = Vec::with_capacity(due.len());
	for id in due {
		let Some(m) = cx.st.nodes.get_mut(&id) else {
			continue;
		};
		if dedup && !seen.insert(m.el) {
			continue;
		}
		if !cx.ui.layout_ready(m.el) {
			// Placeholder geometry cannot fit content. Becoming laid out changes
			// this revision and schedules the callback with real dimensions.
			m.layout = cx.ui.layout_revision(m.el);
			continue;
		}
		let kind = m.kind;
		let mut depth = 0_usize;
		let mut at = doc.get(&id).and_then(Node::parent);
		while let Some(parent) = at {
			depth += 1;
			at = doc.get(parent).and_then(Node::parent);
		}
		items.push(Target { depth, kind, id, el: m.el });
	}
	items.sort_by_key(|t| t.depth);
	items
}

impl FitBatch {
	pub(super) fn current(&self, doc: &Document) -> bool {
		self.doc == doc.epoch()
	}

	fn run(&mut self, cx: &mut Cx<'_>) -> bool {
		while let Some(last) = self.targets.last() {
			let start = self.targets.partition_point(|t| t.depth < last.depth);
			let level = &self.targets[start..];
			while self.stage != Stage::Record {
				let at = cx.ui.generation();
				for t in level {
					let run: fn(&mut Cx<'_>, &Node, &mut Mounted) = match self.stage {
						Stage::Restore if has_unfit(t.kind) => kinds::unfit,
						Stage::Fit if has_fit(t.kind) => kinds::fit,
						Stage::Settle if has_settle(t.kind) => kinds::settle,
						_ => continue,
					};
					with_mounted(cx, &t.id, |cx, node, m| {
						if m.el == t.el && cx.ui.layout_ready(m.el) {
							// Record the interval the painter actually reads. Its
							// writes can yield to layout and move the viewport before
							// Stage::Record.
							if m.fit.is_some_and(|when| when.scroll)
								&& (self.stage == Stage::Settle || !has_settle(t.kind))
							{
								m.sight = cx.ui.visible_part(m.el);
							}
							run(cx, node, m);
						}
					});
				}
				self.stage = match self.stage {
					Stage::Restore => Stage::Fit,
					Stage::Fit => Stage::Settle,
					Stage::Settle => Stage::Record,
					Stage::Record => unreachable!(),
				};
				if cx.ui.generation() != at && cx.ui.needs_flush() {
					return false;
				}
			}
			let region_rev =
				[cx.ui.layout_revision(cx.st.regions[1]), cx.ui.layout_revision(cx.st.regions[2])];
			for t in level {
				if let Some(m) = cx.st.nodes.get_mut(&t.id).filter(|m| m.el == t.el) {
					m.layout = cx.ui.layout_revision(m.el);
					m.region_rev = region_rev;
				}
			}
			self.targets.truncate(start);
			self.stage = Stage::Restore;
		}
		true
	}
}

/// Runs `f` on node `id` and its mounted state, when both exist.
pub fn with_mounted(cx: &mut Cx<'_>, id: &str, f: impl FnOnce(&mut Cx<'_>, &Node, &mut Mounted)) {
	let Some(node) = cx.doc().get(id) else {
		return;
	};
	let Some((key, mut m)) = cx.st.nodes.remove_entry(id) else {
		return;
	};
	f(cx, node, &mut m);
	if let Some(when) = m.fit {
		cx.st.fitter(id, when);
	}
	cx.st.nodes.insert(key, m);
}
