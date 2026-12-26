//! A tall omp ask stays inside its pane. In a pane shorter than the window
//! (the lower half of a split) the ask used to grow to the window's 60vh cap
//! and run off the pane's top, its tabs and question out of sight; now the
//! dock never outgrows the pane, the ask's options (and its Review tab's
//! answers) scroll, and its actions stay at its foot.
//!
//! Headless: omp's three-question ask (`omp-panel-ask-multi.jsonl`) in the
//! lower pane of a 760×600 window split down, then an ask whose question
//! runs to several paragraphs (`omp-panel-ask-tall.jsonl`), which used to
//! push Submit and Skip off the ask's foot, in the composer's place: the
//! question scrolls instead, and the composer's model and effort chips, which
//! went with the composer, stay in sight in the ask's footer.
//!
//! An ask written as an HTML form (`omp-panel-ask-form.jsonl`: six tabs,
//! sentence-long question labels) keeps what the user is on in sight: the
//! form scrolls to the text field it focuses, which used to stay below the
//! fold, the tab strip scrolls to the active tab, which used to stay clipped
//! past the strip's end, and Review's answers keep their room, which the
//! labels used to take whole.

use stencil_harness::{Session, Viewport};
use stencil_math::DRect;
use stencil_window::Json;
use tern::view::Tern;

use crate::checkout;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// The box (`[left, top, width, height]`, px) of every element `selector`
/// matches.
fn rects(session: &mut Session<Tern>, selector: &str) -> Vec<DRect> {
	let dump = run(session, &format!("dump {selector}")).expect("dump");
	let rects: Vec<DRect> = dump["elements"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|e| {
			let rect = &e["rect"];
			Some(DRect::new(
				rect[0].as_f64()?,
				rect[1].as_f64()?,
				rect[2].as_f64()?,
				rect[3].as_f64()?,
			))
		})
		.collect();
	assert!(!rects.is_empty(), "no {selector} box: {dump}");
	rects
}

/// The top and bottom (px) of every element `selector` matches.
fn spans(session: &mut Session<Tern>, selector: &str) -> Vec<(f64, f64)> {
	rects(session, selector)
		.into_iter()
		.map(|r| (r.y, r.y + r.h))
		.collect()
}

/// A headless 760×600 Tern named `name`.
fn boot(name: &str) -> Session<Tern> {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 760.0, height: 600.0, scale: 1.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	session
}

/// The control line that plays recording `fixture` (of `goldens/fixtures`)
/// up to frame `until`.
fn play(fixture: &str, until: u32) -> String {
	let path = checkout::crate_dir().join("goldens/fixtures").join(fixture);
	format!("surface-play {:?} until {until}", path.display().to_string())
}

/// The control line that plays recording `fixture` on from after frame
/// `from` up to frame `until`, in the pane already playing it.
fn resume(fixture: &str, from: u32, until: u32) -> String {
	let path = checkout::crate_dir().join("goldens/fixtures").join(fixture);
	format!("surface-play {:?} from {from} until {until}", path.display().to_string())
}

/// Asserts the ask lies inside the lower pane with its actions at its foot.
fn assert_inside(session: &mut Session<Tern>, tab: &str) {
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	let pane = spans(session, ".tv")
		.into_iter()
		.max_by(|a, b| a.0.total_cmp(&b.0))
		.expect("the lower pane");
	let ask = spans(session, ASK)[0];
	let actions = spans(session, &format!("{ASK} > [data-role='omp.actions']"))[0];
	assert!(
		ask.0 >= pane.0 && ask.1 <= pane.1 + 0.5,
		"{tab}: the ask spans {ask:?}, outside its pane at {pane:?}"
	);
	assert!(
		actions.1 <= ask.1 + 0.5,
		"{tab}: the ask's actions end at {}, below the ask's foot at {}",
		actions.1,
		ask.1
	);
}

#[test]
fn long_permission_choices_keep_the_enter_default_in_view() {
	const SHEET: &str = "[data-role='omp.overlay.permission']";
	let mut session = boot("dock-permission");
	for line in ["ready", &play("acp-permission.jsonl", 1), "wait 500"] {
		run(&mut session, line);
	}
	for (width, style) in [(760, "Reader"), (420, "Console")] {
		run(&mut session, &format!("size {width} 600"));
		run(&mut session, &format!("palette \"Chat style: {style}\""));
		run(&mut session, "key Enter");
		run(&mut session, "wait 500");
		let sheet = rects(&mut session, SHEET)[0];
		assert!(sheet.x >= 0.0 && sheet.x + sheet.w <= f64::from(width), "{style}: {sheet:?}");
		let buttons = format!("{SHEET} [data-role='omp.btn']");
		let options = rects(&mut session, &buttons);
		let labels = rects(&mut session, &format!("{buttons} > .sf-text"));
		let primary = rects(&mut session, &format!("{buttons}[data-tone='accent']"))[0];
		assert_eq!(options.len(), 3);
		assert_eq!(labels.len(), options.len());
		assert_eq!(primary, options[2]);
		for pair in options.windows(2) {
			let [a, b] = [pair[0], pair[1]];
			assert!(a.x + a.w <= b.x || a.y + a.h <= b.y, "{style}: {a:?} overlaps {b:?}");
		}
		for (button, label) in options.iter().zip(labels) {
			for (outer, inner) in [(sheet, *button), (*button, label)] {
				assert!(
					inner.w > 0.0
						&& inner.h > 0.0
						&& inner.x >= outer.x - 0.5
						&& inner.y >= outer.y - 0.5
						&& inner.x + inner.w <= outer.x + outer.w + 0.5
						&& inner.y + inner.h <= outer.y + outer.h + 0.5,
					"{width}px: {inner:?} outside {outer:?}"
				);
			}
		}
	}
}

