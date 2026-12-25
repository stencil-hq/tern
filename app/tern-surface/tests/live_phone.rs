//! omp's `/live` call panel on a phone: the composer's corners in the dock,
//! the microphone as its Mute button, omp's speaker button and an End call in
//! the same red in every theme, for the trees current and older omp builds
//! send.

use serde_json::{Value, json};
use stencil_icons::IconHandle;
use stencil_math::Rect;
use stencil_ui::{
	color::Rgba8,
	css::{self, Property},
};
use tern_icons::Icon;

use crate::support::Pane;

/// The trees omp builds send for the call panel.
#[derive(Clone, Copy, Debug)]
enum Tree {
	/// The buttons in a row of their own inside the actions row (omp 19.8.9 and
	/// later).
	Grouped,
	/// The buttons straight in the actions row (omp 19.8.8 and older).
	Loose,
	/// Neither device buttons nor a voice model yet (omp 19.3.0).
	Wave,
	/// The phase in words only, in a row over a level meter (omp before
	/// 19.3.0).
	Level,
}

impl Tree {
	const ALL: [Self; 4] = [Self::Grouped, Self::Loose, Self::Wave, Self::Level];
	/// The trees that say in a dot whether the call is muted.
	const DOTTED: [Self; 3] = [Self::Grouped, Self::Loose, Self::Wave];

	/// The buttons its call shows on a phone, in order.
	const fn buttons(self) -> &'static [&'static str] {
		match self {
			Self::Grouped | Self::Loose => &["mute", "speaker", "end"],
			Self::Wave | Self::Level => &["mute", "end"],
		}
	}
}

/// The dock's call panel as omp sends it, on a phone whose theme has its own
/// control radius and a danger fill that is light and not red.
fn call(tree: Tree) -> Pane {
	call_on(tree, true)
}

/// [`call`], on a `phone` or a desktop.
fn call_on(tree: Tree, phone: bool) -> Pane {
	let mut pane = Pane::new();
	pane.phone = phone;
	let ui = &mut pane.app.ui;
	ui.set_viewport(390.0, 508.0, 1.0);
	let root = ui.root();
	ui.toggle_class(root, "tn-phone", phone);
	let errors = ui.add_sheet(
		"theme.css",
		":root { --bad-fill: cyan; --bad-fill-press: cyan; --ctl-r-touch: 5px; }",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let icon = |id: &str, name: &str| {
		json!({"id": id, "k": "button", "p": {"role": "omp.app.ibtn", "variant": "quiet", "icon": name,
		"actions": {"click": id}}})
	};
	let row = |id: &str, role: &str, kids: &[Value]| json!({"id": id, "k": "row", "p": {"role": role}, "c": kids});
	let word = json!({"id": "word", "k": "text", "p": {"text": "listening"}});
	let dot =
		json!({"id": "dot", "k": "text", "p": {"role": "omp.app.live.dot", "spans": [{"t": "●"}]}});
	let phase = row("phase", "omp.app.live.phase", &[dot, word.clone()]);
	let space = json!({"id": "space", "k": "spacer", "p": {"grow": 1}});
	let mic = icon("mic", "mic");
	let speaker = icon("speaker", "volume");
	let mute = json!({"id": "mute", "k": "button", "p": {"role": "omp.btn", "text": "Mute",
		"title": "Mute  ␣", "keys": ["space"], "actions": {"click": "mute"}}});
	let end = json!({"id": "end", "k": "button", "p": {
		"role": "omp.btn", "text": "End call", "tone": "error", "variant": "danger",
	}});
	let wave = json!({"id": "wave", "k": "meter", "p": {
		"role": "omp.app.live.wave", "style": "wave", "size": "lg", "value": 0.5,
	}});
	let body = match tree {
		Tree::Grouped => {
			let controls = row("controls", "omp.app.live.controls", &[mic, speaker, mute, end]);
			vec![wave, row("actions", "omp.actions", &[phase, space, controls])]
		},
		Tree::Loose => {
			vec![wave, row("actions", "omp.actions", &[phase, space, mic, speaker, mute, end])]
		},
		Tree::Wave => vec![wave, row("actions", "omp.actions", &[phase, space, mute, end])],
		Tree::Level => {
			let level =
				json!({"id": "level", "k": "meter", "p": {"style": "bar", "value": 0.5, "grow": 1}});
			vec![
				json!({"id": "head", "k": "row", "c": [word]}),
				row("wave", "omp.app.live.level", &[level]),
				row("actions", "omp.actions", &[space, mute, end]),
			]
		},
	};
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "slot", "k": "col", "c": [
				{"id": "dialog", "k": "col", "p": {"role": "omp.dock.dialog"}, "c": [
					{"id": "live", "k": "card", "p": {"role": "omp.app.live", "tone": "success"}, "c": body},
				]},
			]},
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}},
		]}],
	]));
	pane.sync();
	pane.pass(1000.0);
	pane
}

