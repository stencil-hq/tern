//! A chat's composer on a phone: a finger held on it lists the session's
//! agents on a menu rising out of it (Paste without agents), and its one row
//! holds +, the model with the context's ring, the microphone and Send or Stop.

use serde_json::{Value, json};
use stencil_ui::{NodeId, css::Property};
use tern_surface::{
	Chat, EditOp, Output,
	view::{ComposerAct, ComposerMenu},
};

use crate::support::{Pane, apc};

/// A phone pane whose dock holds `extra` (omp's activity line, its pill, its
/// tray) before the composer, whose bar holds the usage.
fn phone(extra: Vec<Value>) -> Pane {
	let mut p = Pane::new();
	p.phone = true;
	let mut dock = extra;
	dock.push(json!({"id": "g", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.input", "k": "editor", "p": {"text": ""}},
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.37"}},
			]},
		]},
	]}));
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": dock}],
		["focus", "n.input"],
	]));
	p.sync();
	p.sync();
	p
}

/// omp's tray with a card per agent in `agents` (id, status), which opens the
/// hub on `agents.open` (`hub`).
fn tray(agents: &[(&str, &str)]) -> Value {
	let mut node = old_tray(agents);
	node["p"]["hub"] = json!(true);
	node
}

/// [`tray`] as an omp from before its tray opened the hub sends it.
fn old_tray(agents: &[(&str, &str)]) -> Value {
	let cards: Vec<Value> = agents
		.iter()
		.map(|(id, status)| {
			json!({"id": id, "k": "col", "p": {"role": "omp.tray.card", "item": "agent", "ref": id,
				"status": status}, "c": [
				{"id": format!("{id}.name"), "k": "text", "p": {"role": "omp.tray.name", "text": id}},
			]})
		})
		.collect();
	json!({"id": "tray", "k": "col", "p": {"role": "omp.tray"}, "c": cards})
}

/// omp's running-work pill, its agents segment opening the hub.
fn pill() -> Value {
	json!({"id": "hud", "k": "row", "p": {"role": "omp.hud"}, "c": [
		{"id": "hud.pill", "k": "row", "p": {"role": "omp.hud.pill"}, "c": [
			{"id": "seg", "k": "row", "p": {"role": "omp.hud.seg", "actions": {"click": "agents.open"}}, "c": [
				{"id": "seg.icon", "k": "icon", "p": {"name": "users"}},
				{"id": "seg.count", "k": "text", "p": {"text": "2"}},
			]},
		]},
	]})
}

/// A menu a hold raised: the node it is for, its rows' actions, and what it
/// rises out of.
struct Held {
	node: String,
	acts: Vec<String>,
	from: Option<NodeId>,
}

/// Holds the composer's bar and lifts; the menu that raised, if one did, and
/// whether the field's menu (Paste) was asked for.
fn hold(p: &mut Pane) -> (Option<Held>, bool) {
	let at = p.middle(p.el("n.bar").expect("bar drawn"));
	p.view.take();
	p.hold_at(at);
	p.lift(at);
	let out = p.view.take();
	let paste = out.iter().any(|o| matches!(o, Output::FieldMenu { .. }));
	let held = out.into_iter().find_map(|o| match o {
		Output::Menu { node, items, from, .. } => {
			Some(Held { node, acts: items.into_iter().map(|i| i.act).collect(), from })
		},
		_ => None,
	});
	(held, paste)
}

/// The agents a menu lists to jump to, in order.
fn listed(held: &Held) -> Vec<&str> {
	held
		.acts
		.iter()
		.filter_map(|a| a.strip_prefix("agent:open:"))
		.collect()
}

#[test]
fn holding_the_composer_lists_the_agents_running_first_on_a_menu_rising_out_of_it() {
	let mut p =
		phone(vec![tray(&[("a", "running"), ("b", "failed"), ("c", "running"), ("d", "done")])]);
	let composer = p.el("n").expect("composer drawn");
	let (held, paste) = hold(&mut p);
	let held = held.expect("a menu");
	assert!(!paste, "a hold that lists the agents is no Paste");
	assert_eq!(held.from, Some(composer), "it rises out of the composer");
	assert_eq!(listed(&held), ["a", "c", "b", "d"], "running ones first");
	assert_eq!(held.node, "tray", "All agents… opens the hub through the tray");
	assert!(held.acts.iter().any(|a| a == "agents.open"));
}

#[test]
fn the_hold_lists_six_agents_and_leaves_the_rest_to_the_hub() {
	let ids = ["x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8"];
	let agents: Vec<(&str, &str)> = ids.iter().map(|id| (*id, "done")).collect();
	let mut p = phone(vec![tray(&agents)]);
	let held = hold(&mut p).0.expect("a menu");
	assert_eq!(listed(&held), ids[..6]);
	assert!(held.acts.iter().any(|a| a == "agents.open"));
}

#[test]
fn all_agents_opens_omps_hub_through_its_tray() {
	let mut p = phone(vec![tray(&[("a", "running")])]);
	p.view.take();
	assert!(p.view.open_hub(&mut p.app.ui));
	p.sync();
	let opened = p.view.take().into_iter().any(|o| match o {
		Output::Event(e) => e["id"] == "tray" && e["act"] == "agents.open",
		_ => false,
	});
	assert!(opened);
}

#[test]
fn an_older_omps_tray_opens_no_hub_so_the_hold_lists_every_agent() {
	let ids = ["x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8"];
	let agents: Vec<(&str, &str)> = ids.iter().map(|id| (*id, "done")).collect();
	let mut p = phone(vec![old_tray(&agents)]);
	let held = hold(&mut p).0.expect("a menu");
	assert_eq!(listed(&held), ids);
	assert!(!held.acts.iter().any(|a| a == "agents.open"), "no All agents… that would do nothing");
}

#[test]
fn on_an_older_omps_tray_all_agents_raises_the_list_out_of_the_composer() {
	let mut p = phone(vec![old_tray(&[("a", "running"), ("b", "done")])]);
	let composer = p.el("n").expect("composer drawn");
	p.view.take();
	assert!(p.view.has_hub());
	assert!(p.view.open_hub(&mut p.app.ui));
	let menu = p.view.take().into_iter().find_map(|o| match o {
		Output::Menu { items, from, .. } => Some((items, from)),
		_ => None,
	});
	let (items, from) = menu.expect("the list, now");
	assert_eq!(from, Some(composer));
	let acts: Vec<&str> = items.iter().map(|i| i.act.as_str()).collect();
	assert!(acts.contains(&"agent:open:a") && acts.contains(&"agent:open:b"));
}

