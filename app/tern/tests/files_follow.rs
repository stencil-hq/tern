//! The Files pane keeps its place when a file opens inside the shown tree.

use std::{fmt, fs, path::Path, process::Command};

use stencil_harness::{Session, Viewport};
use stencil_window::grammar;
use tern::view::Tern;

fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

fn window(scratch: &Path, root: &Path) -> Session<Tern> {
	let mut session = Session::new(vec![String::from("--dir"), root.display().to_string()])
		.expect("a GPU and a boot");
	let viewport = Viewport { width: 1280.0, height: 700.0, scale: 1.0 };
	session
		.open("files-follow", scratch.to_path_buf(), viewport, false, "")
		.unwrap();
	run(&mut session, "files show");
	session
}

fn open(session: &mut Session<Tern>, file: &Path, how: &str) {
	let path = fmt::from_fn(|f| grammar::word(f, file.to_str().unwrap()));
	run(session, &format!("file open {path} {how}"));
	run(session, "files wait");
}

#[test]
fn opening_a_nested_file_keeps_the_expanded_tree_and_scroll() {
	let temp = tempfile::tempdir().unwrap();
	let scratch = dunce::canonicalize(temp.path()).unwrap();
	let root = scratch.join("workspace");
	let repo = root.join("repo");
	let clips = repo.join("output/video");
	let src = repo.join("src/deep");
	fs::create_dir_all(&clips).unwrap();
	fs::create_dir_all(&src).unwrap();
	let status = Command::new("git")
		.args(["init", "-q"])
		.current_dir(&repo)
		.status()
		.unwrap();
	assert!(status.success());
	for i in 0..48 {
		fs::write(clips.join(format!("clip-{i:02}.txt")), "").unwrap();
	}
	fs::write(src.join("main.py"), "print(1)\n").unwrap();
	let rel = "repo/output/video/review.txt";
	let file = root.join(rel);
	fs::write(&file, "Notes\n").unwrap();

	let mut session = window(&scratch, &root);
	run(&mut session, "files expand repo/output/video repo/src/deep");
	run(&mut session, &format!("files reveal {rel}"));
	let before = session.app().files_state();
	let scroll = &before["rows"]["scroll"];
	assert!(scroll.as_f64().unwrap() > 0.0, "the fixture scrolled the tree");
	for how in ["split", "tab"] {
		open(&mut session, &file, how);
		let files = session.app().files_state();
		assert_eq!(files["root"], before["root"], "{how}");
		assert_eq!(files["visible"], before["visible"], "{how} keeps both branches open");
		assert_eq!(files["rows"]["scroll"], *scroll, "{how}");
		assert_eq!(files["selected"], serde_json::json!([rel]), "{how}");
		run(&mut session, "close");
	}
}

#[test]
fn files_follow_a_file_outside_the_shown_tree() {
	let temp = tempfile::tempdir().unwrap();
	let scratch = dunce::canonicalize(temp.path()).unwrap();
	let root = scratch.join("proj");
	let outside = scratch.join("project");
	fs::create_dir(&root).unwrap();
	fs::create_dir(&outside).unwrap();
	let file = outside.join("note.txt");
	fs::write(&file, "Notes\n").unwrap();

	let mut session = window(&scratch, &root);
	open(&mut session, &file, "tab");
	assert_eq!(session.app().files_state()["root"], outside.display().to_string());
}