/// The computed background color of node `id`'s element.
fn fill(pane: &Pane, id: &str) -> Rgba8 {
	let el = pane.el(id).expect("drawn");
	match pane
		.app
		.ui
		.node(el)
		.style()
		.computed
		.get(Property::BackgroundColor)
	{
		css::Value::Color(c) => Rgba8(c.0.map(|v| (v * 255.0).round() as u8)),
		other => panic!("a background color, not {other:?}"),
	}
}

/// The computed corner radius of node `id`'s element.
fn corner(pane: &Pane, id: &str) -> String {
	let el = pane.el(id).expect("drawn");
	let style = &pane.app.ui.node(el).style().computed;
	style.get(Property::BorderTopLeftRadius).to_string()
}

/// The box of node `id`'s element.
fn area(pane: &mut Pane, id: &str) -> Rect {
	let el = pane.el(id).expect("drawn");
	pane.app.ui.rect(el).raw()
}

/// A finger rests on node `id`'s element.
fn hold(pane: &mut Pane, id: &str) {
	let el = pane.el(id).expect("drawn");
	let at = pane.middle(el);
	pane.touch_down(at);
	pane.pass(1000.0);
}

#[test]
fn the_call_panel_has_the_corners_of_the_composer_under_it() {
	let pane = call(Tree::Grouped);
	assert_eq!(corner(&pane, "dialog"), corner(&pane, "composer"));
}

#[test]
fn end_call_is_one_red_whatever_the_themes_danger_fill_and_darkens_under_a_finger() {
	let red = Rgba8::new(0xd5, 0x2e, 0x43, 255);
	let lightness = |c: Rgba8| c.rgb().to_oklch().0[0];
	for tree in Tree::ALL {
		let mut pane = call(tree);
		assert_eq!(fill(&pane, "end"), red, "{tree:?}");
		hold(&mut pane, "end");
		let pressed = fill(&pane, "end");
		assert_eq!(pressed.a(), 255, "{tree:?}: still solid");
		assert!(
			lightness(pressed) < lightness(red) - 0.02,
			"{tree:?}: {pressed:?} is not darker than {red:?}"
		);
	}
}

#[test]
fn a_calls_buttons_share_one_row_under_the_wave_across_the_card() {
	for (tree, width) in Tree::ALL.into_iter().flat_map(|t| [(t, 393.0), (t, 320.0)]) {
		let mut pane = call(tree);
		pane.app.ui.set_viewport(width, 568.0, 1.0);
		send(&mut pane, json!([["set", "end", {"text": "Anruf beenden"}]]));
		let [card, wave, mute, end] = ["live", "wave", "mute", "end"].map(|id| area(&mut pane, id));
		let row: Vec<Rect> = tree
			.buttons()
			.iter()
			.map(|id| area(&mut pane, id))
			.collect();
		let said = format!("{tree:?} at {width}: {card:?} {wave:?} {row:?}");
		assert!(mute.y >= wave.bottom(), "{said}");
		for pair in row.windows(2) {
			let gap = pair[1].x - pair[0].right();
			assert!((pair[0].y - pair[1].y).abs() < 1.0 && gap > 2.0 && gap < 12.0, "{said}");
		}
		assert!(row.iter().all(|b| b.w >= 44.0 && b.w <= end.w), "{said}");
		assert!(((mute.x - card.x) - (card.right() - end.right())).abs() < 1.0, "{said}");
	}
}

