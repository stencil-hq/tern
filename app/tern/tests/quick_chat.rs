//! A model chooser in Summon gets room for its rows, not a window as tall as
//! the display.

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

use crate::checkout;

fn run(session: &mut Session<Tern>, cmd: &str) -> Option<Json> {
	session
		.control(cmd)
		.0
		.unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

fn span(rect: &Json) -> (f64, f64) {
	let top = rect[1].as_f64().unwrap();
	(top, top + rect[3].as_f64().unwrap())
}

fn first(session: &mut Session<Tern>, selector: &str) -> (f64, f64) {
	let tree = run(session, &format!("tree {selector}")).unwrap();
	span(&tree["nodes"][0]["rect"])
}

fn visible_choices(session: &mut Session<Tern>) -> usize {
	let (top, bottom) = first(session, ".pk-scroll");
	let tree = run(session, "tree .pk-row:not(.grp)").unwrap();
	tree["nodes"]
		.as_array()
		.unwrap()
		.iter()
		.filter(|row| {
			let (start, end) = span(&row["rect"]);
			end > start && start >= top - 1.0 && end <= bottom + 1.0
		})
		.count()
}

#[test]
fn model_chooser_hugs_the_editor_on_either_side() {
	for (name, recording, open, initial) in [
		("quick-model-below", "omp-picker-switch", 4, true),
		("quick-model-above", "omp-picker-switch-up", 110, false),
	] {
		let mut session = Session::<Tern>::new(Vec::new()).expect("headless Tern");
		let work = Viewport { width: 760.0, height: 1260.0, scale: 1.0 };
		session
			.open(name, std::env::temp_dir().join(name), work, false, "")
			.unwrap();
		let path = checkout::crate_dir().join(format!("goldens/fixtures/{recording}.jsonl"));
		let play = format!("surface-play {:?}", path.display().to_string());
		run(&mut session, "ready");
		run(&mut session, "quick summon");
		run(&mut session, &format!("{play} until s:1#{open}"));
		run(&mut session, "wait 800");
		let h = run(&mut session, "state").unwrap()["quick"]["height"]
			.as_f64()
			.unwrap();
		let (top, bottom) = first(&mut session, ".pk-sheet");
		let (editor, end) = first(&mut session, "[data-role='omp.editor']");
		assert_eq!(visible_choices(&mut session), 3, "{name}: model choices in view");
		assert!(top >= 0.0 && bottom <= h + 1.0, "{name}: {top}..{bottom} in {h}");
		if initial {
			assert!(
				editor < 32.0 && top >= end - 1.0 && h - bottom < 32.0,
				"{name}: editor {editor}..{end}, picker {top}..{bottom}, window {h}"
			);
			run(&mut session, &format!("{play} from s:1#4 until s:1#5"));
			run(&mut session, "wait 600");
			let closed = run(&mut session, "state").unwrap()["quick"]["height"]
				.as_f64()
				.unwrap();
			assert!(closed <= end + 32.0, "closing the picker left {closed}px of {h}px");
		} else {
			assert!(
				bottom <= editor + 1.0 && h - end < 32.0 && h < f64::from(work.height) - 100.0,
				"{name}: picker {top}..{bottom}, editor {editor}..{end}, window {h}"
			);
		}
	}
}

#[test]
fn resizing_a_regular_terminal_changes_how_many_models_fit_not_which_are_available() {
	let mut session = Session::<Tern>::new(Vec::new()).unwrap();
	let work = Viewport { width: 760.0, height: 800.0, scale: 1.0 };
	session
		.open("small-model-list", std::env::temp_dir().join("small-model-list"), work, false, "")
		.unwrap();
	let path = checkout::crate_dir().join("goldens/fixtures/omp-picker-switch.jsonl");
	run(&mut session, "ready");
	run(&mut session, &format!("surface-play {:?} until 4", path.display().to_string()));
	run(&mut session, "wait 500");
	assert_eq!(visible_choices(&mut session), 3);
	let ui = &session.app().ui;
	let caret = ui.query_all(".sf-dock .sf-editor .sf-caret").unwrap()[0];
	assert!(!ui.visible(caret), "only the model picker has the caret");
	run(&mut session, "resize 470 740");
	run(&mut session, "wait 500");
	assert_eq!(visible_choices(&mut session), 2);
	run(&mut session, "resize 890 410");
	run(&mut session, "wait 500");
	assert_eq!(visible_choices(&mut session), 2);
	run(&mut session, "resize 1280 800");
	run(&mut session, "wait 500");
	assert!(visible_choices(&mut session) > 3, "the other choices should return to view");
}
