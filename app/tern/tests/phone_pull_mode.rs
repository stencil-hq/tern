//! The menu a hold on Pull opens in the phone's Git bar: it sets how Pull
//! integrates, pulls nothing, and stays on screen.

use std::{
	path::{Path, PathBuf},
	process::Command,
	thread,
	time::Duration,
};

use stencil_git::model::PullMode;
use stencil_harness::{Session, Viewport};
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

fn pull_git(dir: &Path, args: &[&str]) -> String {
	let out = Command::new("git")
		.args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
		.args(args)
		.current_dir(dir)
		.env("GIT_CONFIG_GLOBAL", "/dev/null")
		.env("GIT_CONFIG_NOSYSTEM", "1")
		.output()
		.expect("git runs");
	assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
	String::from_utf8(out.stdout).expect("text")
}

/// Where the checkout and its view of the remote stand.
fn stands(work: &Path) -> String {
	pull_git(work, &["rev-parse", "HEAD", "origin/main"])
}

/// The git block of the checkout `work` on a phone.
fn pull_phone(work: &Path, shots: &Path) -> Session<Tern> {
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 393.0, height: 852.0, scale: 1.0 };
	session
		.open("phone-pull-mode", shots.to_path_buf(), viewport, false, "")
		.expect("tern boots");
	for line in ["phone", "ready", &format!("git open {}", work.display()), "git wait", "wait 600"] {
		run(&mut session, line);
	}
	session
}

/// A checkout one commit behind its remote, so that any mode's pull moves it
/// or its remote branch.
fn behind(dir: &Path) -> (PathBuf, PathBuf) {
	let (upstream, work) = (dir.join("upstream"), dir.join("work"));
	std::fs::create_dir(&upstream).expect("a folder");
	pull_git(&upstream, &["init", "-q", "-b", "main"]);
	pull_git(&upstream, &["commit", "-q", "--allow-empty", "-m", "one"]);
	pull_git(dir, &["clone", "-q", "upstream", "work"]);
	pull_git(&upstream, &["commit", "-q", "--allow-empty", "-m", "two"]);
	(upstream, work)
}

#[test]
fn a_mode_chosen_by_holding_pull_is_set_and_pulls_nothing() {
	let dir = tempfile::tempdir().expect("a folder");
	let (upstream, work) = behind(dir.path());
	let before = stands(&work);
	let mut session = pull_phone(&work, &dir.path().join("shots"));
	for (row, mode) in PullMode::ALL.into_iter().enumerate() {
		run(&mut session, "click .gp-pull right");
		run(&mut session, "wait 600");
		// By its end, which is on screen wherever the menu opens.
		let ui = &session.app().ui;
		let item = ui.rect_now(ui.query_all(".gp-mi").unwrap()[row]).raw();
		run(&mut session, &format!("click {} {}", item.x + item.w - 20.0, item.y + item.h / 2.0));
		run(&mut session, "wait 50");
		let app = session.app();
		assert_eq!(app.session.settings.git.pull_mode, mode);
		assert!(app.ui.query_all(".gp-menu").unwrap().is_empty(), "the choice closes the menu");
		assert!(app.ui.query_all(".gp-pull.busy").unwrap().is_empty(), "{mode:?} started a pull");
		run(&mut session, "wait 600");
		run(&mut session, "git wait");
		assert_eq!(stands(&work), before, "{mode:?} pulled");
	}

	// Pull itself still pulls.
	run(&mut session, "click .gp-pull");
	let theirs = pull_git(&upstream, &["rev-parse", "HEAD"]);
	for _ in 0..200 {
		run(&mut session, "wait 50");
		if pull_git(&work, &["rev-parse", "HEAD"]) == theirs {
			return;
		}
		thread::sleep(Duration::from_millis(25));
	}
	panic!("Pull did not pull");
}

#[test]
fn the_menu_of_pull_modes_stays_on_screen() {
	let dir = tempfile::tempdir().expect("a folder");
	let (_, work) = behind(dir.path());
	let mut session = pull_phone(&work, &dir.path().join("shots"));
	for width in [320.0_f32, 393.0, 430.0] {
		run(&mut session, &format!("size {width} 852"));
		run(&mut session, "wait 600");
		run(&mut session, "click .gp-pull right");
		run(&mut session, "wait 600");
		let ui = &session.app().ui;
		let menu = ui.rect_now(ui.query_all(".gp-menu").unwrap()[0]).raw();
		assert!(
			menu.x >= 0.0 && menu.x + menu.w <= width && menu.y >= 0.0 && menu.y + menu.h <= 852.0,
			"{width}: the menu leaves the screen: {menu:?}"
		);
		run(&mut session, "key Escape");
	}
}
