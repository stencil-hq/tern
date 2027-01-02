//! An `md` node's action on a selection in its text (`selection_action`):
//! when its badge shows, where it stands and what a click tells the program.

use serde_json::{Value, json};
use stencil_math::Vec2;
use stencil_ui::{
	Modifiers, NodeId, NodeKind, Pointer, PointerButton, TextPos,
	css::{Keyword, Property},
	gfx::Rect,
};
use tern_surface::Chat;

use crate::support::Pane;

/// Longer than a selection holds still before its badge shows (ms).
const STILL: f64 = 400.0;

/// An `md` node offering `expand`.
fn offering(id: &str, text: &str) -> Value {
	json!({"id": id, "k": "md", "p": {
		"text": text,
		"selection_action": {"act": "expand", "label": "Expand", "icon": "sparkles"},
	}})
}

fn showing(nodes: &[Value]) -> Pane {
	let mut pane = Pane::new();
	pane.main(nodes);
	pane
}

/// The badges in sight.
fn badges(pane: &Pane) -> Vec<NodeId> {
	let ui = &pane.app.ui;
	let mut drawn = ui.query_all(".sf-select-act").expect("selector");
	drawn.retain(|&b| {
		!ui.node(b)
			.style()
			.computed
			.is(Property::Visibility, Keyword::Hidden)
	});
	drawn
}

/// The boxes of all the text drawn in `main` but the badge's.
fn all_text(pane: &Pane) -> Vec<Rect> {
	let ui = &pane.app.ui;
	let mut stack = ui.query_all(".sf-main > :not(.sf-deco)").expect("selector");
	let mut out = Vec::new();
	while let Some(n) = stack.pop() {
		let node = ui.node(n);
		if let NodeKind::Text(t) = &node.kind {
			out.extend(ui.text_rects(TextPos::new(ui, n, 0), TextPos::new(ui, n, t.len())));
		}
		stack.extend(&node.children);
	}
	out
}

/// The one badge's box, which no text reaches into.
fn clear_badge(pane: &mut Pane) -> Rect {
	let badge = badge_box(pane);
	// Boxes of adjoining lines meet but for rounding.
	let inner = badge.outset(-0.25);
	for text in all_text(pane) {
		assert!(!overlap(inner, text), "{badge:?} covers {text:?}");
	}
	badge
}

/// The boxes of the first `words` drawn in node `id`, which lie in one text
/// node.
fn boxes(pane: &Pane, id: &str, words: &str) -> Vec<Rect> {
	let ui = &pane.app.ui;
	let mut stack = vec![pane.el(id).expect("drawn")];
	while let Some(n) = stack.pop() {
		let node = ui.node(n);
		if let NodeKind::Text(t) = &node.kind
			&& let Some(at) = t.find(words)
		{
			let to = at + words.len();
			return ui
				.text_rects(TextPos::new(ui, n, at), TextPos::new(ui, n, to))
				.into_vec();
		}
		stack.extend(node.children.iter().rev());
	}
	panic!("no {words:?} drawn in {id}");
}

/// Where a drag over `words` of node `id` starts and ends.
fn ends(pane: &Pane, id: &str, words: &str) -> (Vec2, Vec2) {
	let boxes = boxes(pane, id, words);
	let (first, last) = (boxes[0], boxes[boxes.len() - 1]);
	(Vec2::new(first.x + 0.5, first.center().y), Vec2::new(last.right() - 0.5, last.center().y))
}

fn drag(pane: &mut Pane, from: Vec2, to: Vec2) {
	pane.press(from, 1);
	pane.move_to(to);
	pane.release(to);
	pane.sync();
}

/// Lets `ms` pass, running the timers due.
fn wait(pane: &mut Pane, ms: f64) {
	pane.pass(ms);
	pane.app.ui.run_callbacks();
	pane.sync();
}

/// Drags over `words` of node `id` and waits for its badge.
fn select(pane: &mut Pane, id: &str, words: &str) {
	let (from, to) = ends(pane, id, words);
	drag(pane, from, to);
	wait(pane, STILL);
}

/// Clicks the one badge and returns the events that sent.
fn take(pane: &mut Pane) -> Vec<Value> {
	pane.events();
	let badge = badges(pane)[0];
	let at = pane.app.ui.rect(badge).raw().center();
	pane.move_to(at);
	pane.press(at, 1);
	pane.release(at);
	pane.sync();
	pane.events()
}

