//! A field typed in stays in view of the form or sheet that scrolls around it,
//! or its caret once it no longer fits, as its text grows and as the sheet
//! shrinks (a phone's keyboard); scrolled away, the sheet stays put until the
//! user types on or it shrinks.

use serde_json::json;
use stencil_math::Vec2;
use stencil_ui::{EditCommand, NodeId, ScrollBehavior, css::Property, input::Preedit};
use tern_surface::{EditOp, EditSent, kinds::editing::EXPECT_MS};

use crate::support::Pane;

/// What scrolls in the sheet.
const SHEET: &str = ".sf-list-scroll";

/// What the answers repeat.
const PHRASE: &str = "a longer answer ";

/// A phone question answered in its third row, in a list that scrolls past
/// five lines. The field grows to `max_lines`, 0 for as long as its text.
fn answering(kind: &str, max_lines: usize) -> Pane {
	let row = |id: &str| json!({"id": id, "k": "item", "p": {"label": id}});
	let field = json!({"id": "answer", "k": kind, "p": {"tag": "input", "maxLines": max_lines}});
	let mut p = Pane::new();
	p.app.ui.set_viewport(390.0, 844.0, 2.0);
	p.frame(json!([
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "sheet", "k": "list", "p": {"max": {"lines": 5}}, "c": [
				row("a"), row("b"), {"id": "other", "k": "item", "c": [field]}, row("c"), row("d"), row("e"),
			]},
		]}],
		["focus", "answer"],
	]));
	p.sync();
	p
}

/// The program shows an answer `n` phrases long, the caret at its end.
fn answer(p: &mut Pane, n: usize) {
	let text = PHRASE.repeat(n);
	p.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
	p.sync();
}

/// The keyboard composes `text` at the caret, or nothing any more.
fn compose(p: &mut Pane, text: Option<&str>) {
	let preedit = text.map(|text| Preedit { text: text.into(), cursor: None });
	p.view.compose(&mut p.app.ui, preedit.as_ref());
	p.sync();
}

/// Caps the sheet at `lines`, as a keyboard sliding in does.
fn cap(p: &mut Pane, lines: usize) {
	p.frame(json!([["set", "sheet", {"max": {"lines": lines}}]]));
	p.sync();
}

/// Gives the sheet omp's room around what it brings into view.
fn pad(p: &mut Pane) {
	let sheet = find(p, SHEET);
	p.app
		.ui
		.style(sheet)
		.set(Property::ScrollPaddingTop, 32.0)
		.set(Property::ScrollPaddingBottom, 8.0);
}

/// The element `selector` names.
fn find(p: &Pane, selector: &str) -> NodeId {
	p.app.ui.query_all(selector).expect("selector")[0]
}

/// The user scrolls the sheet to its top.
fn scroll_up(p: &mut Pane) {
	let sheet = find(p, SHEET);
	p.app.ui.scroll_to(sheet, 0.0, 0.0, ScrollBehavior::Instant);
}

/// How far down the sheet is scrolled.
fn scrolled(p: &Pane) -> f32 {
	p.app.ui.node(find(p, SHEET)).scroll.y
}

/// How far inside the sheet's top and bottom edges `selector`'s element is.
fn room(p: &Pane, selector: &str) -> [f32; 2] {
	let [sheet, el] = [SHEET, selector].map(|s| p.app.ui.rect_now(find(p, s)).raw());
	[el.y - sheet.y, sheet.y + sheet.h - el.y - el.h]
}

/// Whether the sheet shows `selector`'s element whole.
fn shows(p: &Pane, selector: &str) -> bool {
	room(p, selector).into_iter().all(|px| px >= -0.5)
}

/// The word of the answer at viewport point `at`, if it is over one.
fn word_at(p: &Pane, at: Vec2) -> Option<String> {
	let ui = &p.app.ui;
	let pos = ui.text_position_at(at)?;
	let field = find(p, "[data-id=answer]");
	if !ui.inclusive_ancestors(pos.node).any(|el| el == field) {
		return None;
	}
	let text = ui.text_content(pos.node);
	let (before, after) = text.split_at(pos.offset);
	let word = [before.rsplit(' ').next()?, after.split(' ').next()?].concat();
	Some(word).filter(|word| !word.is_empty())
}