#[test]
fn a_tall_ask_stays_inside_a_split_pane() {
	const FIXTURE: &str = "omp-panel-ask-multi.jsonl";
	let mut session = boot("dock-ask");

	for line in ["ready", "split down", &play(FIXTURE, 8), "wait 500"] {
		run(&mut session, line);
	}
	assert_inside(&mut session, "the Tests question");

	for line in [&play(FIXTURE, 9), "wait 500"] {
		run(&mut session, line);
	}
	assert_inside(&mut session, "Review");

	// The composer, its bar, then an ask with a long question in its place,
	// in a fresh window.
	const TALL: &str = "omp-panel-ask-tall.jsonl";
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	drop(session);
	let mut session = boot("dock-ask-tall");
	for line in ["ready", "split down", &play(TALL, 1), "wait 500", &resume(TALL, 1, 2), "wait 500"]
	{
		run(&mut session, line);
	}
	assert_inside(&mut session, "a long question");
	let ask = spans(&mut session, ASK)[0];
	let question = spans(&mut session, &format!("{ASK} > [data-role='omp.ask.question']"))[0];
	assert!(
		question.1 - question.0 >= 20.0 && question.0 >= ask.0,
		"the question spans {question:?} in an ask at {ask:?}"
	);
	const FOOT: &str = "> [data-role='omp.actions']";
	let actions = spans(&mut session, &format!("{ASK} {FOOT}"))[0];
	let model = rects(&mut session, &format!("{ASK} {FOOT} > .sf-ask-bar .sf-ask-model"))[0];
	let (top, width, height) = (model.y, model.w, model.h);
	assert!(
		width > 0.0 && height > 0.0 && top >= actions.0 && top + height <= actions.1 + 0.5,
		"the model chip is {width}×{height} at {top}, outside the ask's actions at {actions:?}"
	);
}

#[test]
fn a_form_ask_keeps_what_the_user_is_on_in_sight() {
	const FIXTURE: &str = "omp-panel-ask-form.jsonl";
	const FORM: &str = ".sf-col[data-role='omp.editor.ask'] > .sf-list";
	const TABS: &str = ".sf-tabs[data-role='omp.ask.questions']";
	const ANSWERS: &str = ".sf-kv[data-role='omp.ask.answers']";
	let mut session = boot("dock-ask-form");

	// The form opens with the caret in its text field, under more context
	// than the ask's height shows.
	for line in ["ready", &play(FIXTURE, 1), "wait 500"] {
		run(&mut session, line);
	}
	let view = spans(&mut session, FORM)[0];
	let field = spans(&mut session, &format!("{FORM} .sf-editor"))[0];
	assert!(
		field.0 >= view.0 && field.1 <= view.1 + 0.5,
		"the focused field spans {field:?}, outside the form's view at {view:?}"
	);

	// The fifth question's tab lies past the strip's width.
	for line in [&play(FIXTURE, 9), "wait 500"] {
		run(&mut session, line);
	}
	let strip = rects(&mut session, TABS)[0];
	let (left, width) = (strip.x, strip.w);
	let active = rects(&mut session, &format!("{TABS} > .sf-tab.on"))[0];
	let (tab, tab_width) = (active.x, active.w);
	assert!(
		tab >= left && tab + tab_width <= left + width + 0.5,
		"the active tab spans {tab}..{}, outside its strip at {left}..{}",
		tab + tab_width,
		left + width
	);

	for line in [&play(FIXTURE, 10), "wait 500"] {
		run(&mut session, line);
	}
	let room = rects(&mut session, ANSWERS)[0].w;
	for r in rects(&mut session, &format!("{ANSWERS} .sf-kv-v")) {
		let answer = r.w;
		assert!(answer >= room / 2.0, "an answer is {answer} px wide in a review {room} px wide");
	}
}

/// Plays `fixture` to its first frame on a phone 320px wide, taps `field` and
/// opens the keyboard: 312px of the window are left, less Tern's key row.
fn type_on_a_small_phone(session: &mut Session<Tern>, fixture: &str, field: &str) {
	for line in [
		"size 320 568 3",
		"phone",
		"home-indicator 0",
		"ready",
		&play(fixture, 1),
		"wait 500",
		&format!("click {field}"),
		"size 320 312 3",
		"wait 500",
	] {
		run(session, line);
	}
}

#[test]
fn the_field_typed_in_stays_in_sight_as_the_keyboard_opens() {
	const FORM: &str = ".sf-col[data-role='omp.editor.ask'] > .sf-list";
	let mut session = boot("dock-ask-form-keyboard");
	let editor = format!("{FORM} .sf-editor");
	type_on_a_small_phone(&mut session, "omp-panel-ask-form.jsonl", &editor);
	let view = spans(&mut session, FORM)[0];
	let field = spans(&mut session, &editor)[0];
	assert!(
		field.0 >= view.0 && field.1 <= view.1 + 0.5,
		"the field typed in spans {field:?}, outside the form's view at {view:?}"
	);
}

/// The form without its context fits the small phone's sheet whole; only the
/// keyboard makes it scroll.
#[test]
fn a_form_that_fit_keeps_its_field_in_sight_as_the_keyboard_opens() {
	const FORM: &str = ".sf-col[data-role='omp.editor.ask'] > .sf-list";
	let recorded = checkout::crate_dir().join("goldens/fixtures/omp-panel-ask-form.jsonl");
	let recorded = std::fs::read_to_string(recorded).expect("the recording");
	let short: Vec<String> = recorded
		.lines()
		.take_while(|line| !line.contains("\"s\":2,"))
		.map(|line| {
			let mut op: serde_json::Value = serde_json::from_str(line).expect("a recorded line");
			if let Some(ops) = op["body"]["ops"].as_array_mut() {
				ops.insert(ops.len() - 1, serde_json::json!(["del", "0.body0/0/s0/1"]));
			}
			op.to_string()
		})
		.collect();
	let path = std::env::temp_dir().join(format!("dock-ask-short-{}.jsonl", std::process::id()));
	std::fs::write(&path, short.join("\n") + "\n").expect("a recording to play");
	let mut session = boot("dock-ask-short-form");
	let editor = format!("{FORM} .sf-editor");
	let sees = |session: &mut Session<Tern>, when: &str| {
		let view = spans(session, FORM)[0];
		let field = spans(session, &editor)[0];
		assert!(
			field.0 >= view.0 && field.1 <= view.1 + 0.5,
			"{when} the field spans {field:?}, outside the form's view at {view:?}"
		);
	};
	for line in [
		// The sheet then gets shorter at once, not over several frames.
		"reduce-motion on",
		"size 320 568 3",
		"phone",
		"home-indicator 0",
		"ready",
		&format!("surface-play {:?} until 1", path.display().to_string()),
		"wait 500",
		&format!("click {editor}"),
	] {
		run(&mut session, line);
	}
	sees(&mut session, "before the keyboard");
	for line in ["size 320 312 3", "wait 500"] {
		run(&mut session, line);
	}
	std::fs::remove_file(&path).expect("the recording goes");
	sees(&mut session, "over the keyboard");
}

