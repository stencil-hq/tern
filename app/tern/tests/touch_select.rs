//! Which controls a finger reaches and who receives the next keystroke.
//! A terminal selection stays put with the keyboard down; a text field
//! keeps its input through a scope change and a keyboard resize.
//!
//! Replay marked output from the top row so the finger lands on the same
//! text regardless of the machine's shell, prompt and startup notices.

use serde_json::json;
use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;
use tern_surface::Chat;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Feed a completed command's output without waiting for a shell prompt or
/// a directory refresh. OSC 133 keeps the block boundaries selectable.
fn output(dir: &tempfile::TempDir, text: &str) -> String {
	let path = dir.path().join("output.txt");
	let block = format!("\\e[2J\\e[H\\e]133;C\\a{text}\\e]133;D;0\\a");
	std::fs::write(&path, block).expect("write terminal output");
	format!("feed {:?}", path.to_str().expect("test path"))
}

/// A menu mounted above the visible grid can exist without being tappable.
fn assert_tappable(session: &mut Session<Tern>, selector: &str) {
	let ui = &session.app().ui;
	let buttons = ui.query_all(selector).expect("selector");
	let &[button] = buttons.as_slice() else {
		panic!("expected one {selector}, got {}", buttons.len());
	};
	let at = ui.rect_now(button).raw().center();
	assert!(
		ui.hit_test(at.x, at.y)
			.is_some_and(|hit| ui.inclusive_ancestors(hit).any(|el| el == button)),
		"{selector} is not tappable at {at:?}"
	);
}

#[test]
fn a_long_press_selection_in_a_phone_terminal_keeps_the_keyboard_down() {
	let dir = tempfile::tempdir().expect("fixtures and shots");
	let here = env!("CARGO_MANIFEST_DIR");
	let args = vec![String::from("--dir"), String::from(here)];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
	session
		.open("touch-select", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	// The finger holds `error` on the top row, off the path link below.
	let feed = output(
		&dir,
		"error[E0425]: cannot find value `total` in this scope\n --> src/main.rs:12:5\n",
	);
	for line in [
		"phone",
		"home-indicator 34",
		&feed,
		r#"expect "error[E0425]""#,
		"wait 300",
		"touch down 1 40 70",
		"wait 600",
		"touch up 1 40 70",
		"wait 300",
	] {
		run(&mut session, line);
	}
	assert!(session.app().ui.query_all(".ph-typing").unwrap().is_empty(), "the keyboard stays down");
	assert_tappable(&mut session, ".ts-block");
}

#[test]
fn a_tablet_long_press_selects_shell_output_in_the_desktop_layout() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1180.0, height: 820.0, scale: 2.0 };
	session
		.open("tablet-select", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	let feed = output(&dir, &"selectable output\n".repeat(10));
	for line in [
		"phone",
		"layout tiles",
		&feed,
		r#"expect "selectable output""#,
		"wait 300",
		"touch down 1 50 120",
		"wait 600",
		"touch up 1 50 120",
		"wait 300",
	] {
		run(&mut session, line);
	}
	assert_tappable(&mut session, ".ts-copy");
}

fn phone(dir: &tempfile::TempDir) -> Session<Tern> {
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
	session
		.open("phone-input", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "phone");
	run(&mut session, "ready");
	session
}

fn tap(session: &mut Session<Tern>, selector: &str) {
	let ui = &session.app().ui;
	let node = ui.query_all(selector).unwrap()[0];
	let at = ui.rect_now(node).raw().center();
	tap_at(session, at.x, at.y);
}

fn tap_at(session: &mut Session<Tern>, x: f32, y: f32) {
	run(session, &format!("touch tap 1 {x} {y}"));
	run(session, "wait 300");
}

#[test]
fn a_phone_chat_can_return_from_less_than_a_screen_back_and_follow_output() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = "surface-play \"goldens/fixtures/omp-scrollback.jsonl\"";
	run(&mut session, &format!("{play} until s:1#134"));
	let at_end = |s: &mut Session<Tern>| s.app().ui.query_all(".tv.scrolled").unwrap().is_empty();
	assert!(at_end(&mut session));
	run(&mut session, "scroll 10");
	run(&mut session, "wait 500");
	assert!(!at_end(&mut session));
	assert_tappable(&mut session, ".tv-back");
	tap(&mut session, ".tv-back");
	run(&mut session, &format!("{play} from s:1#134 until s:1#138"));
	run(&mut session, "wait 800");
	assert!(at_end(&mut session), "the tap reached the live end");
	run(&mut session, &format!("{play} from s:1#138 until s:1#141"));
	assert!(at_end(&mut session), "the view followed the reply");
}

/// The button leaves where it stood instead of dropping onto the composer
/// while still visible, and once gone takes no taps.
#[test]
fn a_phone_chats_latest_button_fades_out_above_the_composer() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, "surface-play \"goldens/fixtures/omp-scrollback.jsonl\" until s:1#134");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 500");
	let rect = |s: &mut Session<Tern>, selector: &str| {
		let ui = &s.app().ui;
		ui.rect_now(ui.query_all(selector).unwrap()[0]).raw()
	};
	let opacity = |s: &mut Session<Tern>| {
		let ui = &s.app().ui;
		let button = ui.query_all(".tv-back").unwrap()[0];
		let style = &ui.node(button).style().computed;
		style
			.number(stencil_ui::css::Property::Opacity)
			.unwrap_or(1.0)
	};
	let button = rect(&mut session, ".tv-back");
	let dock = rect(&mut session, ".tv-dock");
	assert!(dock.h > 40.0 && button.bottom() <= dock.y, "shown above the composer");
	let at = button.center();
	run(&mut session, &format!("touch tap 1 {} {}", at.x, at.y));
	let left = (0..200).any(|_| {
		run(&mut session, "wait 8");
		session
			.app()
			.ui
			.query_all(".tv-back.scrolled")
			.unwrap()
			.is_empty()
	});
	assert!(left, "the tap reached the live end");
	assert!(opacity(&mut session) > 0.5, "it fades instead of vanishing");
	for _ in 0..12 {
		assert_eq!(rect(&mut session, ".tv-back"), button, "it fades where it stood");
		run(&mut session, "wait 16");
	}
	assert!(opacity(&mut session) < 0.01, "it is gone");
	let ui = &session.app().ui;
	let hit = ui.hit_test(at.x, at.y).expect("the transcript");
	assert!(ui.closest(hit, ".tv-back").is_none(), "nothing unseen takes the tap");
}

