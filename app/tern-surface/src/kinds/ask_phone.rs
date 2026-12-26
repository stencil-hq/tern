//! omp's questions on a phone ([`crate::Env::phone`]).
//!
//! The ask omp docks in
//! place of the composer (`omp.editor.ask`, `col`) becomes a sheet, and its
//! hidden form (`omp.editor.ask.hidden`) the peek bar above the composer.
//!
//! The sheet gets a grabber (`div.ph-ask-grab`, first in the column);
//! dragging it (or flinging it) down parks the question, as omp's Hide does,
//! which the phone calls Later (its label, and `.ph-later` on that button
//! where it floats at the head's end). Note stays in the footer: it acts on
//! the highlighted answer, which is not necessarily a checked answer. The
//! question reads whole while the sheet has room ([`fit_question`]).
//! Styles: `omp-phone.css`.

use std::hash::{Hash, Hasher};

use serde_json::json;
use stencil_math::Size;
use stencil_term::{Document, Kind, Node};
use stencil_ui::{
	NodeId, Tag,
	css::{Keyword, Length, Property},
};

use crate::{
	Haptic,
	kinds::phone_sheet,
	props::Props,
	view::{Chat, Cx, FitWhen, Mounted, Output, State},
};

/// The ask's role, and its parked form's.
pub(super) const ASK: &str = "omp.editor.ask";
const PARKED: &str = "omp.editor.ask.hidden";
/// What the question and the answers get at least (CSS px) before the sheet
/// is drawn smaller.
const LEAST: f32 = 88.0;
/// The park button's label on the phone (omp's Hide).
const LATER: &str = "Later";

/// The size the sheet was drawn at too large for its room ([`fit_zoom`]).
#[derive(Default)]
struct Refused {
	/// The smallest zoom that did not fit; `None` until one does not.
	zoom: Option<f32>,
	/// What it was measured in: another one may let it fit.
	room: Option<Room>,
}

/// What decides which zoom fits the sheet, none of it moved by the zoom.
#[derive(Clone, Copy, PartialEq)]
struct Room {
	window:  Size,
	pane:    Size,
	/// The zoom at the interface's font size.
	most:    f32,
	chat:    Chat,
	/// Something in the sheet or beside it still plays its exit.
	leaving: bool,
	/// A hash of the revisions of what keeps its height ([`content`]).
	content: u64,
}

/// Marks an ask column for [`fit`] on the phone.
pub fn mark(cx: &Cx<'_>, node: &Node, m: &mut Mounted) {
	if cx.env.phone && node.kind() == Kind::Col && matches!(role(node), ASK | PARKED) {
		m.fit = Some(FitWhen { always: true, ..FitWhen::default() });
	}
}

/// After layout: the open ask's grabber and Later.
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	if !cx.env.phone || node.kind() != Kind::Col || role(node) != ASK {
		return;
	}
	let el = m.el;
	let doc = cx.doc();
	let hide = button(doc, node, "hide").map(|n| n.id().to_owned());
	// Several questions carry step chips where Later would float: it stays
	// in the footer there.
	let steps = find(doc, node, "omp.ask.head").is_some();
	// A form of one question has no question line for Later to share.
	let question = find(doc, node, "omp.ask.question").map(Node::id);
	let question = question.and_then(|id| cx.st.nodes.get(id)).map(|q| q.el);
	let ui = &mut *cx.ui;
	let zoom = ui.node(el).style().computed.zoom();
	let first = ui.children(el).first().copied();
	if !first.is_some_and(|f| ui.has_class(f, "ph-ask-grab")) {
		let grab = ui.create(Tag::Div);
		ui.add_class(grab, "ph-ask-grab");
		ui.set_attr(grab, "aria-hidden", "true");
		ui.insert_before(el, grab, first);
		let id = hide.clone();
		phone_sheet::hook(cx, grab, el, move |st: &mut State, _ui| {
			if let Some(id) = &id {
				park(st, id);
			}
		});
	}
	let ui = &mut *cx.ui;
	if let Some(id) = &hide
		&& let Some(b) = cx.st.nodes.get(id).map(|n| n.el)
	{
		ui.toggle_class(b, "ph-later", !steps);
		// omp labels it Hide; the phone's word is Later (its text redraws only
		// when omp's label changes, and this pass runs after every one).
		if let Some(t) = ui
			.children(b)
			.iter()
			.copied()
			.find(|&k| ui.has_class(k, "sf-text"))
			&& ui.text_content(t) != LATER
		{
			ui.set_text(t, LATER);
		}
	}
	ui.toggle_class(el, "ph-ask-later", hide.is_some() && !steps);
	ui.toggle_class(el, "ph-ask-bare", question.is_none());
	if let Some(question) = question {
		fit_question(ui, question, zoom);
	}
	let fixed = fit_room(ui, el, zoom);
	fit_zoom(cx, node, m, zoom, fixed);
}