/// An inline ask on a phone, its text field in sight and focused.
fn inline_ask(name: &str, field: &str) -> Session<Tern> {
	let path = checkout::crate_dir().join("goldens/fixtures/omp-ask.jsonl");
	let ask = format!("surface-play {:?} until s:1#107", path.display().to_string());
	let mut session = boot(name);
	for line in [
		"size 320 568 3",
		"phone",
		"home-indicator 0",
		"ready",
		&ask,
		"wait 500",
		"hover .tv",
		"wheel 0 300",
		"wait 500",
		&format!("click {field}"),
		"wait 300",
	] {
		run(&mut session, line);
	}
	session
}

#[test]
fn an_inline_asks_field_stays_in_sight_as_the_keyboard_opens() {
	const FIELD: &str = ".sf-col[data-role='omp.ask.card'] .sf-editor";
	let mut session = inline_ask("inline-ask-keyboard", FIELD);
	for line in ["size 320 312 3", "wait 700"] {
		run(&mut session, line);
	}
	let pane = spans(&mut session, ".tv")[0];
	let dock = spans(&mut session, ".tv-dock")[0];
	let field = spans(&mut session, FIELD)[0];
	assert!(
		field.0 >= pane.0 - 0.5 && field.1 <= dock.0 + 0.5,
		"the field typed in spans {field:?}, outside {pane:?} over the dock at {dock:?}"
	);
}

/// At its end the transcript keeps the end over the keyboard: the field, near
/// the pane's top, goes out of it unless it is brought back.
#[test]
fn an_inline_asks_field_the_transcripts_end_lifts_away_stays_in_sight() {
	const FIELD: &str = ".sf-col[data-role='omp.ask.card'] .sf-editor";
	let recorded = checkout::crate_dir().join("goldens/fixtures/omp-ask.jsonl");
	let recorded = std::fs::read_to_string(recorded).expect("the recording");
	let mut lines = Vec::new();
	for line in recorded.lines() {
		let mut frame: serde_json::Value = serde_json::from_str(line).expect("a recorded line");
		if frame["verb"] != "f" || frame["body"]["s"] != 107 {
			lines.push(line.to_owned());
			continue;
		}
		// Only one question under the field's, so both it and the end show.
		let ops = frame["body"]["ops"]
			.as_array_mut()
			.expect("the frame's ops");
		let at = ops
			.iter()
			.position(|op| op[0] == "reveal")
			.expect("the ask's reveal");
		for group in ["g2", "g3", "g4"] {
			ops.insert(at, serde_json::json!(["del", format!("t.body/{group}")]));
		}
		lines.push(frame.to_string());
		break;
	}
	let path = std::env::temp_dir().join(format!("inline-ask-end-{}.jsonl", std::process::id()));
	std::fs::write(&path, lines.join("\n") + "\n").expect("a recording to play");
	let mut session = boot("inline-ask-end");
	for line in [
		"size 320 680 3",
		"phone",
		"home-indicator 0",
		"ready",
		&format!("surface-play {:?} until s:1#107", path.display().to_string()),
		"wait 500",
		"hover .tv",
		"wheel 0 9000",
		"wait 700",
	] {
		run(&mut session, line);
	}
	std::fs::remove_file(&path).expect("the recording goes");
	let pane = spans(&mut session, ".tv")[0];
	let field = spans(&mut session, FIELD)[0];
	let dock = spans(&mut session, ".tv-dock")[0];
	assert!(
		field.0 >= pane.0 - 0.5 && field.1 <= dock.0 + 0.5,
		"{field:?} shows in {pane:?} over {dock:?}"
	);
	// The end moves up by what the window loses: the field by more than it has
	// over it.
	let lost = field.0 - pane.0 + 100.0;
	for line in [&format!("size 320 {} 3", (680.0 - lost).round()), "wait 700"] {
		run(&mut session, line);
	}
	let pane = spans(&mut session, ".tv")[0];
	let dock = spans(&mut session, ".tv-dock")[0];
	let after = spans(&mut session, FIELD)[0];
	assert!(
		after.0 >= pane.0 - 0.5 && after.1 <= dock.0 + 0.5,
		"the field went from {field:?} to {after:?}, outside {pane:?} over {dock:?}"
	);
}

/// The keyboard answers the tap at once; the program's focus comes after it,
/// as over a slow link.
#[test]
fn an_inline_asks_field_focused_after_the_keyboard_opened_is_in_sight() {
	const FIELD: &str = ".sf-col[data-role='omp.ask.card'] .sf-editor";
	let recorded = checkout::crate_dir().join("goldens/fixtures/omp-ask.jsonl");
	let recorded = std::fs::read_to_string(recorded).expect("the recording");
	let mut lines = Vec::new();
	for line in recorded.lines() {
		let mut frame: serde_json::Value = serde_json::from_str(line).expect("a recorded line");
		if frame["verb"] != "f" || frame["body"]["s"] != 107 {
			lines.push(line.to_owned());
			continue;
		}
		let ops = frame["body"]["ops"]
			.as_array_mut()
			.expect("the frame's ops");
		let focus = ops
			.iter_mut()
			.find(|op| op[0] == "focus")
			.expect("the ask's focus");
		let answer = std::mem::replace(focus, serde_json::json!(["focus", null]));
		lines.push(frame.to_string());
		frame["body"]["s"] = 108.into();
		frame["body"]["ops"] = serde_json::json!([answer]);
		lines.push(frame.to_string());
		break;
	}
	let path = std::env::temp_dir().join(format!("inline-ask-late-{}.jsonl", std::process::id()));
	std::fs::write(&path, lines.join("\n") + "\n").expect("a recording to play");
	let file = path.display().to_string();
	let mut session = boot("inline-ask-late-focus");
	for line in [
		"size 390 844 3",
		"phone",
		"home-indicator 0",
		"ready",
		&format!("surface-play {file:?} until s:1#107"),
		"wait 500",
	] {
		run(&mut session, line);
	}
	// Whole, just over the dock.
	let dock = spans(&mut session, ".tv-dock")[0].0;
	let by = spans(&mut session, FIELD)[0].1 - (dock - 8.0);
	for line in ["hover .tv", &format!("wheel 0 {by}"), "wait 500"] {
		run(&mut session, line);
	}
	let before = spans(&mut session, FIELD)[0];
	assert!(before.0 > 500.0 && before.1 <= dock, "{before:?} is not over the dock at {dock}");
	for line in [
		&format!("click {FIELD}"),
		"size 390 500 3",
		"wait 100",
		&format!("surface-play {file:?} from s:1#107 until s:1#108"),
		"wait 700",
	] {
		run(&mut session, line);
	}
	std::fs::remove_file(&path).expect("the recording goes");
	let pane = spans(&mut session, ".tv")[0];
	let dock = spans(&mut session, ".tv-dock")[0];
	let field = spans(&mut session, FIELD)[0];
	assert!(
		field.0 >= pane.0 - 0.5 && field.1 <= dock.0 + 0.5,
		"the field tapped spans {field:?}, outside {pane:?} over the dock at {dock:?}"
	);
}