fn value(session: &mut Session<Tern>, selector: &str) -> String {
	let ui = &session.app().ui;
	ui.input_value(ui.query_all(selector).unwrap()[0])
		.to_owned()
}

fn keyboard_up(session: &mut Session<Tern>) {
	run(session, "home-indicator 0");
	run(session, "size 390 470 3");
	run(session, "wait 700");
}

fn typing(session: &mut Session<Tern>) -> bool {
	let ui = &session.app().ui;
	ui.focused()
		.is_some_and(|node| ui.has_class(node, "tv-input"))
}

#[test]
fn a_tap_on_interactive_console_output_keeps_the_keyboard_input_focused() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, r#"surface-play "goldens/fixtures/omp-console-minimized.jsonl" until 1"#);
	run(&mut session, "wait 700");
	tap(&mut session, "[data-id='con.screen']");
	assert!(typing(&mut session));
}

#[test]
fn a_phone_terminals_scrollbar_keeps_the_keyboard_up() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let feed = output(&dir, &"scrollback\n".repeat(200));
	run(&mut session, &feed);
	run(&mut session, r#"expect "scrollback""#);
	run(&mut session, "wait 300");
	tap_at(&mut session, 100.0, 300.0);
	assert!(typing(&mut session), "a tap on the cells types");
	let ui = &session.app().ui;
	let bar = ui.query_all(".tv-bar.has").unwrap()[0];
	let at = ui.rect_now(bar).raw().center();
	let hit = ui.hit_test(at.x, at.y).expect("the scrollbar");
	assert_eq!(ui.closest(hit, ".tv-bar"), Some(bar), "the scrollbar takes the touch");
	run(&mut session, &format!("touch down 1 {} {}", at.x, at.y));
	run(&mut session, &format!("touch move 1 {} {} steps 6", at.x, at.y - 120.0));
	run(&mut session, "wait 100");
	assert!(typing(&mut session), "still typing as the scrollbar is dragged");
	run(&mut session, &format!("touch up 1 {} {}", at.x, at.y - 120.0));
	run(&mut session, "wait 300");
	tap_at(&mut session, at.x, at.y);
	assert!(typing(&mut session), "still typing after a tap on the scrollbar");
}

/// Play through `frame` and return the command for continuing the recording.
fn play_picker(session: &mut Session<Tern>, name: &str, frame: u32) -> String {
	let play = format!(r#"surface-play "goldens/fixtures/omp-picker-{name}.jsonl""#);
	run(session, &format!("{play} until s:1#{frame}"));
	run(session, "wait 900");
	play
}

#[test]
fn a_slash_command_hands_the_keyboard_to_search_but_not_to_a_choice_list() {
	for (name, before, open, search) in [("sessions", 10, 12, true), ("copy", 69, 70, false)] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		let play = play_picker(&mut session, name, before);
		tap(&mut session, "[data-role='omp.editor']");
		assert!(typing(&mut session), "{name}: typing the command");
		tap(&mut session, ".ph-strip .sf-item");
		assert!(typing(&mut session), "{name}: picking a suggestion");
		run(&mut session, &format!("{play} from s:1#{before} until s:1#{open}"));
		run(&mut session, "wait 700");
		assert_eq!(typing(&mut session), search, "{name}: keyboard after the command");
	}
}

#[test]
fn a_picker_opened_for_browsing_takes_typing_on_the_first_search_tap() {
	for (name, frame) in [("switch", 4), ("sessions", 12), ("models-search", 16)] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		play_picker(&mut session, name, frame);
		assert!(!typing(&mut session), "{name}: opening alone must not summon the keyboard");
		tap(&mut session, ".pk-search");
		assert!(typing(&mut session), "{name}: the search has the keyboard");
		keyboard_up(&mut session);
		assert_tappable(&mut session, ".pk-search");
		assert!(typing(&mut session), "{name}: still typing after the keyboard rose");
		if name == "models-search" {
			tap(&mut session, ".pk-segb");
			assert!(typing(&mut session), "changing the scope keeps the keyboard");
			// Replacing the recorded query asks the program to clear its
			// search before forwarding the text, not edit the composer.
			run(&mut session, "key Meta+a");
			run(&mut session, r#"commit "opus""#);
			let state = run(&mut session, "state").unwrap();
			let events = state["focused"]["surface_events"].as_array().unwrap();
			assert!(events.iter().any(|e| e["act"] == "clear"), "{events:?}");
		}
	}
}

#[test]
fn tablet_picker_search_takes_a_tap_above_the_text() {
	for (name, frame) in [("switch", 4), ("sessions", 12)] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		run(&mut session, "size 1024 768 2");
		run(&mut session, "layout tiles");
		play_picker(&mut session, name, frame);
		let ui = &session.app().ui;
		let field = ui.query_all(".pk-search").unwrap()[0];
		let at = ui.rect_now(field).raw().center();
		run(&mut session, &format!("touch tap 1 {} {}", at.x, at.y - 20.0));
		assert!(typing(&mut session), "{name}: the top of the search row types");
	}
}

#[test]
fn a_tap_below_the_tablet_grip_reaches_the_terminal() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	run(&mut session, "size 1280 800 2");
	run(&mut session, "layout rail");
	run(&mut session, "wait 500");
	let ui = &session.app().ui;
	let grip = ui.rect_now(ui.query_all(".tn-grip").unwrap()[0]).raw();
	tap_at(&mut session, grip.center().x, grip.bottom() + 16.0);
	assert!(typing(&mut session), "the drag target stole a tap on the terminal");
	tap(&mut session, ".tn-grip");
	assert_eq!(run(&mut session, "state").unwrap()["menu"], true);
}

