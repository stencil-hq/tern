//! `actions.outside`: a press starting outside the node sends its action;
//! one on the node or in the dock's composer, which writes to it, does not.
//! Under a modal overlay only the modal's own nodes hear it.

use serde_json::{Value, json};

use crate::support::Pane;

/// A note with an `outside` action over another block, and a composer in
/// the dock.
fn pane() -> Pane {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "note", "k": "col", "p": {"actions": {"click": "focus", "outside": "blur"}}, "c": [
				{"id": "q", "k": "text", "p": {"text": "how much is left?"}},
			]},
			{"id": "other", "k": "text", "p": {"text": "the chat goes on"}},
		]}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "in", "k": "input", "p": {"text": ""}},
			]},
			{"id": "status", "k": "text", "p": {"text": "Working…"}},
		]}],
	]));
	pane.sync();
	pane.view.take();
	pane
}

/// Clicks node `id` and returns the `act`s of the action events it sent.
fn acts(pane: &mut Pane, id: &str) -> Vec<(String, String)> {
	pane.click_id(id);
	pane
		.events()
		.into_iter()
		.filter(|ev| ev["ev"] == "action")
		.map(|ev: Value| {
			(
				ev["id"].as_str().unwrap_or_default().into(),
				ev["act"].as_str().unwrap_or_default().into(),
			)
		})
		.collect()
}

#[test]
fn a_press_outside_the_node_sends_its_outside_action() {
	let mut p = pane();
	assert_eq!(acts(&mut p, "other"), [("note".into(), "blur".into())]);
	assert_eq!(
		acts(&mut p, "status"),
		[("note".into(), "blur".into())],
		"the dock outside the composer"
	);
}

#[test]
fn a_press_on_the_node_or_in_the_composer_keeps_it() {
	let mut p = pane();
	assert_eq!(acts(&mut p, "q"), [("note".into(), "focus".into())]);
	assert_eq!(acts(&mut p, "in"), []);
}

#[test]
fn a_recordings_presses_elsewhere_send_nothing() {
	let mut p = pane();
	p.view.play_back();
	assert_eq!(acts(&mut p, "other"), []);
	assert_eq!(acts(&mut p, "q"), [("note".into(), "focus".into())], "a click on one does");
	p.view.crash(&mut p.app.ui, "a drawing failure");
	p.sync();
	let reload = p.app.ui.query_all(".sf-crash-reload").expect("selector")[0];
	p.click(reload);
	p.sync();
	assert_eq!(acts(&mut p, "other"), [], "nor once the view is reloaded");
}

#[test]
fn an_independent_field_commits_on_clicking_away_including_the_composer() {
	let mut p = pane();
	p.frame(json!([["add", "field", "main", null, {"id": "field", "k": "editor", "p": {
		"text": "compress first", "actions": {"outside": "save-note"}
	}}]]));
	p.sync();
	p.events();

	assert!(!acts(&mut p, "field").iter().any(|(id, _)| id == "field"));
	let composer = p.el("in").expect("composer field");
	let at = p.middle(composer);
	p.press(at, 1);
	p.sync();
	assert!(sent(&mut p).is_empty(), "do not move the target before release");
	p.release(at);
	p.sync();
	assert_eq!(sent(&mut p), [("field".into(), "save-note".into())]);
}

/// [`pane`] with a modal dialog in the layer: the overlay `dlg` and a
/// `pick` inside its card both have an `outside` action.
fn modal() -> Pane {
	let mut pane = pane();
	pane.frame(json!([
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "dlg", "layer", null, {"id": "dlg", "k": "overlay",
			"p": {"modal": true, "head": "Rename", "actions": {"outside": "cancel"}}, "c": [
			{"id": "msg", "k": "text", "p": {"text": "A new name"}},
			{"id": "pick", "k": "col", "p": {"actions": {"outside": "shut"}}, "c": [
				{"id": "pq", "k": "text", "p": {"text": "Colour"}},
			]},
		]}],
	]));
	pane.sync();
	pane.events();
	pane
}

/// The sorted `(id, act)` of the action events `pane` sent.
fn sent(pane: &mut Pane) -> Vec<(String, String)> {
	let mut acts: Vec<(String, String)> = pane
		.events()
		.into_iter()
		.filter(|ev| ev["ev"] == "action")
		.map(|ev: Value| {
			(
				ev["id"].as_str().unwrap_or_default().into(),
				ev["act"].as_str().unwrap_or_default().into(),
			)
		})
		.collect();
	acts.sort();
	acts
}

#[test]
fn a_press_on_a_modal_backdrop_sends_the_modals_own_outside() {
	let mut p = modal();
	let el = p.el("dlg").expect("drawn");
	let r = p.app.ui.rect(el).raw();
	let at = stencil_math::Vec2::new(r.x + 4.0, r.y + 4.0);
	p.press(at, 1);
	p.release(at);
	p.sync();
	assert_eq!(
		sent(&mut p),
		[("dlg".into(), "cancel".into()), ("pick".into(), "shut".into())],
		"the modal's nodes, not the main or dock rows it covers"
	);
}

#[test]
fn a_press_in_a_modal_card_sends_outside_only_to_its_nodes_it_misses() {
	let mut p = modal();
	p.click_id("msg");
	assert_eq!(sent(&mut p), [("pick".into(), "shut".into())]);
	p.click_id("pq");
	assert_eq!(sent(&mut p), []);
}