/// A recording of omp's form with one question, so no tabs and no question
/// over it, written for test `name`; the test removes it.
fn single_form(name: &str) -> std::path::PathBuf {
	let recorded = checkout::crate_dir().join("goldens/fixtures/omp-panel-ask-form.jsonl");
	let recorded = std::fs::read_to_string(recorded).expect("the recording");
	let single: Vec<String> = recorded
		.lines()
		.take_while(|line| !line.contains("\"s\":2,"))
		.map(|line| {
			let mut frame: serde_json::Value = serde_json::from_str(line).expect("a recorded line");
			for op in frame["body"]["ops"].as_array_mut().into_iter().flatten() {
				if op[0] == "add" && op[4]["p"]["role"] == "omp.editor.ask" {
					let kids = op[4]["c"].as_array_mut().expect("the ask's nodes");
					kids.retain(|kid| kid["p"]["role"] != "omp.ask.head");
				}
			}
			frame.to_string()
		})
		.collect();
	let path = std::env::temp_dir().join(format!("{name}-{}.jsonl", std::process::id()));
	std::fs::write(&path, single.join("\n") + "\n").expect("a recording to play");
	path
}

/// omp's form of one question has no tabs and no question over it: Later
/// does not lie over its text, scrolled or not.
#[test]
fn a_form_of_one_question_keeps_later_off_its_text() {
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	let path = single_form("dock-ask-single");
	let mut session = boot("dock-ask-single-form");
	for line in [
		"size 375 667 2",
		"phone",
		"home-indicator 0",
		"ready",
		&format!("surface-play {:?} until 1", path.display().to_string()),
		"wait 2500",
	] {
		run(&mut session, line);
	}
	std::fs::remove_file(&path).expect("the recording goes");
	for size in ["size 375 667 2", "size 375 400 2", "size 320 312 2"] {
		for line in [size, "wait 700"] {
			run(&mut session, line);
		}
		let sheet = rects(&mut session, ASK)[0];
		let form = rects(&mut session, &format!("{ASK} > .sf-list"))[0];
		let later = rects(&mut session, &format!("{ASK} [data-id$='actions/hide']"))[0];
		assert!(
			later.y >= form.y + form.h - 0.5 || later.y + later.h <= form.y + 0.5,
			"{size}: Later at {later:?} lies over the form at {form:?}"
		);
		assert!(
			later.h >= 44.0 && later.y >= sheet.y && later.y + later.h <= sheet.y + sheet.h + 0.5,
			"{size}: the sheet {sheet:?} cuts Later at {later:?}"
		);
	}
}

/// A tap into the sheet, which opens the keyboard, leaves Later the head
/// strip it floats in.
#[test]
fn a_tap_into_the_sheet_keeps_later_off_its_text() {
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	let question = format!("{ASK} > [data-role='omp.ask.question']");
	let list = format!("{ASK} > .sf-list");
	let field = format!("{list} .sf-editor");
	let form = single_form("dock-ask-tapped");
	let asks = [
		("dock-ask-tapped-question", play("omp-panel-ask.jsonl", 1), &question, vec![
			&question, &list,
		]),
		(
			"dock-ask-tapped-form",
			format!("surface-play {:?} until 1", form.display().to_string()),
			&field,
			vec![&list],
		),
	];
	for (name, ask, tap, texts) in asks {
		let mut session = boot(name);
		for line in ["size 375 667 2", "phone", "home-indicator 0", "ready", &ask, "wait 2500"] {
			run(&mut session, line);
		}
		run(&mut session, &format!("click {tap}"));
		for size in ["size 375 667 2", "size 375 460 2"] {
			for line in [size, "wait 900"] {
				run(&mut session, line);
			}
			// The tap engaged the pane.
			rects(&mut session, "#panel.ph-typing");
			let later = rects(&mut session, &format!("{ASK} [data-id$='actions/hide']"))[0];
			for text in &texts {
				let text = rects(&mut session, text)[0];
				assert!(
					later.y >= text.y + text.h - 0.5 || later.y + later.h <= text.y + 0.5,
					"{name}, {size}: Later at {later:?} lies over {text:?}"
				);
			}
		}
	}
	std::fs::remove_file(&form).expect("the recording goes");
}