#[test]
fn a_calls_buttons_take_the_themes_radius_and_fit_a_finger() {
	for tree in Tree::ALL {
		let mut pane = call(tree);
		for id in tree.buttons() {
			assert_eq!(corner(&pane, id), "5px", "{tree:?}: {id}");
			let button = area(&mut pane, id);
			assert!(button.w >= 44.0 && button.h >= 44.0, "{tree:?}: {id} {button:?}");
		}
	}
}

/// Applies `ops` and draws them.
fn send(pane: &mut Pane, ops: Value) {
	pane.frame(ops);
	pane.sync();
	pane.pass(1000.0);
}

/// omp's dot before the phase reads `dot`.
fn say(pane: &mut Pane, dot: &str) {
	send(pane, json!([["set", "dot", {"spans": [{"t": dot}]}]]));
}

/// What Mute shows: whether as a muted microphone, or `None` as its words.
fn microphone(pane: &Pane) -> Option<bool> {
	let ui = &pane.app.ui;
	let el = pane.el("mute").expect("drawn");
	let name = ui.attr(el, "aria-label").and_then(|v| v.text());
	let glyph = ui
		.children(el)
		.iter()
		.find_map(|&root| IconHandle { root }.current(ui));
	let on = ui.has_class(el, "on");
	let Some(glyph) = glyph else {
		assert!(name.is_none() && !on && !ui.text_content(el).is_empty(), "its words, {name:?}");
		return None;
	};
	assert_eq!(ui.text_content(el), "", "no words beside the microphone");
	let muted = glyph == Icon::MicOff.any();
	assert!(muted || glyph == Icon::Mic.any(), "a microphone");
	assert_eq!(on, muted, "fill and glyph agree");
	assert!(ui.attr(el, "aria-pressed").is_none(), "the name says it already");
	let want = if muted {
		"Microphone muted. Unmute"
	} else {
		"Microphone on. Mute"
	};
	assert_eq!(name.as_deref(), Some(want));
	Some(muted)
}

#[test]
fn the_microphone_shows_what_omp_last_said_and_not_what_a_tap_asks_for() {
	for tree in Tree::DOTTED {
		let mut pane = call(tree);
		assert_eq!(microphone(&pane), Some(false), "{tree:?}");
		pane.events();
		for tap in ["first", "second"] {
			let at = area(&mut pane, "mute").center();
			pane.tap_at(at);
			pane.sync();
			let sent = pane.events();
			let acts = sent.iter().filter(|e| e["act"] == "mute").count();
			assert_eq!(acts, 1, "{tree:?}: {tap} tap sent {sent:?}");
			assert_eq!(microphone(&pane), Some(false), "{tree:?}: {tap} tap, omp has not answered");
		}
		// Muted, here or elsewhere; the words alone, in any language, say
		// nothing.
		say(&mut pane, "×");
		assert_eq!(microphone(&pane), Some(true), "{tree:?}");
		send(&mut pane, json!([["set", "mute", {"text": "Stummschaltung aus"}]]));
		assert_eq!(microphone(&pane), Some(true), "{tree:?}: a new label");
		say(&mut pane, "!");
		assert_eq!(microphone(&pane), Some(true), "{tree:?}: failed while muted");
		for live in ["○", "●", "»"] {
			say(&mut pane, "×");
			say(&mut pane, live);
			assert_eq!(microphone(&pane), Some(false), "{tree:?}: {live}");
		}
		say(&mut pane, "×");
		send(
			&mut pane,
			json!([["del", "phase"], ["add", "work", "actions", null,
			{"id": "work", "k": "spinner", "p": {"label": "working"}}]]),
		);
		assert_eq!(microphone(&pane), Some(false), "{tree:?}: working");
	}
}

#[test]
fn mute_keeps_its_words_while_omp_does_not_say_whether_the_call_is_muted() {
	assert_eq!(microphone(&call(Tree::Level)), None);
	for tree in Tree::DOTTED {
		let mut pane = call(tree);
		say(&mut pane, "×");
		say(&mut pane, "?");
		assert_eq!(microphone(&pane), None, "{tree:?}: an unknown dot");
		say(&mut pane, "×");
		assert_eq!(microphone(&pane), Some(true), "{tree:?}");
		send(&mut pane, json!([["del", "dot"]]));
		assert_eq!(microphone(&pane), None, "{tree:?}: no dot");
	}
}