/// The event a click sends for bytes `from..to` of node `id`, read `text`.
fn event(id: &str, text: &str, from: usize, to: usize) -> Value {
	json!({"ev": "action", "sf": "s1", "id": id, "act": "expand",
		"value": {"text": text, "from": from, "to": to}})
}

#[test]
fn a_badge_shows_once_the_gesture_is_over_and_only_where_offered() {
	let text = "One two three four five";
	let mut p =
		showing(&[json!({"id": "plain", "k": "md", "p": {"text": text}}), offering("m", text)]);
	let (from, to) = ends(&p, "m", "two three");
	p.press(from, 1);
	p.move_to(to);
	p.sync();
	wait(&mut p, STILL);
	assert!(badges(&p).is_empty(), "the drag goes on, held still");
	p.release(to);
	p.sync();
	assert_eq!(badges(&p).len(), 1);
	let badge = badges(&p)[0];
	let ui = &p.app.ui;
	let named = |name: &str| {
		ui.attr(badge, name)
			.and_then(|v| v.text().map(|v| v.into_owned()))
	};
	assert_eq!(named("aria-label").as_deref(), Some("Expand"));
	assert_eq!(named("title").as_deref(), Some("Expand"));

	// A node without the prop.
	select(&mut p, "plain", "two three");
	assert!(badges(&p).is_empty());
	assert!(!stencil_ui::input::selection_text(&p.app.ui).is_empty());
}

#[test]
fn a_badge_waits_for_a_double_click_to_hold_still() {
	let mut p = showing(&[offering("m", "One two three")]);
	let at = boxes(&p, "m", "two")[0].center();
	for clicks in 1..=2 {
		p.press(at, clicks);
		p.release(at);
		p.sync();
	}
	wait(&mut p, 100.0);
	assert!(badges(&p).is_empty(), "a third click may follow");
	wait(&mut p, STILL);
	assert_eq!(take(&mut p), [event("m", "two", 4, 7)]);
}

#[test]
fn a_click_sends_the_selection_once_and_the_badge_stays_away() {
	let mut p = showing(&[offering("m", "Say **hello** to [the hello](https://a.test) now.")]);
	select(&mut p, "m", "the hello");
	let want = event("m", "the hello", 18, 27);
	assert_eq!(take(&mut p), std::slice::from_ref(&want));
	assert_eq!(stencil_ui::input::selection_text(&p.app.ui), "the hello", "still selected");
	wait(&mut p, STILL);
	wait(&mut p, STILL);
	assert!(badges(&p).is_empty(), "not again for the same selection");
	assert!(p.events().is_empty());
	// Selected anew, it is offered anew.
	let at = boxes(&p, "m", "now")[0].center();
	drag(&mut p, at, at);
	select(&mut p, "m", "the hello");
	assert_eq!(take(&mut p), [want]);
}

#[test]
fn clearing_or_changing_the_selection_hides_the_badge_and_sends_nothing() {
	let mut p = showing(&[offering("m", "One two three four five")]);
	select(&mut p, "m", "two");
	p.events();
	let at = boxes(&p, "m", "five")[0].center();
	p.press(at, 1);
	p.release(at);
	p.sync();
	assert!(badges(&p).is_empty(), "cleared");
	assert!(p.events().is_empty());

	select(&mut p, "m", "two");
	// ⇧-click extends the selection without a drag.
	let to = ends(&p, "m", "four").1;
	let mods = Modifiers { shift: true, ..Modifiers::default() };
	for down in [true, false] {
		let (x, y, button, pointer) = (to.x, to.y, PointerButton::Primary, Pointer::default());
		p.app.ui.handle_input(if down {
			stencil_ui::InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods }
		} else {
			stencil_ui::InputEvent::PointerUp { x, y, button, pointer, mods }
		});
	}
	p.sync();
	assert!(badges(&p).is_empty(), "changed");
	wait(&mut p, STILL);
	assert_eq!(take(&mut p), [event("m", "two three four", 4, 18)]);
}

