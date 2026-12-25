//! Browser block App Mode end-to-end layout, auto-exit, and escape-hatch tests.

use stencil_harness::{Session, Viewport};
use tern::view::Tern;

fn run(window: &mut Session<Tern>, line: &str) {
	let (result, _) = window.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

fn open_window(name: &str) -> Session<Tern> {
	let args = vec![String::from("--dir"), std::env::temp_dir().to_string_lossy().into_owned()];
	let mut window = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1280.0, height: 800.0, scale: 2.0 };
	window
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("tern boots");
	run(&mut window, "ready");
	window
}

#[test]
fn app_mode_collapses_toolbar_and_tabs_and_restores_on_cross_origin_navigation() {
	let mut window = open_window("browser-app-mode-chrome");
	for line in [
		r#"browser open "http://[0:0:0:0:0:0:0:1]:3000/dashboard""#,
		r#"webview ".tn-pane.on .kit-web-page" url "http://[0:0:0:0:0:0:0:1]:3000/dashboard""#,
		r#"webview ".tn-pane.on .kit-web-page" title "Local App""#,
		r#"webview ".tn-pane.on .kit-web-page" loading 1"#,
		// Open a second tab so `.kit-web-tabs` is genuinely visible before App
		// Mode.
		"click .tn-pane.on .kit-web-add",
		r#"type "http://[0:0:0:0:0:0:0:1]:3000/canvas""#,
		"key Enter",
		r#"webview ".tn-pane.on .kit-web-page:not([hidden])" url "http://[0:0:0:0:0:0:0:1]:3000/canvas""#,
		r#"webview ".tn-pane.on .kit-web-page:not([hidden])" title "Canvas""#,
		r#"webview ".tn-pane.on .kit-web-page:not([hidden])" loading 0.5"#,
	] {
		run(&mut window, line);
	}

	// Normal mode: both toolbar (~40px) and tab strip (~30px) have positive
	// height.
	let (bar_before, tabs_before) = {
		let ui = &window.app().ui;
		let bar = ui.query_all(".tn-pane.on .kit-web-bar").expect("bar")[0];
		let tabs = ui.query_all(".tn-pane.on .kit-web-tabs").expect("tabs")[0];
		(ui.rect_now(bar).raw().h, ui.rect_now(tabs).raw().h)
	};
	assert!(bar_before >= 30.0, "normal browser toolbar renders ({bar_before}px)");
	assert!(tabs_before >= 20.0, "multi-tab strip renders before App Mode ({tabs_before}px)");

	// Enable App Mode: toolbar and tab strip collapse with display: none (0px),
	// progress bar sits flush at top.
	run(&mut window, "browser app-mode");
	let (web_top, bar_h, tabs_h, prog_top, has_class) = {
		let ui = &window.app().ui;
		let root = ui.query_all(".tn-pane.on .kit-web").expect("root")[0];
		let bar = ui.query_all(".tn-pane.on .kit-web-bar").expect("bar")[0];
		let tabs = ui.query_all(".tn-pane.on .kit-web-tabs").expect("tabs")[0];
		let prog = ui.query_all(".tn-pane.on .kit-web-prog").expect("prog")[0];
		(
			ui.rect_now(root).raw().y,
			ui.rect_now(bar).raw().h,
			ui.rect_now(tabs).raw().h,
			ui.rect_now(prog).raw().y,
			ui.has_class(root, "app-mode"),
		)
	};
	assert!(has_class, ".kit-web wears .app-mode");
	assert_eq!(bar_h, 0.0, "toolbar collapsed via display: none");
	assert_eq!(tabs_h, 0.0, "tab strip collapsed via display: none");
	assert!(
		(prog_top - web_top).abs() <= 1.0,
		"loading bar sits flush at top of .kit-web (web_top={web_top}, prog_top={prog_top})"
	);

	// Canonical equivalent IPv6 origin keeps App Mode active.
	run(
		&mut window,
		r#"webview ".tn-pane.on .kit-web-page:not([hidden])" url "http://[::1]:3000/settings""#,
	);
	assert!(
		tern::view::browser::focused_app_mode(window.app()),
		"canonical equivalent IPv6 origin keeps App Mode"
	);

	// Navigating to a prefix-spoofed or external origin exits App Mode and
	// restores both toolbar and multi-tab strip immediately.
	run(
		&mut window,
		r#"webview ".tn-pane.on .kit-web-page:not([hidden])" url "http://localhost:3000.example.com/phish""#,
	);
	assert!(
		!tern::view::browser::focused_app_mode(window.app()),
		"cross-origin navigation exits App Mode"
	);
	let (bar_after, tabs_after) = {
		let ui = &window.app().ui;
		let bar = ui.query_all(".tn-pane.on .kit-web-bar").expect("bar")[0];
		let tabs = ui.query_all(".tn-pane.on .kit-web-tabs").expect("tabs")[0];
		(ui.rect_now(bar).raw().h, ui.rect_now(tabs).raw().h)
	};
	assert!(bar_after >= 30.0, "toolbar immediately restored ({bar_after}px)");
	assert!(tabs_after >= 20.0, "multi-tab strip immediately restored ({tabs_after}px)");
}