#[test]
fn a_new_calls_microphone_does_not_take_over_what_omp_said_of_the_last_one() {
	let mut pane = call(Tree::Grouped);
	say(&mut pane, "×");
	assert_eq!(microphone(&pane), Some(true));
	send(&mut pane, json!([["del", "live"]]));
	send(
		&mut pane,
		json!([["add", "live", "dialog", null, {"id": "live", "k": "card",
			"p": {"role": "omp.app.live"}, "c": [
			{"id": "actions", "k": "row", "p": {"role": "omp.actions"}, "c": [
				{"id": "dot", "k": "text", "p": {"role": "omp.app.live.dot", "spans": [{"t": "!"}]}},
				{"id": "mute", "k": "button", "p": {"role": "omp.btn", "text": "Mute",
					"actions": {"click": "mute"}}},
			]},
		]}]]),
	);
	assert_eq!(microphone(&pane), None, "failed before omp said");
}

/// omp's list of speakers, over the call.
fn speakers(note: &str) -> Value {
	list("md", "Speaker", note)
}

/// A list of `size` without a search, named `title` over `note`.
fn list(size: &str, title: &str, note: &str) -> Value {
	json!(["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
		"title": title, "subtitle": note, "noun": "devices", "size": size, "layout": "rows",
		"items": [{"id": "host:a", "label": "Built-in"}, {"id": "remote:1", "label": "Remote: laptop"}],
		"order": ["host:a", "remote:1"], "selected": "host:a", "current": ["host:a"],
		"actions": [{"id": "close", "label": "Close", "keys": ["esc"], "end": true}],
	}}])
}

#[test]
fn a_phones_call_picks_its_speaker_only_and_a_desktops_keeps_all_four_buttons() {
	for tree in [Tree::Grouped, Tree::Loose] {
		for phone in [true, false] {
			let mut pane = call_on(tree, phone);
			// omp redraws them when a device changes.
			for id in ["mic", "speaker"] {
				send(&mut pane, json!([["set", id, {"title": "USB  o", "aria": "omp's"}]]));
			}
			let [mic, speaker] = ["mic", "speaker"].map(|id| pane.el(id).expect("drawn"));
			let ui = &pane.app.ui;
			assert_eq!(ui.node(mic).layout().has_box, !phone, "{tree:?}, phone: {phone}");
			assert!(ui.node(speaker).layout().has_box, "{tree:?}, phone: {phone}");
			let name = ui.attr(speaker, "aria-label").and_then(|v| v.text());
			let want = if phone {
				"Choose where the call's sound plays"
			} else {
				"USB"
			};
			assert_eq!(name.as_deref(), Some(want), "{tree:?}");
			assert_eq!(microphone(&pane), phone.then_some(false), "{tree:?}, phone: {phone}");
		}
	}
}

#[test]
fn picking_a_speaker_leaves_the_row_and_the_mute_as_they_were() {
	for (tree, dot) in [Tree::Grouped, Tree::Loose]
		.into_iter()
		.flat_map(|t| [(t, "●"), (t, "×")])
	{
		let mut pane = call(tree);
		say(&mut pane, dot);
		let row = |pane: &mut Pane| -> Vec<Rect> {
			tree.buttons().iter().map(|id| area(pane, id)).collect()
		};
		let (muted, before) = (Some(dot == "×"), row(&mut pane));
		pane.events();
		let at = area(&mut pane, "speaker").center();
		pane.tap_at(at);
		pane.sync();
		let sent = pane.events();
		let acts: Vec<&Value> = sent.iter().filter(|e| e["ev"] == "action").collect();
		assert!(acts.len() == 1 && acts[0]["act"] == "speaker", "{tree:?}: {sent:?}");
		// The list opens, and a pick closes it and reconnects the call; omp
		// says a muted call is muted throughout.
		let again = if dot == "×" { "×" } else { "○" };
		for ops in [
			json!([speakers("Both")]),
			json!([["del", "pk"], ["set", "dot", {"spans": [{"t": again}]}]]),
			json!([["set", "dot", {"spans": [{"t": dot}]}]]),
		] {
			send(&mut pane, ops);
			assert_eq!(microphone(&pane), muted, "{tree:?}, {dot}");
			assert_eq!(row(&mut pane), before, "{tree:?}, {dot}");
		}
	}
}

