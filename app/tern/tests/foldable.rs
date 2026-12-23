//! An inner screen has room for navigation or two panes, not all three.
use stencil_harness::{Session, Viewport};
use tern::view::Tern;

fn run(s: &mut Session<Tern>, line: &str) {
	let (result, _) = s.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

#[test]
fn foldable_keeps_the_focused_split_across_cover_and_inner_screen() {
	let dir = tempfile::tempdir().expect("shots");
	let mut s =
		Session::<Tern>::new(vec![String::from("--dir"), String::from(env!("CARGO_MANIFEST_DIR"))])
			.expect("session");
	let viewport = Viewport { width: 760.0, height: 830.0, scale: 2.0 };
	s.open("foldable", dir.path().to_path_buf(), viewport, false, "")
		.expect("boot");
	for line in ["phone", "phone large", "phone unfolded", "ready", "layout tiles", "wait 400"] {
		run(&mut s, line);
	}
	let ui = &s.app().ui;
	assert!(ui.has_class(ui.root(), "lay-rail"));
	for line in ["split right", "ready", "wait 400"] {
		run(&mut s, line);
	}
	let focus = s.app().session.focus_id().expect("focused split");
	for (size, class, count) in [
		("760 830", "lay-tiles", 2),
		("480 620", "tn-phone", 1),
		("830 760", "lay-tiles", 2),
		("760 380", "lay-tiles", 2),
	] {
		run(&mut s, &format!("size {size} 2"));
		run(&mut s, "wait 400");
		let ui = &s.app().ui;
		assert!(ui.has_class(ui.root(), class), "{size}: expected {class}");
		assert_eq!(s.app().session.focus_id(), Some(focus));
		let visible = ui
			.query_all(".tn-pane")
			.expect("panes")
			.into_iter()
			.filter(|&node| ui.rect_now(node).raw().w > 0.0)
			.count();
		assert_eq!(visible, count, "{size}");
	}
}
