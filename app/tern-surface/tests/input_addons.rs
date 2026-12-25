//! `input` addons: the clear ×, the stepper, attached buttons and a secret
//! field's eye send what they say (or flip locally), and nothing on a
//! surface that does not listen.

use serde_json::{Value, json};
use stencil_ui::NodeId;
use tern_surface::Output;

use crate::support::{Pane, apc};

/// A pane drawing `fields` (input nodes) in a `main` column.
fn pane_with(fields: Value) -> Pane {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": fields}]]));
	pane.sync();
	pane
}

/// The elements with class `class` inside node `id`'s element, in document
/// order.
fn parts(pane: &Pane, id: &str, class: &str) -> Vec<NodeId> {
	let ui = &pane.app.ui;
	let mut stack = vec![pane.el(id).expect("field drawn")];
	let mut found = Vec::new();
	while let Some(n) = stack.pop() {
		if ui.has_class(n, class) {
			found.push(n);
		}
		stack.extend(ui.children(n).iter().rev().copied());
	}
	found
}

/// The one element with class `class` inside node `id`'s element.
fn part(pane: &Pane, id: &str, class: &str) -> NodeId {
	let found = parts(pane, id, class);
	assert_eq!(found.len(), 1, "one .{class} in {id}");
	found[0]
}

/// The text field `id` draws (its dots while secret).
fn drawn(pane: &Pane, id: &str) -> String {
	pane.app.ui.text_content(part(pane, id, "sf-ed-text"))
}

/// The action event `act` on node `id` of surface `s1`.
fn action(id: &str, act: &str) -> Output {
	Output::Event(json!({"ev": "action", "id": id, "act": act, "sf": "s1"}))
}

#[test]
fn clear_sends_its_action_without_asking_for_the_keys() {
	let mut pane = pane_with(json!([
		{"id": "q", "k": "input", "p": {"text": "alice", "cursor": 5, "icon": "search", "clear": true}},
	]));
	pane.click(part(&pane, "q", "sf-in-x"));
	pane.sync();
	// The field has no focus, yet a press of its × asks for none: it is
	// the button's alone.
	assert_eq!(pane.view.take(), [action("q", "clear")]);
	// The rest of the field still asks for the keys.
	pane.click(part(&pane, "q", "sf-in-ic"));
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Event(json!({"ev": "focus", "id": "q", "sf": "s1"}))]);
}

#[test]
fn the_stepper_sends_inc_and_dec_unless_the_field_is_readonly() {
	let mut pane = pane_with(json!([
		{"id": "n", "k": "input", "p": {"text": "4096", "stepper": true, "unit": "bytes"}},
		{"id": "ro", "k": "input", "p": {"text": "8", "stepper": true, "readonly": true}},
	]));
	let steps = parts(&pane, "n", "sf-in-stepb");
	let [up, down] = steps[..] else {
		panic!("two stepper buttons");
	};
	pane.click(up);
	pane.click(down);
	pane.sync();
	assert_eq!(pane.view.take(), [action("n", "inc"), action("n", "dec")]);
	for b in parts(&pane, "ro", "sf-in-stepb") {
		pane.click(b);
	}
	pane.sync();
	assert_eq!(pane.view.take(), []);
}

#[test]
fn buttons_send_their_act_and_copy_copies_the_text() {
	let mut pane = pane_with(json!([
		{"id": "ask", "k": "input", "p": {"text": "hi", "buttons": [
			{"act": "attach", "icon": "plus", "title": "Attach", "disabled": true},
			{"act": "send", "text": "Send", "variant": "primary"},
		]}},
		{"id": "key", "k": "input", "p": {"text": "sk-123", "buttons": [{"act": "copy", "icon": "copy"}]}},
	]));
	let attach = part(&pane, "ask", "sf-in-seg");
	let send = part(&pane, "ask", "sf-in-btn");
	pane.click(attach);
	pane.click(send);
	pane.sync();
	assert_eq!(pane.view.take(), [action("ask", "send")], "a disabled button sends nothing");
	pane.click(part(&pane, "key", "sf-in-seg"));
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Copy { text: "sk-123".into(), node: Some("key".into()) }]);
}