#[test]
fn on_an_older_omps_tray_kill_goes_through_the_agents_card() {
	let mut p = phone(vec![old_tray(&[("a", "running")])]);
	p.view.take();
	assert!(p.view.kill("a"));
	let killed = p.view.take().into_iter().any(|o| match o {
		Output::Event(e) => e["id"] == "tray" && e["act"] == "tray.kill" && e["value"] == "a",
		_ => false,
	});
	assert!(killed, "omp's tray kills the agent its value names");
}

#[test]
fn on_a_tray_host_without_agents_there_is_no_way_in_and_the_hold_asks_for_paste() {
	let mut p = phone(vec![tray(&[])]);
	assert!(!p.view.has_hub());
	let (held, paste) = hold(&mut p);
	assert!(held.is_none());
	assert!(paste);
}

#[test]
fn with_omps_pill_the_hold_opens_the_hub_on_its_agents_segment() {
	let mut p = phone(vec![pill()]);
	let held = hold(&mut p).0.expect("a menu");
	assert_eq!(held.node, "seg");
	assert!(held.acts.iter().any(|a| a == "agents.open"));
}

#[test]
fn without_agents_the_hold_asks_for_paste() {
	let mut p = phone(Vec::new());
	let (held, paste) = hold(&mut p);
	assert!(held.is_none());
	assert!(paste);
}

/// A phone pane whose composer has everything omp puts in it.
fn full(text: &str) -> Pane {
	let mut p = Pane::new();
	p.phone = true;
	p.run = true;
	let root = p.app.ui.root();
	p.app.ui.add_class(root, "tn-phone");
	fill(&mut p, text);
	p
}

fn fill(p: &mut Pane, text: &str) {
	let click = |act: &str| json!({"click": act});
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "ctx", "k": "meter", "p": {"role": "omp.composer.context", "value": 0.6,
					"label": "60%", "total": "200K", "title": "Context 60% used\n120K of 200K tokens",
					"thresholds": {"warn": 0.5, "bad": 0.9}, "actions": click("status.context"),
					"marks": [{"at": 0.3, "title": "Compacts on send", "act": "compaction.cancel"}]}},
				{"id": "chips", "k": "row", "p": {"role": "omp.composer.chips", "hidden": true}},
				{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": text, "cursor": text.len(), "sendable": true}},
				]},
				{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
					{"id": "model", "k": "row", "p": {"role": "omp.composer.model", "actions": click("status.model")}, "c": [
						{"id": "model.icon", "k": "icon", "p": {"name": "model"}},
						{"id": "model.name", "k": "text", "p": {"text": "Demo Model"}},
					]},
					{"id": "fx", "k": "row", "p": {"role": "omp.composer.effort", "actions": click("thinking.cycle")}, "c": [
						{"id": "fx.g", "k": "effort", "p": {"level": "high", "levels": ["off", "high"]}},
					]},
					{"id": "extras", "k": "status", "p": {"role": "omp.composer.extras"}, "c": [
						{"id": "plan", "k": "seg", "p": {"text": "Plan"}},
						{"id": "git", "k": "seg", "p": {"text": "main *1", "actions": click("status.git")}},
					]},
					{"id": "cost", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.24",
						"title": "Session cost $0.24", "actions": click("status.cost")}},
					{"id": "mic", "k": "row", "p": {"role": "omp.composer.dictation", "title": "Start dictation",
						"actions": click("dictation.toggle")}, "c": [{"id": "mic.i", "k": "icon", "p": {"name": "mic"}}]},
					{"id": "send", "k": "kbd", "p": {"role": "omp.composer.send", "keys": ["enter"],
						"title": "Send", "actions": click("submit")}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	settle(p);
}

/// Syncs, and lets the fold land.
fn settle(p: &mut Pane) {
	p.sync();
	p.now += 800.0;
	p.app.ui.update(p.now);
	p.sync();
}

/// A turn starts: Stop in Send's place.
fn work(p: &mut Pane) {
	p.frame(json!([["del", "send"], ["add", "stop", "bar", null, {"id": "stop", "k": "text", "p": {
		"role": "omp.composer.stop", "text": "Stop", "title": "Stop", "actions": {"click": "interrupt"}}}]]));
	settle(p);
}

fn shows(p: &Pane, el: NodeId) -> bool {
	p.app.ui.node(el).layout().has_box
}

fn find(p: &Pane, selector: &str) -> Option<NodeId> {
	p.app
		.ui
		.query_all(selector)
		.expect("selector")
		.first()
		.copied()
}

fn attr(p: &Pane, el: NodeId, name: &str) -> Option<String> {
	Some(p.app.ui.attr(el, name)?.text()?.into_owned())
}

/// Taps `el`'s middle; the events that sent.
fn tap(p: &mut Pane, el: NodeId) -> Vec<Value> {
	p.events();
	let at = p.middle(el);
	p.tap_at(at);
	p.sync();
	p.events()
}

fn sent(events: &[Value], id: &str, act: &str) -> bool {
	events.iter().any(|e| e["id"] == id && e["act"] == act)
}

#[test]
fn send_waits_for_text_or_an_attachment() {
	let mut p = full("");
	let send = p.el("send").expect("send");
	assert_eq!(attr(&p, send, "aria-disabled").as_deref(), Some("true"));
	let events = tap(&mut p, send);
	assert!(!sent(&events, "send", "submit"), "nothing to send: {events:?}");

	p.frame(json!([["set", "ed", {"text": "Fix it", "cursor": 6}]]));
	settle(&mut p);
	assert_eq!(attr(&p, send, "aria-disabled").as_deref(), Some("false"));
	let events = tap(&mut p, send);
	assert!(sent(&events, "send", "submit"), "{events:?}");

	p.frame(json!([
		["set", "ed", {"text": "", "cursor": 0}],
		["add", "c1", "chips", null, {"id": "c1", "k": "text", "p": {"text": "notes.txt"}}],
		["set", "chips", {"hidden": null}],
	]));
	settle(&mut p);
	assert_eq!(attr(&p, send, "aria-disabled").as_deref(), Some("false"), "an attachment is enough");
}

/// Outside the phone's layout Send takes a screen reader's press again.
#[test]
fn leaving_the_phones_layout_enables_send_again() {
	let mut p = full("");
	let send = p.el("send").expect("send");
	assert_eq!(attr(&p, send, "aria-disabled").as_deref(), Some("true"));
	p.phone = false;
	settle(&mut p);
	assert_eq!(attr(&p, send, "aria-disabled"), None);
}

