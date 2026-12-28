//! A press on another session's tab, headless in both modes of
//! `cross_session_click`: Switch (the default) switches to that session;
//! Stay keeps the current one for a single press, in the vertical tab list
//! and in Mission Control, while a double click, ⏎ and the session
//! switcher still switch.

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

#[test]
fn phone_session_replaces_file_subtitle_with_only_the_new_directory() {
	let dir = tempfile::tempdir().expect("scratch directory");
	let folder = dir.path().join("previous-folder");
	std::fs::create_dir(&folder).unwrap();
	let file = folder.join("notes.txt");
	std::fs::write(&file, "A note").unwrap();
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 1.0 };
	session
		.open("phone-session", dir.path().to_owned(), viewport, false, "")
		.expect("tern boots");
	let open = format!("file open {:?} tab", file.to_string_lossy());
	for line in ["phone", "ready", &open, "file wait"] {
		run(&mut session, line);
	}
	let subtitle = |app: &Tern| {
		app.ui.text_content(
			app.ui
				.get_element_by_id("tn-ph-place")
				.expect("phone subtitle"),
		)
	};
	assert!(subtitle(session.app()).contains("previous-folder"));
	for line in ["session new review", "ready", "click .ph-head", "wait 600"] {
		run(&mut session, line);
	}
	let app = session.app();
	let active = app.session.focused().expect("new shell");
	let expected = app.session.place(active).label;
	assert_eq!(subtitle(app), expected);
	let row = app.ui.query_all(".pw-row.on .pw-sub").unwrap()[0];
	assert_eq!(app.ui.text_content(row), expected, "no position count for one pane");
}

/// The current session's name.
fn current(session: &mut Session<Tern>) -> String {
	let s = &session.app().session;
	s.spaces
		.iter()
		.find(|sp| sp.id == s.space)
		.map(|sp| sp.name.clone())
		.expect("a current session")
}

/// The tab of the open Mission Control's selected block.
fn selected_tab(session: &mut Session<Tern>) -> String {
	let state = run(session, "state").expect("state replies");
	let peek = &state["peek"];
	let at = peek["selected"].as_u64().expect("a selection");
	peek["blocks"][usize::try_from(at).expect("an index")]["tab"]
		.as_str()
		.expect("a tab title")
		.to_owned()
}

#[test]
fn stay_keeps_the_session_for_single_presses_and_switch_switches() {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1200.0, height: 800.0, scale: 1.0 };
	session
		.open(
			"cross-session",
			std::env::temp_dir().join("stencil-cross-session"),
			viewport,
			false,
			"",
		)
		.expect("tern boots");
	for line in [
		"tabs vertical",
		"session rename \"main\"",
		"rename \"home\"",
		"session new \"side\"",
		"rename \"away\"",
		"session rename \"side\"",
		"session switch \"main\"",
		"ready",
	] {
		run(&mut session, line);
	}
	let away = "\".tn-vt [aria-label=away]\"";
	let block = "\".tp-tab[aria-label=away] .tp-blk\"";

	// Stay: a press on the other session's row keeps this one; a double
	// click switches.
	run(&mut session, "cross-session-click stay");
	run(&mut session, &format!("click {away}"));
	assert_eq!(current(&mut session), "main", "a single press stays");
	run(&mut session, &format!("dblclick {away}"));
	assert_eq!(current(&mut session), "side", "a double click switches");

	// Mission Control: a click only selects the other session's block, ⏎
	// opens it.
	run(&mut session, "session switch \"main\"");
	run(&mut session, "peek mission");
	run(&mut session, &format!("click {block}"));
	assert_eq!(current(&mut session), "main", "a block click stays");
	assert_eq!(selected_tab(&mut session), "away", "the clicked block is selected");
	run(&mut session, "key Enter");
	// The stage zooms into the opened block (420 ms): let it land.
	run(&mut session, "wait 500");
	assert_eq!(current(&mut session), "side", "⏎ opens the selected block");

	// Switch, the default: one press switches, in the list and in Mission
	// Control.
	run(&mut session, "cross-session-click switch");
	run(&mut session, "session switch \"main\"");
	run(&mut session, &format!("click {away}"));
	assert_eq!(current(&mut session), "side");
	run(&mut session, "session switch \"main\"");
	run(&mut session, "peek mission");
	run(&mut session, &format!("click {block}"));
	run(&mut session, "wait 500");
	assert_eq!(current(&mut session), "side");
}