#[test]
fn the_drawer_leaves_the_transcript_where_the_user_scrolled_it() {
	const FIELD: &str = ".sf-col[data-role='omp.ask.card'] .sf-editor";
	let mut session = inline_ask("inline-ask-drawer", FIELD);
	let bar = spans(&mut session, ".tv")[0].0;
	let dock = spans(&mut session, ".tv-dock")[0].0;
	// Cut by the dock, then by the top bar.
	for (edge, top) in [(dock, dock - 18.0), (bar, bar - 24.0)] {
		let by = spans(&mut session, FIELD)[0].0 - top;
		for line in ["hover .tv", &format!("wheel 0 {by}"), "wait 500"] {
			run(&mut session, line);
		}
		let before = spans(&mut session, FIELD)[0];
		assert!(before.0 < edge && before.1 > edge, "{before:?} is not cut at {edge}");
		for line in [
			"touch down 1 3 300",
			"touch move 1 20 300 steps 4",
			"touch move 1 250 300 steps 12",
			"wait 200",
		] {
			run(&mut session, line);
		}
		let out = rects(&mut session, "#tn-ph-win")[0];
		assert!(out.x > 100.0, "the drawer is not out: the window is at {out:?}");
		for line in ["touch move 1 3 300 steps 12", "touch up 1 3 300", "wait 900"] {
			run(&mut session, line);
		}
		let window = rects(&mut session, "#tn-ph-win")[0];
		assert!(window.x.abs() < 0.5, "the drawer is still out: {window:?}");
		let after = spans(&mut session, FIELD)[0];
		assert!((after.0 - before.0).abs() < 1.0, "the field jumped from {before:?} to {after:?}");
	}
}

/// omp's ask in the place of a composer that had drawn its model and effort,
/// with a countdown, a Note and a question of several paragraphs: in a short
/// window, with Tern's key row taking more of it as the user types, and with
/// an answer's preview over the answers too.
#[test]
fn a_question_in_a_composers_place_keeps_one_footer_line_over_the_keyboard() {
	const TALL: &str = "omp-panel-ask-tall.jsonl";
	const ASK: &str = ".sf-col[data-role='omp.editor.ask']";
	const FOOT: &str = ".sf-col[data-role='omp.editor.ask'] > [data-role='omp.actions']";
	let recorded = checkout::crate_dir().join("goldens/fixtures").join(TALL);
	let recorded = std::fs::read_to_string(recorded).expect("the recording");
	let previewed: Vec<String> = recorded
		.lines()
		.map(|line| {
			let mut frame: serde_json::Value = serde_json::from_str(line).expect("a recorded line");
			for op in frame["body"]["ops"].as_array_mut().into_iter().flatten() {
				if op[0] == "add" && op[4]["p"]["role"] == "omp.editor.ask" {
					let kids = op[4]["c"].as_array_mut().expect("the ask's nodes");
					kids.insert(
						2,
						serde_json::json!({"id": "preview", "k": "md", "p": {
							"role": "omp.ask.preview", "text": "Keeps the last frames.",
						}}),
					);
				}
			}
			frame.to_string()
		})
		.collect();
	let path = std::env::temp_dir().join(format!("dock-ask-preview-{}.jsonl", std::process::id()));
	std::fs::write(&path, previewed.join("\n") + "\n").expect("a recording to play");
	let preview = format!("surface-play {:?} from 1 until 2", path.display().to_string());
	for (name, typing, ask) in [
		("dock-ask-footer", false, resume(TALL, 1, 2)),
		("dock-ask-footer-typing", true, resume(TALL, 1, 2)),
		("dock-ask-footer-preview", true, preview),
	] {
		let mut session = boot(name);
		if typing {
			type_on_a_small_phone(&mut session, TALL, ".tv-dock .sf-editor");
		} else {
			for line in
				["size 320 312 3", "phone", "home-indicator 0", "ready", &play(TALL, 1), "wait 500"]
			{
				run(&mut session, line);
			}
		}
		for line in [&ask, "wait 2500"] {
			run(&mut session, line);
		}
		let previews =
			run(&mut session, &format!("dump {ASK} > [data-role='omp.ask.preview']")).expect("dump");
		assert_eq!(
			previews["elements"]
				.as_array()
				.is_some_and(|e| !e.is_empty()),
			name.ends_with("preview"),
			"{name}: {previews}"
		);
		let sheet = rects(&mut session, ASK)[0];
		let foot = rects(&mut session, FOOT)[0];
		let buttons = rects(&mut session, &format!("{FOOT} > [data-role='omp.btn']"));
		assert_eq!(buttons.len(), 4, "Later, Note, Skip and Next: {buttons:?}");
		for b in &buttons {
			assert!(
				b.h >= 44.0
					&& (b.y - buttons[0].y).abs() < 0.5
					&& b.x >= foot.x
					&& b.x + b.w <= foot.x + foot.w + 0.5,
				"{name}: the footer {foot:?} breaks or cuts its buttons: {buttons:?}"
			);
			assert!(
				b.y + b.h <= sheet.y + sheet.h + 0.5,
				"{name}: the sheet {sheet:?} cuts its button {b:?}"
			);
		}
	}
	std::fs::remove_file(&path).expect("the recording goes");
}

#[test]
fn a_long_questions_paragraphs_scroll_one_after_another() {
	const TALL: &str = "omp-panel-ask-tall.jsonl";
	const QUESTION: &str =
		".sf-col[data-role='omp.editor.ask'] > .sf-md[data-role='omp.ask.question']";
	for (name, size) in
		[("dock-ask-read", "size 390 844 3"), ("dock-ask-read-short", "size 320 312 3")]
	{
		let mut session = boot(name);
		for line in [
			size,
			"phone",
			"home-indicator 0",
			"ready",
			&play(TALL, 1),
			"wait 500",
			&resume(TALL, 1, 2),
			"wait 2500",
		] {
			run(&mut session, line);
		}
		let paragraphs = format!("{QUESTION} > .md > p");
		let laid = spans(&mut session, &paragraphs);
		assert!(laid.len() >= 4, "the question's paragraphs: {laid:?}");
		for pair in laid.windows(2) {
			assert!(pair[0].1 <= pair[1].0 + 0.5, "{size}: paragraphs overlap: {laid:?}");
		}
		for line in [&format!("hover {QUESTION}"), "wheel 0 3000", "wait 500"] {
			run(&mut session, line);
		}
		let view = spans(&mut session, QUESTION)[0];
		let end = spans(&mut session, &format!("{QUESTION} > .md"))
			.last()
			.expect("the last block")
			.1;
		// A scroller's range is whole pixels: less than one may stay under its
		// edge.
		assert!(end < view.1 + 1.0, "{size}: the question ends at {end}, never in {view:?}");
	}
}