/// What an input method still composes is something to send: Send commits it
/// first, and takes Stop's place for it while a turn runs.
#[test]
fn a_composition_in_an_empty_draft_can_be_sent() {
	let kana = stencil_ui::input::Preedit { text: "にほん".into(), cursor: None };
	let mut p = full("");
	let send = p.el("send").expect("send");
	p.view.compose(&mut p.app.ui, Some(&kana));
	settle(&mut p);
	assert_eq!(attr(&p, send, "aria-disabled").as_deref(), Some("false"));
	let events = tap(&mut p, send);
	assert!(sent(&events, "send", "submit"), "{events:?}");
	p.view.compose(&mut p.app.ui, None);
	settle(&mut p);
	assert_eq!(attr(&p, send, "aria-disabled").as_deref(), Some("true"), "cancelled: blank again");

	work(&mut p);
	p.view.compose(&mut p.app.ui, Some(&kana));
	settle(&mut p);
	assert!(!shows(&p, p.el("stop").expect("stop")), "a tap there would interrupt the turn");
	let send = find(&p, ".sf-send").expect("Send");
	let events = tap(&mut p, send);
	assert!(sent(&events, "n", "submit"), "{events:?}");
}

/// Tern 1.0.3's ACP chats name their composer's part and take no `submit` on
/// it: a Send there would do nothing, in the place of the button that stops
/// the turn.
#[test]
fn stop_stays_while_the_program_takes_no_send_in_its_place() {
	let mut p = full("Then test");
	p.frame(json!([["set", "n", {"composerPart": "composer"}]]));
	work(&mut p);
	let stop = p.el("stop").expect("stop");
	assert!(shows(&p, stop) && find(&p, ".sf-send").is_none());
	let events = tap(&mut p, stop);
	assert!(sent(&events, "stop", "interrupt"), "{events:?}");

	p.frame(json!([["set", "n", {"steer": true}]]));
	settle(&mut p);
	assert!(!shows(&p, stop), "one button in the slot");
	let send = find(&p, ".sf-send").expect("Send");
	let events = tap(&mut p, send);
	assert!(sent(&events, "n", "submit"), "{events:?}");
}

/// A program may keep both buttons and show the one of the moment: only a
/// Stop that shows gives its place to Send.
#[test]
fn a_hidden_stop_gives_its_place_to_no_second_send() {
	let mut p = full("Then test");
	p.frame(json!([["add", "stop", "bar", null, {"id": "stop", "k": "text", "p": {
		"role": "omp.composer.stop", "text": "Stop", "hidden": true,
		"actions": {"click": "interrupt"}}}]]));
	settle(&mut p);
	for _ in 0..2 {
		assert!(find(&p, ".sf-send").is_none(), "idle: the program's own Send");
		let send = p.el("send").expect("send");
		let events = tap(&mut p, send);
		assert!(sent(&events, "send", "submit") && !sent(&events, "n", "submit"), "{events:?}");

		p.frame(json!([["set", "stop", {"hidden": null}], ["set", "send", {"hidden": true}]]));
		settle(&mut p);
		assert!(find(&p, ".sf-send").is_some() && !shows(&p, p.el("stop").expect("stop")));
		p.frame(json!([["set", "stop", {"hidden": true}], ["set", "send", {"hidden": null}]]));
		settle(&mut p);
	}
}

/// A program that shows its own Send beside Stop keeps both: no second Send,
/// and Stop still there to tap.
#[test]
fn a_send_shown_beside_stop_leaves_both_in_place() {
	let mut p = full("Then test");
	p.frame(json!([["add", "stop", "bar", null, {"id": "stop", "k": "text", "p": {
		"role": "omp.composer.stop", "text": "Stop", "actions": {"click": "interrupt"}}}]]));
	settle(&mut p);
	assert!(find(&p, ".sf-send").is_none(), "one Send");
	for (id, act) in [("send", "submit"), ("stop", "interrupt")] {
		let el = p.el(id).expect(id);
		assert!(shows(&p, el), "{id}");
		let events = tap(&mut p, el);
		assert!(sent(&events, id, act), "{events:?}");
	}
	// A Send that takes no tap is a hint the sheet hides: Tern's stands in.
	p.frame(json!([["set", "send", {"actions": null}]]));
	settle(&mut p);
	assert!(find(&p, ".sf-send").is_some() && !shows(&p, p.el("stop").expect("stop")));
}

/// Text the editor keeps until its program reads input goes ahead of the
/// Send that is to send it.
#[test]
fn a_steering_send_goes_after_the_text_its_editor_kept() {
	let mut p = full("");
	work(&mut p);
	p.frame(json!([["set", "ed", {"typeahead": true}]]));
	settle(&mut p);
	assert!(
		p.view
			.edit(&mut p.app.ui, EditOp::Insert("and test"))
			.is_some()
	);
	settle(&mut p);
	p.view.take();
	let send = find(&p, ".sf-send").expect("the kept text can be sent");
	let at = p.middle(send);
	p.tap_at(at);
	p.sync();
	let out = p.view.take();
	let typed = out
		.iter()
		.position(|o| matches!(o, Output::Typed(text) if text == "and test"));
	let submit = out
		.iter()
		.position(|o| matches!(o, Output::Event(e) if e["id"] == "n" && e["act"] == "submit"));
	assert!(typed.is_some() && typed < submit, "{typed:?} {submit:?}");
}

/// A new session has no usage to show until its agent reports some.
#[test]
fn the_models_icon_is_back_once_the_context_is_unknown() {
	let mut p = full("one");
	let icon = p.el("model.icon").expect("icon");
	assert!(find(&p, ".sf-ctx").is_some() && !shows(&p, icon), "the ring in its place");
	p.frame(json!([["del", "ctx"]]));
	settle(&mut p);
	assert!(find(&p, ".sf-ctx").is_none() && shows(&p, icon));
}

#[test]
fn a_running_turn_shows_stop_until_there_is_something_to_send() {
	let mut p = full("");
	work(&mut p);
	let stop = p.el("stop").expect("stop");
	assert!(shows(&p, stop) && find(&p, ".sf-send").is_none());
	let events = tap(&mut p, stop);
	assert!(sent(&events, "stop", "interrupt"), "{events:?}");

	p.frame(json!([["set", "ed", {"text": "Then test", "cursor": 9}]]));
	settle(&mut p);
	let send = find(&p, ".sf-send").expect("Send");
	assert!(!shows(&p, stop), "one button in the slot");
	assert!(attr(&p, send, "aria-label").is_some_and(|l| !l.is_empty()));
	let events = tap(&mut p, send);
	assert!(sent(&events, "n", "submit"), "it steers the turn: {events:?}");

	p.frame(json!([["set", "ed", {"text": "", "cursor": 0}]]));
	settle(&mut p);
	let stop = p.el("stop").expect("stop");
	assert!(shows(&p, stop) && find(&p, ".sf-send").is_none(), "sent: Stop again");
}