#[test]
fn a_field_keeps_its_caret_in_view_as_it_grows_and_the_sheet_shrinks() {
	let caret = ".sf-caret";
	// A device field (`el`) draws its own.
	for (kind, max_lines, caret) in
		[("editor", 0, caret), ("editor", 3, caret), ("input", 0, caret), ("el", 0, "input")]
	{
		let mut p = answering(kind, max_lines);
		for n in 1..=24 {
			answer(&mut p, n);
			assert!(shows(&p, caret), "{kind} of {max_lines} lines, {n} phrases");
		}
		// 40 lines show it all: the keyboard goes, and is back in one step.
		for lines in [4, 3, 2, 40, 2] {
			cap(&mut p, lines);
			assert!(shows(&p, caret), "{kind} of {max_lines} lines, a sheet of {lines}");
		}
	}
}

#[test]
fn a_field_stays_in_view_whole_while_it_fits() {
	for kind in ["editor", "el"] {
		let mut p = answering(kind, 0);
		p.frame(json!([["set", "answer", {"variant": "field"}]]));
		pad(&mut p);
		for lines in [4, 3, 2] {
			cap(&mut p, lines);
			assert!(shows(&p, "[data-id=answer]"), "{kind}, a sheet of {lines} lines");
		}
	}
}

/// A fitting answer whose last line is cut by the top of the sheet.
#[test]
fn typing_on_a_clipped_line_brings_the_whole_answer_back() {
	for predicted in [true, false] {
		let mut p = answering("editor", 0);
		answer(&mut p, 5);
		// Leave room below the answer to scroll its last line to the top.
		p.frame(json!([
			["add", "f", "sheet", null, {"id": "f", "k": "item", "p": {"label": "f"}}],
			["add", "g", "sheet", null, {"id": "g", "k": "item", "p": {"label": "g"}}],
		]));
		p.sync();
		let sheet = find(&p, SHEET);
		let caret = p.app.ui.rect_now(find(&p, ".sf-caret")).raw();
		let to = scrolled(&p) + room(&p, ".sf-caret")[0] + caret.h / 2.0;
		p.app.ui.scroll_to(sheet, 0.0, to, ScrollBehavior::Instant);
		p.sync();
		assert!((-caret.h..0.0).contains(&room(&p, ".sf-caret")[0]));
		if predicted {
			p.view.sent(&mut p.app.ui, EditSent::Text("x"));
		} else {
			let text = PHRASE.repeat(5) + "x";
			p.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
		}
		p.sync();
		assert!(shows(&p, "[data-id=answer]"), "predicted: {predicted}");
	}
}

#[test]
fn replacing_a_selection_at_the_same_offset_reveals_once() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	let mut text = PHRASE.repeat(24);
	let end = text.len();
	p.view
		.host_select(&mut p.app.ui, end - 1, end)
		.expect("select");
	p.sync();
	scroll_up(&mut p);
	p.view
		.edit(&mut p.app.ui, EditOp::Insert("x"))
		.expect("replace");
	p.sync();
	assert!(shows(&p, ".sf-caret"));

	scroll_up(&mut p);
	text.replace_range(end - 1.., "x");
	p.frame(json!([["set", "answer", {"text": text, "cursor": end}]]));
	p.sync();
	assert_eq!(scrolled(&p), 0.0, "the echo is not another edit");
}

#[test]
fn a_secret_follows_its_value_not_its_dots() {
	let mut p = answering("input", 0);
	p.frame(json!([["set", "answer", {"secret": true, "text": "old", "cursor": 3}]]));
	cap(&mut p, 2);
	scroll_up(&mut p);
	for reveal in [true, false] {
		p.frame(json!([["set", "answer", {"reveal": reveal}]]));
		p.sync();
		assert_eq!(scrolled(&p), 0.0, "visibility changed");
	}

	p.frame(json!([["set", "answer", {"text": "new"}]]));
	p.sync();
	assert!(shows(&p, ".sf-caret"), "same dots, different value");
}