/// The Review step's notice takes a line less once the sheet is drawn smaller:
/// the sheet still settles on one size that fits, and grows back with its room.
#[test]
fn a_sheet_whose_notice_wraps_settles_on_one_size() {
	const SHEET: &str = ".sf-col[data-role='omp.editor.ask']";
	let foot = format!("{SHEET} > [data-role='omp.actions']");
	let submit = format!("{foot} > [data-id$='actions/submit']");
	let mut session = boot("dock-ask-review");
	for line in [
		"size 375 667 2",
		"phone",
		"home-indicator 0",
		"ready",
		&play("omp-panel-ask-multi.jsonl", 9),
		"wait 2500",
	] {
		run(&mut session, line);
	}
	let mut moving = Vec::new();
	// The height from which the notice takes one line less at the smaller size.
	for (font, width, wraps) in [(14, 320, 332), (16, 360, 356), (16, 375, 372), (17, 390, 388)] {
		run(&mut session, &format!("ui-font-size {font}"));
		run(&mut session, &format!("size {width} 667 2"));
		run(&mut session, "wait 300");
		let full = rects(&mut session, &submit)[0].h;
		let mut shrunk = 0;
		for height in [300, wraps, wraps + 8] {
			let when = format!("font {font}, {width}x{height}");
			run(&mut session, &format!("size {width} {height} 2"));
			run(&mut session, "wait 300");
			let first = rects(&mut session, &submit)[0];
			let (mut heights, mut busy) = (Vec::new(), true);
			// Past the sheet's transitions, which a new size starts anew.
			for _ in 0..20 {
				run(&mut session, "wait 45");
				heights.push(rects(&mut session, &submit)[0].h);
				let stats = run(&mut session, "stats").expect("stats");
				// A layout that never settles always wants the next frame at once.
				busy &= stats["animating"]["nextTimer"]
					.as_f64()
					.is_some_and(|ms| ms <= 0.0);
			}
			if busy || heights.iter().any(|h| (h - first.h).abs() > 0.1) {
				moving.push(format!("{when}: {} then {heights:?}, busy {busy}", first.h));
			}
			let (sheet, foot) = (rects(&mut session, SHEET)[0], rects(&mut session, &foot)[0]);
			assert!(
				foot.y >= sheet.y && foot.y + foot.h <= sheet.y + sheet.h + 0.5,
				"{when}: the sheet {sheet:?} cuts its footer {foot:?}"
			);
			shrunk += usize::from(first.h < full - 0.5);
		}
		assert!(shrunk > 0, "font {font}, {width}: no window drew the sheet smaller");
		run(&mut session, &format!("size {width} 667 2"));
		run(&mut session, "wait 300");
		let again = rects(&mut session, &submit)[0].h;
		assert!((again - full).abs() < 0.1, "font {font}, {width}: {again}, not {full} again");
	}
	assert!(moving.is_empty(), "the sheet never settles:\n{}", moving.join("\n"));
}

/// Interface font sizes: the smallest, the default, a larger and the largest.
const EVERY_FONT: [u32; 4] = [8, 13, 16, 32];
/// Windows a phone's keyboard, key row and browser bars leave: the shortest,
/// both sides of the heights where the styles change (420px the sheet's,
/// 520px the top bar's), and a phone on its side.
const WINDOWS: [(u32, u32); 8] =
	[(320, 312), (320, 420), (320, 421), (320, 521), (375, 312), (375, 421), (375, 520), (568, 320)];

/// Asserts every button of the sheet's footer is whole in it and a finger's
/// size, in chat style `style`, with and without tabs, before a tap in the
/// sheet and after one, which shows the key row over the sheet's foot, at the
/// interface's smallest, default, larger and largest font sizes.
fn assert_footer_whole(style: &str) {
	const SHEET: &str = ".sf-col[data-role='omp.editor.ask']";
	let buttons = format!("{SHEET} > [data-role='omp.actions'] > [data-role='omp.btn']");
	// The same long question without its tabs.
	let tabbed = checkout::crate_dir().join("goldens/fixtures/omp-panel-ask-tall.jsonl");
	let recorded = std::fs::read_to_string(&tabbed).expect("the recording");
	let single: Vec<String> = recorded
		.lines()
		.map(|line| {
			let mut frame: serde_json::Value = serde_json::from_str(line).expect("a recorded line");
			for op in frame["body"]["ops"].as_array_mut().into_iter().flatten() {
				if op[4]["p"]["role"] == "omp.editor.ask" {
					let parts = op[4]["c"].as_array_mut().expect("the ask's parts");
					parts.retain(|part| part["p"]["role"] != "omp.ask.head");
				}
			}
			frame.to_string()
		})
		.collect();
	let path = std::env::temp_dir().join(format!("ask-single-{style}-{}.jsonl", std::process::id()));
	std::fs::write(&path, single.join("\n") + "\n").expect("a recording to play");
	let mut cut = Vec::new();
	for (name, recording) in [("tabs", &tabbed), ("no tabs", &path)] {
		let mut session = boot(&format!("dock-ask-footer-{style}-{name}"));
		for line in [
			&format!("palette \"Chat style: {style}\""),
			"key Enter",
			"wait 500",
			"size 375 667 2",
			"phone",
			"home-indicator 0",
			"ready",
			&format!("surface-play {:?} until 2", recording.display().to_string()),
			"wait 1500",
		] {
			run(&mut session, line);
		}
		for tapped in [false, true] {
			if tapped {
				run(&mut session, "size 375 667 2");
				run(&mut session, "wait 300");
				run(&mut session, &format!("click {SHEET} > [data-role='omp.ask.question']"));
				run(&mut session, "wait 700");
			}
			for font in EVERY_FONT {
				run(&mut session, &format!("ui-font-size {font}"));
				for (width, height) in WINDOWS {
					run(&mut session, &format!("size {width} {height} 2"));
					run(&mut session, "wait 300");
					let when = format!("{name}, tapped {tapped}, font {font}, {width}x{height}");
					let foot = spans(&mut session, ".tv-dock")[0].1;
					let row = f64::from(height) - foot;
					assert_eq!(row >= 40.0, tapped, "{when}: {row} px of key row");
					let sheet = rects(&mut session, SHEET)[0];
					let laid = rects(&mut session, &buttons);
					assert_eq!(laid.len(), 4, "{when}: {laid:?}");
					cut.extend(
						laid
							.iter()
							.filter(|b| {
								b.w < 43.9
									|| b.h < 43.9
									|| b.x < sheet.x - 0.5
									|| b.x + b.w > sheet.x + sheet.w + 0.5
									|| b.y < sheet.y - 0.5
									|| b.y + b.h > sheet.y + sheet.h + 0.5
							})
							.map(|b| format!("{when}: {b:?} in {sheet:?}")),
					);
				}
			}
		}
	}
	std::fs::remove_file(&path).expect("the recording goes");
	assert!(cut.is_empty(), "{style}: {} buttons cut or small:\n{}", cut.len(), cut.join("\n"));
}