#[test]
fn native_surface_fields_and_program_owned_codes_receive_their_own_input() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	let path = dir.path().join("fields.jsonl");
	let open = json!({"t": 0, "dir": "out", "verb": "o", "body": {"id": "s:1", "mode": "inline"}});
	let frame = json!({"t": 1, "dir": "out", "verb": "f", "body": {"sf": "s:1", "s": 1, "ops": [
		["add", "dock", "s:1", null, {"id": "dock", "k": "col", "c": [
			{"id": "name", "k": "el", "p": {"tag": "input", "placeholder": "Name"}},
			{"id": "note", "k": "el", "p": {"tag": "textarea", "placeholder": "Notes"}},
			{"id": "locked", "k": "otp", "p": {"disabled": true}},
			{"id": "code", "k": "otp", "p": {"text": ""}},
			{"id": "done", "k": "button", "p": {"text": "Done", "actions": {"click": "finish"}}}
		]}]
	]}});
	std::fs::write(&path, format!("{open}\n{frame}\n")).unwrap();
	run(&mut session, &format!("surface-play {path:?} until 1"));
	run(&mut session, "wait 700");
	tap(&mut session, "[data-id='locked'] .sf-otp-cell:nth-child(2)");
	assert!(!typing(&mut session));
	tap(&mut session, "[data-id='code'] .sf-otp-cell:nth-child(2)");
	assert!(typing(&mut session), "the code takes program input");
	for field in ["input.sf-el", "textarea.sf-el"] {
		tap(&mut session, field);
		run(&mut session, r#"commit "local""#);
		assert_eq!(value(&mut session, field), "local", "{field} lost typing to the terminal");
	}

	// Briefly focusing the grid on press would move Done by a whole
	// accessory row and make the finger miss it on release.
	let ui = &session.app().ui;
	let done = ui.query_all("[data-id='done']").unwrap()[0];
	let at = ui.rect_now(done).raw().center();
	run(&mut session, &format!("touch down 1 {} {}", at.x, at.y));
	run(&mut session, "wait 100");
	assert!(!typing(&mut session));
	run(&mut session, &format!("touch up 1 {} {}", at.x, at.y));
	run(&mut session, "wait 300");
	let state = run(&mut session, "state").unwrap();
	let events = state["focused"]["surface_events"].as_array().unwrap();
	assert!(events.iter().any(|e| e["act"] == "finish"), "{events:?}");
}

#[test]
fn mentions_keep_typing_through_a_scope_change_and_insertion() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	let play = r#"surface-play "goldens/fixtures/phone-omp-mention-bar.jsonl""#;
	run(&mut session, &format!("{play} until 1"));
	run(&mut session, "wait 600");
	tap(&mut session, "[data-role='omp.editor']");
	keyboard_up(&mut session);
	run(&mut session, &format!("{play} from 1 until 2"));
	run(&mut session, "wait 900");
	tap(&mut session, ".pk-sb:not(.off)");
	run(&mut session, &format!("{play} from 2 until 3"));
	run(&mut session, "wait 700");
	assert!(typing(&mut session), "switching scopes folded the composer");
	tap(&mut session, ".pk-row.sel");
	let state = run(&mut session, "state").unwrap();
	let events = state["focused"]["surface_events"].as_array().unwrap();
	assert!(events.iter().any(|e| e["act"] == "scope"));
	assert!(events.iter().any(|e| e["ev"] == "activate"));
	assert!(typing(&mut session), "inserting a mention ended typing");
}

