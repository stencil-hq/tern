//! Which controls a finger reaches and who receives the next keystroke.
//! A terminal selection stays put with the keyboard down; a text field
//! keeps its input through a scope change and a keyboard resize.
//!
//! Replay marked output from the top row so the finger lands on the same
//! text regardless of the machine's shell, prompt and startup notices.

use serde_json::json;
use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::{
	daemon::{
		client::{Client, Welcome},
		identity::Identity,
		wire,
	},
	session::{
		hosts::native,
		tmux::{Mirror, Tmux},
	},
	view::Tern,
};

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

/// A phone showing the demo chat, whose program takes pastes.
fn phone_composer(dir: &tempfile::TempDir) -> Session<Tern> {
	let mut session = phone(dir);
	run(&mut session, r#"surface-play "goldens/fixtures/phone-composer.jsonl" until 1"#);
	run(&mut session, r#"feed "goldens/fixtures/paste-events.txt""#);
	run(&mut session, "wait 700");
	session
}

fn has(session: &mut Session<Tern>, selector: &str) -> bool {
	!session.app().ui.query_all(selector).unwrap().is_empty()
}

#[test]
fn a_phone_composers_plus_opens_its_sheet_and_leaves_the_keyboard_as_it_was() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	tap(&mut session, ".sf-attach");
	run(&mut session, "wait 600");
	assert!(!typing(&mut session), "a button is no wish to type");
	for key in ["attach", "git", "folder", "effort", "fact"] {
		assert!(has(&mut session, &format!(".ps-composer .ps-row[data-key={key}]")), "{key}");
	}
	tap(&mut session, ".ps-composer .ps-row[data-key=effort]");
	run(&mut session, "wait 600");
	assert!(has(&mut session, ".ps-composer .ps-row[data-key=level]"), "the levels to pick from");
}

/// A picker opened from + of a folded composer, cancelled, brings no keyboard;
/// opened from one being typed in, it gives the keyboard back.
#[test]
fn a_picker_from_a_phones_plus_leaves_typing_as_it_was() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	for open in [false, true] {
		if open {
			tap(&mut session, "[data-composer-part='composer']");
			run(&mut session, "wait 700");
		}
		assert_eq!(typing(&mut session), open);
		tap(&mut session, ".sf-attach");
		run(&mut session, "wait 600");
		tap(&mut session, ".ps-composer .ps-row[data-key=attach]");
		run(&mut session, "wait 600");
		run(&mut session, "dialog cancel");
		run(&mut session, "wait 600");
		assert_eq!(typing(&mut session), open, "typing before: {open}");
		assert_eq!(has(&mut session, "#panel.ph-typing"), open);
	}
}

/// The gray Send keeps a tap for itself: the composer stays folded.
#[test]
fn a_tap_on_a_phones_send_with_nothing_to_send_opens_no_keyboard() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	assert!(has(&mut session, ".sf-blank > [data-role='omp.composer.send']"));
	tap(&mut session, "[data-role='omp.composer.send']");
	run(&mut session, "wait 600");
	assert!(!typing(&mut session) && !has(&mut session, "#panel.ph-typing"));
	assert!(has(&mut session, ".sf-dock.sf-folded"));
}