#[test]
fn the_box_is_one_row_until_somebody_types_then_grows_with_the_draft() {
	let mut p = full("one");
	let (col, model) = (p.el("n").expect("composer"), p.el("model").expect("model"));
	let height = |p: &mut Pane| p.app.ui.rect(col).raw().h;
	let one = height(&mut p);
	assert!(shows(&p, model));
	p.frame(json!([["set", "ed", {"text": "one\ntwo\nthree", "cursor": 13}]]));
	settle(&mut p);
	assert!(height(&mut p) > one + 30.0, "two more lines");
	p.focused = false;
	settle(&mut p);
	assert!(height(&mut p) < one, "folded, the row alone");
	assert!(!shows(&p, model));
	for button in [find(&p, ".sf-attach"), p.el("mic"), p.el("send")] {
		let r = p.app.ui.rect(button.expect("a button")).raw();
		assert!(r.w >= 40.0 && r.h >= 40.0, "a finger's target: {r:?}");
	}
}

/// Whether taps 21.5px from `el`'s middle, on each side, land on it.
fn takes_44px(p: &mut Pane, el: NodeId) -> bool {
	let at = p.middle(el);
	[(-21.5, 0.0), (21.5, 0.0), (0.0, -21.5), (0.0, 21.5)]
		.into_iter()
		.all(|(x, y)| {
			p.app
				.ui
				.hit_test(at.x + x, at.y + y)
				.is_some_and(|hit| p.app.ui.inclusive_ancestors(hit).any(|n| n == el))
		})
}

#[test]
fn the_rows_buttons_take_a_finger_44px_wide_and_tall() {
	let mut p = full("one");
	for folded in [false, true] {
		p.focused = !folded;
		settle(&mut p);
		for (name, el) in [("+", find(&p, ".sf-attach")), ("Send", p.el("send"))] {
			assert!(takes_44px(&mut p, el.expect(name)), "{name}, folded: {folded}");
		}
	}
	p.focused = true;
	work(&mut p);
	let steer = find(&p, ".sf-send").expect("Send in Stop's place");
	assert!(takes_44px(&mut p, steer));
	p.frame(json!([["set", "ed", {"text": "", "cursor": 0}]]));
	settle(&mut p);
	let stop = p.el("stop").expect("Stop");
	assert!(takes_44px(&mut p, stop));
}

/// A draft addressed to an agent says so over the text; folded, that row
/// leaves with the text.
#[test]
fn a_folded_composer_keeps_no_room_for_the_drafts_addressee() {
	let mut p = full("one");
	let col = p.el("n").expect("composer");
	p.focused = false;
	settle(&mut p);
	let one = p.app.ui.rect(col).raw().h;

	p.frame(json!([["add", "to", "n", "line", {"id": "to", "k": "row", "p": {
		"role": "omp.composer.to", "ref": "UxDialogs", "status": "running"}, "c": [
		{"id": "to.name", "k": "text", "p": {"role": "omp.composer.to.name", "text": "UxDialogs",
			"wrap": "none"}},
		{"id": "to.clear", "k": "button", "p": {"text": "Main", "size": "sm",
			"actions": {"click": "composer.to.clear"}}},
	]}]]));
	settle(&mut p);
	let folded = p.app.ui.rect(col).raw().h;
	assert!((folded - one).abs() < 0.5, "one row: {folded}, without an addressee {one}");
	p.focused = true;
	settle(&mut p);
	assert!(shows(&p, p.el("to").expect("addressee")), "typing, it shows");
}

/// omp's bar sends a growing gap in place of missing facts. The phone's row
/// has its own order: no gap takes the caption's room or parts + and the
/// model.
#[test]
fn a_bars_growing_gap_takes_no_room_in_the_phones_row() {
	let mut p = full("one");
	p.frame(json!([
		["del", "extras"],
		["add", "gap", "bar", "model", {"id": "gap", "k": "row", "p": {"grow": 1}}],
		["add", "space", "bar", "model", {"id": "space", "k": "spacer", "p": {"grow": 1}}],
	]));
	for focused in [true, false] {
		p.focused = focused;
		settle(&mut p);
		let plus = find(&p, ".sf-attach").expect("+");
		let next = if focused {
			p.el("model")
		} else {
			find(&p, ".sf-caption")
		};
		let end = p.app.ui.rect(plus).raw().right();
		let start = p.app.ui.rect(next.expect("beside +")).raw().x;
		assert!(start - end < 10.0, "focused: {focused}, {start} after + ending at {end}");
	}
}

/// A read-only view of a subagent has a composer with nothing but its header:
/// there is no row to fold to, so the header and its way back stay.
#[test]
fn a_composer_without_a_bar_keeps_its_header_on_a_phone() {
	let mut p = Pane::new();
	p.phone = true;
	p.focused = false;
	let root = p.app.ui.root();
	p.app.ui.add_class(root, "tn-phone");
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"role": "omp.editor", "composerPart": "composer",
				"foldUnfocused": true}, "c": [
				{"id": "head", "k": "row", "p": {"role": "omp.composer.focus"}, "c": [
					{"id": "agent", "k": "text", "p": {"role": "omp.composer.agent", "text": "Scout"}},
					{"id": "exit", "k": "row", "p": {"role": "omp.composer.exit",
						"actions": {"click": "focus:Main"}}, "c": [
						{"id": "back", "k": "text", "p": {"text": "Back"}},
					]},
				]},
			]},
		]}],
	]));
	settle(&mut p);
	for folded in [false, true] {
		p.frame(json!([["set", "n", {"folded": folded}]]));
		settle(&mut p);
		let exit = p.el("exit").expect("the way back");
		let events = tap(&mut p, exit);
		assert!(sent(&events, "exit", "focus:Main"), "folded by the program: {folded}, {events:?}");
	}
}

