//! The phone's pane strip: a swipe along it moves between the session's open
//! panes, and a long press names one.
#![cfg(all(unix, hosts))]

use stencil_harness::{Session, Viewport};
use tern::view::Tern;

struct Phone {
	session: Session<Tern>,
	_dir:    tempfile::TempDir,
}

impl Phone {
	/// A phone with one shell, its keyboard down.
	fn new() -> Self {
		let dir = tempfile::tempdir().expect("tmp");
		let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
		let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
		let viewport = Viewport { width: 390.0, height: 844.0, scale: 1.0 };
		session
			.open("phone-panes", dir.path().to_path_buf(), viewport, false, "")
			.expect("tern boots");
		let mut phone = Self { session, _dir: dir };
		phone.run(&["phone", "home-indicator 34", "ready"]);
		phone
	}

	fn run(&mut self, lines: &[&str]) {
		for line in lines {
			let (result, _) = self.session.control(line);
			result.unwrap_or_else(|e| panic!("{line}: {e}"));
		}
	}

	/// A finger along the strip from `from` to `to`, then at rest.
	fn swipe(&mut self, from: u16, to: u16) {
		let down = format!("touch down 1 {from} 800");
		let over = format!("touch move 1 {to} 800 steps 8");
		let up = format!("touch up 1 {to} 800");
		// Held a moment before it lifts, so its distance decides, not a fling.
		self.run(&[&down, &over, "wait 200", &up, "wait 700"]);
	}

	/// The strip's names, the shown pane's marked.
	fn names(&mut self) -> Vec<(String, bool)> {
		let ui = &self.session.app().ui;
		ui.query_all("#tn-ph-panes:not([hidden]) .ph-pn")
			.expect("a selector")
			.into_iter()
			.map(|n| (ui.text_content(n).trim().to_owned(), ui.has_class(n, "on")))
			.collect()
	}

	/// Which name on the strip is the shown pane's.
	fn at(&mut self) -> Option<usize> {
		self.names().iter().position(|(_, on)| *on)
	}

	fn focus(&mut self) -> u64 {
		self.session.app().session.focus_id().expect("a pane")
	}
}

#[test]
fn a_swipe_along_the_strip_moves_between_the_sessions_panes() {
	let mut phone = Phone::new();
	assert!(phone.names().is_empty(), "one pane has nothing to switch to");
	let first = phone.focus();
	phone.run(&["split right", "ready"]);
	let second = phone.focus();
	phone.run(&["tab new", "ready"]);
	let third = phone.focus();
	assert_eq!((phone.names().len(), phone.at()), (3, Some(2)));

	phone.swipe(300, 180);
	assert_eq!(phone.focus(), third, "nothing after the last");
	phone.swipe(100, 220);
	assert_eq!((phone.focus(), phone.at()), (second, Some(1)), "back into the split tab");
	phone.swipe(100, 220);
	assert_eq!((phone.focus(), phone.at()), (first, Some(0)));
	phone.swipe(100, 220);
	assert_eq!(phone.focus(), first, "nothing before the first");
	phone.swipe(200, 170);
	assert_eq!(phone.focus(), first, "too short");
	phone.swipe(300, 180);
	assert_eq!(phone.focus(), second);

	phone.run(&["touch tap 1 330 800", "wait 400"]);
	assert_eq!(phone.focus(), third, "a tap shows the pane under it");
}

#[test]
fn a_held_name_renames_its_pane_until_it_is_cleared() {
	let mut phone = Phone::new();
	phone.run(&["split right", "ready"]);
	let auto = phone.names();
	let hold = ["touch down 1 290 800", "wait 700", "touch up 1 290 800", "wait 500"];
	phone.run(&hold);
	phone.run(&["type \"dropped\"", "key Escape", "wait 500"]);
	assert_eq!(phone.names(), auto, "backing out changes nothing");

	phone.run(&hold);
	phone.run(&["type \"  api tests \"", "key Enter", "wait 500"]);
	assert_eq!(phone.names(), [auto[0].clone(), (String::from("api tests"), true)]);

	phone.run(&hold);
	phone.run(&["key Backspace", "key Enter", "wait 500"]);
	assert_eq!(phone.names(), auto, "a blank name goes back to the program's");
}