#[test]
fn a_password_echo_does_not_undo_a_scroll() {
	let mut p = answering("input", 0);
	p.frame(json!([["set", "answer", {"secret": true}]]));
	cap(&mut p, 2);
	scroll_up(&mut p);
	p.view.sent(&mut p.app.ui, EditSent::Text("x"));
	p.sync();
	assert!(shows(&p, ".sf-caret"));
	assert_eq!(p.app.ui.text_content(find(&p, ".sf-ed-text")), "•");

	scroll_up(&mut p);
	p.frame(json!([["set", "answer", {"text": "x", "cursor": 1}]]));
	p.sync();
	assert_eq!(scrolled(&p), 0.0);

	for key in ["y", "z"] {
		p.view.sent(&mut p.app.ui, EditSent::Text(key));
	}
	p.sync();
	scroll_up(&mut p);
	for text in ["xy", "xyz"] {
		p.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
		p.sync();
		assert_eq!(scrolled(&p), 0.0, "echo of {text}");
	}
}

#[test]
fn changing_password_visibility_keeps_pending_echoes_from_scrolling() {
	for reveal in [false, true] {
		let mut p = answering("input", 0);
		p.frame(json!([["set", "answer", {"secret": true, "reveal": reveal}]]));
		cap(&mut p, 2);
		for key in ["x", "y"] {
			p.view.sent(&mut p.app.ui, EditSent::Text(key));
		}
		p.sync();
		scroll_up(&mut p);
		p.frame(json!([["set", "answer", {"reveal": !reveal}]]));
		p.sync();
		assert_eq!(scrolled(&p), 0.0, "visibility changed");
		for text in ["x", "xy"] {
			p.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
			p.sync();
			assert_eq!(scrolled(&p), 0.0, "echo of {text}");
		}
	}
}

#[test]
fn a_replaced_password_shows_though_a_caret_move_is_pending() {
	for typed in [false, true] {
		let mut p = answering("input", 0);
		p.frame(json!([["set", "answer", {"secret": true, "text": "ab", "cursor": 2}]]));
		cap(&mut p, 2);
		if typed {
			p.view.sent(&mut p.app.ui, EditSent::Text("x"));
		}
		p.view.host_select(&mut p.app.ui, 1, 1).expect("move caret");
		if typed {
			// The typing is confirmed, the caret move not yet.
			p.frame(json!([["set", "answer", {"text": "abx", "cursor": 3}]]));
		}
		p.sync();
		scroll_up(&mut p);
		let other = if typed { "xyz" } else { "yz" };
		p.frame(json!([["set", "answer", {"text": other, "cursor": 1}]]));
		p.sync();
		assert!(shows(&p, ".sf-caret"), "typed: {typed}");
	}
}

#[test]
fn a_password_copies_as_drawn_while_typing_is_pending() {
	for (reveal, text) in [(true, "abx"), (false, "•••")] {
		let mut p = answering("input", 0);
		p.frame(json!([["set", "answer", {
			"secret": true, "reveal": !reveal, "text": "ab", "cursor": 2
		}]]));
		p.sync();
		p.view.sent(&mut p.app.ui, EditSent::Text("x"));
		p.frame(json!([["set", "answer", {"reveal": reveal}]]));
		p.sync();
		p.view
			.edit(&mut p.app.ui, EditOp::Command(EditCommand::SelectAll))
			.expect("select all");
		let copied = p
			.view
			.edit(&mut p.app.ui, EditOp::Command(EditCommand::Copy))
			.and_then(|edited| edited.copy)
			.expect("copy");
		assert_eq!(copied.text, text);
	}
}