/// A plugin's composer may hold its editor directly, with no row around it:
/// the box is the field there too, and folds to the same one row as omp's.
#[test]
fn an_editor_directly_in_the_composer_is_no_field_inside_the_box() {
	const LOOK: [Property; 5] = [
		Property::BackgroundColor,
		Property::BoxShadow,
		Property::PaddingTop,
		Property::PaddingLeft,
		Property::BorderTopLeftRadius,
	];
	let look = |p: &Pane| {
		let style = p.app.ui.node(p.el("ed").expect("editor")).style();
		LOOK.map(|property| style.computed.get(property).clone())
	};
	// Where the text and + start in the box.
	let starts = |p: &Pane| {
		let plus = find(p, ".sf-attach").expect("+");
		let x = |el: NodeId| p.app.ui.rect_now(el).raw().x;
		let col = x(p.el("n").expect("composer"));
		[x(p.el("ed").expect("editor")) - col, x(plus) - col]
	};
	let mut omp = full("one");
	let (field, at) = (look(&omp), starts(&omp));
	omp.focused = false;
	settle(&mut omp);
	let col = omp.el("n").expect("composer");
	let row = omp.app.ui.rect(col).raw().h;

	let mut p = Pane::new();
	p.phone = true;
	p.attach = true;
	let root = p.app.ui.root();
	p.app.ui.add_class(root, "tn-phone");
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "one", "cursor": 3, "sendable": true}},
				{"id": "bar", "k": "row", "p": {"composerPart": "bar"}, "c": [
					{"id": "model", "k": "text", "p": {"composerPart": "model", "text": "echo"}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	settle(&mut p);
	assert_eq!(look(&p), field, "typing, as omp's");
	assert_eq!(starts(&p), at, "typing, where omp's do");
	let col = p.el("n").expect("composer");

	p.focused = false;
	settle(&mut p);
	let folded = p.app.ui.rect(col).raw().h;
	assert!((folded - row).abs() < 0.5, "one row: {folded}, omp's {row}");
}

/// A program that names its composer's parts, with none of omp's roles, has
/// the phone's row too: what + lists is not in the row as well, clickable
/// one-line texts included. Stop and the context have no part, only a role.
/// So it is in a chat and in a surface no chat style draws.
#[test]
fn a_composer_without_omps_roles_has_the_phones_row() {
	for chat in [true, false] {
		has_the_phones_row(chat);
	}
}

/// A phone pane whose program opened its surface without a role, as a chat or
/// not.
fn roleless(chat: bool) -> Pane {
	let mut p = Pane::new();
	p.phone = true;
	let root = p.app.ui.root();
	p.app.ui.add_class(root, "tn-phone");
	p.screen
		.feed(&apc("x", &json!({"id": "s1", "keep": false})));
	p.screen
		.feed(&apc("o", &json!({"id": "s1", "mode": "inline", "chat": chat})));
	p
}

fn has_the_phones_row(chat: bool) {
	let mut p = roleless(chat);
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"composerPart": "composer", "steer": true}, "c": [
				{"id": "ctx", "k": "meter", "p": {"role": "omp.composer.context", "value": 0.6}},
				{"id": "line", "k": "row", "p": {"composerPart": "fold-row"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "one", "cursor": 3, "sendable": true}},
				]},
				{"id": "bar", "k": "row", "p": {"composerPart": "bar"}, "c": [
					{"id": "model", "k": "text", "p": {"composerPart": "model", "text": "Demo Model",
						"wrap": "none", "actions": {"click": "model"}}},
					{"id": "extras", "k": "status", "p": {"composerPart": "extras"}, "c": [
						{"id": "plan", "k": "seg", "p": {"text": "Plan"}},
					]},
					{"id": "cost", "k": "text", "p": {"composerPart": "usage", "text": "$0.24",
						"wrap": "none", "actions": {"click": "cost"}}},
					{"id": "stop", "k": "text", "p": {"role": "omp.composer.stop", "text": "Stop",
						"wrap": "none", "actions": {"click": "interrupt"}}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	settle(&mut p);
	let labels: Vec<String> = menu(&p).rows.into_iter().map(|r| r.label).collect();
	assert_eq!(labels, ["Context", "Plan", "$0.24"]);
	let ring = find(&p, ".sf-ctx").expect("the ring");
	let ring = p.app.ui.rect(ring).raw();
	assert!(ring.w >= 14.0 && ring.h >= 14.0, "in a model that is a text too: {ring:?}");
	for id in ["extras", "cost"] {
		assert!(!shows(&p, p.el(id).expect(id)), "{id} is behind +, chat: {chat}");
	}
	let send = find(&p, ".sf-send").expect("the draft steers the turn");
	assert!(takes_44px(&mut p, send));
	assert!(!shows(&p, p.el("stop").expect("stop")), "one button in the slot");
	let plus = find(&p, ".sf-attach").expect("+");
	assert!(takes_44px(&mut p, plus));
	let (col, model) = (p.el("n").expect("composer"), p.el("model").expect("model"));
	let open = p.app.ui.rect(col).raw().h;
	assert!(shows(&p, model));
	p.focused = false;
	settle(&mut p);
	assert!(p.app.ui.rect(col).raw().h < open && !shows(&p, model), "folded, the row alone");
}

/// A program's composer whose bar holds a model named `model` alone, and none
/// of the host's chips.
fn bare(model: &str) -> Pane {
	let mut p = roleless(true);
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "one", "cursor": 3, "sendable": true}},
				{"id": "bar", "k": "row", "p": {"composerPart": "bar", "hostChips": []}, "c": [
					{"id": "model", "k": "text", "p": {"composerPart": "model", "text": model,
						"wrap": "none", "actions": {"click": "model"}}},
				]},
			]},
		]}],
		["focus", "ed"],
	]));
	settle(&mut p);
	p
}

/// A model that is a text too long for the row is cut to fit, and cut again
/// as it changes: the ring leads what is left of it.
#[test]
fn the_context_ring_leads_a_model_name_cut_to_fit() {
	let long = "provider/a-model-with-a-very-long-name".repeat(6);
	let mut p = bare(&long);
	p.frame(json!([["add", "ctx", "n", "ed", {"id": "ctx", "k": "meter", "p": {
		"role": "omp.composer.context", "value": 0.6}}]]));
	let model = p.el("model").expect("model");
	for text in [long.clone(), "Demo Model".to_owned(), format!("other/{long}")] {
		p.frame(json!([["set", "model", {"text": text}]]));
		for _ in 0..3 {
			settle(&mut p);
			p.fit();
			let shown = p.app.ui.text_content(model);
			assert_eq!(shown.contains('…'), text.len() > 20, "{shown}");
			let ring = p.app.ui.rect(find(&p, ".sf-ctx").expect("the ring")).raw();
			let chip = p.app.ui.rect(model).raw();
			assert!(ring.x - chip.x < 16.0 && ring.w >= 14.0, "{ring:?} leads {chip:?}: {shown}");
			let ui = &p.app.ui;
			let end = ui
				.children(model)
				.iter()
				.map(|&el| ui.rect_now(el).raw().right());
			let end = end.fold(0.0, f32::max);
			assert!(end <= chip.right(), "{end} runs past {chip:?}: {shown}");
		}
	}
}