#[test]
fn a_sheets_note_shows_whole_under_done_at_any_sheet_and_text_size() {
	for (width, font) in [(393.0, 13.0), (320.0, 13.0), (393.0, 20.0), (320.0, 20.0)] {
		for (size, title, note) in [
			("md", "Speaker", "A remote viewer takes both microphone and speaker"),
			("md", "Speaker", "Eine entfernte Ansicht übernimmt Mikrofon und Lautsprecher"),
			("lg", "Copy", "Pick what to put on the clipboard"),
			("lg", "Models", "Cleared roles fall back to auto-selection"),
		] {
			let said = format!("{width}, {font}, {size}: {note:?}");
			let mut pane = call(Tree::Grouped);
			pane.app.ui.set_viewport(width, 568.0, 1.0);
			pane.ui_font = font;
			send(&mut pane, json!([list(size, title, note)]));
			let ui = &mut pane.app.ui;
			let [title, sub, done] = [".pk-title .t", ".pk-title .sub", ".pk-esc"]
				.map(|s| ui.query_all(s).expect("selector")[0]);
			for text in [title, sub] {
				let cut = ui.max_scroll(text);
				assert!(cut.x < 1.0 && cut.y < 1.0, "{said} cut by {cut:?}");
			}
			let [title, sub, done] = [title, sub, done].map(|el| ui.rect(el).raw());
			assert!(title.w > 0.0 && sub.w > 100.0, "{said}: {title:?} {sub:?}");
			assert!(sub.y >= done.center().y + 8.0, "{said}: {sub:?} beside {done:?}");
		}
	}
}

#[test]
fn a_question_as_a_sheets_title_shows_whole_and_a_long_one_leaves_its_answers_in_reach() {
	let question = "Your agent is asking to speak to a tool's manager.";
	for (size, width, font) in ["md", "lg"]
		.into_iter()
		.flat_map(|s| [(s, 393.0, 13.0), (s, 320.0, 13.0), (s, 393.0, 20.0), (s, 320.0, 20.0)])
	{
		for (title, long) in [(question.to_owned(), false), (question.repeat(20), true)] {
			let said = format!("{size}, {width}, {font}, long: {long}");
			let mut pane = call(Tree::Grouped);
			pane.app.ui.set_viewport(width, 568.0, 1.0);
			pane.ui_font = font;
			let note = if long { title.as_str() } else { "Both" };
			send(&mut pane, json!([list(size, &title, note)]));
			let ui = &mut pane.app.ui;
			let [title, sub, done, sheet, answers] =
				[".pk-title .t", ".pk-title .sub", ".pk-esc", ".pk-sheet", ".pk-list"]
					.map(|s| ui.query_all(s).expect("selector")[0]);
			let cut = ui.max_scroll(title);
			assert!(cut.x < 1.0 && (cut.y >= 1.0) == long, "{said}: cut by {cut:?}");
			let [title, sub, done, sheet, answers] =
				[title, sub, done, sheet, answers].map(|el| ui.rect(el).raw());
			// An ellipsis leaves nothing to scroll, and one line.
			assert!(title.h >= 40.0, "{said}: one line, {title:?}");
			assert!(title.right() <= done.x && title.bottom() <= sub.y, "{said}: {title:?} {sub:?}");
			assert!(done.w >= 44.0 && done.h >= 44.0, "{said}: {done:?}");
			assert!(
				answers.h >= 88.0 && answers.bottom() < sheet.bottom() + 1.0,
				"{said}: {answers:?}"
			);
			assert!(size == "lg" || sheet.h <= 568.0 * 0.88 + 1.0, "{said}: {sheet:?}");
		}
	}
}