#[test]
fn reconnecting_does_not_replay_a_password_edit_over_later_keys() {
	for reveal in [false, true] {
		for offline_at_edit in [false, true] {
			let mut p = answering("input", 0);
			p.frame(json!([["set", "answer", {
				"secret": true, "reveal": reveal, "text": "ab", "cursor": 2
			}]]));
			p.sync();
			p.events();
			p.view.set_offline(offline_at_edit, p.now);

			p.view
				.edit(&mut p.app.ui, EditOp::Command(EditCommand::SelectAll))
				.expect("select all");
			let event = p
				.view
				.edit(&mut p.app.ui, EditOp::Insert("n"))
				.and_then(|edited| edited.event)
				.expect("typed over the selection");
			assert_eq!((&event["text"], &event["len"]), (&json!("n"), &json!(2)));

			// The link is now down, before the program has echoed "n".
			p.view.set_offline(true, p.now);
			assert!(p.view.edit(&mut p.app.ui, EditOp::Insert("ew")).is_none());
			p.view.set_offline(false, p.now);
			p.sync();
			assert!(p.events().is_empty(), "a replay of 'n' would overwrite 'new'");
		}
	}
}

#[test]
fn an_explicit_reveal_wins_over_an_edit_in_the_same_sheet() {
	let mut p = answering("editor", 0);
	cap(&mut p, 2);
	for text in ["answer", ""] {
		p.frame(json!([
			["set", "answer", {"text": text, "cursor": text.len()}],
			["reveal", "e", "nearest"],
		]));
		p.sync();
		assert!(shows(&p, "[data-id=e]"));
		assert!(!shows(&p, ".sf-caret"));
	}
	// A reveal outside the sheet doesn't take over its scrolling.
	p.frame(json!([
		["add", "label", "dock", null, {"id": "label", "k": "text", "p": {"text": "Title"}}],
		["set", "answer", {"text": "x", "cursor": 1}],
		["reveal", "label", "nearest"],
	]));
	p.sync();
	assert!(shows(&p, ".sf-caret"), "typing resumes following");
}

/// omp's docked question form, its cursor moving to "Other": one frame
/// reveals that row and focuses the input it opens below.
#[test]
fn a_field_focused_along_with_a_reveal_comes_into_view() {
	// A tall answer shows its caret, and an unfocused pane its field.
	for (typed, phrases, shown) in [(true, 24, ".sf-caret"), (false, 1, "[data-id=answer]")] {
		let mut p = answering("editor", 0);
		answer(&mut p, phrases);
		p.focused = typed;
		p.frame(json!([["focus", null]]));
		cap(&mut p, 2);
		scroll_up(&mut p);
		assert!(!shows(&p, shown));
		p.frame(json!([["reveal", "b", "nearest"], ["focus", "answer"]]));
		p.sync();
		assert!(shows(&p, shown), "typed: {typed}");
	}
}

#[test]
fn partial_echoes_leave_the_sheet_where_it_was_scrolled() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	for _ in 0..2 {
		p.view.sent(&mut p.app.ui, EditSent::Text(PHRASE));
	}
	p.sync();
	scroll_up(&mut p);
	for n in [25, 26] {
		answer(&mut p, n);
		assert_eq!(scrolled(&p), 0.0, "{n} phrases echoed");
	}
}

#[test]
fn a_selection_made_by_keyboard_stays_in_view() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	for command in
		[EditCommand::MoveDocStart { extend: true }, EditCommand::MoveDocEnd { extend: true }]
	{
		p.view.edit(&mut p.app.ui, EditOp::Command(command));
		p.sync();
		assert!(shows(&p, ".sf-caret"), "{command:?}");
	}
}

#[test]
fn typing_stays_in_view_before_the_program_shows_it() {
	let mut p = answering("editor", 0);
	let typed = PHRASE.repeat(24);
	p.view.sent(&mut p.app.ui, EditSent::Text(&typed));
	p.sync();
	assert!(shows(&p, ".sf-caret"));
}