/// A bar whose `hostChips` names none of Tern's own chips keeps them out of
/// the sheet too.
#[test]
fn a_phone_composers_sheet_leaves_out_the_chips_its_program_does_not_take() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	let fixture = std::fs::read_to_string("goldens/fixtures/phone-composer.jsonl").expect("fixture");
	let bar = r#""role":"omp.composer.bar""#;
	assert!(fixture.contains(bar));
	let path = dir.path().join("no-chips.jsonl");
	std::fs::write(&path, fixture.replace(bar, &format!(r#"{bar},"hostChips":[]"#)))
		.expect("written");
	run(&mut session, &format!("surface-play {:?} until 1", path.to_str().expect("UTF-8")));
	run(&mut session, "wait 700");
	tap(&mut session, ".sf-attach");
	run(&mut session, "wait 600");
	assert!(has(&mut session, ".ps-composer .ps-row[data-key=fact]"), "the program's own stay");
	for key in ["pull", "folder"] {
		assert!(!has(&mut session, &format!(".ps-composer .ps-row[data-key={key}]")), "{key}");
	}
}

/// A composer with nothing for + to list shows none until its program takes
/// pastes, which the host can then attach to, or lets Tern list the folder.
#[test]
fn a_phone_composers_plus_waits_for_something_to_list() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let play = |session: &mut Session<Tern>, name: &str, bar: serde_json::Value| {
		let mut ops = vec![
			json!({"verb": "q", "body": {"q": "hello", "v": [1], "app": "demo"}}),
			json!({"verb": "o", "body": {"id": "s:1", "mode": "inline", "title": "demo", "chat": true}}),
		];
		ops.push(json!({"verb": "f", "body": {"sf": "s:1", "s": 1, "ops": [
			["add", "main", "s:1", null, {"id": "main", "k": "col"}],
			["add", "dock", "s:1", null, {"id": "dock", "k": "col", "c": [
				{"id": "n", "k": "col", "p": {"composerPart": "composer"}, "c": [
					{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "sendable": true}},
					{"id": "bar", "k": "row", "p": bar, "c": [
						{"id": "model", "k": "text", "p": {"composerPart": "model", "text": "Demo"}},
					]},
				]},
			]}],
		]}}));
		let lines: Vec<String> = ops
			.into_iter()
			.map(|mut op| {
				op["t"] = json!(0);
				op["dir"] = json!("out");
				op.to_string()
			})
			.collect();
		let path = dir.path().join(name);
		std::fs::write(&path, lines.join("\n") + "\n").expect("written");
		run(session, &format!("surface-play {:?}", path.to_str().expect("UTF-8")));
		run(session, "wait 700");
		assert!(has(session, ".sf-dock [data-composer-part=bar]"), "the composer");
	};
	play(&mut session, "folder.jsonl", json!({"composerPart": "bar"}));
	assert!(has(&mut session, ".sf-attach"), "the folder");
	play(&mut session, "bare.jsonl", json!({"composerPart": "bar", "hostChips": []}));
	assert!(!has(&mut session, ".sf-attach"), "nothing to list");
	run(&mut session, r#"feed "goldens/fixtures/paste-events.txt""#);
	run(&mut session, "wait 700");
	assert!(has(&mut session, ".sf-attach"), "files to attach");
}

/// The + of a sleeping chat lists what its bar holds, and a row wakes the
/// pane with its action, as the bar's own controls do.
#[test]
fn a_sleeping_composers_plus_lists_its_items_and_a_row_wakes_the_pane() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	let app = session.app();
	// A render hands the session its terminals back from the grids.
	app.render();
	let local = app.session.focus_id().expect("a pane");
	let term = app.session.pane(local).expect("the pane").term.as_ref();
	let screen = term.expect("its terminal").screen();
	let (cols, rows, saved) = (screen.cols(), screen.rows(), screen.save());
	// A daemon showing the same chat, which never answers the wake.
	let client = Client::replaying(wire::VERSION);
	app.session.attach(client.clone(), Welcome {
		ids:      1,
		layout:   None,
		identity: Identity { hops: Vec::new() },
		conn:     1,
		build:    None,
		version:  wire::VERSION,
		plugins:  None,
		window:   Some(String::new()),
	});
	app.render();
	let id = app.session.focus_id().expect("a pane");
	client.replay(wire::Reply::Snapshot {
		pane: native(id),
		cols,
		rows,
		exited: None,
		keep_open: false,
		screen: saved.into(),
		instance: 1,
		restart_id: 0,
	});
	app.session.poll();
	app.render();
	run(&mut session, "wait 700");
	let app = session.app();
	app.render();
	let pane = app.session.pane_mut(id).expect("the pane");
	let screen = pane.term.as_mut().expect("its terminal").screen_mut();
	assert!(screen.hibernate_live_surfaces());
	pane.hibernated = true;
	app.render();
	run(&mut session, "wait 700");
	tap(&mut session, ".sf-attach");
	run(&mut session, "wait 600");
	let waking =
		|session: &mut Session<Tern>| session.app().session.pane(id).expect("the pane").waking;
	assert!(has(&mut session, ".ps-composer .ps-row[data-key=fact]"), "the bar's facts");
	assert!(!waking(&mut session), "looking does not wake it");
	tap(&mut session, ".ps-composer .ps-row[data-key=effort]");
	run(&mut session, "wait 600");
	tap(&mut session, ".ps-composer .ps-row[data-key=level]");
	run(&mut session, "wait 600");
	assert!(waking(&mut session), "the level picked wakes it");
}