/// Whether the part of the sheet with role `role` scrolls, giving up its
/// height for the others'.
fn scrolls(role: &str) -> bool {
	matches!(role, "omp.ask.question" | "omp.ask.options" | "omp.ask.answers")
}

/// A hash of the revisions of what takes height in the dock beside what
/// scrolls in the ask `node`: its other parts and the nodes around it. Not the
/// countdown, which ticks at one size.
fn content(doc: &Document, node: &Node) -> u64 {
	let mut hash = stencil_hash::hasher();
	doc.node_epoch(node).hash(&mut hash);
	let mut at = node;
	while at.id() != "dock"
		&& let Some(around) = at.parent().and_then(|id| doc.get(id))
	{
		doc.node_epoch(around).hash(&mut hash);
		for beside in doc.children(around).filter(|kid| kid.id() != at.id()) {
			doc.subtree_epoch(beside).hash(&mut hash);
		}
		at = around;
	}
	for part in doc.children(node).filter(|part| !scrolls(role(part))) {
		if role(part) != "omp.actions" {
			doc.subtree_epoch(part).hash(&mut hash);
			continue;
		}
		doc.node_epoch(part).hash(&mut hash);
		for action in doc.children(part).filter(|kid| kid.kind() != Kind::Meter) {
			doc.subtree_epoch(action).hash(&mut hash);
		}
	}
	hash.finish()
}

/// Draws the dock smaller while the parts of its sheet `node` that keep their
/// height (`fixed`, at its zoom `now`) need more than the pane over the
/// keyboard and the key row has at the interface's font size, but never
/// smaller than at the design's own ([`crate::DESIGN_FONT`]).
///
/// Text may take fewer lines at a smaller zoom, which then foretells too
/// little height for a larger one: a zoom that did not fit is not tried again
/// in the same [`Room`].
fn fit_zoom(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, now: f32, fixed: f32) {
	let el = m.el;
	let doc = cx.doc();
	let (dock, most, chat) = (cx.st.regions[1], cx.st.zoom, cx.env.chat);
	let ui = &mut *cx.ui;
	// Classes changed since the layout: the next round measures them.
	if !ui.has_class(dock, "ph-ask") || ui.needs_flush() {
		return;
	}
	let foot = ui.children(el).iter().copied().find(|&kid| {
		ui.attr(kid, "data-role")
			.and_then(|v| v.text())
			.is_some_and(|role| *role == *"omp.actions")
	});
	let (Some(pane), Some(foot)) = (ui.closest(dock, ".tv"), foot) else {
		return;
	};
	// The dock keeps the pane's padding clear at both ends (termview.css).
	let pad = ui
		.node(pane)
		.style()
		.computed
		.var("--tv-py")
		.and_then(|pad| pad.trim().strip_suffix("px")?.parse::<f32>().ok())
		.unwrap_or(0.0);
	let pane = ui.client_size(pane);
	let leaving = ui
		.inclusive_ancestors(el)
		.take_while(|&at| at != dock)
		.chain([dock])
		.any(|at| ui.children(at).iter().any(|&kid| ui.is_exiting(kid)));
	let room = Room { window: ui.viewport, pane, most, chat, leaving, content: content(doc, node) };
	// The sheet's own cap (omp-phone.css), under a top bar of 52px.
	let cap = (0.85 * (pane.h + 52.0)).min(pane.h - 8.0 * most);
	let sheet = ui.box_size(el).h;
	let around = ui.box_size(dock).h - sheet;
	let row = ui.node(foot);
	let inner = row.layout().padding;
	let gap = row.style().computed.px(Property::ColumnGap, 0.0);
	let side = pane.w - (row.layout().width - inner.horizontal());
	let fixed = fixed - row.layout().height + inner.vertical();
	let mut tall = 0.0_f32;
	let widths: Vec<f32> = ui
		.children(foot)
		.iter()
		.map(|&kid| ui.node(kid))
		.filter(|kid| {
			kid.layout().has_box
				&& !kid
					.style()
					.computed
					.is(Property::Position, Keyword::Absolute)
		})
		.map(|kid| {
			tall = tall.max(kid.layout().height);
			let grows = kid
				.style()
				.computed
				.number(Property::FlexGrow)
				.unwrap_or(0.0)
				> 0.0;
			if grows { 0.0 } else { kid.layout().width }
		})
		.collect();
	// All of it scales with the zoom but the pane, and with that how many
	// lines the footer's buttons take.
	let fits = |zoom: f32| {
		let scale = zoom / now;
		let width = pane.w / scale - side + 0.5;
		let (mut lines, mut end) = (1.0, 0.0);
		for w in &widths {
			if end > 0.0 && end + gap + w > width {
				lines += 1.0;
				end = *w;
			} else {
				end += if end > 0.0 { gap + w } else { *w };
			}
		}
		let need = (fixed + lines * tall + (lines - 1.0) * gap + LEAST * now) * scale;
		need <= cap.min(pane.h - 2.0 * pad - around * scale)
	};
	let refused = m.state::<Refused>();
	if refused.room != Some(room) {
		*refused = Refused { zoom: None, room: Some(room) };
	}
	if !fits(now) && refused.zoom.is_none_or(|zoom| now < zoom) {
		refused.zoom = Some(now);
	}
	let least = most.min(1.0);
	let mut zoom = most;
	while zoom > least && (refused.zoom.is_some_and(|refused| zoom >= refused) || !fits(zoom)) {
		zoom = (zoom * 0.96).max(least);
	}
	if (zoom - now).abs() > f32::EPSILON {
		let style = cx.st.region_style(cx.env, zoom);
		cx.ui.set_style(dock, style);
	}
}