#[test]
fn the_footer_stays_whole_in_reader() {
	assert_footer_whole("Reader");
}

#[test]
fn the_footer_stays_whole_in_spine() {
	assert_footer_whole("Spine");
}

#[test]
fn the_footer_stays_whole_in_console() {
	assert_footer_whole("Console");
}

/// The sheet in chat style `style`, playing `recording` up to frame `until`.
fn styled_sheet(style: &str, name: &str, recording: &str) -> Session<Tern> {
	let mut session = boot(&format!("dock-ask-{name}-{style}"));
	for line in [
		&format!("palette \"Chat style: {style}\""),
		"key Enter",
		"wait 500",
		"size 375 667 2",
		"phone",
		"home-indicator 0",
		"ready",
		recording,
		"wait 1500",
	] {
		run(&mut session, line);
	}
	session
}

/// Asserts the sheet is the same at one window size, from its first frame on,
/// whether the window shrank or grew to it, in chat style `style`.
fn assert_one_size(style: &str) {
	const SHEET: &str = ".sf-col[data-role='omp.editor.ask']";
	let submit = format!("{SHEET} > [data-role='omp.actions'] > [data-id$='actions/submit']");
	let mut session = styled_sheet(style, "one-size", &play("omp-panel-ask-multi.jsonl", 9));
	let mut off = Vec::new();
	let mut shrunk = 0;
	for font in EVERY_FONT {
		run(&mut session, &format!("ui-font-size {font}"));
		// Windows where the text takes fewer lines at a smaller size, on both
		// sides of 420px, where the sheet's spacing changes.
		for (width, height) in [(320, 332), (375, 364), (320, 420), (375, 428)] {
			let mut sizes = Vec::new();
			for from in [280, 667] {
				run(&mut session, &format!("size {width} {from} 2"));
				run(&mut session, "wait 700");
				let before = rects(&mut session, &submit)[0].h;
				run(&mut session, &format!("size {width} {height} 2"));
				for wait in ["wait 34", "wait 700"] {
					run(&mut session, wait);
					sizes.push((rects(&mut session, SHEET)[0].h, rects(&mut session, &submit)[0].h));
				}
				shrunk += usize::from(from == 667 && sizes[0].1 < before - 0.5);
			}
			if sizes
				.iter()
				.any(|s| (s.0 - sizes[0].0).abs() > 0.5 || (s.1 - sizes[0].1).abs() > 0.1)
			{
				off.push(format!("font {font}, {width}x{height}: {sizes:?}"));
			}
		}
	}
	assert!(shrunk > 0, "{style}: no window drew the sheet smaller");
	assert!(off.is_empty(), "{style}: {} windows with two sizes:\n{}", off.len(), off.join("\n"));
}

#[test]
fn the_sheet_has_one_size_in_a_window_in_reader() {
	assert_one_size("Reader");
}

#[test]
fn the_sheet_has_one_size_in_a_window_in_spine() {
	assert_one_size("Spine");
}

#[test]
fn the_sheet_has_one_size_in_a_window_in_console() {
	assert_one_size("Console");
}

/// The questions, their Review step and its notice come and go in one window:
/// the sheet is then as large as in a window that just got that size.
#[test]
fn the_sheet_takes_its_size_anew_as_its_parts_change() {
	const FIXTURE: &str = "omp-panel-ask-multi.jsonl";
	const SHEET: &str = ".sf-col[data-role='omp.editor.ask']";
	let buttons = format!("{SHEET} > [data-role='omp.actions'] > [data-role='omp.btn']");
	let size =
		|session: &mut Session<Tern>| (rects(session, SHEET)[0].h, rects(session, &buttons)[0].h);
	let mut off = Vec::new();
	for style in ["Reader", "Spine", "Console"] {
		let mut session = styled_sheet(style, "parts", &play(FIXTURE, 1));
		for (font, width) in [(16, 320), (16, 375), (32, 375)] {
			run(&mut session, &format!("ui-font-size {font}"));
			// The notice takes a line less at the smaller size in these.
			for height in [396, 420] {
				run(&mut session, &format!("size {width} {height} 2"));
				for (from, until) in [(0, 1), (1, 9), (9, 10), (0, 1)] {
					let line = if from == 0 {
						play(FIXTURE, until)
					} else {
						resume(FIXTURE, from, until)
					};
					run(&mut session, &line);
					run(&mut session, "wait 1200");
					let changed = size(&mut session);
					for line in
						[&format!("size {width} 667 2"), "wait 500", &format!("size {width} {height} 2")]
					{
						run(&mut session, line);
					}
					run(&mut session, "wait 500");
					let fresh = size(&mut session);
					if (changed.0 - fresh.0).abs() > 0.5 || (changed.1 - fresh.1).abs() > 0.1 {
						off.push(format!(
							"{style}, font {font}, {width}x{height}, frame {until}: {changed:?}, not \
							 {fresh:?}"
						));
					}
				}
			}
		}
	}
	assert!(off.is_empty(), "{} sheets kept another's size:\n{}", off.len(), off.join("\n"));
}