/// + shows only while it lists something: of the program's or the host's.
#[test]
fn plus_shows_only_while_it_has_something_to_list() {
	let mut p = bare("Demo Model");
	let plus = |p: &mut Pane| {
		settle(p);
		find(p, ".sf-attach").is_some()
	};
	assert!(!plus(&mut p), "nothing to list");

	p.frame(json!([["add", "cost", "bar", null, {"id": "cost", "k": "text", "p": {
		"composerPart": "usage", "text": "$0.24"}}]]));
	assert!(plus(&mut p), "the bar's spending");
	p.frame(json!([["set", "cost", {"hidden": true}]]));
	assert!(!plus(&mut p), "hidden, it is not listed");

	p.place = ("notes".into(), "~/notes".into());
	assert!(!plus(&mut p), "a chip the bar leaves out");
	p.frame(json!([["set", "bar", {"hostChips": ["place"]}]]));
	assert!(plus(&mut p), "the folder");
	p.place = Default::default();
	assert!(!plus(&mut p));

	p.attach = true;
	assert!(plus(&mut p), "files to attach");
	p.attach = false;
	assert!(!plus(&mut p));
	p.tags.0 = "work".into();
	assert!(plus(&mut p), "the profile");
}

/// Without a + the row's text starts where the draft does, and the bar says
/// so to the sheet.
#[test]
fn the_rows_text_moves_in_while_no_plus_leads_it() {
	let mut p = bare("Demo Model");
	let bar = p.el("bar").expect("bar");
	for plus in [false, true, false] {
		p.attach = plus;
		settle(&mut p);
		assert_eq!(find(&p, ".sf-attach").is_some(), plus);
		assert_eq!(p.app.ui.has_class(bar, "sf-no-attach"), !plus, "+: {plus}");
		let caption = find(&p, ".sf-caption").expect("the row's text");
		let inset = p.app.ui.node(caption).layout().padding.left;
		assert_eq!(inset, if plus { 0.0 } else { 11.0 }, "+: {plus}");
	}
	p.phone = false;
	settle(&mut p);
	assert!(!p.app.ui.has_class(bar, "sf-no-attach"), "a phone's row alone");
}

/// A card a program anchors to a part that left the row, as the part's action
/// from + may open it, goes beside the composer; one whose part the program
/// hides itself stays hidden with it.
#[test]
fn a_card_anchored_to_a_part_behind_plus_shows_beside_the_composer() {
	let mut p = full("one");
	let ui = &mut p.app.ui;
	let layer = ui.children(ui.body())[2];
	ui.set_style(layer, "position:absolute;left:0;top:0;width:800px;height:600px".to_owned());
	p.frame(json!([["del", "fx"], ["add", "level", "bar", null, {"id": "level", "k": "text", "p": {
		"composerPart": "effort", "text": "Careful", "actions": {"click": "careful"}}}]]));
	settle(&mut p);
	let row = menu(&p).rows.into_iter().find(|r| r.label == "Careful");
	let act = row.and_then(|r| r.act).expect("listed with its action");
	p.events();
	assert!(run_row(&mut p, &act));
	p.sync();
	assert!(sent(&p.events(), "level", "careful"));

	p.frame(json!([["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
		{"id": "ov", "k": "overlay", "p": {"anchor": {"node": "level"}}, "c": [
			{"id": "ov.t", "k": "text", "p": {"text": "How careful?"}},
		]},
	]}]]));
	settle(&mut p);
	let card = p.child(p.el("ov").expect("overlay"), "sf-ov-card");
	let lost = |p: &Pane| p.app.ui.has_class(card, "lost");
	assert!(!shows(&p, p.el("level").expect("level")), "the part has no box to stand beside");
	assert!(!lost(&p), "the card shows");
	let composer = p.el("n").expect("composer");
	let (at, by) = (p.app.ui.rect(card).raw(), p.app.ui.rect(composer).raw());
	let gap = (at.y - by.bottom()).max(by.y - at.bottom());
	assert!(at.h > 0.0 && (0.0..=12.0).contains(&gap), "{at:?} beside {by:?}");

	for hidden in [true, false] {
		p.frame(json!([["set", "level", {"hidden": hidden}]]));
		settle(&mut p);
		assert_eq!(lost(&p), hidden, "hidden by the program: {hidden}");
	}

	// The model leaves the row as the composer folds.
	p.frame(json!([["set", "ov", {"anchor": {"node": "model"}}]]));
	for focused in [true, false] {
		p.focused = focused;
		settle(&mut p);
		assert_eq!(shows(&p, p.el("model").expect("model")), focused);
		assert!(!lost(&p), "focused: {focused}");
	}
}

/// A surface no chat style draws takes the phone's composer look for a
/// composer alone: other docks, and every dock off a phone, keep their own.
#[test]
fn a_plain_surfaces_dock_changes_its_look_only_for_a_phones_composer() {
	let mut p = roleless(false);
	p.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "note", "k": "text", "p": {"text": "Ready"}},
		]}],
	]));
	settle(&mut p);
	let styled = |p: &Pane| find(p, ".sf-chat-reader").is_some();
	assert!(!styled(&p), "no composer");
	p.frame(json!([["add", "n", "dock", null, {"id": "n", "k": "col", "p": {
		"composerPart": "composer"}, "c": [
		{"id": "ed", "k": "editor", "p": {"text": ""}},
		{"id": "bar", "k": "row", "p": {"composerPart": "bar"}},
	]}]]));
	settle(&mut p);
	assert!(styled(&p));
	assert!(find(&p, ".sf-main.sf-chat-reader").is_none(), "what it shows over it stays its own");
	p.phone = false;
	settle(&mut p);
	assert!(!styled(&p), "a tablet");
	p.phone = true;
	p.frame(json!([["del", "n"]]));
	settle(&mut p);
	assert!(!styled(&p), "the composer left");
}

#[test]
fn the_models_button_carries_how_full_the_context_is() {
	let mut p = full("one");
	let ring = find(&p, ".sf-ctx").expect("the ring");
	let model = p.el("model").expect("model");
	assert_eq!(p.app.ui.parent(ring), Some(model));
	assert_eq!(attr(&p, ring, "data-level").as_deref(), Some("warn"));
	assert_eq!(attr(&p, ring, "aria-label").as_deref(), Some("Context 60% used"));
	assert!(!shows(&p, p.el("ctx").expect("meter")), "one marker for it");
	let events = tap(&mut p, model);
	assert!(sent(&events, "model", "status.model"), "{events:?}");
	p.frame(json!([["set", "ctx", {"value": 0.95}]]));
	p.sync();
	assert_eq!(attr(&p, ring, "data-level").as_deref(), Some("bad"));
	for (at, level) in [(0.5, "warn"), (0.9, "bad")] {
		p.frame(json!([["set", "ctx", {"value": at}]]));
		p.sync();
		let meter = p.el("ctx").expect("meter");
		assert_eq!(attr(&p, meter, "data-level").as_deref(), Some(level));
		assert_eq!(attr(&p, ring, "data-level").as_deref(), Some(level), "at {at}, as the meter");
	}
}

