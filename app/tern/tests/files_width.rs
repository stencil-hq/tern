//! Files pane layout and scrolling in a headless window.

use stencil_harness::{Session, Viewport};
use stencil_ui::gfx::Rect;
use tern::{
	filetree::FilesTab,
	layout::Dir,
	view::{Tern, commands, files as pane, quicklook},
};

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// A fresh window `name`, `width` px wide (device scale 1), with the Files
/// pane open on a small tree of its own.
///
/// The pane is pinned to the tree (`files root`) rather than following the
/// block's shell into it (`files fixture`), which waits for the shell to
/// report its directory: a login shell without Tern's integration (macOS's
/// bash 3.2, CI's runners' login shell) never does.
fn files(name: &str, width: f32) -> Session<Tern> {
	let mut session = window(name, width);
	// The session's own scratch directory: no other session sees it.
	let tree = tern::session::scratch_dir().join(name);
	for rel in ["src/main.rs", "docs/guide.md", "Cargo.toml", "README.md"] {
		let path = tree.join(rel);
		std::fs::create_dir_all(path.parent().expect("a folder")).expect("the tree's folders");
		std::fs::write(path, "").expect("the tree's files");
	}
	for line in ["ready", &format!("files root {}", tree.display()), "files wait"] {
		run(&mut session, line);
	}
	session
}

/// Opens an isolated headless window before choosing the Files pane's root.
fn window(name: &str, width: f32) -> Session<Tern> {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width, height: 700.0, scale: 1.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	session
}

/// Whether the pane floats over the stage (`html.ft-over`).
fn floats(session: &mut Session<Tern>) -> bool {
	let ui = &session.app().ui;
	ui.has_class(ui.root(), "ft-over")
}

fn bounds(session: &mut Session<Tern>, selector: &str) -> Rect {
	let ui = &session.app().ui;
	let nodes = ui.query_all(selector).unwrap();
	let node = nodes
		.into_iter()
		.find(|&node| ui.rendered(node))
		.unwrap_or_else(|| panic!("no visible {selector}"));
	ui.rect_now(node).raw()
}

fn right(session: &mut Session<Tern>) {
	for line in [
		"prefs files",
		"wait 300",
		"click \".pf-seg[aria-label='Side'] button:nth-child(2)\"",
		"prefs close",
		"wait 300",
	] {
		run(session, line);
	}
}

fn near(a: f32, b: f32) {
	assert!((a - b).abs() < 1.0, "{a} ≠ {b}");
}

#[test]
fn right_files_preserves_stage_origin_in_all_layouts() {
	let mut session = files("files-right-layouts", 1440.0);
	let stage = ".tn-stage";
	near(bounds(&mut session, ".ft.on").right(), bounds(&mut session, stage).x);
	right(&mut session);
	for layout in ["tiles", "rail", "float", "studio", "dock"] {
		run(&mut session, &format!("layout {layout}"));
		for tabs in ["horizontal", "vertical"] {
			run(&mut session, &format!("tabs {tabs}"));
			run(&mut session, "files hide");
			run(&mut session, "wait 500");
			let closed = bounds(&mut session, stage);
			run(&mut session, "files show");
			run(&mut session, "wait 500");
			let opened = bounds(&mut session, stage);
			let files = bounds(&mut session, ".ft.on");
			near(files.right(), 1440.0);
			near(opened.x, closed.x);
			near(opened.right(), files.x);
		}
	}
}

#[test]
fn right_files_never_moves_with_the_inspector() {
	let mut session = files("files-right-inspector", 1440.0);
	right(&mut session);
	let anchored = bounds(&mut session, ".ft.on");
	let tray = concat!(env!("CARGO_MANIFEST_DIR"), "/goldens/fixtures/omp-tray.jsonl");
	for line in [
		&format!("surface-play {tray:?} until 1"),
		"wait 700",
		"palette \"Show Agent Inspector\"",
		"key Enter",
		"wait 300",
	] {
		run(&mut session, line);
	}
	let inspector = bounds(&mut session, ".tn-inspector.on");
	let stage = bounds(&mut session, ".tn-stage");
	near(stage.right(), inspector.x);
	near(inspector.right(), anchored.x);
	near(bounds(&mut session, ".ft.on").x, anchored.x);
	run(&mut session, "click .ai-close");
	run(&mut session, "wait 300");
	near(bounds(&mut session, ".tn-stage").right(), anchored.x);
	near(bounds(&mut session, ".ft.on").x, anchored.x);
}

