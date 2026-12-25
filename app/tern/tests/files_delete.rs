//! Delete, ⇧Delete, F2 and New Folder's key in the Files pane, in a headless
//! window.

use std::{
	path::{Path, PathBuf},
	thread,
	time::Duration,
};

use stencil_harness::{Session, Viewport};
use stencil_platform::DialogResult;
use stencil_window::system::answer_dialog;
use tern::view::Tern;

/// The pane on a folder holding `doomed.txt` and `kept.txt`, the cursor on
/// the first.
struct Folder {
	session: Session<Tern>,
	doomed:  PathBuf,
	kept:    PathBuf,
}

impl Folder {
	fn open(name: &str) -> Self {
		let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
		let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
		let viewport = Viewport { width: 1280.0, height: 700.0, scale: 1.0 };
		session
			.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
			.expect("tern boots");
		let tree = tern::session::scratch_dir().join(name);
		std::fs::create_dir_all(&tree).expect("the folder");
		let doomed = tree.join("doomed.txt");
		let kept = tree.join("kept.txt");
		std::fs::write(&doomed, "text").expect("a file");
		std::fs::write(&kept, "text").expect("a file");
		let mut folder = Self { session, doomed, kept };
		for line in ["ready", &format!("files root {}", tree.display()), "files wait"] {
			folder.run(line);
		}
		folder.run("files focus");
		folder.run("files cursor doomed.txt");
		folder
	}

	/// Runs control line `line`; panics on an error.
	fn run(&mut self, line: &str) {
		let (result, _) = self.session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"));
	}

	/// Presses `combo` and waits for what it started.
	fn press(&mut self, combo: &str) {
		self.run(&format!("key {combo}"));
		self.run("files wait");
	}

	/// The system questions not answered yet.
	fn questions(&mut self) -> usize {
		self.session.app().system.dialogs().count()
	}

	/// Opens both files in editor blocks and edits them, then puts the
	/// cursor back on the first.
	fn edit_both(&mut self) {
		// Out of the pane, so typing reaches the editor.
		self.run("files hide");
		for path in [self.doomed.clone(), self.kept.clone()] {
			self.run(&format!("file open {}", path.display()));
			self.run("type x");
		}
		self.run("files show");
		self.run("files wait");
		self.run("files cursor doomed.txt");
	}

	/// What the control line `line` answers.
	fn answer(&mut self, line: &str) -> String {
		let (result, _) = self.session.control(line);
		result
			.unwrap_or_else(|e| panic!("{line}: {e}"))
			.expect("an answer")
			.to_string()
	}

	/// The open file, "text" with an `x` typed before it, has moved to
	/// `path`: its block shows no deleted bar and Save writes there.
	fn saves_at(&mut self, path: &Path) {
		// Long enough for the watcher to have told of the old path.
		thread::sleep(Duration::from_millis(1500));
		self.run("wait 100");
		let state = self.answer("state");
		assert!(!state.contains(r#""bar":"deleted""#), "{state}");
		self.run("file save");
		self.run("file wait saved");
		assert_eq!(std::fs::read_to_string(path).unwrap(), "xtext");
	}

	/// The one open system question, drawn by Tern instead (as without a
	/// system dialog tool).
	fn draw_question(&mut self) {
		let app = self.session.app();
		let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("one question");
		};
		answer_dialog(app, id, DialogResult::Unshown);
		self.run("wait 300");
	}

	/// Whether Tern's drawn question is up.
	fn drawn(&mut self) -> bool {
		let ui = &self.session.app().ui;
		ui.query_all(".tn-ask")
			.expect("a selector")
			.into_iter()
			.any(|n| !ui.is_exiting(n))
	}
}

#[test]
fn delete_trashes_the_selection() {
	let mut folder = Folder::open("files-delete-trash");
	// The headless Trash, emptied of an earlier run's file.
	let trashed = tern::session::scratch_dir().join("tern-trash/.tern-trash/doomed.txt");
	let _ = std::fs::remove_file(&trashed);
	folder.press("Delete");
	assert_eq!(folder.questions(), 0);
	assert!(!folder.doomed.exists());
	assert!(folder.kept.exists());
	assert!(trashed.exists(), "moved to the Trash, not deleted");
}

#[test]
fn shift_delete_asks_and_cancel_keeps_the_file() {
	let mut folder = Folder::open("files-delete-cancel");
	folder.press("shift+Delete");
	assert_eq!(folder.questions(), 1);
	assert!(folder.doomed.exists(), "nothing is deleted before the answer");
	folder.draw_question();
	assert!(folder.drawn());
	// Cancel is the default button.
	folder.press("Enter");
	folder.run("wait 300");
	assert!(!folder.drawn(), "⏎ answered the question");
	assert!(folder.doomed.exists());
}

#[test]
fn the_question_names_an_unsaved_file() {
	let mut folder = Folder::open("files-delete-unsaved");
	folder.edit_both();
	folder.press("shift+Delete");
	let system = folder.answer("system");
	assert!(system.contains(r"doomed.txt\n\nThere are unsaved changes in an editor."), "{system}");
}

#[test]
fn the_phone_sheet_names_every_unsaved_file() {
	let mut folder = Folder::open("files-delete-phone");
	folder.edit_both();
	folder.run("phone on");
	folder.run("size 390 844");
	folder.run("files select doomed.txt kept.txt");
	folder.press("shift+Delete");
	folder.run("wait 600");
	let body = folder.answer("tree .fb-cf-body");
	for line in
		["This can't be undone.", "doomed.txt", "kept.txt", "There are unsaved changes in an editor."]
	{
		assert!(body.contains(line), "{line}: {body}");
	}
}

#[test]
fn the_answer_runs_on_the_host_asked_about() {
	let mut folder = Folder::open("files-delete-host");
	folder.press("shift+Delete");
	// The pane moves to another host while the question is up.
	let app = folder.session.app();
	app.session.files.root_mut().expect("a root").key.host = 1;
	let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
		panic!("one question");
	};
	answer_dialog(app, id, DialogResult::Message { button: 0, checked: false });
	app.session.files.root_mut().expect("a root").key.host = 0;
	folder.run("files wait");
	assert!(!folder.doomed.exists());
}