/// omp's activity line over the sheet stays drawn a moment after omp dropped
/// it: the sheet then takes the room it leaves.
#[test]
fn the_sheet_takes_the_room_of_a_line_that_left() {
	const SHEET: &str = ".sf-col[data-role='omp.editor.ask']";
	let submit = format!("{SHEET} > [data-role='omp.actions'] > [data-id$='actions/submit']");
	let recorded = checkout::crate_dir().join("goldens/fixtures/omp-panel-ask-multi.jsonl");
	let recorded = std::fs::read_to_string(recorded).expect("the recording");
	let mut lines: Vec<String> = recorded.lines().take(10).map(str::to_owned).collect();
	let mut frame = |s: u32, op: serde_json::Value| {
		let mut line: serde_json::Value = serde_json::from_str(&lines[9]).expect("a frame");
		line["body"]["s"] = s.into();
		line["body"]["ops"] = serde_json::json!([op]);
		lines.push(line.to_string());
	};
	let line = serde_json::json!({
		"id": "act", "k": "row", "p": {"role": "omp.hud.activity"},
		"c": [{"id": "act.t", "k": "text", "p": {"role": "omp.working", "text": "Working"}}],
	});
	frame(9, serde_json::json!(["add", "act", "7", "8", line]));
	frame(10, serde_json::json!(["del", "act"]));
	let path = std::env::temp_dir().join(format!("dock-ask-line-{}.jsonl", std::process::id()));
	std::fs::write(&path, lines.join("\n") + "\n").expect("a recording to play");
	let path_text = path.display().to_string();
	let mut off = Vec::new();
	let mut taller = 0;
	for style in ["Reader", "Spine", "Console"] {
		let mut session = styled_sheet(style, "line", &format!("surface-play {path_text:?} until 8"));
		for (font, width) in [(16, 320), (16, 375), (32, 375)] {
			run(&mut session, &format!("ui-font-size {font}"));
			for height in [308, 436] {
				run(&mut session, &format!("size {width} {height} 2"));
				run(&mut session, &format!("surface-play {path_text:?} until 8"));
				run(&mut session, "wait 500");
				let alone = rects(&mut session, &submit)[0].h;
				run(&mut session, &format!("surface-play {path_text:?} from 8 until 9"));
				run(&mut session, "wait 500");
				taller += usize::from(rects(&mut session, &submit)[0].h < alone - 0.1);
				run(&mut session, &format!("surface-play {path_text:?} from 9 until 10"));
				run(&mut session, "wait 700");
				let after = rects(&mut session, &submit)[0].h;
				if (after - alone).abs() > 0.1 {
					off.push(format!("{style}, font {font}, {width}x{height}: {after}, not {alone}"));
				}
			}
		}
	}
	std::fs::remove_file(&path).expect("the recording goes");
	assert!(taller > 0, "the line took no room from the sheet");
	assert!(off.is_empty(), "{} sheets stayed small:\n{}", off.len(), off.join("\n"));
}

/// The form's list, and the field typed in it.
const FORM_LIST: &str = ".sf-col[data-role='omp.editor.ask'] > .sf-list";
const FORM_FIELD: &str = ".sf-col[data-role='omp.editor.ask'] > .sf-list .sf-editor";

/// Asserts the field typed in shows whole where the list has room for it, else
/// in part, in chat style `style`: once the keyboard opened, also as the tap
/// still lays the sheet out, and once the room grew again.
fn assert_field_whole(style: &str) {
	let mut cut = Vec::new();
	let mut whole = 0;
	for font in EVERY_FONT {
		let form = play("omp-panel-ask-form.jsonl", 1);
		let mut session = styled_sheet(style, &format!("field-{font}"), &form);
		run(&mut session, &format!("ui-font-size {font}"));
		for (width, height, low) in
			[(320, 568, 312), (320, 568, 240), (375, 667, 407), (375, 667, 260), (390, 844, 508)]
		{
			run(&mut session, &format!("size {width} {height} 2"));
			run(&mut session, "wait 700");
			run(&mut session, &format!("click {FORM_FIELD}"));
			for window in [low, low + 30, low + 60, low + 90] {
				run(&mut session, &format!("size {width} {window} 2"));
				run(&mut session, "wait 700");
				let view = spans(&mut session, FORM_LIST)[0];
				let field = spans(&mut session, FORM_FIELD)[0];
				let fits = field.1 - field.0 <= view.1 - view.0;
				whole += usize::from(fits);
				let shows = if fits {
					field.0 >= view.0 - 0.5 && field.1 <= view.1 + 0.5
				} else {
					field.0 < view.1 && field.1 > view.0
				};
				if !shows {
					cut.push(format!("font {font}, {width}x{window} from {low}: {field:?} in {view:?}"));
				}
			}
		}
	}
	assert!(whole > 0, "{style}: no list had room for its field");
	assert!(cut.is_empty(), "{style}: the field typed in is cut:\n{}", cut.join("\n"));
}

/// The user scrolled the field typed in partly out of a list too short for it:
/// there it stays as the room grows.
#[test]
fn a_growing_sheet_leaves_the_field_where_the_user_scrolled_it() {
	let mut session = styled_sheet("Spine", "field-scrolled", &play("omp-panel-ask-form.jsonl", 1));
	let head = |session: &mut Session<Tern>| {
		spans(session, FORM_FIELD)[0].0 - spans(session, FORM_LIST)[0].0
	};
	for line in ["size 320 568 2", "wait 700", &format!("click {FORM_FIELD}"), "size 320 240 2"] {
		run(&mut session, line);
	}
	run(&mut session, "wait 700");
	let shown = head(&mut session);
	run(&mut session, &format!("hover {FORM_LIST}"));
	run(&mut session, "wheel 0 -40");
	run(&mut session, "wait 700");
	let scrolled = head(&mut session);
	assert!(scrolled > shown + 4.0, "the wheel moved the field from {shown} to {scrolled}");
	let mut cut = false;
	for height in [270, 300, 312, 330] {
		run(&mut session, &format!("size 320 {height} 2"));
		run(&mut session, "wait 700");
		let now = head(&mut session);
		assert!((now - scrolled).abs() < 0.6, "at {height}px it moved from {scrolled} to {now}");
		let view = spans(&mut session, FORM_LIST)[0];
		let field = spans(&mut session, FORM_FIELD)[0];
		cut |= field.1 > view.1 + 1.0 && field.1 - field.0 <= view.1 - view.0;
	}
	assert!(cut, "no list had room for the field scrolled out of it");
}

#[test]
fn the_field_typed_in_shows_whole_over_the_keyboard_in_reader() {
	assert_field_whole("Reader");
}

#[test]
fn the_field_typed_in_shows_whole_over_the_keyboard_in_spine() {
	assert_field_whole("Spine");
}

#[test]
fn the_field_typed_in_shows_whole_over_the_keyboard_in_console() {
	assert_field_whole("Console");
}