#[test]
fn right_files_mirrors_resize_focus_and_hover() {
	let mut session = files("files-right-input", 1440.0);
	right(&mut session);
	let files = bounds(&mut session, ".ft.on");
	let grip = bounds(&mut session, ".ft-grip").center();
	near(grip.x, files.x);
	run(&mut session, &format!("down {} {}", grip.x, grip.y));
	run(&mut session, &format!("move {} {}", grip.x - 64.0, grip.y));
	run(&mut session, "up");
	let wider = bounds(&mut session, ".ft.on");
	near(wider.w, files.w + 64.0);
	near(wider.right(), files.right());
	run(&mut session, "dblclick .ft-grip");
	near(bounds(&mut session, ".ft.on").w, files.w);

	run(&mut session, "split right");
	run(&mut session, "focus left");
	let left = session.app().session.focus_id();
	let app = session.app();
	commands::focus_dir(app, Dir::Right);
	let adjacent = app.session.focus_id();
	assert_ne!(adjacent, left);
	assert!(!pane::has_focus(app), "normal pane navigation wins before the edge");
	commands::focus_dir(app, Dir::Right);
	assert!(pane::has_focus(app));
	commands::focus_dir(app, Dir::Left);
	assert!(!pane::has_focus(app));
	assert_eq!(app.session.focus_id(), adjacent);
	app.session.settings.focus_enters_files = false;
	commands::focus_dir(app, Dir::Right);
	assert!(!pane::has_focus(app));

	run(&mut session, "hover \".ft-row[data-name='readme.md']\"");
	run(&mut session, "wait 600");
	let card = bounds(&mut session, ".tn-ql.row");
	let notch = bounds(&mut session, ".tn-ql-notch");
	assert!((0.0..=16.0).contains(&(files.x - card.right())));
	near(notch.x, card.right());
}

#[test]
fn right_files_floats_at_the_edge_without_shrinking_the_stage() {
	let mut session = files("files-right-overlay", 1280.0);
	right(&mut session);
	run(&mut session, "size 700 700");
	run(&mut session, "wait 400");
	let open = bounds(&mut session, ".tn-stage");
	let overlay = bounds(&mut session, ".ft.on");
	near(overlay.right(), 700.0);
	let grip = bounds(&mut session, ".ft-grip").center();
	run(&mut session, &format!("down {} {}", grip.x, grip.y));
	run(&mut session, &format!("move {} {}", grip.x - 32.0, grip.y));
	run(&mut session, "up");
	let wider = bounds(&mut session, ".ft.on");
	near(wider.w, overlay.w + 32.0);
	near(wider.right(), overlay.right());
	run(&mut session, "files hide");
	run(&mut session, "wait 600");
	let closed = bounds(&mut session, ".tn-stage");
	near(open.x, closed.x);
	near(open.w, closed.w);
	pane::set_open(session.app(), true);
	session.app().render();
	run(&mut session, "wait 45");
	let app = session.app();
	let shown = stencil_kit::motion::presented(&app.ui, app.tree.root).expect("a sliding pane");
	assert!(shown.rect.x > wider.x && shown.rect.x < wider.right(), "{:?}", shown.rect);
	run(&mut session, "wait 600");
	near(bounds(&mut session, ".ft.on").x, wider.x);
}

#[test]
fn right_files_uses_the_header_switcher_with_top_tabs() {
	let mut session = window("files-right-views", 1440.0);
	for line in ["ready", "layout tiles", "tabs horizontal", "git open fixture", "files show"] {
		run(&mut session, line);
	}
	right(&mut session);
	run(&mut session, "files width 320");
	run(&mut session, "click \".ft-fv:not(.out) .fv-b:nth-child(2)\"");
	assert_eq!(session.app().session.files.tab, FilesTab::Changes);
	run(&mut session, "files width 180");
	run(&mut session, "click .ft-title");
	run(&mut session, "wait 400");
	run(&mut session, "click \".ft-views .ft-view:nth-child(3)\"");
	assert_eq!(session.app().session.files.tab, FilesTab::Refs);
}

#[test]
fn virtual_rows_keep_each_icon_and_name_on_one_line() {
	let mut session = files("files-row-layout", 1280.0);
	let ui = &session.app().ui;
	let rows = ui.query_all(".ft-body .ft-row").unwrap();
	let [first, second, ..] = rows.as_slice() else {
		panic!("expected multiple file rows")
	};
	let row = ui.rect_now(*first).raw();
	let next = ui.rect_now(*second).raw();
	let part = |selector| {
		ui.rect_now(ui.query_all_in(*first, selector).unwrap()[0])
			.raw()
	};
	let icon = part(".ft-ic");
	let name = part(".lbl");
	assert!(row.h > 0.0 && row.bottom() <= next.y, "{row:?} overlaps {next:?}");
	assert!(icon.w > 0.0 && icon.right() <= name.x && name.w > 0.0, "{icon:?}, {name:?}");
	assert!(name.y <= icon.center().y && icon.center().y <= name.bottom(), "{icon:?}, {name:?}");
}