#[test]
fn search_decoration_and_scope_taps_keep_the_query_editable() {
	let dir = tempfile::tempdir().unwrap();
	std::fs::create_dir(dir.path().join("src")).expect("create nested folder for search scope");
	let mut session = phone(&dir);
	run(&mut session, "files page src");
	run(&mut session, "wait 600");
	tap(&mut session, ".fb-spill");
	keyboard_up(&mut session);
	run(&mut session, r#"commit "r""#);
	// The folder scope sits between the root and ignored scopes.
	let here = ".fb-chip:nth-child(2):not(:last-child)";
	tap(&mut session, here);
	let ui = &session.app().ui;
	assert_eq!(ui.query_all(".fb-chip[aria-checked='true']").unwrap(), ui.query_all(here).unwrap());
	run(&mut session, r#"commit "s""#);
	assert_eq!(value(&mut session, ".fb-sin"), "rs");
	tap(&mut session, ".fb-spill .ico");
	run(&mut session, r#"commit "t""#);
	assert_eq!(value(&mut session, ".fb-sin"), "rst");
}

#[test]
fn a_phone_editor_key_is_not_a_parked_terminal() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	run(&mut session, "file scratch sample.rs");
	run(&mut session, "file goto 26");
	keyboard_up(&mut session);
	tap_at(&mut session, 220.0, 200.0);
	let before = run(&mut session, "state").unwrap();
	let ui = &session.app().ui;
	let key = ui
		.query_all(".ed-key")
		.unwrap()
		.into_iter()
		.find(|&key| ui.text_content(key) == ")")
		.expect("closing parenthesis");
	let at = ui.rect_now(key).raw().center();
	tap_at(&mut session, at.x, at.y);
	let after = run(&mut session, "state").unwrap();
	assert_eq!(after["focused"]["id"], before["focused"]["id"]);
	assert_ne!(after["file_blocks"][0]["caret"], before["file_blocks"][0]["caret"]);
}

#[test]
fn a_phone_filter_owns_its_whole_row_and_stays_above_the_sheet_footer() {
	let dir = tempfile::tempdir().unwrap();
	let mut session = phone(&dir);
	run(&mut session, "sqlite fixture sample");
	run(&mut session, "wait 700");
	tap(&mut session, ".sqp-filter input");
	run(&mut session, r#"commit "tr""#);
	assert_eq!(value(&mut session, ".sqp-filter input"), "tr", "pane grip stole the press");
	run(&mut session, "sqlite phone table tracks");
	run(&mut session, "sqlite phone filter album_id");
	run(&mut session, "wait 700");
	tap(&mut session, ".sqp-vin");
	run(&mut session, r#"commit "1""#);
	keyboard_up(&mut session);
	assert_tappable(&mut session, ".sqp-vin");
	let ui = &session.app().ui;
	let rect = |sel| ui.rect_now(ui.query_all(sel).unwrap()[0]).raw();
	let field = rect(".sqp-vin");
	let foot = rect(".ps-sheet > .ps-foot");
	assert!(field.y >= 0.0 && field.bottom() <= foot.y, "field {field:?}, footer {foot:?}");
	tap(&mut session, ".sqp-cchip:nth-child(3)");
	run(&mut session, r#"commit "2""#);
	assert_eq!(value(&mut session, ".sqp-vin"), "12");
}

#[test]
fn the_drawer_reveals_a_session_that_moved_to_the_top() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 550.0, scale: 2.0 };
	session
		.open("drawer", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "phone");
	run(&mut session, "ready");
	for i in 1..=6 {
		run(&mut session, &format!("session new project{i}"));
		run(&mut session, "ready");
	}
	run(&mut session, "click .ph-menu");
	run(&mut session, "wait 600");
	let ui = &mut session.app().ui;
	let last = *ui.query_all(".dw-space .dw-tab").unwrap().last().unwrap();
	let nav = ui.get_element_by_id("tn-dw-nav").unwrap();
	assert!(ui.rect_now(last).raw().bottom() > ui.rect_now(nav).raw().bottom());
	ui.scroll_into_view(last, stencil_ui::ScrollBlock::Nearest);
	let at = ui.rect(last).raw().center();
	run(&mut session, &format!("click {} {}", at.x, at.y));
	run(&mut session, "wait 600");
	run(&mut session, "click .ph-menu");
	run(&mut session, "wait 600");
	let ui = &session.app().ui;
	let visible = ui.rect_now(nav).raw();
	for selector in [".dw-space.on .dw-sh", ".dw-tab.on"] {
		let row = ui.rect_now(ui.query_all(selector).unwrap()[0]).raw();
		assert!(row.y >= visible.y && row.bottom() <= visible.bottom(), "{selector} off screen");
	}
}

/// A chat of `prompts`, each answered by a reply `lines` long, as a
/// recording to play: the fixture's opening, then every turn in one frame. A
/// null prompt leaves its reply without one.
fn chat(dir: &tempfile::TempDir, prompts: &[serde_json::Value], lines: usize) -> String {
	let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/goldens/fixtures/omp-scrollback.jsonl");
	let recorded = std::fs::read_to_string(fixture).expect("fixture");
	let mut out: Vec<String> = recorded.lines().take(11).map(String::from).collect();
	let mut add = |s: usize, id: String, role: &str, part: &serde_json::Value| {
		let node = json!({"id": id, "k": if role == "omp.user" { "card" } else { "col" },
			"p": {"role": role}, "c": [part]});
		out.push(
			json!({"t": 1_795_775_560_000_u64 + s as u64, "dir": "out", "verb": "f", "params": {},
				"body": {"sf": "s:1", "s": s, "ops": [["add", id, "main", null, node]]}})
			.to_string(),
		);
	};
	let mut s = 500;
	for (i, prompt) in prompts.iter().enumerate() {
		if !prompt.is_null() {
			add(s, format!("main/p{i}"), "omp.user", prompt);
		}
		let text = format!("Reply {i}.\n\n").repeat(lines);
		let reply = json!({"id": format!("main/r{i}/md"), "k": "md", "p": {"text": text}});
		add(s + 1, format!("main/r{i}"), "omp.assistant", &reply);
		s += 2;
	}
	let path = dir.path().join("chat.jsonl");
	std::fs::write(&path, out.join("\n")).expect("write chat");
	format!("surface-play {:?}", path.to_str().expect("test path"))
}

fn asks(n: usize) -> Vec<serde_json::Value> {
	(0..n)
		.map(|i| json!({"id": format!("main/p{i}/md"), "k": "md", "p": {"text": format!("ask {i}")}}))
		.collect()
}

fn texts(session: &mut Session<Tern>, selector: &str) -> Vec<String> {
	let ui = &session.app().ui;
	let found = ui.query_all(selector).unwrap();
	found.into_iter().map(|n| ui.text_content(n)).collect()
}

fn shown(session: &mut Session<Tern>, selector: &str) -> bool {
	!session.app().ui.query_all(selector).unwrap().is_empty()
}

/// Where the reply `n` starts on the screen.
fn reply_y(session: &mut Session<Tern>, n: usize) -> Option<f32> {
	let ui = &session.app().ui;
	let label = format!("Reply {n}.");
	let found = ui.query_all(".tv-block p").unwrap();
	let at = found.into_iter().find(|&p| ui.text_content(p) == label)?;
	Some(ui.rect_now(at).raw().y)
}

#[test]
fn a_tap_on_a_phone_chats_dashes_lists_every_prompt_and_a_choice_stays_put() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(300), 6);
	run(&mut session, &format!("{play} until s:1#1091"));
	run(&mut session, "wait 2500");
	assert!(!shown(&mut session, ".tv-bar.on"), "the dashes rest while reading");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	tap_at(&mut session, 368.0, 300.0);
	run(&mut session, "wait 900");
	let rows = texts(&mut session, ".ps-sheet .ps-row .ps-lbl");
	assert_eq!(rows.len(), 296, "the list has the prompts too close to draw");
	assert_eq!(rows[0], "ask 0");
	assert_eq!(texts(&mut session, ".ps-sheet .ps-row[aria-current=true]").len(), 1);
	assert_tappable(&mut session, ".ps-sheet .ps-row[aria-current=true]");
	let ui = &session.app().ui;
	let current = ui
		.query_all(".ps-sheet .ps-row[aria-current=true]")
		.unwrap()[0];
	let row = ui.rect_now(current).raw();
	assert!(row.h >= 44.0);
	let name = ui.text_content(current);
	let n = name.trim_start_matches("ask ").parse::<usize>().unwrap() - 3;
	tap_at(&mut session, 160.0, row.h.mul_add(-3.0, row.center().y));
	run(&mut session, "wait 1200");
	assert!(!shown(&mut session, ".ph-typing"), "choosing a prompt leaves the keyboard down");
	let before = reply_y(&mut session, n).expect("the chosen prompt's reply shows");
	assert!((40.0..300.0).contains(&before), "its reply starts near the top: {before}");
	run(&mut session, &format!("{play} from s:1#1091 until s:1#1099"));
	run(&mut session, "wait 800");
	let after = reply_y(&mut session, n).expect("still there");
	assert!((after - before).abs() < 1.0, "new output pulled the view from {before} to {after}");
	assert_eq!(texts(&mut session, ".tv-back.unread").len(), 1);
	tap(&mut session, ".tv-back");
	run(&mut session, "wait 1500");
	assert!(!shown(&mut session, ".tv-back.unread, .tv.scrolled"), "back at the newest message");
}

/// The first reply on the screen and where it starts: the prompts pass by
/// faster than one reply can be watched.
fn place(session: &mut Session<Tern>) -> (usize, f32) {
	(0..120)
		.find_map(|n| reply_y(session, n).map(|y| (n, y)))
		.expect("a reply shows")
}

fn flick(session: &mut Session<Tern>, x: f32) {
	run(session, &format!("touch down 1 {x} 300"));
	run(session, &format!("touch move 1 {x} 420 steps 6"));
	run(session, &format!("touch up 1 {x} 420"));
}

/// Whether the view still moves by itself.
fn coasts(session: &mut Session<Tern>) -> bool {
	let lifted = place(session);
	run(session, "wait 200");
	lifted != place(session)
}

/// Plays the recording of [`chat`] on with `messages` (verb, body).
fn play_on(session: &mut Session<Tern>, dir: &tempfile::TempDir, messages: &[(&str, Json)]) {
	let mut recorded = std::fs::read_to_string(dir.path().join("chat.jsonl")).expect("chat");
	let last: Json = serde_json::from_str(recorded.lines().last().unwrap()).expect("a frame");
	for (verb, body) in messages {
		let message = json!({
			"t": 1_795_775_570_000_u64, "dir": "out", "verb": verb, "params": {}, "body": body,
		});
		recorded.push('\n');
		recorded.push_str(&message.to_string());
	}
	let on = dir.path().join("on.jsonl");
	std::fs::write(&on, recorded).expect("write chat");
	let on = on.to_str().expect("test path");
	run(session, &format!("surface-play {on:?} from s:1#{}", last["body"]["s"]));
	run(session, "wait 500");
}

#[test]
fn a_finger_beside_a_phone_chats_dashes_flicks_and_rests_as_on_the_transcript() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(120), 12);
	run(&mut session, &play);
	run(&mut session, "wait 2500");
	assert!(!shown(&mut session, ".tv-bar.on"));
	flick(&mut session, 355.0);
	assert!(coasts(&mut session), "the dashes were hidden");
	assert!(shown(&mut session, ".tv-bar.on"), "the dashes show");
	flick(&mut session, 355.0);
	assert!(coasts(&mut session), "beside the dashes");
	run(&mut session, "touch down 1 355 300");
	let stopped = place(&mut session);
	run(&mut session, "wait 400");
	assert_eq!(place(&mut session), stopped, "the rest jumped");
	assert!(!shown(&mut session, ".tv-bar.scrub"));
	run(&mut session, "touch up 1 355 300");
}