#[test]
fn a_caret_keeps_the_scroll_padding_its_sheet_has_room_for() {
	let mut p = answering("editor", 0);
	pad(&mut p);
	answer(&mut p, 24);
	assert!(room(&p, ".sf-caret")[1] >= 7.5, "under the last line");
	// Its line just out of sight, typing on brings it back with that room.
	let [_, below] = room(&p, ".sf-caret");
	let line = p.app.ui.rect_now(find(&p, ".sf-caret")).raw().h;
	let to = scrolled(&p) - below - line - 2.0;
	let el = find(&p, SHEET);
	p.app.ui.scroll_to(el, 0.0, to, ScrollBehavior::Instant);
	p.view.sent(&mut p.app.ui, EditSent::Text("x"));
	p.sync();
	assert!(room(&p, ".sf-caret")[1] >= 7.5, "typed on, just out of sight");
	answer(&mut p, 0);
	assert!(room(&p, ".sf-caret")[0] >= 31.5, "over the first");

	cap(&mut p, 2);
	for n in 1..=24 {
		answer(&mut p, n);
		assert!(shows(&p, ".sf-caret"), "a sheet too small for both, {n} phrases");
	}
}

#[test]
fn a_sheet_scrolled_away_stays_put_until_the_caret_moves_or_it_shrinks() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	scroll_up(&mut p);
	answer(&mut p, 25);
	assert!(shows(&p, ".sf-caret"), "typing comes back to the caret");
	scroll_up(&mut p);
	for lines in [6, 7] {
		cap(&mut p, lines);
		assert_eq!(scrolled(&p), 0.0, "a sheet of {lines} lines");
	}
	cap(&mut p, 6);
	assert!(shows(&p, ".sf-caret"), "a shorter one");
}

/// The second press of a double click finds the word its first was on.
#[test]
fn a_click_leaves_the_text_under_the_pointer() {
	// An answer that would fit the sheet, and one that does not.
	for n in [8, 24] {
		let mut p = answering("editor", 0);
		pad(&mut p);
		answer(&mut p, n);
		scroll_up(&mut p);
		p.sync();
		// On its last line in sight.
		let [sheet, field] =
			[SHEET, "[data-id=answer]"].map(|s| p.app.ui.rect_now(find(&p, s)).raw());
		let word = Vec2::new(field.x + 60.0, sheet.y + sheet.h - 10.0);
		for clicks in [1, 2] {
			p.press(word, clicks);
			p.release(word);
			p.sync();
			assert_eq!(scrolled(&p), 0.0, "{n} phrases, click {clicks}");
		}
		assert!(!p.selected("answer").is_empty(), "the double click selects a word");
	}
}

/// The line comes into view whole, and the second press of a double click
/// finds the word its first was on.
#[test]
fn a_click_on_a_line_the_edge_cuts_leaves_its_word_under_the_pointer() {
	// An answer that would fit the sheet, and one that does not.
	for words in [18, 54] {
		// No two alike, so a double click on another one shows.
		let text: String = (0..words).map(|i| (i + 1000).to_string() + " ").collect();
		// The sheet scrolled into the field by every part of a line.
		for down in (0..24_u8).step_by(4) {
			// Under the top edge, then over the bottom one: past a line's
			// leading, on its glyphs.
			for dy in [6.0, -6.0] {
				let mut p = answering("editor", 0);
				pad(&mut p);
				p.frame(json!([["set", "answer", {"text": text, "cursor": text.len()}]]));
				p.sync();
				let to = scrolled(&p) + room(&p, "[data-id=answer]")[0] + f32::from(down);
				let el = find(&p, SHEET);
				p.app.ui.scroll_to(el, 0.0, to, ScrollBehavior::Instant);
				p.sync();
				let [sheet, field] =
					[SHEET, "[data-id=answer]"].map(|s| p.app.ui.rect_now(find(&p, s)).raw());
				let edge = if dy > 0.0 { sheet.y } else { sheet.bottom() };
				let at = Vec2::new(field.x + 60.0, edge + dy);
				let Some(aimed) = word_at(&p, at) else {
					continue;
				};
				for clicks in [1, 2] {
					p.press(at, clicks);
					p.release(at);
					p.sync();
				}
				let case = format!("{words} words, scrolled {down} px, {dy} px from an edge");
				assert_eq!(p.selected("answer").trim(), aimed, "{case}");
				assert!(shows(&p, ".sf-caret"), "{case}");
			}
		}
	}
}