#[test]
fn a_badge_goes_with_its_prop_and_its_node() {
	let text = "One two three";
	let mut p = showing(&[offering("m", text), json!({"id": "t", "k": "text", "p": {"text": "x"}})]);
	select(&mut p, "m", "two");
	p.frame(json!([["set", "m", {"selection_action": null}]]));
	p.sync();
	p.sync();
	assert!(badges(&p).is_empty(), "no longer offered");

	let mut p = showing(&[offering("m", text), json!({"id": "t", "k": "text", "p": {"text": "x"}})]);
	select(&mut p, "m", "two");
	assert_eq!(badges(&p).len(), 1);
	p.frame(json!([["del", "m"]]));
	p.sync();
	p.sync();
	assert!(badges(&p).is_empty(), "its node is gone");
}

#[test]
fn offsets_count_bytes_and_tell_repeated_sentences_apart() {
	let text = "Árvíztűrő **😀 tükör** fúró.\n\nUgyanaz a mondat.\n\nUgyanaz a mondat.";
	let mut p = showing(&[offering("m", text)]);
	select(&mut p, "m", "😀 tükör");
	let from = text.find('😀').expect("there");
	let want = event("m", "😀 tükör", from, from + "😀 tükör".len());
	assert_eq!(take(&mut p), [want]);

	// The second of two paragraphs reading the same.
	let line = boxes(&p, "m", "Ugyanaz a mondat.")[0];
	let all = p.app.ui.query_all(".sf-md p").expect("selector");
	let step = p.app.ui.rect(all[2]).raw().y - p.app.ui.rect(all[1]).raw().y;
	let y = line.center().y + step;
	drag(&mut p, Vec2::new(line.x + 0.5, y), Vec2::new(line.right() - 0.5, y));
	wait(&mut p, STILL);
	let from = text.rfind("Ugyanaz").expect("there");
	assert_eq!(take(&mut p), [event("m", "Ugyanaz a mondat.", from, text.len())]);
}

#[test]
fn a_selection_over_several_nodes_acts_on_the_last_one_offering() {
	let mut p = showing(&[
		offering("a", "First thought here"),
		offering("b", "Second thought here"),
		json!({"id": "c", "k": "md", "p": {"text": "Third thought here"}}),
	]);
	let from = ends(&p, "a", "thought").0;
	let to = ends(&p, "c", "Third").1;
	drag(&mut p, from, to);
	wait(&mut p, STILL);
	assert_eq!(take(&mut p), [event("b", "Second thought here", 0, 19)]);

	// Ending inside it, dragged upwards: the part up to there.
	let from = ends(&p, "b", "Second").1;
	let to = ends(&p, "a", "thought").0;
	drag(&mut p, from, to);
	wait(&mut p, STILL);
	assert_eq!(take(&mut p), [event("b", "Second", 0, 6)]);
}

#[test]
fn code_and_tables_send_what_they_show_and_its_source() {
	let text = "Run\n\n```sh\necho one\necho two\n```\n\n| a | b |\n|---|---|\n| left | right |\n";
	let mut p = showing(&[offering("m", text)]);
	let from = ends(&p, "m", "Run").0;
	let to = ends(&p, "m", "left").1;
	drag(&mut p, from, to);
	wait(&mut p, STILL);
	let sent = take(&mut p);
	assert_eq!(sent.len(), 1);
	let value = &sent[0]["value"];
	assert_eq!(value["from"], 0);
	assert_eq!(value["to"], text.find("left").expect("there") + 4);
	let shown = stencil_ui::input::selection_text(&p.app.ui);
	assert_eq!(value["text"], shown.as_str(), "as a copy reads it");
	assert!(shown.contains("echo one\necho two"), "{shown:?}");
}

