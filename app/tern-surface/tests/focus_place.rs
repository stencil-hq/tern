//! The focused field of a docked sheet stays in sight while layout moves
//! around it: a phone's keyboard shortens the sheet, or the answer grows.
//! Only the user's own scrolling takes it out of sight.

use serde_json::{Value, json};
use stencil_math::Vec2;
use stencil_ui::{NodeId, ScrollBehavior};

use crate::support::Pane;

/// Heights as in a form: 400px of question over a field, and as much after.
const SHEET: &str = "
	[data-id=form] { overflow-y: auto; }
	[data-id=form] > * { flex-shrink: 0; }
	[data-id=question], [data-id=rest] { height: 400px; }
	.sf-input, .sf-editor { font: 14px/20px sans-serif; }
";

/// A phone pane whose dock holds a form `room` px tall with the focused
/// `field` (id `answer`) under a long question.
fn form(field: &Value, room: f32) -> Pane {
	let mut pane = Pane::new();
	pane.phone = true;
	pane.app.ui.set_viewport(390.0, 1200.0, 1.0);
	pane.app.ui.add_sheet("focus-place.css", SHEET);
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "form", "k": "col", "c": [
				{"id": "question", "k": "text", "p": {"text": "What should it keep?"}},
				field,
				{"id": "rest", "k": "text", "p": {"text": "More questions"}},
			]},
		]}],
		["focus", "answer"],
	]));
	pane.sync();
	resize(&mut pane, room);
	pane
}

/// Gives the form `room` px, as the keyboard's height does.
fn resize(pane: &mut Pane, room: f32) {
	let form = pane.el("form").expect("form");
	pane.app.ui.set_style(form, format!("height:{room}px"));
	settle(pane);
}

fn settle(pane: &mut Pane) {
	for _ in 0..3 {
		pane.sync();
	}
}

/// The user scrolls the form to `top`.
fn scroll(pane: &mut Pane, top: f32) {
	let form = pane.el("form").expect("form");
	pane
		.app
		.ui
		.scroll_to(form, 0.0, top, ScrollBehavior::Instant);
	settle(pane);
}

fn offset(pane: &Pane) -> f32 {
	pane.app.ui.node(pane.el("form").expect("form")).scroll.y
}

/// How far `el` reaches past the form's top and bottom edges (px).
fn cut(pane: &Pane, el: NodeId) -> [f32; 2] {
	let view = pane.app.ui.rect_now(pane.el("form").expect("form")).raw();
	let at = pane.app.ui.rect_now(el).raw();
	[(view.y - at.y).max(0.0), (at.bottom() - view.bottom()).max(0.0)]
}

fn assert_whole(pane: &Pane, el: NodeId, case: &str) {
	let [above, below] = cut(pane, el);
	assert!(above < 0.6 && below < 0.6, "{case}: cut by {above}px above, {below}px below");
}

fn caret(pane: &Pane) -> NodeId {
	pane.app.ui.query_all(".sf-caret").expect("selector")[0]
}

/// An editor of `lines` lines, the caret at its end.
fn editor(lines: usize) -> Value {
	let text = vec!["line"; lines].join("\n");
	json!({"id": "answer", "k": "editor", "p": {"text": text, "cursor": text.len()}})
}

#[test]
fn a_sheet_the_keyboard_shortens_keeps_the_focused_field_in_sight() {
	let input = json!({"id": "answer", "k": "input", "p": {"text": "", "cursor": 0}});
	// omp's Other answer, typed in its own row.
	let other = json!({"id": "options", "k": "list", "p": {"selected": "other"}, "c": [
		{"id": "other", "k": "item", "p": {"label": "Other…"}, "c": [input]},
	]});
	for (name, field) in [("input", &input), ("editor", &editor(3)), ("other", &other)] {
		// 1000px holds all of the form: nothing scrolls until it shrinks.
		for room in [1000.0, 600.0] {
			let mut pane = form(field, room);
			let answer = pane.el("answer").expect("answer");
			assert_eq!(offset(&pane), 0.0, "{name}: in sight as it opens");
			for room in [420.0, 200.0, 120.0] {
				resize(&mut pane, room);
				assert_whole(&pane, answer, &format!("{name} in {room}px"));
			}
		}
	}
}

#[test]
fn a_field_taller_than_its_sheet_shows_the_line_typed_in() {
	let mut pane = form(&editor(20), 820.0);
	for room in [300.0, 120.0] {
		resize(&mut pane, room);
		assert_whole(&pane, caret(&pane), &format!("the last line in {room}px"));
	}
	pane.frame(json!([["set", "answer", {"cursor": 0}]]));
	settle(&mut pane);
	assert_whole(&pane, caret(&pane), "the first line, once the caret is there");
}

#[test]
fn an_answer_that_grows_past_the_sheets_end_stays_in_sight() {
	let mut pane = form(&editor(1), 200.0);
	let answer = pane.el("answer").expect("answer");
	for lines in 2..=6 {
		let text = vec!["line"; lines].join("\n");
		pane.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
		settle(&mut pane);
		assert_whole(&pane, answer, &format!("{lines} lines"));
	}
}

#[test]
fn a_field_the_user_scrolled_away_stays_away() {
	let mut pane = form(&editor(3), 300.0);
	// Cut by the sheet's end: no fit takes the scroll back.
	scroll(&mut pane, 130.0);
	let [_, below] = cut(&pane, pane.el("answer").expect("answer"));
	assert!(below > 1.0, "the field is cut");
	pane.frame(json!([["set", "question", {"text": "What should it drop?"}]]));
	settle(&mut pane);
	assert_eq!(offset(&pane), 130.0);
	// Out of sight: nor does the keyboard.
	scroll(&mut pane, 0.0);
	for room in [250.0, 120.0, 300.0] {
		resize(&mut pane, room);
		assert_eq!(offset(&pane), 0.0, "{room}px");
	}
}

#[test]
fn a_sheet_shortened_under_a_press_waits_for_its_release() {
	let mut pane = form(&editor(3), 600.0);
	let at = Vec2::new(40.0, 40.0);
	pane.press(at, 1);
	resize(&mut pane, 200.0);
	assert_eq!(offset(&pane), 0.0, "what is pressed stays under the pointer");
	pane.release(at);
	settle(&mut pane);
	assert_whole(&pane, pane.el("answer").expect("answer"), "released");
}