/// A mode's bud on the draft's row is outlined with the box.
#[test]
fn the_box_knows_when_a_modes_bud_stands_on_it() {
	let mut p = full("one");
	assert!(find(&p, ".sf-budded").is_none());
	p.frame(json!([["add", "bud", "line", null, {"id": "bud", "k": "row", "p": {
		"role": "omp.composer.mode"}, "c": [{"id": "bud.t", "k": "text", "p": {"text": "Plan"}}]}]]));
	settle(&mut p);
	assert_eq!(find(&p, ".sf-budded"), p.el("n"));
	p.frame(json!([["del", "bud"]]));
	settle(&mut p);
	settle(&mut p);
	assert!(find(&p, ".sf-budded").is_none());
}

/// Settings › Context line off (the shell's `tn-no-context`): no ring, the
/// model's own icon in its place.
#[test]
fn without_the_context_line_the_model_keeps_its_icon() {
	let mut p = full("one");
	let (ring, icon) = (find(&p, ".sf-ctx").expect("ring"), p.el("model.icon").expect("icon"));
	let root = p.app.ui.root();
	for off in [false, true, false] {
		p.app.ui.toggle_class(root, "tn-no-context", off);
		settle(&mut p);
		assert_eq!((shows(&p, ring), shows(&p, icon)), (!off, off), "off: {off}");
	}
}

#[test]
fn the_microphone_shows_only_where_the_program_records_here() {
	let mut p = full("");
	let mic = p.el("mic").expect("mic");
	assert!(shows(&p, mic));
	p.run = false;
	settle(&mut p);
	assert!(!shows(&p, mic), "another machine's microphone is not this one's");
	p.frame(json!([["set", "mic", {"tone": "error"}]]));
	settle(&mut p);
	assert!(shows(&p, mic), "one that records can be stopped");
}

/// omp takes no Send until what was said is in the draft: its Send then has
/// no click, and a button there would ignore the tap.
#[test]
fn send_leaves_the_row_while_dictation_holds_the_draft() {
	let mut p = full("Fix it");
	p.run = false;
	p.frame(json!([
		["set", "ed", {"sendable": false}],
		["set", "mic", {"tone": "error", "title": "Stop recording and transcribe"}],
		["set", "send", {"tone": "muted", "title": "Finish dictation before sending", "actions": null}],
	]));
	for focused in [true, false] {
		p.focused = focused;
		settle(&mut p);
		assert!(!shows(&p, p.el("send").expect("send")), "focused: {focused}");
		assert!(shows(&p, p.el("mic").expect("mic")), "focused: {focused}");
	}

	p.focused = true;
	p.frame(json!([
		["set", "ed", {"sendable": true}],
		["set", "mic", {"tone": null}],
		["set", "send", {"tone": null, "title": "Send", "actions": {"click": "submit"}}],
	]));
	settle(&mut p);
	let send = p.el("send").expect("send");
	let events = tap(&mut p, send);
	assert!(sent(&events, "send", "submit"), "{events:?}");
}

/// omp's question stands in the composer's place, not on its glass: the
/// transcript behind it is not seen through it.
#[test]
fn a_question_and_its_parked_bar_keep_an_opaque_face() {
	for role in ["omp.editor.ask", "omp.editor.ask.hidden", "omp.editor.ask.approval"] {
		let mut p = full("");
		let style = |p: &Pane, id: &str, property: Property| {
			let el = p.el(id).expect("drawn");
			p.app.ui.node(el).style().computed.get(property).clone()
		};
		let none = style(&p, "bar", Property::BackdropFilter);
		assert_ne!(style(&p, "n", Property::BackdropFilter), none, "the composer is glass");
		let ring = style(&p, "n", Property::BoxShadow);

		p.frame(json!([["del", "n"], ["add", "ask", "dock", null, {"id": "ask", "k": "col",
		"p": {"role": role}, "c": [
			{"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": "Which one?"}},
			{"id": "acts", "k": "row", "p": {"role": "omp.actions"}},
		]}]]));
		settle(&mut p);
		assert_eq!(style(&p, "ask", Property::BackdropFilter), none, "{role}");
		assert_ne!(style(&p, "ask", Property::BoxShadow), ring, "{role}: its own edge");
	}
}

fn menu(p: &Pane) -> ComposerMenu {
	let surface = p.screen.surfaces().live().expect("live");
	p.view.composer_menu(surface).expect("a composer")
}

fn run_row(p: &mut Pane, act: &ComposerAct) -> bool {
	let surface = p.screen.surfaces().live().expect("live");
	p.view.run_composer_row(surface, act)
}

/// What the program hides is not listed, alone or within what holds it, and a
/// row listed before does nothing once it is.
#[test]
fn plus_leaves_out_what_the_program_hides() {
	let mut p = full("");
	let before = menu(&p);
	let git = before.git.and_then(|row| row.act).expect("git acts");
	p.frame(json!([
		["set", "plan", {"hidden": true}],
		["set", "cost", {"hidden": true}],
		["set", "ctx", {"hidden": true}],
		["set", "fx", {"hidden": true}],
	]));
	settle(&mut p);
	let some = menu(&p);
	assert!(some.rows.is_empty() && some.effort.is_none(), "{:?}", some.rows);
	assert!(some.git.is_some());
	p.frame(json!([["set", "extras", {"hidden": true}]]));
	settle(&mut p);
	assert!(menu(&p).git.is_none(), "hidden with its strip");
	p.events();
	assert!(!run_row(&mut p, &git));
	p.sync();
	assert!(p.events().is_empty());
}

/// A mode drawn as a button acts from + only while the button itself would.
#[test]
fn a_disabled_or_busy_button_does_nothing_from_plus() {
	let mut p = full("");
	p.frame(json!([["add", "mode", "bar", null, {"id": "mode", "k": "button", "p": {
		"role": "omp.composer.mode", "text": "Fast", "actions": {"click": "mode.fast"}}}]]));
	settle(&mut p);
	let row = |p: &Pane| {
		menu(p)
			.rows
			.into_iter()
			.find(|r| r.label == "Fast")
			.expect("the mode")
	};
	let act = row(&p).act.expect("acts");
	for state in ["disabled", "busy"] {
		p.frame(json!([["set", "mode", {state: true}]]));
		settle(&mut p);
		assert_eq!(row(&p).act, None, "{state}");
		p.events();
		assert!(!run_row(&mut p, &act), "{state} since it was listed");
		p.sync();
		assert!(p.events().is_empty(), "{state}");
		p.frame(json!([["set", "mode", {state: null}]]));
		settle(&mut p);
	}
	assert!(run_row(&mut p, &act));
	p.sync();
	assert!(sent(&p.events(), "mode", "mode.fast"));
}