#[test]
fn coming_back_from_another_pane_leaves_the_sheet_where_it_was_scrolled() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	scroll_up(&mut p);
	// A pane opens beside this one, takes the keys, and closes again.
	for (width, typed) in [(300.0, false), (300.0, true), (390.0, true)] {
		p.app.ui.set_viewport(width, 844.0, 2.0);
		p.focused = typed;
		p.sync();
		assert_eq!(scrolled(&p), 0.0, "{width} px wide, typed in: {typed}");
	}
	// Or below it, which leaves the sheet shorter.
	p.focused = false;
	cap(&mut p, 3);
	p.focused = true;
	p.frame(json!([["set", "a", {"label": "drawn since"}]]));
	p.sync();
	assert_eq!(scrolled(&p), 0.0, "a shorter sheet");
}

const ANSWER: &str =
	"zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen";

/// A pane opens below, leaving only the start of the answer in view.
fn split_below(lines: usize) -> Pane {
	let mut p = answering("editor", 0);
	pad(&mut p);
	p.frame(json!([["set", "answer", {"text": ANSWER, "cursor": ANSWER.len()}]]));
	cap(&mut p, lines);
	p.focused = false;
	cap(&mut p, 3);
	p
}

#[test]
fn clicking_back_after_a_split_picks_the_row_under_the_pointer() {
	for (before, moved) in [(5, false), (40, false), (5, true), (40, true)] {
		let mut p = split_below(before);
		if moved {
			p.frame(json!([["set", "answer", {"cursor": ANSWER.len() - 1}]]));
			p.sync();
		}
		let row = p.app.ui.rect_now(find(&p, "[data-id=b]")).raw().center();
		let offset = scrolled(&p);
		p.press(row, 1);
		p.focused = true;
		p.frame(json!([["set", "e", {"label": "drawn since"}]]));
		p.sync();
		assert_eq!(scrolled(&p), offset, "pressed");
		p.release(row);
		p.sync();
		assert!(
			p.events()
				.iter()
				.any(|e| e["ev"] == "select" && e["item"] == "b")
		);
		assert_eq!(scrolled(&p), offset, "released");
	}
}

#[test]
fn a_cursor_update_during_the_press_keeps_the_picked_row_in_place() {
	let mut p = split_below(5);
	let row = p.app.ui.rect_now(find(&p, "[data-id=b]")).raw().center();
	let offset = scrolled(&p);
	p.press(row, 1);
	p.frame(json!([["set", "answer", {"cursor": ANSWER.len() - 1}]]));
	p.sync();
	assert_eq!(scrolled(&p), offset, "pressed");

	p.release(row);
	p.focused = true;
	p.frame(json!([["set", "e", {"label": "drawn since"}]]));
	p.sync();
	assert_eq!(scrolled(&p), offset, "released");
	assert!(
		p.events()
			.iter()
			.any(|e| e["ev"] == "select" && e["item"] == "b")
	);
}

#[test]
fn double_clicking_back_after_a_split_selects_the_word_under_the_pointer() {
	let mut p = split_below(5);
	let field = p.app.ui.rect_now(find(&p, "[data-id=answer]")).raw();
	let at = Vec2::new(field.x + 24.0, field.y + 10.0);
	let word = word_at(&p, at).expect("a visible word");
	for clicks in [1, 2] {
		p.press(at, clicks);
		p.release(at);
		p.focused = true;
		p.sync();
	}
	assert_eq!(p.selected("answer").trim(), word);
}

#[test]
fn returning_by_keyboard_shows_the_cursor_moved_while_away() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	p.focused = false;
	p.frame(json!([["set", "answer", {"cursor": 0}]]));
	p.sync();
	assert!(!shows(&p, ".sf-caret"));
	p.focused = true;
	p.sync();
	assert!(shows(&p, ".sf-caret"));
}

