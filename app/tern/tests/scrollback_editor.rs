//! Opens real terminal history through both editor destinations.
#![cfg(all(unix, hosts))]

use std::{
	fs,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

const HISTORY: &str = "first line of the build";
const LATEST: &str = "final build result";

fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

fn feed(session: &mut Session<Tern>, dir: &Path, text: &str) {
	let path = dir.join("output.txt");
	fs::write(&path, text).expect("terminal output");
	run(session, &format!("feed {:?}", path));
}

fn terminal(dir: &Path) -> Session<Tern> {
	let mut session = Session::<Tern>::new(Vec::new()).expect("headless session");
	let viewport = Viewport { width: 900.0, height: 600.0, scale: 1.0 };
	session
		.open("scrollback", dir.to_path_buf(), viewport, false, "")
		.expect("Tern window");
	run(&mut session, "ready");
	feed(&mut session, dir, &format!("{HISTORY}\n{}", "build output\n".repeat(80)));
	session
}

fn open_scrollback(session: &mut Session<Tern>) {
	run(session, r#"palette "Open scrollback in editor""#);
	run(session, "key Enter");
}

fn until<T>(
	session: &mut Session<Tern>,
	mut read: impl FnMut(&mut Session<Tern>) -> Option<T>,
) -> T {
	let deadline = Instant::now() + Duration::from_secs(5);
	loop {
		if let Some(value) = read(session) {
			return value;
		}
		assert!(Instant::now() < deadline, "scrollback did not open");
		run(session, "wait 50");
		std::thread::sleep(Duration::from_millis(5));
	}
}

fn external_paths(session: &mut Session<Tern>) -> Vec<PathBuf> {
	let system = run(session, "system").expect("system state");
	system["log"]
		.as_array()
		.expect("system calls")
		.iter()
		.filter(|call| call["op"] == "open-path")
		.filter_map(|call| call["path"].as_str().map(PathBuf::from))
		.collect()
}

fn editor_path(session: &mut Session<Tern>) -> PathBuf {
	let path =
		until(session, |session| Some(session.app().session.focused()?.file()?.file.path.clone()));
	run(session, "file wait loaded");
	path
}

#[test]
fn scrollback_uses_the_system_editor_by_default() {
	let dir = tempfile::tempdir().expect("fixture folder");
	let mut session = terminal(dir.path());
	let shell = session.app().session.focus_id();
	open_scrollback(&mut session);
	let path = until(&mut session, |session| external_paths(session).pop());
	assert!(
		fs::read_to_string(path)
			.expect("snapshot")
			.contains(HISTORY)
	);
	assert_eq!(session.app().session.focus_id(), shell);
}

#[test]
fn tern_editor_opens_independent_scrollback_snapshots() {
	let dir = tempfile::tempdir().expect("fixture folder");
	let mut session = terminal(dir.path());
	let shell = session.app().session.focus_id().expect("shell");
	run(&mut session, "prefs terminal");
	run(&mut session, r#"prefs search "Open scrollback in""#);
	run(&mut session, r#"click ".pf-seg[aria-label='Open scrollback in'] button:first-child""#);
	run(&mut session, "prefs close");
	open_scrollback(&mut session);
	let first = editor_path(&mut session);
	let original = fs::read_to_string(&first).expect("first snapshot");
	assert!(original.contains(HISTORY));
	assert!(!original.contains(LATEST));

	let app = session.app();
	app.session.focus(shell);
	app.render();
	feed(&mut session, dir.path(), &format!("{LATEST}\n"));
	open_scrollback(&mut session);
	let second = editor_path(&mut session);
	let updated = fs::read_to_string(&second).expect("second snapshot");
	assert!(updated.contains(HISTORY) && updated.contains(LATEST));
	assert_ne!(first, second);
	assert_eq!(fs::read_to_string(first).expect("first snapshot"), original);
	assert!(external_paths(&mut session).is_empty());
}