#[test]
fn a_badge_never_covers_text_and_stays_near_and_in_the_pane() {
	let sentence = "Alpha beta gamma, a longer delta epsilon, **zeta eta** theta iota with \
	                `kappa` lambda and [mu nu](https://a.test) xi omicron internationally";
	let text = format!("{sentence}, {sentence}, {sentence}.");
	let mut missing = Vec::new();
	let mut tried = 0;
	for chat in [Chat::Reader, Chat::Console] {
		for width in [240.0, 290.0, 480.0, 800.0] {
			let mut p = Pane::new();
			p.chat = chat;
			p.app.ui.set_viewport(width, 600.0, 1.0);
			p.main(&[offering("m", &format!("{text}\n\n{text}\n\n{text}"))]);
			// Every word of the paragraph in the middle.
			let paragraph = p.app.ui.query_all(".sf-md p").expect("selector")[1];
			let mut stack = vec![paragraph];
			let mut words = Vec::new();
			while let Some(n) = stack.pop() {
				let node = p.app.ui.node(n);
				if let NodeKind::Text(t) = &node.kind {
					let mut at = 0;
					for word in t.split_inclusive(' ') {
						let end = at + word.trim_end().len();
						if end > at {
							words.push((TextPos::new(&p.app.ui, n, at), TextPos::new(&p.app.ui, n, end)));
						}
						at += word.len();
					}
				}
				stack.extend(node.children.iter().rev());
			}
			for (from, to) in words {
				let lines = p.app.ui.text_rects(from, to);
				let (first, end) = (lines[0], lines[lines.len() - 1]);
				drag(
					&mut p,
					Vec2::new(first.x + 0.5, first.center().y),
					Vec2::new(end.right() - 0.5, end.center().y),
				);
				wait(&mut p, STILL);
				tried += 1;
				if badges(&p).is_empty() {
					missing.push((chat, width, end));
					continue;
				}
				let badge = clear_badge(&mut p);
				assert!(badge.x >= 0.0 && badge.right() <= width, "{badge:?} in {width}");
				let away = (badge.center().y - end.center().y).abs();
				assert!(away <= 5.5 * end.h, "{badge:?} near {end:?}");
			}
		}
	}
	assert!(missing.is_empty(), "no place: {missing:?}");

	// Nothing follows on the line: beside it.
	let mut p = showing(&[offering("m", "One two three")]);
	select(&mut p, "m", "three");
	let end = boxes(&p, "m", "three")[0];
	let badge = clear_badge(&mut p);
	assert!(badge.x > end.right() && badge.x < end.right() + 10.0, "{badge:?} by {end:?}");
	assert!((badge.center().y - end.center().y).abs() < 1.0, "{badge:?} by {end:?}");
}

#[test]
fn a_badge_in_a_wrapped_paragraph_scrolled_to_the_top_covers_nothing() {
	let words = (0..200)
		.map(|i| format!("word{i}"))
		.collect::<Vec<_>>()
		.join(" ");
	let mut p = Pane::new();
	p.app.ui.set_viewport(330.0, 600.0, 1.0);
	p.main(&[offering("m", &words)]);
	p.clip(200.0);
	let line = boxes(&p, "m", "word100")[0];
	p.scroll_to(line.y);
	p.sync();
	select(&mut p, "m", "word100");
	let host = p.app.ui.rect(p.host).raw();
	let end = boxes(&p, "m", "word100")[0];
	assert!((end.y - host.y).abs() < 2.0, "at the top: {end:?} in {host:?}");
	let badge = clear_badge(&mut p);
	assert!(badge.y >= host.y - 0.5 && badge.bottom() <= host.y + 200.0, "in sight: {badge:?}");
}

#[test]
fn a_badge_with_no_clear_place_shows_once_there_is_one() {
	let mut p = Pane::new();
	// Every line runs the whole width, with no margin.
	p.app
		.ui
		.add_sheet("full.css", ".sf-main { padding: 0 !important }");
	p.app.ui.set_viewport(300.0, 600.0, 1.0);
	p.main(&[offering("m", &format!("{0}x{0}", "m".repeat(600)))]);
	select(&mut p, "m", "x");
	assert!(badges(&p).is_empty(), "nowhere to stand");
	p.app
		.ui
		.add_sheet("room.css", ".sf-main { padding: 0 60px 0 0 !important }");
	p.sync();
	p.sync();
	clear_badge(&mut p);
}

#[test]
fn text_streaming_in_below_keeps_the_badge_and_its_range() {
	let mut p = showing(&[offering("m", "First paragraph.\n\nSecond")]);
	select(&mut p, "m", "First paragraph.");
	let badge = badges(&p)[0];
	p.app.ui.focus(badge);
	p.frame(json!([["append", "m", " one goes on\n\nThird"]]));
	p.sync();
	wait(&mut p, STILL);
	assert_eq!(badges(&p), [badge], "the same badge");
	let focused = p
		.app
		.ui
		.query_all(".sf-select-act:focus")
		.expect("selector");
	assert_eq!(focused, [badge], "still focused");
	assert_eq!(take(&mut p), [event("m", "First paragraph.", 0, 16)]);
}