/// Tells the styles the height the sheet `el` has for what scrolls in it
/// (`--ph-ask-room`), beside the tabs, the footer and the gaps: what the
/// question and the answers keep at least comes out of it, so the footer
/// stays whole whatever the window, the key row and the chat style leave.
/// Returns the height of all the rest (window px).
fn fit_room(ui: &mut stencil_ui::Document, el: NodeId, zoom: f32) -> f32 {
	let sheet = ui.node(el).layout();
	let height = sheet.height;
	let foot = height - sheet.padding.bottom - sheet.border.bottom;
	let (mut room, mut end) = (foot, 0.0);
	for &kid in ui.children(el) {
		let part = ui.node(kid).layout();
		if !part.has_box || ui.has_class(kid, "ph-ask-grab") {
			continue;
		}
		room -= part.y - end;
		end = part.y + part.height;
		let role = ui.attr(kid, "data-role").and_then(|v| v.text());
		room -= match role.as_deref() {
			Some(role) if scrolls(role) => 0.0,
			// It gives up all of its text before they give up a line.
			Some("omp.ask.preview") => part.padding.vertical() + part.border.vertical(),
			_ => part.height,
		};
	}
	ui.style(el)
		.var("--ph-ask-room", Length::Px(room.max(0.0) / zoom));
	height - room
}

/// Tells the styles the height of `question`'s text (`--ph-ask-text`): it
/// gives up its height before the answers do, but keeps a few lines, or all
/// of a shorter one.
fn fit_question(ui: &mut stencil_ui::Document, question: NodeId, zoom: f32) {
	let Some(&last) = ui.children(question).last() else {
		return;
	};
	let (text, own) = (ui.node(last).layout(), ui.node(question).layout());
	let h = text.y + text.height + own.padding.bottom + own.border.bottom;
	ui.style(question)
		.var("--ph-ask-text", Length::Px(h / zoom));
}

/// The first descendant of `node` with role `role`.
fn find<'d>(doc: &'d Document, node: &'d Node, role: &str) -> Option<&'d Node> {
	doc.children(node).find_map(|kid| {
		if Props(kid.props()).str("role") == Some(role) {
			Some(kid)
		} else {
			find(doc, kid, role)
		}
	})
}

/// Parks the ask (its Hide button `id`): the sheet drops into the peek bar.
fn park(st: &mut State, id: &str) {
	st.event(json!({ "ev": "action", "id": id, "act": "hide" }));
	st.out.push(Output::Haptic(Haptic::Light));
}

/// `node`'s role.
fn role(node: &Node) -> &str {
	Props(node.props()).str("role").unwrap_or_default()
}

/// The `omp.btn` under `node` whose click runs `act`.
fn button<'d>(doc: &'d Document, node: &'d Node, act: &str) -> Option<&'d Node> {
	for kid in doc.children(node) {
		let p = Props(kid.props());
		if p.str("role") == Some("omp.btn")
			&& p.obj("actions").and_then(|a| a.str("click")) == Some(act)
		{
			return Some(kid);
		}
		if let Some(hit) = button(doc, kid, act) {
			return Some(hit);
		}
	}
	None
}
