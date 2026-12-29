//! Settings › Files & Editor › Edit rendered Markdown: off, an open rendered
//! file only reads, while its Source and notes still edit.

use std::fs;

use stencil_harness::{Session, Viewport};
use stencil_ui::InputEvent;
use tern::view::Tern;

const TEXT: &str = "# Title\n\nSome prose here.\n\n- [ ] a task\n\nSee [the other](other.md).\n";

/// Runs control lines; panics on an error.
fn run(session: &mut Session<Tern>, lines: &[&str]) {
	for line in lines {
		let (result, _) = session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"));
	}
}

/// How many nodes match `selector`.
fn count(session: &mut Session<Tern>, selector: &str) -> usize {
	session
		.app()
		.ui
		.query_all(selector)
		.expect("a selector")
		.len()
}

/// Whether block `id` has unsaved edits.
fn dirty(session: &mut Session<Tern>, id: u64) -> bool {
	session
		.app()
		.session
		.pane(id)
		.and_then(|p| p.file())
		.expect("a file block")
		.dirty
}

/// Pastes `text` where focus is.
fn paste(session: &mut Session<Tern>, text: &str) {
	session
		.app()
		.ui
		.handle_input(InputEvent::Paste(text.to_owned()));
	run(session, &["wait 100"]);
}

#[test]
fn rendered_markdown_with_editing_off_only_reads() {
	let dir = tempfile::tempdir().expect("a scratch directory");
	let path = dir.path().join("readme.md");
	fs::write(&path, TEXT).expect("write the file");
	fs::write(dir.path().join("other.md"), "# Other\n").expect("write the linked file");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1280.0, height: 800.0, scale: 1.0 };
	session
		.open("markdown-reading", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	let open = format!("file open {:?} split", path.to_string_lossy());
	run(&mut session, &["ready", &open, "file wait", "hover \".md p\"", "wait 300"]);
	let block = session.app().session.focus_id().expect("the file block");
	assert_eq!(count(&mut session, ".mde-handle.on"), 1, "editing offers the block handle");

	run(&mut session, &[
		"prefs files",
		"wait 100",
		r#"click "[aria-label='Edit rendered Markdown']""#,
		"wait 100",
		"prefs close",
		"wait 100",
	]);
	assert!(!session.app().session.settings.files.markdown_editing);

	run(&mut session, &["hover \".md h1\"", "wait 300", "hover \".md p\"", "wait 300"]);
	assert_eq!(count(&mut session, ".mde-handle.on"), 0, "no + or drag handle on hover");
	run(&mut session, &["click \".md .cb\"", "wait 100", "click \".md p\"", "wait 100"]);
	assert_eq!(count(&mut session, ".mde.editable"), 0);
	run(&mut session, &["type x", "key Enter", "key Backspace", "key Alt+ArrowUp"]);
	paste(&mut session, "pasted");
	assert!(!dirty(&mut session, block), "no input changes the text");
	assert_eq!(count(&mut session, ".toast"), 0, "a refused key says nothing");

	run(&mut session, &["key Meta+a", "key Meta+c", "key Meta+v", "wait 100"]);
	assert!(!dirty(&mut session, block), "a paste key changes nothing");

	run(&mut session, &["key Meta+f", "type prose", "wait 100"]);
	assert_eq!(count(&mut session, ".ed-find:not([hidden])"), 1, "text still searches");
	run(&mut session, &["key Escape", "wait 100"]);

	run(&mut session, &["file mode source", "file goto 1:1", "type x", "wait 100"]);
	assert!(dirty(&mut session, block), "Source edits");
	run(&mut session, &["file save", "file wait saved", "file mode rendered", "wait 100"]);
	assert_eq!(fs::read_to_string(&path).expect("the file"), format!("x{TEXT}"));

	run(&mut session, &["click \".md a\"", "wait 300"]);
	let opened = session.app().session.file_block_ids();
	assert!(
		opened.iter().any(|&id| {
			session
				.app()
				.session
				.pane(id)
				.and_then(|p| p.file())
				.is_some_and(|f| f.file.path.ends_with("other.md"))
		}),
		"a plain click follows a link"
	);

	let note = session.app().session.new_note().expect("a note");
	session.app().render();
	run(&mut session, &["file wait", "wait 300", "key Meta+v", "wait 100"]);
	assert_eq!(session.app().session.focus_id(), Some(note));
	assert_eq!(
		count(&mut session, ".mde.editable .cb"),
		1,
		"a note is written where it shows, here with what the file let copy"
	);
}