#[test]
fn scrolling_past_files_does_not_open_a_preview_for_each_row() {
	let mut session = files("files-scroll-preview", 1280.0);
	run(&mut session, "files model 10000");
	run(&mut session, "hover \".ft-row[data-name='file000_000006.rs']\"");
	run(&mut session, "wait 500");
	assert!(quicklook::row_card(session.app()).is_some(), "resting opens the preview");
	for _ in 0..4 {
		run(&mut session, "wheel 0 48");
		run(&mut session, "wait 30");
		assert!(quicklook::row_card(session.app()).is_none(), "the wheel dismissed the preview");
	}
	run(&mut session, "hover \".ft-row[data-name='file000_000017.rs']\"");
	run(&mut session, "wait 500");
	let (_, file) = quicklook::row_card(session.app()).expect("a new rest opens the new file");
	assert!(file.path.ends_with("file000_000017.rs"));
}

#[test]
fn widening_a_narrow_window_docks_the_pane() {
	let mut session = files("files-widen", 700.0);
	assert!(floats(&mut session), "a 700px window is narrow");
	run(&mut session, "size 1280 700");
	run(&mut session, "wait 50");
	assert!(!floats(&mut session), "a 1280px window has room for it beside the stage");
}

#[test]
fn narrowing_a_wide_window_floats_the_pane() {
	let mut session = files("files-narrow-down", 1280.0);
	assert!(!floats(&mut session));
	run(&mut session, "size 700 700");
	run(&mut session, "wait 50");
	assert!(floats(&mut session), "a 700px window is narrow");
}

#[test]
fn the_side_tabs_switcher_stands_beside_hide_and_leaves_the_name_room() {
	let mut session = window("files-side-room", 1280.0);
	for line in [
		"ready",
		"layout studio",
		"tabs vertical",
		"git open fixture",
		"files show",
		"files width 256",
	] {
		run(&mut session, line);
	}
	let mut at = Vec::new();
	for index in [2, 3, 1] {
		run(&mut session, &format!("click \".ft-fv:not(.out) .fv-b:nth-child({index})\""));
		run(&mut session, "wait 300");
		let ui = &session.app().ui;
		let rect = |selector: &str| ui.rect_now(ui.query_all(selector).unwrap()[0]).raw();
		let (views, hide) = (rect(".ft-fv"), rect(".ft-hide"));
		let gap = hide.x - (views.x + views.w);
		assert!((0.0..=8.0).contains(&gap), "view {index}: {gap}px before Hide");
		at.push(views.x);
		// The pointer is in the pane, so the Files tab shows its tools.
		if index == 1 {
			let more = rect(".ft-tools > .ft-rv:not(.ft-opt)");
			let room = more.x - rect(".ft-name").x;
			assert!(more.x + more.w <= views.x, "More stands before the views");
			assert!(room >= 56.0, "{room}px for the folder name");
		}
	}
	assert!(at.iter().all(|x| (x - at[0]).abs() < 0.5), "the views moved: {at:?}");
}

#[test]
fn side_tabs_keep_the_files_view_when_the_switcher_moves_to_the_dropdown() {
	let mut session = window("files-side-views", 1280.0);
	for line in [
		"ready",
		"layout studio",
		"tabs vertical",
		"git open fixture",
		"files show",
		"files width 320",
	] {
		run(&mut session, line);
	}
	let ui = &session.app().ui;
	let buttons = ui.query_all(".ft-fv .fv-b").unwrap();
	let &[files, changes, refs] = buttons.as_slice() else {
		panic!("expected the three view buttons");
	};
	let [files, changes, refs] = [files, changes, refs].map(|n| ui.rect_now(n).raw().center());
	for (index, tab, point) in
		[(2, FilesTab::Changes, changes), (3, FilesTab::Refs, refs), (1, FilesTab::Files, files)]
	{
		run(&mut session, &format!("click {} {}", point.x, point.y));
		assert_eq!(session.app().session.files.tab, tab);
		let pressed = format!(".ft-fv:not(.out) .fv-b:nth-child({index})[aria-pressed=true]");
		assert_eq!(session.app().ui.query_all(&pressed).unwrap().len(), 1);
	}

	run(&mut session, "files width 180");
	run(&mut session, "click .ft-title");
	run(&mut session, "wait 400");
	run(&mut session, "click \".ft-views .ft-view:nth-child(2)\"");
	assert_eq!(session.app().session.files.tab, FilesTab::Changes);

	run(&mut session, "files width 320");
	let selected = ".ft-fv:not(.out) .fv-b:nth-child(2)[aria-pressed=true]";
	assert_eq!(session.app().ui.query_all(selected).unwrap().len(), 1);
	run(&mut session, &format!("click \"{selected}\""));
	assert!(!tern::view::files::is_open(session.app()), "clicking the active view hides Files");
	run(&mut session, "files show");

	let app = session.app();
	app.session.settings.file_tree.view_tabs = false;
	app.render();
	run(&mut session, "wait 50");
	run(&mut session, "click .ft-title");
	run(&mut session, "wait 400");
	run(&mut session, "click \".ft-views .ft-view:nth-child(3)\"");
	assert_eq!(session.app().session.files.tab, FilesTab::Refs);
}