/// A program's end of a terminal: what is sent to it, for as long as the test
/// listens.
struct Sent(flume::Sender<Vec<u8>>);

impl stencil_term::Link for Sent {
	fn write(&mut self, bytes: &[u8]) {
		drop(self.0.send(bytes.to_vec()));
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// A chat inside tmux is drawn over the pane tmux runs in: its + lists what
/// its own bar holds, and a row acts in its program.
#[test]
fn the_plus_of_a_chat_inside_tmux_lists_its_items_and_a_row_acts_in_it() {
	const MIRROR: u64 = 900;
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let app = session.app();
	// A render hands the session its terminals back from the grids.
	app.render();
	let host = app.session.focus_id().expect("a pane");
	let pane = app.session.pane_mut(host).expect("the pane");
	let screen = pane.term.as_ref().expect("its terminal").screen();
	let (cols, rows) = (screen.cols(), screen.rows());
	let config = stencil_term::Config { surfaces: true, ..stencil_term::Config::default() };
	let mut screen = stencil_term::Screen::with_config(cols, rows, config);
	let open = json!({"id": "s1", "mode": "inline", "chat": true});
	let frame = json!({"sf": "s1", "s": 1, "ops": [
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": [
			{"id": "n", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": {"text": "", "cursor": 0, "sendable": true}},
				{"id": "bar", "k": "row", "p": {"composerPart": "bar"}, "c": [
					{"id": "fast", "k": "text", "p": {"role": "omp.composer.mode", "text": "Fast",
						"actions": {"click": "mode.fast"}}},
				]},
			]},
		]}],
		["focus", "ed"],
	]});
	screen.feed(format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	let (tx, rx) = flume::unbounded();
	let term = stencil_term::Terminal::remote(screen, Sent(tx), &stencil_term::Inbox::new());
	let overlay = wire::TmuxOverlay { pane: MIRROR, col: 0, row: 0, cols, rows, active: true };
	pane.tmux = Some(Tmux {
		view:    wire::TmuxView {
			cols,
			rows,
			overlays: vec![overlay],
			mirrors: vec![MIRROR],
			..wire::TmuxView::default()
		},
		mirrors: vec![Mirror { id: MIRROR, term: Some(term) }],
	});
	app.render();
	run(&mut session, "wait 700");

	tap(&mut session, ".sf-attach");
	run(&mut session, "wait 600");
	assert_eq!(session.app().session.focus_id(), Some(host));
	assert!(has(&mut session, ".ps-composer .ps-row[data-key=fact]"), "the mode in its bar");
	assert!(!has(&mut session, ".ps-composer .ps-row[data-key=folder]"), "none of Tern's own");
	tap(&mut session, ".ps-composer .ps-row[data-key=fact]");
	run(&mut session, "wait 600");
	let bytes: Vec<u8> = rx.drain().flatten().collect();
	let sent = String::from_utf8_lossy(&bytes);
	assert!(sent.contains(r#""act":"mode.fast""#), "{sent:?}");
}

/// A read-only view of a subagent has nothing to type into: its ways back
/// show without a tap on the composer first, and bring no keyboard, whether
/// omp's roles or a program's own parts mark them.
#[test]
fn back_from_a_read_only_subagent_on_a_phone_opens_no_keyboard() {
	let omp = json!({"p": {"role": "omp.editor"}, "c": [
		{"id": "head", "k": "row", "p": {"role": "omp.composer.focus"}, "c": [
			{"id": "crumb", "k": "text", "p": {"role": "omp.composer.crumb", "text": "Planner",
				"actions": {"click": "focus:Planner"}}},
			{"id": "agent", "k": "text", "p": {"role": "omp.composer.agent", "text": "Scout"}},
			{"id": "exit", "k": "row", "p": {"role": "omp.composer.exit",
				"actions": {"click": "focus:Main"}}, "c": [
				{"id": "back", "k": "text", "p": {"text": "Back"}},
			]},
		]},
	]});
	let own = json!({"p": {"composerPart": "composer"}, "c": [
		{"id": "head", "k": "row", "c": [
			{"id": "crumb", "k": "text", "p": {"composerPart": "crumb", "text": "Planner",
				"actions": {"click": "show:planner"}}},
			{"id": "agent", "k": "text", "p": {"text": "Scout"}},
			{"id": "exit", "k": "row", "p": {"composerPart": "exit",
				"actions": {"click": "show:main"}}, "c": [
				{"id": "back", "k": "text", "p": {"text": "Back"}},
			]},
		]},
	]});
	for (name, view) in [("omp's roles", omp), ("its own parts", own)] {
		ways_back_open_no_keyboard(name, &view);
	}
}

/// The demo chat with its composer's props and children replaced by `view`'s.
fn ways_back_open_no_keyboard(name: &str, view: &serde_json::Value) {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	let fixture = std::fs::read_to_string("goldens/fixtures/phone-composer.jsonl").expect("fixture");
	let mut lines: Vec<serde_json::Value> = fixture
		.lines()
		.map(|line| serde_json::from_str(line).expect("a line"))
		.collect();
	let composer = lines
		.iter_mut()
		.find_map(|line| composer_of(line))
		.expect("the composer");
	for key in ["p", "c"] {
		composer[key] = view[key].clone();
	}
	let path = dir.path().join("read-only.jsonl");
	let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
	std::fs::write(&path, lines.join("\n")).expect("written");
	run(&mut session, &format!("surface-play {:?} until 1", path.to_str().expect("UTF-8")));
	run(&mut session, "wait 700");
	for part in ["crumb", "exit"] {
		let selector = format!("[data-composer-part='{part}']");
		assert_tappable(&mut session, &selector);
		tap(&mut session, &selector);
		assert!(
			!typing(&mut session) && !has(&mut session, "#panel.ph-typing"),
			"{part}, marked by {name}"
		);
	}
}

/// The composer's node (`omp.editor`) somewhere in `value`.
fn composer_of(value: &mut serde_json::Value) -> Option<&mut serde_json::Value> {
	if value["p"]["role"] == "omp.editor" {
		return Some(value);
	}
	match value {
		serde_json::Value::Array(items) => items.iter_mut().find_map(composer_of),
		serde_json::Value::Object(map) => map.values_mut().find_map(composer_of),
		_ => None,
	}
}

#[test]
fn stop_in_a_phones_folded_composer_opens_no_keyboard() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone_composer(&dir);
	run(&mut session, r#"surface-play "goldens/fixtures/phone-composer.jsonl" from 1 until 3"#);
	run(&mut session, "wait 700");
	tap(&mut session, "[data-role='omp.composer.stop']");
	assert!(!typing(&mut session));
	assert!(has(&mut session, ".sf-dock.sf-folded"), "still one row");
	tap(&mut session, ".sf-caption");
	assert!(typing(&mut session), "a tap on the row's text types");
}