#[test]
fn a_caret_another_pane_pushed_out_of_view_is_back_once_typed_in_again() {
	// It opened beside this one, or below it, the sheet scrolling or not.
	for (width, before, lines) in [(300.0, 5, 5), (390.0, 5, 3), (390.0, 40, 3)] {
		let mut p = answering("editor", 0);
		answer(&mut p, 24);
		cap(&mut p, before);
		p.focused = false;
		p.app.ui.set_viewport(width, 844.0, 2.0);
		cap(&mut p, lines);
		let case = format!("{width} px wide, {before} lines, then {lines}");
		assert!(!shows(&p, ".sf-caret"), "{case}");
		// Returning by keyboard, even with the mouse over the sheet.
		let center = p.app.ui.rect_now(find(&p, SHEET)).raw().center();
		p.move_to(center);
		p.focused = true;
		p.sync();
		assert!(shows(&p, ".sf-caret"), "{case}, typed in again");
	}
}

#[test]
fn typing_the_program_never_shows_leaves_the_sheet_where_it_is() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	p.view.sent(&mut p.app.ui, EditSent::Text("x"));
	// The program draws on without it, and the view gives up on it.
	p.frame(json!([["set", "a", {"label": "drawn since"}]]));
	p.sync();
	scroll_up(&mut p);
	p.now += EXPECT_MS + 1.0;
	p.app.ui.update(p.now);
	p.app.ui.run_callbacks();
	p.sync();
	assert_eq!(scrolled(&p), 0.0);
	p.view.sent(&mut p.app.ui, EditSent::Text("x"));
	p.sync();
	assert!(shows(&p, ".sf-caret"), "typing on comes back to the caret");
}

#[test]
fn composing_comes_back_to_the_caret_and_ending_it_does_not() {
	let mut p = answering("editor", 0);
	answer(&mut p, 24);
	// Hangul composes a syllable in place.
	for text in ["요", "욤", PHRASE] {
		scroll_up(&mut p);
		compose(&mut p, Some(text));
		assert!(shows(&p, ".sf-caret"), "composing {text}");
	}

	// A click on another answer commits what is composed.
	scroll_up(&mut p);
	p.view.sent(&mut p.app.ui, EditSent::Text(PHRASE));
	compose(&mut p, None);
	assert_eq!(scrolled(&p), 0.0, "the sheet stays under the pointer");
	answer(&mut p, 25);
	assert_eq!(scrolled(&p), 0.0, "and once the program shows the text");
	answer(&mut p, 24);
	assert!(shows(&p, ".sf-caret"), "deleting it comes back to the caret");

	// A finger on one drops it, and puts a phone's keyboard away.
	compose(&mut p, Some(PHRASE));
	scroll_up(&mut p);
	p.focused = false;
	compose(&mut p, None);
	assert_eq!(scrolled(&p), 0.0, "the sheet stays under the finger");
}

/// Some keyboards (Gboard) take the word tapped back up, to compose it anew.
#[test]
fn composing_where_the_caret_shows_leaves_the_sheet_where_it_is() {
	let mut p = answering("editor", 0);
	pad(&mut p);
	answer(&mut p, 8);
	scroll_up(&mut p);
	p.sync();
	// A tap on its first line, which shows whole.
	let field = p.app.ui.rect_now(find(&p, "[data-id=answer]")).raw();
	let at = Vec2::new(field.x + 60.0, field.y + 8.0);
	p.press(at, 1);
	p.release(at);
	p.sync();
	compose(&mut p, Some("longer"));
	assert_eq!(scrolled(&p), 0.0);
}

