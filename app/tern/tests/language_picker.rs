//! The file editor's toolbar Python selector picks the interpreter used for
//! Python run and pytest commands.

use std::{
	path::{Path, PathBuf},
	thread,
	time::{Duration, Instant},
};

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

fn nodes(session: &mut Session<Tern>, selector: &str) -> Vec<Json> {
	let tree = run(session, &format!("tree {selector}")).expect("tree");
	tree["nodes"].as_array().cloned().unwrap_or_default()
}

fn checked(row: &Json) -> bool {
	row["class"]
		.as_str()
		.is_some_and(|classes| classes.split_whitespace().any(|class| class == "on"))
}

fn until(
	session: &mut Session<Tern>,
	what: &str,
	mut done: impl FnMut(&mut Session<Tern>) -> bool,
) {
	let deadline = Instant::now() + Duration::from_secs(15);
	while !done(session) {
		assert!(Instant::now() < deadline, "timed out waiting for {what}");
		thread::sleep(Duration::from_millis(10));
		run(session, "wait 16");
	}
}

fn fake_venv(project: &Path) -> PathBuf {
	let venv = project.join(".venv");
	std::fs::create_dir_all(&venv).expect("venv folder");
	std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").expect("venv config");
	let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
	std::fs::create_dir_all(&bin).expect("venv bin");
	let python = bin.join(if cfg!(windows) {
		"python.exe"
	} else {
		"python"
	});
	std::fs::write(&python, "").expect("interpreter");
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755))
			.expect("python mode");
	}
	python.canonicalize().expect("interpreter path")
}

fn click_node(session: &mut Session<Tern>, selector: &str) {
	let rows = nodes(session, selector);
	let row = rows.first().unwrap_or_else(|| panic!("no {selector}"));
	let rect = row["rect"].as_array().expect("rect");
	let [x, y, w, h] = [0, 1, 2, 3].map(|i| rect[i].as_f64().expect("coordinate"));
	run(session, &format!("click {:.1} {:.1}", x + w / 2.0, y + h / 2.0));
}

fn click_row(session: &mut Session<Tern>, selector: &str, needle: &str) {
	let rows = nodes(session, selector);
	let row = rows
		.iter()
		.find(|row| {
			row["text"]
				.as_str()
				.is_some_and(|label| label.contains(needle))
		})
		.unwrap_or_else(|| panic!("row `{needle}` in {selector}: {rows:?}"));
	let rect = row["rect"].as_array().expect("row rect");
	let [x, y, w, h] = [0, 1, 2, 3].map(|i| rect[i].as_f64().expect("coordinate"));
	run(session, &format!("click {:.1} {:.1}", x + w / 2.0, y + h / 2.0));
}

#[test]
fn python_selector_lives_in_the_editor_toolbar() {
	let dir = tempfile::tempdir().expect("tempdir");
	let project = dir.path().join("project");
	std::fs::create_dir_all(&project).expect("project");
	let python = fake_venv(&project);
	let file = project.join("main.py");
	std::fs::write(&file, "print(1)\n").expect("python file");
	let file = file.canonicalize().expect("file");

	let out_dir = dir.path().join("shots");
	let args = vec![String::from("--dir"), project.to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	session
		.open(
			"python-selector",
			out_dir,
			Viewport { width: 1280.0, height: 800.0, scale: 1.0 },
			false,
			"",
		)
		.expect("tern boots");
	let open = format!("file open {:?}", file.to_string_lossy());
	for line in ["ready", &open, "file wait", "wait 200"] {
		run(&mut session, line);
	}

	until(&mut session, "the Python selector", |session| {
		nodes(session, ".ed-lang.python").iter().any(|node| {
			node["text"]
				.as_str()
				.is_some_and(|text| text.contains(".venv"))
		})
	});
	click_node(&mut session, ".ed-lang.python");

	until(&mut session, "the interpreter rows", |session| {
		nodes(session, ".py-pop .py-row").iter().any(|row| {
			row["text"].as_str().is_some_and(|text| {
				text.contains(".venv") && !text.to_lowercase().contains("automatic")
			})
		})
	});
	let check = nodes(&mut session, ".py-pop .py-check");
	let folder = nodes(&mut session, ".py-pop .py-folder");
	let center = |node: &Json| {
		let rect = node["rect"].as_array().expect("rect");
		rect[0].as_f64().expect("x") + rect[2].as_f64().expect("w") / 2.0
	};
	assert_eq!(check.len(), 1, "selected check: {check:?}");
	assert_eq!(folder.len(), 1, "folder mark: {folder:?}");
	assert!(
		(center(&check[0]) - center(&folder[0])).abs() < 0.5,
		"check and folder share one axis: {check:?} {folder:?}"
	);
	let rows = nodes(&mut session, ".py-pop .py-row");
	assert!(
		rows.iter().any(|row| row["text"]
			.as_str()
			.is_some_and(|text| text.contains("automatic"))
			&& checked(row)),
		"Automatic starts selected: {rows:?}"
	);

	click_row(&mut session, ".py-pop .py-row", ".venv");
	until(&mut session, "the saved interpreter", |session| {
		session.app().session.settings.python.chosen_for(&file) == Some(python.as_path())
	});
	click_node(&mut session, ".ed-lang.python");
	until(&mut session, "the selected interpreter row", |session| {
		nodes(session, ".py-pop .py-row").iter().any(|row| {
			row["text"]
				.as_str()
				.is_some_and(|text| text.contains(".venv"))
				&& checked(row)
		})
	});
}

#[test]
fn extensionless_python_script_gets_the_selector() {
	let dir = tempfile::tempdir().expect("tempdir");
	let project = dir.path().join("project");
	std::fs::create_dir_all(&project).expect("project");
	let file = project.join("script");
	std::fs::write(&file, "#!/usr/bin/env python3\nprint(1)\n").expect("script");
	let file = file.canonicalize().expect("file");

	let out_dir = dir.path().join("shots");
	let args = vec![String::from("--dir"), project.to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	session
		.open(
			"python-shebang",
			out_dir,
			Viewport { width: 1280.0, height: 800.0, scale: 1.0 },
			false,
			"",
		)
		.expect("tern boots");
	let open = format!("file open {:?}", file.to_string_lossy());
	for line in ["ready", &open, "file wait", "wait 200"] {
		run(&mut session, line);
	}
	until(&mut session, "the shebang Python selector", |session| {
		!nodes(session, ".ed-lang.python").is_empty()
	});
}