#[test]
fn an_action_without_a_name_or_label_is_none_and_one_without_an_icon_says_its_label() {
	let node = |action: Value| json!({"id": "m", "k": "md", "p": {"text": "One two three", "selection_action": action}});
	for bad in [
		json!({"act": "expand"}),
		json!({"act": "", "label": "Expand"}),
		json!({"act": "a=b", "label": "Expand"}),
		json!({"act": "expand", "label": "  "}),
		json!("expand"),
	] {
		let mut p = showing(&[node(bad.clone())]);
		select(&mut p, "m", "two");
		assert!(badges(&p).is_empty(), "{bad}");
	}
	let mut p = showing(&[node(json!({"act": "expand", "label": "Expand", "icon": "no-such"}))]);
	select(&mut p, "m", "two");
	assert_eq!(p.app.ui.text_content(badges(&p)[0]), "Expand");
}

#[test]
fn a_finger_selection_offers_the_action_once_the_finger_lifts() {
	let mut p = showing(&[offering("m", "One two three four")]);
	let at = boxes(&p, "m", "two")[0].center();
	p.hold_at(at);
	p.sync();
	wait(&mut p, STILL);
	assert!(badges(&p).is_empty(), "the finger is down");
	p.lift(at);
	p.sync();
	wait(&mut p, STILL);
	let badge = badges(&p)[0];
	let at = p.app.ui.rect(badge).raw().center();
	p.events();
	p.tap_at(at);
	p.sync();
	assert_eq!(p.events(), [event("m", "two", 4, 7)]);
}

#[test]
fn setting_and_clearing_notes_leaves_the_badge() {
	let mut p = showing(&[offering("m", "One two three")]);
	select(&mut p, "m", "two");
	let note = tern_surface::notes::Note { id: "n".into(), ..Default::default() };
	for notes in [vec![note], Vec::new()] {
		p.view.set_notes(&mut p.app.ui, notes);
		p.sync();
		assert_eq!(badges(&p).len(), 1);
	}
	p.app.ui.clear_selection();
	p.sync();
	assert!(
		p.app
			.ui
			.query_all(".sf-notes")
			.expect("selector")
			.is_empty()
	);
}

/// `n` paragraphs, each a line shorter than the one after it.
fn staggered(n: usize) -> String {
	(0..n)
		.map(|i| format!("Number {i}\n\nA longer paragraph {i} here"))
		.collect::<Vec<_>>()
		.join("\n\n")
}

#[test]
fn an_action_gained_later_shows_on_the_standing_selection_unless_its_ran() {
	let action = json!({"selection_action": {"act": "expand", "label": "Expand"}});
	let plain = json!({"id": "b", "k": "md", "p": {"text": "Second thought here"}});
	let mut p = showing(&[offering("a", "First thought here"), plain]);
	select(&mut p, "b", "Second");
	wait(&mut p, STILL);
	assert!(badges(&p).is_empty(), "not offered there");
	p.frame(json!([["set", "b", action]]));
	p.sync();
	p.sync();
	assert_eq!(take(&mut p), [event("b", "Second", 0, 6)]);

	// Its action ran: offered anew, by it or another, it stays away.
	p.frame(json!([["set", "b", {"selection_action": null}]]));
	p.sync();
	p.frame(json!([["set", "b", action]]));
	p.sync();
	wait(&mut p, STILL);
	assert!(badges(&p).is_empty(), "its action ran");
	p.frame(
		json!([["set", "b", {"selection_action": null}], ["set", "a", {"selection_action": null}]]),
	);
	p.sync();
	p.frame(json!([["set", "b", action]]));
	p.sync();
	wait(&mut p, STILL);
	assert!(badges(&p).is_empty(), "its action ran, nothing offered meanwhile");
}

#[test]
fn a_later_node_that_starts_offering_takes_the_badge_over() {
	let plain = json!({"id": "b", "k": "md", "p": {"text": "Second thought here"}});
	let mut p = showing(&[offering("a", "First thought here"), plain]);
	let (from, to) = (ends(&p, "a", "thought").0, ends(&p, "b", "Second").1);
	drag(&mut p, from, to);
	wait(&mut p, STILL);
	assert_eq!(badges(&p).len(), 1);
	p.frame(json!([["set", "b", {"selection_action": {"act": "expand", "label": "Expand"}}]]));
	p.sync();
	p.sync();
	assert_eq!(take(&mut p), [event("b", "Second", 0, 6)]);
}