#[test]
fn a_keyboard_coming_back_brings_the_field_with_it() {
	let mut p = answering("editor", 0);
	answer(&mut p, 10);
	// A finger scrolling the answers ends the typing, and so the keyboard goes;
	// Android's Back puts it away alone. The sheet then still scrolls, or not.
	for (typed, lines) in [(false, 40), (false, 6), (true, 40), (true, 6)] {
		p.focused = typed;
		cap(&mut p, lines);
		scroll_up(&mut p);
		p.sync();
		assert_eq!(scrolled(&p), 0.0, "the sheet stays under the finger");
		p.focused = true;
		cap(&mut p, 3);
		assert!(shows(&p, ".sf-caret"), "typed in: {typed}, back from {lines} lines");
	}
}

#[test]
fn a_field_the_focus_moves_to_scrolls_into_view_whole() {
	let mut p = answering("editor", 0);
	answer(&mut p, 2);
	// With a phone's keyboard away as the focus moves, or up.
	for typed in [false, true] {
		p.frame(json!([["focus", null], ["set", "answer", {"cursor": 0}]]));
		cap(&mut p, 3);
		scroll_up(&mut p);
		assert!(!shows(&p, ".sf-editor"), "the field starts below the fold");
		p.focused = typed;
		p.frame(json!([["focus", "answer"]]));
		p.sync();
		assert!(shows(&p, ".sf-editor"), "typed in: {typed}");
		p.focused = true;
		cap(&mut p, 2);
		assert!(shows(&p, ".sf-editor"), "typed in: {typed}, then a smaller sheet");
	}
	// Too long to show whole, it shows its caret, where the focus left it.
	answer(&mut p, 24);
	p.frame(json!([["focus", null]]));
	p.sync();
	scroll_up(&mut p);
	p.frame(json!([["focus", "answer"]]));
	p.sync();
	assert!(shows(&p, ".sf-caret"), "a longer field");
}

/// A field told not to follow its caret, or another node the program focuses.
#[test]
fn what_has_no_caret_to_follow_shows_from_its_start() {
	for kind in ["editor", "text"] {
		let mut p = answering(kind, 0);
		p.frame(json!([["focus", null], ["set", "answer", {"followCursor": false}]]));
		answer(&mut p, 24);
		p.frame(json!([["focus", "answer"]]));
		p.sync();
		let start = |p: &Pane| room(p, "[data-id=answer]")[0];
		assert!(start(&p).abs() < 0.5, "{kind} focused");
		answer(&mut p, 25);
		assert!(start(&p).abs() < 0.5, "{kind} longer");
		cap(&mut p, 40);
		cap(&mut p, 3);
		assert!(start(&p).abs() < 0.5, "{kind} once the keyboard is back");
		scroll_up(&mut p);
		answer(&mut p, 24);
		assert_eq!(scrolled(&p), 0.0, "{kind} scrolled away");
		compose(&mut p, Some(PHRASE));
		assert_eq!(scrolled(&p), 0.0, "{kind} composed in");
	}
}

#[test]
fn a_field_scrolled_away_from_its_caret_stays_in_view_itself() {
	// The caret at one end of its text, the field scrolled to the other.
	for (cursor, to) in [(PHRASE.len() * 24, 0.0), (0, f32::MAX)] {
		let mut p = answering("editor", 3);
		answer(&mut p, 24);
		p.frame(json!([["set", "answer", {"cursor": cursor}]]));
		p.sync();
		let field = find(&p, ".sf-ed-scroll");
		p.app.ui.scroll_to(field, 0.0, to, ScrollBehavior::Instant);
		cap(&mut p, 2);
		let [sheet, field] = [find(&p, SHEET), field].map(|el| p.app.ui.rect_now(el).raw());
		let seen = (field.y + field.h).min(sheet.y + sheet.h) - field.y.max(sheet.y);
		assert!(seen > 16.0, "{seen} px of the field left, its caret at {cursor}");
	}
}

#[test]
fn a_field_in_the_chat_is_the_hosts_to_scroll() {
	let mut p = answering("editor", 0);
	p.frame(json!([
		["focus", null],
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["move", "sheet", "main", null],
	]));
	p.sync();
	p.clip(40.0);
	p.frame(json!([["focus", "answer"]]));
	answer(&mut p, 24);
	assert_eq!(p.scroll_top(), 0.0);
}