/// An action the program withdrew since + listed it does not run, as a tap on
/// the item itself no longer does.
#[test]
fn an_action_withdrawn_since_plus_listed_it_does_nothing() {
	let mut p = full("");
	p.frame(json!([["add", "mode", "bar", null, {"id": "mode", "k": "row", "p": {
		"role": "omp.composer.mode", "actions": {"click": "mode.fast"}}, "c": [
		{"id": "mode.name", "k": "text", "p": {"text": "Fast"}}]}]]));
	settle(&mut p);
	let listed = menu(&p);
	let row = |label: &str| {
		let row = listed.rows.iter().find(|r| r.label == label).expect(label);
		row.act.clone().expect("acts")
	};
	let (mode, mark) = (row("Fast"), row("Compacts on send"));
	let level = listed.effort.expect("a level").levels[0].1.clone();
	p.frame(json!([
		["set", "mode", {"actions": null}],
		["set", "ctx", {"marks": null}],
		["set", "fx", {"actions": null}],
	]));
	settle(&mut p);
	p.events();
	for act in [&mode, &mark, &level] {
		assert!(!run_row(&mut p, act), "{act:?}");
	}
	p.sync();
	assert!(p.events().is_empty());
}

#[test]
fn plus_lists_what_the_row_has_no_room_for() {
	let mut p = full("");
	let surface = p.screen.surfaces().live().expect("live");
	let menu = p.view.composer_menu(surface).expect("a composer");
	let labels: Vec<&str> = menu.rows.iter().map(|r| r.label.as_str()).collect();
	assert_eq!(labels, ["Context", "Compacts on send", "Plan", "Session cost $0.24"]);
	assert_eq!(menu.rows[0].value, "60% / 200K");
	assert_eq!(menu.git.as_ref().map(|r| r.label.as_str()), Some("main *1"));
	let effort = menu.effort.expect("a level");
	assert_eq!(effort.level, "high");
	let (level, off) = &effort.levels[0];
	assert_eq!((level.as_str(), effort.levels.len()), ("off", 2));
	p.events();
	assert!(run_row(&mut p, off));
	assert!(run_row(&mut p, menu.rows[1].act.as_ref().expect("cancels")));
	p.sync();
	assert_eq!(p.events(), [
		json!({"ev": "action", "id": "fx", "act": "thinking.set", "value": "off", "sf": "s1"}),
		json!({"ev": "action", "id": "ctx", "act": "compaction.cancel", "sf": "s1"}),
	]);
}

/// The parts that leave the row are listed in any shape, not only omp's: a
/// level that is a text or the glyph itself, a rate without a number, extras
/// without facts in them.
#[test]
fn plus_lists_parts_that_are_not_shaped_like_omps() {
	let mut p = full("");
	p.frame(json!([
		["del", "fx"], ["del", "extras"], ["del", "cost"], ["del", "ctx"],
		["add", "level", "bar", null, {"id": "level", "k": "text", "p": {
			"composerPart": "effort", "text": "Careful", "actions": {"click": "careful"}}}],
		["add", "rate", "bar", null, {"id": "rate", "k": "text", "p": {
			"composerPart": "rate", "text": "42 tok/s", "actions": {"click": "speed"}}}],
		["add", "facts", "bar", null, {"id": "facts", "k": "text", "p": {
			"composerPart": "extras", "text": "Read only", "actions": {"click": "access"}}}],
	]));
	settle(&mut p);
	let listed = menu(&p);
	assert!(listed.effort.is_none());
	for (id, label, act) in [
		("level", "Careful", "careful"),
		("rate", "42 tok/s", "speed"),
		("facts", "Read only", "access"),
	] {
		assert!(!shows(&p, p.el(id).expect(id)), "{id} left the row");
		let row = listed.rows.iter().find(|r| r.label == label).expect(label);
		p.events();
		assert!(run_row(&mut p, row.act.as_ref().expect("acts")), "{id}");
		p.sync();
		assert!(sent(&p.events(), id, act), "{id}");
	}
	assert_eq!(listed.rows.len(), 3, "{:?}", listed.rows);

	p.frame(json!([["del", "level"], ["add", "fx", "bar", null, {"id": "fx", "k": "effort", "p": {
		"composerPart": "effort", "level": "high", "actions": {"click": "cycle"}}}]]));
	settle(&mut p);
	let listed = menu(&p);
	let effort = listed.effort.expect("the level");
	assert_eq!((effort.level.as_str(), listed.rows.len()), ("high", 2), "listed once");
	p.events();
	assert!(run_row(&mut p, effort.step.as_ref().expect("steps")));
	p.sync();
	assert!(sent(&p.events(), "fx", "cycle"));
}

/// An ACP agent's spending has a title without the amount.
#[test]
fn plus_shows_the_amount_beside_a_title_that_leaves_it_out() {
	let mut p = full("");
	p.frame(json!([["set", "cost", {"title": "Session cost"}]]));
	settle(&mut p);
	let surface = p.screen.surfaces().live().expect("live");
	let menu = p.view.composer_menu(surface).expect("a composer");
	let cost = menu.rows.last().expect("the spending");
	assert_eq!((cost.label.as_str(), cost.value.as_str()), ("Session cost", "$0.24"));
}

#[test]
fn every_chat_style_has_the_phones_one_composer_and_a_desktop_none_of_it() {
	for chat in [Chat::Reader, Chat::Spine, Chat::Console] {
		let mut p = full("one");
		p.chat = chat;
		settle(&mut p);
		assert_eq!(
			p.app
				.ui
				.query_all(".sf-dock.sf-chat-reader")
				.expect("selector")
				.len(),
			1
		);

		let mut desk = Pane::new();
		desk.chat = chat;
		fill(&mut desk, "one");
		work(&mut desk);
		assert!(find(&desk, ".sf-ctx, .sf-send, .sf-blank, .sf-steers").is_none());
		let docks = desk
			.app
			.ui
			.query_all(".sf-dock.sf-chat-reader")
			.expect("selector");
		assert_eq!(docks.len(), usize::from(chat == Chat::Reader), "its own style's dock");
	}
}