#[test]
fn an_action_named_as_a_checkable_menu_entry_reports_no_check() {
	let mut node = offering("m", "One two three");
	node["p"]["actions"] = json!({"menu": [{"id": "expand", "label": "Expand", "checked": false}]});
	let mut p = showing(&[node]);
	select(&mut p, "m", "two");
	assert_eq!(take(&mut p), [event("m", "two", 4, 7)]);
	p.view.menu_chosen("m", None, "expand");
	p.sync();
	assert_eq!(p.events(), [
		json!({"ev": "action", "sf": "s1", "id": "m", "act": "expand", "checked": true})
	]);
}

#[test]
fn the_focused_badge_answers_enter() {
	let mut p = showing(&[offering("m", "One two three")]);
	select(&mut p, "m", "two");
	p.events();
	let badge = badges(&p)[0];
	p.app.ui.focus(badge);
	p.key(stencil_ui::Key::Enter);
	p.sync();
	assert_eq!(p.events(), [event("m", "two", 4, 7)]);
}

/// The box of the one badge.
fn badge_box(pane: &mut Pane) -> Rect {
	let badge = badges(pane)[0];
	pane.app.ui.rect(badge).raw()
}

fn overlap(a: Rect, b: Rect) -> bool {
	a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

#[test]
fn a_shown_badge_stays_in_sight_as_its_line_scrolls_to_the_top() {
	let mut p = showing(&[offering("m", &staggered(20))]);
	p.clip(200.0);
	select(&mut p, "m", "A longer paragraph 2");
	let line = boxes(&p, "m", "A longer paragraph 2")[0];
	let above = clear_badge(&mut p);
	assert!(above.bottom() <= line.y + 1.0, "above the line: {above:?}");
	p.scroll_to(line.y);
	p.sync();
	p.sync();
	let (line, badge) = (boxes(&p, "m", "A longer paragraph 2")[0], clear_badge(&mut p));
	assert!(badge.y >= line.y - 0.5, "in sight: {badge:?} by {line:?}");
	p.scroll_to(0.0);
	p.sync();
	p.sync();
	assert_eq!(badge_box(&mut p), above, "back where it was");
}

#[test]
fn a_surface_whose_program_is_gone_offers_nothing_and_sends_nothing() {
	let close = |p: &mut Pane| {
		p.screen
			.feed(&crate::support::apc("x", &json!({"id": "s1", "keep": true})));
	};
	let mut p = showing(&[offering("m", "One two three four")]);
	select(&mut p, "m", "two");
	close(&mut p);
	p.sync();
	p.sync();
	assert!(badges(&p).is_empty(), "the shown badge goes");
	select(&mut p, "m", "two three");
	assert!(badges(&p).is_empty(), "and none comes");

	// Closed as the click is on its way.
	let mut p = showing(&[offering("m", "One two three four")]);
	select(&mut p, "m", "two");
	p.events();
	let at = badge_box(&mut p).center();
	close(&mut p);
	p.press(at, 1);
	p.release(at);
	p.sync();
	assert!(p.events().is_empty());
}

#[test]
fn a_finger_reaches_the_badge_beside_the_drag_handles() {
	use stencil_ui::SelectionHandles::{Lollipop, Teardrop};
	for look in [Lollipop, Teardrop] {
		// At a line's end, in its middle, and on the first line in sight.
		for (words, scrolled) in [("four", false), ("two", false), ("two", true)] {
			let mut p = showing(&[offering("m", "Before\n\nOne two three four\n\nAfter\n\nmore")]);
			let mut host = *p.app.ui.host_config();
			host.caps.selection_handles = look;
			p.app.ui.set_host_config(host);
			if scrolled {
				p.clip(60.0);
				let top = boxes(&p, "m", words)[0].y;
				p.scroll_to(top);
				p.sync();
			}
			let at = boxes(&p, "m", words)[0].center();
			p.hold_at(at);
			p.lift(at);
			p.sync();
			wait(&mut p, STILL);
			p.sync();
			assert_eq!(p.app.ui.selection_handles().len(), 2, "handles show");
			let badge = badge_box(&mut p);
			for handle in p.app.ui.selection_handles() {
				assert!(!overlap(badge, handle), "{look:?} {words} {scrolled}: {badge:?} {handle:?}");
			}
			if scrolled {
				continue;
			}
			p.events();
			p.tap_at(badge.center());
			p.sync();
			let from = "Before\n\nOne two three four".find(words).expect("there");
			assert_eq!(p.events(), [event("m", words, from, from + words.len())], "{look:?} {words}");
		}
	}
}

#[test]
fn a_badge_keeps_clear_of_a_notes_badge_on_its_line() {
	use tern_surface::notes::{Note, Of, TextRange};
	let mut p = Pane::new();
	// No margin for the note's badge: it follows the words.
	p.app.ui.add_sheet(
		"note.css",
		".sf-region.sf-main { padding: 0 } .sf-main > .sf-md { max-width: none; width: 100% }",
	);
	p.main(&[offering("m", "First\n\nOne two three")]);
	select(&mut p, "m", "three");
	let range = TextRange { node: "m".into(), from: 15, to: 20, of: Of::Source };
	let note = Note {
		id: "n".into(),
		ranges: vec![range],
		badge: Some("Question".into()),
		..Note::default()
	};
	p.view.set_notes(&mut p.app.ui, vec![note]);
	for _ in 0..3 {
		p.sync();
	}
	let notes = p
		.app
		.ui
		.query_all(".sf-note-badge:not(.sf-select-act)")
		.expect("selector");
	let note = p.app.ui.rect(notes[0]).raw();
	let line = boxes(&p, "m", "three")[0];
	assert!(note.x < line.right() + 20.0 && note.y < line.bottom(), "the note's is by the words");
	let badge = badge_box(&mut p);
	assert!(!overlap(badge, note), "{badge:?} over {note:?}");
}

#[test]
fn a_badge_comes_back_with_a_node_scrolled_out_of_the_transcript() {
	let mut nodes = vec![
		json!({"id": "a", "k": "md", "p": {"text": "Alpha words"}}),
		offering("b", "Beta words"),
		json!({"id": "c", "k": "md", "p": {"text": "Gamma words"}}),
	];
	nodes.extend((0..120).map(|i| {
		json!({"id": format!("n{i}"), "k": "md", "p": {"text": format!("Filler number {i}\n\nand more")}})
	}));
	let mut p = showing(&nodes);
	p.clip(300.0);
	p.sync();
	let (from, to) = (ends(&p, "a", "Alpha").0, ends(&p, "c", "Gamma").1);
	drag(&mut p, from, to);
	wait(&mut p, STILL);
	assert_eq!(badges(&p).len(), 1);
	p.scroll_end();
	for _ in 0..4 {
		p.sync();
	}
	assert!(p.el("b").is_none_or(|el| !p.app.ui.is_attached(el)), "unmounted");
	assert!(!stencil_ui::input::selection_text(&p.app.ui).is_empty(), "still selected");
	p.scroll_to(0.0);
	for _ in 0..4 {
		p.sync();
	}
	assert!(p.app.ui.rect(badges(&p)[0]).raw().w > 0.0, "drawn again");
	assert_eq!(take(&mut p), [event("b", "Beta words", 0, 10)]);
}

#[test]
fn a_selection_where_nothing_is_offered_leaves_the_view_at_rest() {
	let mut p = showing(&[json!({"id": "m", "k": "md", "p": {"text": "One two three"}})]);
	p.sync();
	let settled = |p: &Pane| {
		let surfaces = p.screen.surfaces();
		p.view
			.fit_settled(&p.app.ui, surfaces.live().expect("live"))
	};
	assert!(settled(&p));
	let (from, to) = ends(&p, "m", "two");
	p.press(from, 1);
	p.move_to(to);
	p.release(to);
	assert!(settled(&p), "no fit for the selection");
	// The node starts offering: the standing selection has its badge.
	p.frame(json!([["set", "m", {"selection_action": {"act": "expand", "label": "Expand"}}]]));
	p.sync();
	wait(&mut p, STILL);
	assert_eq!(take(&mut p), [event("m", "two", 4, 7)]);
}