#[test]
fn a_sheets_title_is_level_with_done_and_clear_of_the_note() {
	for size in ["md", "lg"] {
		let mut pane = call(Tree::Grouped);
		send(&mut pane, json!([list(size, "Speaker", "Both")]));
		let ui = &mut pane.app.ui;
		let [title, sub, done] = [".pk-title .t", ".pk-title .sub", ".pk-esc"]
			.map(|s| ui.query_all(s).expect("selector")[0])
			.map(|el| ui.rect(el).raw());
		let off = title.center().y - done.center().y;
		assert!(off.abs() < 1.0, "{size}: {title:?} is {off} off {done:?}");
		assert!(sub.y >= title.bottom(), "{size}: {sub:?} over {title:?}");
	}
}

#[test]
fn a_sheets_title_is_centered_and_ends_before_done_in_every_language() {
	for (size, width, font) in ["md", "lg"]
		.into_iter()
		.flat_map(|s| [(s, 393.0, 13.0), (s, 320.0, 13.0), (s, 393.0, 20.0)])
	{
		let mut pane = call(Tree::Grouped);
		pane.app.ui.set_viewport(width, 568.0, 1.0);
		pane.ui_font = font;
		let locales = stencil_i18n::available_locales();
		for tag in ["fil", "fr", "pt-BR", "ro"] {
			let locale = stencil_i18n::Locale::parse(tag).expect("a tag");
			assert!(locales.contains(&locale), "{tag} is shipped");
		}
		for locale in locales {
			let said = format!("{size}, {width}, {font}, {locale:?}");
			// The title's text (its box without padding), Done's and the sheet.
			let mut show = |title: &str| {
				stencil_i18n::with_locale(locale.clone(), || {
					send(&mut pane, json!([list(size, title, "Both")]));
				});
				let ui = &mut pane.app.ui;
				let [t, done, sheet] = [".pk-title .t", ".pk-done", ".pk-sheet"]
					.map(|s| ui.query_all(s).expect("selector")[0]);
				let pad = ui.node(t).layout().padding;
				let [t, done, sheet] = [t, done, sheet].map(|el| ui.rect(el).raw());
				send(&mut pane, json!([["del", "pk"]]));
				pane.pass(1000.0);
				(t.x + pad.left, t.right() - pad.right, done, sheet)
			};
			let (left, right, done, sheet) =
				show("Allow this command to change the files outside of the project?");
			assert!(done.w > 0.0 && right > left, "{said}: {left}..{right}, {done:?}");
			assert!(right <= done.x && left >= sheet.x, "{said}: {left}..{right}, {done:?}");
			if (width, font) == (393.0, 13.0) {
				let (left, right, _, sheet) = show("Speaker");
				let off = f32::midpoint(left, right) - sheet.center().x;
				assert!(off.abs() < 1.0, "{said}: {off} off center");
			}
		}
	}
}

#[test]
fn a_finger_scrolls_a_sheets_long_title_or_note_and_drags_the_sheet_by_a_short_one() {
	for (part, lines, long) in [
		(".pk-title .sub", 1, false),
		(".pk-title .sub", 40, true),
		(".pk-title .t", 1, false),
		(".pk-title .t", 40, true),
	] {
		let mut pane = call(Tree::Grouped);
		let text = vec!["a line of the question"; lines].join("\n");
		let sheet = if part == ".pk-title .t" {
			list("md", &text, "Both")
		} else {
			speakers(&text)
		};
		send(&mut pane, json!([sheet]));
		let [sheet, text] =
			[".pk-sheet", part].map(|s| pane.app.ui.query_all(s).expect("selector")[0]);
		let (at, top) = (pane.middle(text), pane.app.ui.rect(sheet).raw().y);
		pane.touch_down(at);
		// Up through a long text, and down to pull a sheet away.
		let step = if long { -20.0 } else { 20.0 };
		for n in 1..=3_u8 {
			pane.drag_to(at + stencil_math::Vec2::new(0.0, step * f32::from(n)));
			pane.pass(16.0);
		}
		let scrolled = pane.app.ui.node(text).scroll[1] > 0.0;
		let dragged = (pane.app.ui.rect(sheet).raw().y - top).abs() > 1.0;
		assert_eq!((scrolled, dragged), (long, !long), "{part}, {lines} lines");
	}
}