#[test]
fn a_rest_on_a_phone_chats_dashes_takes_them_unless_it_stopped_a_coast() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(120), 12);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	flick(&mut session, 200.0);
	assert!(coasts(&mut session));
	run(&mut session, "touch down 1 376 300");
	let stopped = place(&mut session);
	run(&mut session, "wait 400");
	assert_eq!(place(&mut session), stopped, "the rest jumped");
	run(&mut session, "touch up 1 376 300");
	run(&mut session, "wait 300");
	assert!(!shown(&mut session, ".tv-bar.scrub, .ps-sheet"), "it only stopped the coast");
	flick(&mut session, 200.0);
	assert!(coasts(&mut session));
	tap_at(&mut session, 376.0, 300.0);
	let stopped = place(&mut session);
	run(&mut session, "wait 900");
	assert_eq!(place(&mut session), stopped, "a short tap stops it too");
	assert!(!shown(&mut session, ".ps-sheet"), "and asks for nothing");
	run(&mut session, "touch down 1 376 300");
	run(&mut session, "wait 400");
	assert!(shown(&mut session, ".tv-bar.scrub"), "nothing coasted: it takes the dashes");
	assert_ne!(place(&mut session), stopped);
	run(&mut session, "touch up 1 376 300");
	assert!(!shown(&mut session, ".tv-bar.scrub"));
}

/// Another program's output follows the chat: a drag on its dashes scrolls.
#[test]
fn a_flick_on_the_dashes_of_a_phone_chat_left_in_the_scrollback_coasts() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(120), 12);
	run(&mut session, &play);
	let text = json!({"id": "text", "k": "text", "p": {"text": "later output"}});
	let main = json!({"id": "main", "k": "col", "c": [text]});
	play_on(&mut session, &dir, &[
		("x", json!({"id": "s:1", "keep": true})),
		("o", json!({"id": "later", "mode": "flow", "title": "later"})),
		("f", json!({"sf": "later", "s": 1, "ops": [["add", "main", "later", null, main]]})),
	]);
	run(&mut session, "scroll 60");
	run(&mut session, "wait 100");
	assert!(shown(&mut session, ".tv-bar.marked.on"), "the chat keeps its dashes");
	flick(&mut session, 384.0);
	assert!(coasts(&mut session));
}

/// Whether the dashes take a touch at `x`, `y`.
fn on_dashes(session: &mut Session<Tern>, x: f32, y: f32) -> bool {
	let ui = &session.app().ui;
	ui.hit_test(x, y)
		.is_some_and(|hit| ui.closest(hit, ".tv-bar").is_some())
}

#[test]
fn a_phone_chats_dashes_leave_a_code_blocks_copy_button_its_taps() {
	for (style, padding) in Chat::ALL
		.into_iter()
		.flat_map(|style| [(style, 10), (style, 0)])
	{
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		session.app().session.settings.surface_chat = style;
		session.app().session.settings.padding_x = padding;
		let play = chat(&dir, &asks(40), 6);
		run(&mut session, &play);
		let code = json!({
			"id": "main/code/md", "k": "md", "p": {"text": "```text\nls\n```\n\nEnd."},
		});
		let reply = json!({
			"id": "main/code", "k": "col", "p": {"role": "omp.assistant"}, "c": [code],
		});
		play_on(&mut session, &dir, &[(
			"f",
			json!({"sf": "s:1", "s": 580, "ops": [["add", "main/code", "main", null, reply]]}),
		)]);
		run(&mut session, "scroll 1");
		run(&mut session, "wait 100");
		assert!(shown(&mut session, ".tv-bar.on"));
		let ui = &session.app().ui;
		let copy = ui.rect_now(ui.query_all(".code-copy").unwrap()[0]).raw();
		let (x, y) = (copy.right() - 1.0, copy.center().y);
		assert!(!on_dashes(&mut session, x, y), "{style:?} {padding}: over {copy:?}");
		if padding > 0 {
			assert!(on_dashes(&mut session, 386.0, y), "{style:?}: the edge is theirs");
		}
		tap_at(&mut session, copy.right() - 4.0, y);
		assert_eq!(texts(&mut session, ".code-copy"), ["Copied"], "{style:?} {padding}");
		assert!(!shown(&mut session, ".ps-sheet"));
	}
}