#[test]
fn masking_or_revealing_a_secret_ends_a_word_drag() {
	for reveal in [true, false] {
		let mut pane = pane_with(json!([
			{"id": "pw", "k": "input", "p": {
				"text": "alpha beta gamma", "cursor": 8, "secret": true, "reveal": reveal
			}},
		]));
		pane.frame(json!([["focus", "pw"]]));
		pane.sync();
		let caret = pane.app.ui.rect(part(&pane, "pw", "sf-caret")).raw();
		let at = (caret.x - 2.0, caret.center().y);
		pane.press(at.into(), 2);
		assert!(!pane.selected("pw").is_empty());

		pane.frame(json!([["set", "pw", {"reveal": !reveal}]]));
		pane.sync();
		let flow = pane.app.ui.rect(part(&pane, "pw", "sf-ed-text")).raw();
		let start = (flow.x + 1.0, flow.center().y);
		pane.move_to(start.into());
		assert_eq!(pane.selected("pw"), "", "drag after reveal: {}", !reveal);
		pane.release(start.into());
		assert_eq!(pane.selected("pw"), "");
	}
}

#[test]
fn a_secret_shows_dots_until_its_eye_reveals_it_locally() {
	let mut pane = pane_with(json!([
		{"id": "pw", "k": "input", "p": {"key": "pw", "text": "hunter2", "cursor": 7, "secret": true}},
	]));
	assert_eq!(drawn(&pane, "pw"), "•••••••");
	// The eye flips at once and tells the program nothing.
	pane.click(part(&pane, "pw", "sf-in-eye"));
	assert_eq!(drawn(&pane, "pw"), "hunter2");
	pane.sync();
	assert_eq!(pane.view.take(), []);
	// New text keeps the choice, as does a rebuild under the same key.
	pane.frame(json!([["set", "pw", {"text": "hunter22", "cursor": 8}]]));
	pane.sync();
	assert_eq!(drawn(&pane, "pw"), "hunter22");
	pane.frame(json!([["del", "pw"], ["add", "pw2", "main", null,
		{"id": "pw2", "k": "input", "p": {"key": "pw", "text": "hunter22", "secret": true}}]]));
	pane.sync();
	assert_eq!(drawn(&pane, "pw2"), "hunter22");
	// A change of `reveal` wins over the eye.
	pane.frame(json!([["set", "pw2", {"reveal": true}]]));
	pane.sync();
	assert_eq!(drawn(&pane, "pw2"), "hunter22");
	pane.frame(json!([["set", "pw2", {"reveal": false}]]));
	pane.sync();
	assert_eq!(drawn(&pane, "pw2"), "••••••••");
	// Offsets stay the text's: a dot per UTF-16 unit.
	pane.frame(json!([["set", "pw2", {"text": "pä😀"}]]));
	pane.sync();
	assert_eq!(drawn(&pane, "pw2"), "••••");
}

#[test]
fn addons_of_a_closed_surface_send_nothing_and_do_not_flip() {
	let mut pane = pane_with(json!([
		{"id": "pw", "k": "input", "p": {"text": "hunter2", "secret": true, "clear": true,
			"stepper": true, "buttons": [{"act": "send", "text": "Send", "variant": "primary"}]}},
	]));
	pane
		.screen
		.feed(&apc("x", &json!({"id": "s1", "keep": true})));
	assert!(pane.screen.surfaces().live().is_none(), "closed");
	pane.sync();
	pane.click(part(&pane, "pw", "sf-in-eye"));
	pane.click(part(&pane, "pw", "sf-in-x"));
	pane.click(part(&pane, "pw", "sf-in-btn"));
	for b in parts(&pane, "pw", "sf-in-stepb") {
		pane.click(b);
	}
	pane.sync();
	assert_eq!(drawn(&pane, "pw"), "•••••••");
	assert!(
		!pane
			.view
			.take()
			.iter()
			.any(|o| matches!(o, Output::Event(_) | Output::Copy { .. })),
		"inert"
	);
}
