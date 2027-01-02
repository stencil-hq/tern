//! A phone's in-app banner marks the characters that hide in what a program
//! says, and leaves the inbox entry as it was sent.

use stencil_harness::{Session, Viewport};
use tern::{session::Alert, view::Tern};

#[test]
fn a_phones_banner_marks_what_hides_in_it_and_the_inbox_keeps_it_as_sent() {
	const SENT: &str = "Run a\u{202e}txt.sh?";
	let dir = tempfile::tempdir().expect("a folder");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 1.0 };
	session
		.open("banner-marks", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	let run = |session: &mut Session<Tern>, line: &str| {
		let (result, _) = session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"));
	};
	for line in ["phone", "ready", "window-focus on"] {
		run(&mut session, line);
	}
	let app = session.app();
	let home = app.session.space;
	app.session.new_space(None);
	let pane = app.session.focus_id().expect("a pane");
	// Its only tab shares its name with the session.
	app.session.rename_tab(Some("o\u{200b}mp"));
	app.session.switch_space(home);
	app.session.record(pane, Alert::Waiting, SENT.to_owned());
	app.render();
	run(&mut session, "wait 50");

	let app = session.app();
	let ui = &app.ui;
	assert!(ui.has_class(ui.root(), "tn-phone"));
	let one = |selector: &str| {
		let nodes = ui.query_all(selector).expect("a selector");
		assert_eq!(nodes.len(), 1, "{selector}");
		nodes[0]
	};
	let said = |selector: &str| ui.text_content(one(selector));
	assert_eq!(said("#banners .tn-bn-s"), "o<U+200B>mp");
	let (label, line) = (said("#banners .tn-bn-t"), said("#banners .tn-bn-b"));
	assert!(label.contains("o<U+200B>mp"), "{label:?}");
	assert!(line.contains("Run a<U+202E>txt.sh?"), "{line:?}");
	let spoken = ui
		.attr(one("#banners .tn-bn-card"), "aria-label")
		.and_then(|label| label.text())
		.expect("a name");
	assert!(spoken.contains("o<U+200B>mp") && spoken.contains("Run a<U+202E>txt.sh?"), "{spoken:?}");
	assert_eq!(app.session.inbox.entries()[0].detail, SENT);
}