/// A reply below the newest prompts, which are too near the end to reach
/// the top of the view.
fn reply_below(session: &mut Session<Tern>, dir: &tempfile::TempDir) {
	let text = "More.\n\n".repeat(60);
	let md = json!({"id": "main/more/md", "k": "md", "p": {"text": text}});
	let reply = json!({"id": "main/more", "k": "col", "p": {"role": "omp.assistant"}, "c": [md]});
	play_on(session, dir, &[(
		"f",
		json!({"sf": "s:1", "s": 580, "ops": [["add", "main/more", "main", null, reply]]}),
	)]);
	run(session, "wait 500");
}

#[test]
fn a_jump_to_a_prompt_near_the_end_stays_there_as_output_arrives() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 1);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 30");
	run(&mut session, "wait 100");
	tap_at(&mut session, 384.0, 300.0);
	run(&mut session, "wait 900");
	let ui = &mut session.app().ui;
	let rows = ui.query_all(".ps-sheet .ps-row").unwrap();
	let row = *rows
		.iter()
		.find(|&&r| ui.text_content(r) == "ask 38")
		.unwrap();
	ui.scroll_into_view(row, stencil_ui::ScrollBlock::Center);
	run(&mut session, "wait 100");
	let ui = &session.app().ui;
	let at = ui.rect_now(row).raw().center();
	tap_at(&mut session, at.x, at.y);
	run(&mut session, "wait 1200");
	let before = reply_y(&mut session, 38).expect("the prompt's reply shows");
	reply_below(&mut session, &dir);
	let after = reply_y(&mut session, 38).expect("still there");
	assert!((after - before).abs() < 1.0, "the reply moved the view from {before} to {after}");
	assert!(shown(&mut session, ".tv-back.scrolled.unread"), "the arrow tells of it");
	tap(&mut session, ".tv-back");
	run(&mut session, "wait 1500");
	assert!(!shown(&mut session, ".tv.scrolled"), "back at the newest message");
}

#[test]
fn a_drag_to_a_prompt_near_the_end_stays_there_until_pushed_on() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 1);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 30");
	run(&mut session, "wait 100");
	let ui = &session.app().ui;
	let end = ui
		.rect_now(ui.query_all(".tv-bar").unwrap()[0])
		.raw()
		.bottom()
		- 4.0;
	run(&mut session, "touch down 1 384 300");
	run(&mut session, &format!("touch move 1 384 {end} steps 8"));
	run(&mut session, &format!("touch up 1 384 {end}"));
	run(&mut session, "wait 300");
	assert!(!shown(&mut session, ".tv.scrolled"), "the last prompt is at the end");
	let before = reply_y(&mut session, 39).expect("the last reply shows");
	reply_below(&mut session, &dir);
	let after = reply_y(&mut session, 39).expect("still there");
	assert!((after - before).abs() < 1.0, "the reply moved the view from {before} to {after}");
	assert!(shown(&mut session, ".tv-back.scrolled.unread"), "the arrow tells of it");
	// Pushing on at the end follows it again.
	for _ in 0..12 {
		run(&mut session, "touch down 1 200 600");
		run(&mut session, "touch move 1 200 200 steps 4");
		run(&mut session, "touch up 1 200 200");
		run(&mut session, "wait 300");
	}
	run(&mut session, "wait 1500");
	assert!(
		session
			.app()
			.ui
			.query_all(".tv.scrolled")
			.unwrap()
			.is_empty()
	);
}

#[test]
fn words_that_arrived_in_view_after_a_drag_to_the_end_are_not_new_output() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 1);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 30");
	run(&mut session, "wait 100");
	let ui = &session.app().ui;
	let bar = ui.rect_now(ui.query_all(".tv-bar").unwrap()[0]).raw();
	let end = bar.bottom() - 4.0;
	run(&mut session, "touch down 1 384 300");
	run(&mut session, &format!("touch move 1 384 {end} steps 8"));
	run(&mut session, &format!("touch up 1 384 {end}"));
	run(&mut session, "wait 300");
	assert!(!shown(&mut session, ".tv.scrolled"), "the last prompt is at the end");
	let words = json!(["set", "main/r39/md", {"text": "Reply 39. Done."}]);
	play_on(&mut session, &dir, &[("f", json!({"sf": "s:1", "s": 580, "ops": [words]}))]);
	assert!(
		texts(&mut session, ".tv-block p").contains(&String::from("Reply 39. Done.")),
		"the words arrived"
	);
	assert!(!shown(&mut session, ".tv.scrolled"), "on the line in view");
	run(&mut session, "scroll 5");
	run(&mut session, "wait 300");
	assert!(shown(&mut session, ".tv-back.scrolled"), "the arrow shows");
	assert!(!shown(&mut session, ".tv-back.unread"), "nothing new is below");
}

#[test]
fn a_chosen_prompt_shows_at_once_with_smooth_scrolling_off() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	session.app().session.settings.smooth_scroll = false;
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	tap_at(&mut session, 384.0, 300.0);
	run(&mut session, "wait 900");
	let ui = &session.app().ui;
	let current = ui
		.query_all(".ps-sheet .ps-row[aria-current=true]")
		.unwrap()[0];
	let row = ui.rect_now(current).raw();
	let name = ui.text_content(current);
	let n = name.trim_start_matches("ask ").parse::<usize>().unwrap() - 3;
	let y = row.h.mul_add(-3.0, row.center().y);
	run(&mut session, &format!("touch tap 1 160 {y}"));
	run(&mut session, "wait 50");
	let at_once = reply_y(&mut session, n).expect("the chosen prompt's reply shows");
	run(&mut session, "wait 1200");
	let rests = reply_y(&mut session, n).expect("still there");
	assert!((40.0..300.0).contains(&rests), "its reply starts near the top: {rests}");
	assert!((at_once - rests).abs() < 1.0, "the view glided from {at_once} to {rests}");
}