#[test]
fn shift_delete_confirmed_deletes_the_file() {
	let mut folder = Folder::open("files-delete-confirm");
	folder.press("shift+Delete");
	folder.run("dialog button 0");
	folder.run("files wait");
	assert!(!folder.doomed.exists());
	assert!(folder.kept.exists());
}

/// Renaming a file open with unsaved text keeps its block on it: no deleted
/// bar, and Save writes the new name.
#[test]
fn a_renamed_open_file_saves_under_its_new_name() {
	let mut folder = Folder::open("files-rename-open");
	let renamed = folder.doomed.with_file_name("renamed.txt");
	let _ = std::fs::remove_file(&renamed);
	// Out of the pane, so typing reaches the editor.
	folder.run("files hide");
	folder.run(&format!("file open {}", folder.doomed.display()));
	folder.run("type x");
	for line in ["files show", "files wait", "files cursor doomed.txt"] {
		folder.run(line);
	}
	folder.press("F2");
	folder.run("type renamed");
	folder.press("Enter");
	assert!(renamed.exists() && !folder.doomed.exists());
	folder.saves_at(&renamed);
	assert!(!folder.doomed.exists(), "the old name came back");
}

/// A file open from a folder that is renamed follows it the same.
#[test]
fn a_file_open_in_a_renamed_folder_saves_in_the_folders_new_place() {
	let mut folder = Folder::open("files-rename-folder");
	let tree = folder.kept.parent().expect("its folder").to_owned();
	let (old, new) = (tree.join("before"), tree.join("after"));
	let _ = std::fs::remove_dir_all(&new);
	std::fs::create_dir_all(&old).unwrap();
	std::fs::write(old.join("inner.txt"), "text").unwrap();
	folder.run("files hide");
	folder.run(&format!("file open {}", old.join("inner.txt").display()));
	folder.run("type x");
	for line in ["files show", &format!("files root {}", tree.display()), "files wait"] {
		folder.run(line);
	}
	folder.run("files cursor before");
	folder.press("F2");
	folder.run("type after");
	folder.press("Enter");
	assert!(new.exists() && !old.exists());
	folder.saves_at(&new.join("inner.txt"));
	assert!(!old.exists(), "the old folder came back");
}

/// ⇧⌘N makes a folder while a row of Files has the focus, though it starts a
/// session elsewhere. PCs start one with a key Files has no use for.
#[test]
fn new_folder_keeps_the_new_sessions_key_in_files() {
	let mut folder = Folder::open("files-new-folder-key");
	let sessions = folder.session.app().session.spaces.len();
	let editing = |folder: &mut Folder, selector: &str| {
		!folder
			.session
			.app()
			.ui
			.query_all(selector)
			.unwrap()
			.is_empty()
	};
	let pc = cfg!(any(windows, target_os = "linux"));
	if pc {
		// On PCs `cmd` is Ctrl and AltGr+N can arrive as Ctrl+Alt+N.
		folder.press("cmd+alt+n");
		assert!(!editing(&mut folder, ".ft-rename.phantom"));
	}
	folder.press("cmd+n");
	assert!(editing(&mut folder, ".ft-rename.phantom"));
	assert!(!editing(&mut folder, ".ft-rename.phantom.dir"));
	folder.press("Escape");
	folder.press("cmd+shift+n");
	assert!(editing(&mut folder, ".ft-rename.phantom.dir"));
	assert_eq!(folder.session.app().session.spaces.len(), sessions);
	if pc {
		folder.press("Escape");
		folder.press("cmd+shift+F9");
		assert_eq!(folder.session.app().session.spaces.len(), sessions + 1);
	}
}

#[test]
fn delete_with_another_modifier_does_nothing() {
	let mut folder = Folder::open("files-delete-modified");
	for combo in ["cmd+Delete", "ctrl+Delete", "alt+Delete", "cmd+shift+Delete"] {
		folder.press(combo);
		assert_eq!(folder.questions(), 0, "{combo}");
		assert!(folder.doomed.exists(), "{combo}");
	}
}