/// The phone's rule that a finger stopping a coast does nothing else, and the
/// coast of a flick on the dashes, are the phone's alone.
#[test]
fn a_tablet_chats_rail_takes_a_rest_that_stops_a_coast_and_does_not_coast() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, "size 1024 768 2");
	run(&mut session, "layout tiles");
	let play = chat(&dir, &asks(120), 12);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	flick(&mut session, 500.0);
	assert!(coasts(&mut session));
	let ui = &session.app().ui;
	let bar = ui
		.rect_now(ui.query_all(".tv-bar.has").unwrap()[0])
		.raw()
		.center();
	run(&mut session, &format!("touch down 1 {} 300", bar.x));
	run(&mut session, "wait 400");
	assert!(shown(&mut session, ".tv-bar.scrub"), "the rest takes the rail");
	run(&mut session, &format!("touch up 1 {} 300", bar.x));
	run(&mut session, "wait 500");
	let before = place(&mut session);
	flick(&mut session, bar.x);
	assert_ne!(place(&mut session), before, "the drag scrolls");
	assert!(!coasts(&mut session), "its flick ends with the finger");
}

/// Tern scrolls by its own Smooth scrolling setting, not the system's Reduce
/// Motion.
#[test]
fn a_phone_chats_latest_button_glides_under_reduce_motion() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, "reduce-motion on");
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 30");
	run(&mut session, "wait 500");
	let ui = &session.app().ui;
	let at = ui
		.rect_now(ui.query_all(".tv-back").unwrap()[0])
		.raw()
		.center();
	run(&mut session, &format!("touch tap 1 {} {}", at.x, at.y));
	run(&mut session, "wait 32");
	assert!(shown(&mut session, ".tv.scrolled"), "on its way");
	run(&mut session, "wait 1500");
	assert!(!shown(&mut session, ".tv.scrolled"), "back at the newest message");
}

/// A mouse pressed on the dashes keeps them until it is released, wherever.
#[test]
fn a_mouse_dragged_off_a_phone_chats_dashes_lets_go_of_them() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	run(&mut session, "move 384 500");
	run(&mut session, "down 384 500");
	run(&mut session, "move 384 400");
	run(&mut session, "move 120 300");
	assert!(shown(&mut session, ".tv-bar.scrub"), "the drag took the dashes");
	run(&mut session, "up 120 300");
	assert!(!shown(&mut session, ".tv-bar.scrub"), "the release let go");
	run(&mut session, "wait 300");
	let stays = place(&mut session);
	run(&mut session, "move 120 500");
	run(&mut session, "wait 400");
	assert_eq!(place(&mut session), stays, "nothing follows the mouse any more");
}

#[test]
fn a_phone_chat_that_fits_the_screen_lists_its_prompts_in_the_pane_menu() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(2), 1);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	assert!(!shown(&mut session, ".tv-bar.has"), "it fits");
	tap(&mut session, "#tn-ph-more");
	run(&mut session, "wait 900");
	let ui = &session.app().ui;
	let rows = ui.query_all(".ps-sheet .ps-row").unwrap();
	let row = rows.into_iter().find(|&r| ui.text_content(r) == "Prompts");
	let at = ui
		.rect_now(row.expect("the menu has Prompts"))
		.raw()
		.center();
	tap_at(&mut session, at.x, at.y);
	run(&mut session, "wait 900");
	let current = texts(&mut session, ".ps-sheet .ps-row[aria-current=true]");
	assert_eq!(current, ["ask 1"], "both listed, the newest current");
}

#[test]
fn a_prompt_chosen_after_an_earlier_one_was_removed_is_still_reached() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	tap_at(&mut session, 368.0, 300.0);
	run(&mut session, "wait 900");
	let removed = dir.path().join("removed.jsonl");
	let frame = json!({"t": 1_795_775_570_000_u64, "dir": "out", "verb": "f", "params": {},
		"body": {"sf": "s:1", "s": 580, "ops": [["del", "main/p0"]]}});
	let recorded = std::fs::read_to_string(dir.path().join("chat.jsonl")).expect("chat");
	std::fs::write(&removed, format!("{recorded}\n{frame}")).expect("write removal");
	run(&mut session, &format!("surface-play {removed:?} from s:1#579"));
	run(&mut session, "wait 300");
	let rows = texts(&mut session, ".ps-sheet .ps-row .ps-lbl");
	assert!(rows.contains(&String::from("ask 0")), "the open list stays as it was");
	let ui = &session.app().ui;
	let current = ui
		.query_all(".ps-sheet .ps-row[aria-current=true]")
		.unwrap()[0];
	let row = ui.rect_now(current).raw();
	let name = ui.text_content(current);
	let n = name.trim_start_matches("ask ").parse::<usize>().unwrap() - 3;
	tap_at(&mut session, 160.0, row.h.mul_add(-3.0, row.center().y));
	run(&mut session, "wait 1200");
	let y = reply_y(&mut session, n).expect("the chosen prompt's reply shows");
	assert!((40.0..300.0).contains(&y), "its reply starts near the top: {y}");
}

#[test]
fn a_prompt_jumped_to_is_reached_as_an_earlier_one_is_removed_on_the_way() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	tap_at(&mut session, 384.0, 300.0);
	run(&mut session, "wait 900");
	let removed = dir.path().join("removed.jsonl");
	let frame = json!({"t": 1_795_775_570_000_u64, "dir": "out", "verb": "f", "params": {},
		"body": {"sf": "s:1", "s": 580, "ops": [["del", "main/p0"]]}});
	let recorded = std::fs::read_to_string(dir.path().join("chat.jsonl")).expect("chat");
	std::fs::write(&removed, format!("{recorded}\n{frame}")).expect("write removal");
	let ui = &session.app().ui;
	let current = ui
		.query_all(".ps-sheet .ps-row[aria-current=true]")
		.unwrap()[0];
	let row = ui.rect_now(current).raw();
	let name = ui.text_content(current);
	let n = name.trim_start_matches("ask ").parse::<usize>().unwrap() - 3;
	let from = place(&mut session);
	run(&mut session, &format!("touch tap 1 160 {}", row.h.mul_add(-3.0, row.center().y)));
	run(&mut session, "wait 100");
	assert_ne!(place(&mut session), from, "under way");
	run(&mut session, &format!("surface-play {removed:?} from s:1#579"));
	run(&mut session, "wait 1200");
	let y = reply_y(&mut session, n).expect("the chosen prompt's reply shows");
	assert!((40.0..300.0).contains(&y), "its reply starts near the top: {y}");
}

/// The Scrollbar setting's Always keeps the dashes up and in reach.
#[test]
fn a_phone_chats_dashes_stay_when_the_scrollbar_always_shows() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	session.app().session.settings.scrollbar = tern::settings::Scrollbar::Always;
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &play);
	run(&mut session, "wait 2500");
	assert!(shown(&mut session, ".tv-bar.marked.always:not(.on)"), "nothing scrolled lately");
	let ui = &session.app().ui;
	let bar = ui.query_all(".tv-bar").unwrap()[0];
	let opacity = ui
		.node(bar)
		.style()
		.computed
		.number(stencil_ui::css::Property::Opacity);
	assert!(opacity.unwrap_or(1.0) > 0.99, "the dashes show: {opacity:?}");
	tap_at(&mut session, 368.0, 300.0);
	run(&mut session, "wait 900");
	assert_eq!(texts(&mut session, ".ps-sheet .ps-row").len(), 40, "a tap lists the prompts");
}

/// The way back says what it does whether or not output arrived below.
#[test]
fn a_phone_chats_latest_button_keeps_its_name_and_describes_new_output() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = "surface-play \"goldens/fixtures/omp-scrollback.jsonl\"";
	run(&mut session, &format!("{play} until s:1#138"));
	run(&mut session, "scroll 40");
	run(&mut session, "wait 500");
	let read = |s: &mut Session<Tern>| {
		assert_tappable(s, ".tv-back");
		let ui = &s.app().ui;
		let button = ui.query_all(".tv-back").unwrap()[0];
		["aria-label", "aria-description"].map(|name| match ui.attr(button, name) {
			Some(stencil_ui::AttrValue::Str(text)) => text.to_string(),
			_ => String::new(),
		})
	};
	assert_eq!(read(&mut session), ["Back to the live screen", ""]);
	run(&mut session, &format!("{play} from s:1#138 until s:1#141"));
	run(&mut session, "wait 300");
	assert_eq!(read(&mut session), ["Back to the live screen", "New output below"]);
}

#[test]
fn a_drag_along_a_phone_chats_dashes_names_the_prompt_but_a_sideways_one_is_not_a_scrub() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &asks(40), 6);
	run(&mut session, &format!("{play} until s:1#579"));
	run(&mut session, "wait 500");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	run(&mut session, "touch down 1 368 500");
	run(&mut session, "touch move 1 300 505 steps 6");
	assert!(!shown(&mut session, ".tv-bar.scrub"));
	run(&mut session, "touch up 1 300 505");
	run(&mut session, "touch down 3 352 300");
	run(&mut session, "touch move 3 352 340 steps 6");
	assert!(!shown(&mut session, ".tv-bar.scrub"), "a drag beside the dashes scrolls");
	run(&mut session, "touch up 3 352 340");
	run(&mut session, "wait 100");
	run(&mut session, "touch down 2 376 500");
	run(&mut session, "touch move 2 376 200 steps 6");
	run(&mut session, "wait 200");
	assert!(shown(&mut session, ".tv-bar.scrub"));
	let named = texts(&mut session, ".tv-bubble b");
	let n = named[0]
		.trim_start_matches("ask ")
		.parse::<usize>()
		.expect("a prompt's text");
	assert!(reply_y(&mut session, n).is_some(), "the view is at the prompt the bubble names");
	run(&mut session, "touch up 2 376 200");
	assert!(!shown(&mut session, ".tv-bar.scrub"));
}

#[test]
fn a_phone_chat_without_prompts_has_no_prompt_list() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = chat(&dir, &vec![serde_json::Value::Null; 40], 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	run(&mut session, "scroll 10");
	run(&mut session, "wait 100");
	assert!(shown(&mut session, ".tv-back.scrolled"), "the replies scroll");
	tap_at(&mut session, 368.0, 300.0);
	run(&mut session, "wait 900");
	assert!(!shown(&mut session, ".ps-sheet"), "the edge has no list to open");
	tap(&mut session, "#tn-ph-more");
	run(&mut session, "wait 900");
	let rows = texts(&mut session, ".ps-sheet .ps-row .ps-lbl");
	assert!(!rows.is_empty(), "the pane menu opens");
	assert!(!rows.iter().any(|row| row == "Prompts"), "the pane menu offers no list: {rows:?}");
}

#[test]
fn a_desktop_chat_draws_a_dash_for_every_prompt_and_names_it_under_the_pointer() {
	let dir = tempfile::tempdir().expect("shots");
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1100.0, height: 700.0, scale: 2.0 };
	session
		.open("desktop-dashes", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "ready");
	// Closer together than a phone would draw them.
	let play = chat(&dir, &asks(150), 6);
	run(&mut session, &play);
	run(&mut session, "wait 500");
	let bar = {
		let ui = &session.app().ui;
		ui.rect_now(ui.query_all(".tv-bar").unwrap()[0]).raw()
	};
	let x = bar.center().x;
	let mut named = std::collections::BTreeSet::new();
	for y in 0..bar.h as u16 {
		run(&mut session, &format!("move {x} {}", bar.y + f32::from(y)));
		let ui = &session.app().ui;
		let rail = ui.query_all(".tv-bar").unwrap()[0];
		if let Some(stencil_ui::AttrValue::Str(title)) = ui.attr(rail, "title") {
			named.insert(title.to_string());
		}
	}
	assert_eq!(named.len(), 150, "every prompt has a dash");
	run(&mut session, &format!("move {x} {}", bar.center().y));
	run(&mut session, "wait 1500");
	let tip = texts(&mut session, ".tooltip").concat();
	assert!(tip.contains("ask "), "the tooltip names the prompt: {tip:?}");
}
