//! Custom terminal URL schemes (`extra_url_schemes`): live propagation to
//! active panes, rejection of scriptable schemes, and click dispatch through
//! `tern.route.link` before falling back to the OS URL handler.

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Viewport center of visible cell `(row, col)` in pane `pane`.
fn cell_center(session: &mut Session<Tern>, pane: u64, row: u16, col: u16) -> (f32, f32) {
	let app = session.app();
	let handle = app.stage.grid_handle(pane).expect("grid handle");
	let rect = handle
		.with_grid(&mut app.ui, |grid, ui| grid.cell_rect(ui, row, col, 1))
		.flatten()
		.expect("cell rect");
	let center = rect.center();
	(center.x, center.y)
}

/// Visible toast text strings in `session`.
fn toast_texts(session: &mut Session<Tern>) -> Vec<String> {
	let ui = &session.app().ui;
	ui.query_all(".toast")
		.expect("toast selector")
		.into_iter()
		.map(|node| ui.text_content(node))
		.collect()
}

/// URLs recorded in the headless system log (`op == "open-url"`).
fn opened_system_urls(session: &mut Session<Tern>) -> Vec<String> {
	let system = run(session, "system").expect("system replies");
	system["log"]
		.as_array()
		.expect("system log array")
		.iter()
		.filter(|entry| entry["op"] == "open-url")
		.filter_map(|entry| entry["url"].as_str().map(str::to_owned))
		.collect()
}

#[test]
fn custom_url_schemes_propagate_live_route_through_plugins_and_block_unsafe_schemes() {
	let dir = tempfile::tempdir().expect("tempdir");

	// A minimal window plugin whose `tern.route.link` claims `obsidian://`,
	// leaves `linear://` unclaimed for the system handler, and raises an error
	// toast if any blocked scriptable scheme ever reaches it.
	let plugin_dir = dir.path().join("link-router");
	std::fs::create_dir_all(&plugin_dir).expect("plugin dir");
	std::fs::write(
		plugin_dir.join("plugin.toml"),
		"schema = 1\nid = \"link-router\"\nname = \"Link Router\"\nversion = \"1\"\nwindow = \
		 \"window.luau\"\n",
	)
	.expect("plugin.toml");
	std::fs::write(
		plugin_dir.join("window.luau"),
		r#"
local tern = require("tern")

tern.route.link(function(link, cx)
	if string.sub(string.lower(link.url), 1, 11) == "obsidian://" then
		cx:toast("info", "Claimed custom link", link.url)
		return { handled = true }
	end
	if string.sub(string.lower(link.url), 1, 11) == "javascript:" or string.sub(string.lower(link.url), 1, 5) == "data:" then
		cx:toast("error", "LEAKED_BLOCKED_SCHEME", link.url)
		return { handled = true }
	end
	return nil
end)
"#,
	)
	.expect("window.luau");

	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1000.0, height: 600.0, scale: 1.0 };
	session
		.open("term-url-prefixes", dir.path().join("shots"), viewport, false, "")
		.expect("tern boots");

	let load_cmd = format!("plugins load {:?}", plugin_dir.to_str().expect("UTF-8 plugin path"));
	let output_path = dir.path().join("links.txt");
	std::fs::write(
		&output_path,
		concat!(
			"\\e[2J\\e[H",
			"Obsidian://open?vault=notes\n",
			"linear://abc \n",
			"javascript://alert(1)\n",
			"\\e]8;;javascript:alert(1)\\ajs-link\\e]8;;\\a\n",
			"\\e]8;;linear://osc8-ok\\aok-link\\e]8;;\\a\n",
		),
	)
	.expect("write output");
	let feed_cmd = format!("feed {:?}", output_path.to_str().expect("UTF-8 output path"));

	for line in [load_cmd.as_str(), feed_cmd.as_str(), r#"expect "ok-link""#, "wait 100"] {
		run(&mut session, line);
	}

	let pane = session.app().session.focus_id().expect("focused pane");

	// Reclaim lent terminals from the grid (as real input/poll turns do).
	session.app().poll();

	// With default settings, custom schemes are not detected.
	{
		let pane_state = session.app().session.pane(pane).expect("focused pane");
		let screen = pane_state
			.term
			.as_ref()
			.or(pane_state.ended.as_ref())
			.expect("pane terminal screen")
			.screen();
		assert_eq!(screen.url_at(0, 2), None);
		assert_eq!(screen.url_at(1, 2), None);
		assert_eq!(screen.url_at(2, 2), None);
	}

	// Live-update settings with custom schemes plus blocked ones.
	{
		let mut next = session.app().session.settings.clone();
		next.extra_url_schemes = vec![
			String::from("Obsidian://"),
			String::from("linear"),
			String::from("javascript"),
			String::from("data"),
			String::from("vbscript"),
		];
		session.app().session.apply_settings(next);
	}
	assert_eq!(session.app().session.settings.extra_url_schemes, ["obsidian", "linear"]);

	// Active pane screen immediately detects custom schemes (mixed-case and
	// short targets included) and rejects blocked ones.
	{
		let pane_state = session.app().session.pane(pane).expect("focused pane");
		let screen = pane_state
			.term
			.as_ref()
			.or(pane_state.ended.as_ref())
			.expect("pane terminal screen")
			.screen();
		assert_eq!(
			screen.url_at(0, 2).map(|u| u.url).as_deref(),
			Some("Obsidian://open?vault=notes")
		);
		assert_eq!(screen.url_at(1, 2).map(|u| u.url).as_deref(), Some("linear://abc"));
		assert_eq!(screen.url_at(2, 2), None, "javascript must never be detected");
		assert_eq!(
			screen.url_at(3, 2),
			Some(stencil_term::CellUrl {
				url:       String::from("javascript:alert(1)"),
				hyperlink: true,
			}),
			"OSC 8 blocked fixture cell must actually carry the javascript: hyperlink"
		);
		assert_eq!(
			screen.url_at(4, 2),
			Some(stencil_term::CellUrl {
				url:       String::from("linear://osc8-ok"),
				hyperlink: true,
			}),
			"OSC 8 positive-control fixture cell must carry the allowed hyperlink"
		);
	}

	// Clicking `Obsidian://open?vault=notes` routes through `tern.route.link`
	// (claimed) while preserving the original URL casing.
	let (ox, oy) = cell_center(&mut session, pane, 0, 2);
	run(&mut session, &format!("click {ox} {oy}"));
	run(&mut session, "wait 100");
	assert!(
		opened_system_urls(&mut session).is_empty(),
		"claimed obsidian link must not fall through to the OS handler"
	);
	let toasts = toast_texts(&mut session);
	assert!(
		toasts
			.iter()
			.any(|t| t.contains("Claimed custom link") && t.contains("Obsidian://open?vault=notes")),
		"plugin route.link did not claim Obsidian:// link: {toasts:?}"
	);

	// Clicking short `linear://abc` is unclaimed by the plugin and reaches OS
	// open.
	let (lx, ly) = cell_center(&mut session, pane, 1, 2);
	run(&mut session, &format!("click {lx} {ly}"));
	run(&mut session, "wait 100");
	assert_eq!(opened_system_urls(&mut session), ["linear://abc"]);

	// Clicking an OSC 8 `javascript:` hyperlink is blocked before both plugin
	// routing and OS open.
	let (jx, jy) = cell_center(&mut session, pane, 3, 2);
	run(&mut session, &format!("click {jx} {jy}"));
	run(&mut session, "wait 100");
	assert_eq!(
		opened_system_urls(&mut session),
		["linear://abc"],
		"blocked javascript: hyperlink must not reach the OS handler"
	);
	let toasts = toast_texts(&mut session);
	assert!(
		!toasts.iter().any(|t| t.contains("LEAKED_BLOCKED_SCHEME")),
		"blocked javascript: hyperlink must not reach tern.route.link: {toasts:?}"
	);

	// Positive control: clicking an allowed OSC 8 hyperlink dispatches normally.
	let (kx, ky) = cell_center(&mut session, pane, 4, 2);
	run(&mut session, &format!("click {kx} {ky}"));
	run(&mut session, "wait 100");
	assert_eq!(opened_system_urls(&mut session), ["linear://abc", "linear://osc8-ok"]);
}

#[test]
fn phone_link_marks_invalidate_on_unchanged_screen_when_extra_schemes_reload() {
	let dir = tempfile::tempdir().expect("tempdir");
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 2.0 };
	session
		.open("term-url-prefixes-phone", dir.path().join("shots"), viewport, false, "")
		.expect("tern boots on phone viewport");

	let output_path = dir.path().join("phone-links.txt");
	std::fs::write(&output_path, "\\e[2J\\e[Hobsidian://open?vault=notes\n").expect("write output");
	let feed_cmd = format!("feed {:?}", output_path.to_str().expect("UTF-8 output path"));
	for line in ["phone", "ready", feed_cmd.as_str(), r#"expect "obsidian://open""#, "wait 100"] {
		run(&mut session, line);
	}

	let url_marks = |session: &mut Session<Tern>| -> usize {
		session
			.app()
			.ui
			.query_all(".tn-marks > span.url")
			.expect("url mark selector")
			.len()
	};

	assert_eq!(url_marks(&mut session), 0, "no phone URL mark before configuring scheme");

	// Add `obsidian` without writing any new terminal output: marks must appear.
	{
		let mut next = session.app().session.settings.clone();
		next.extra_url_schemes = vec![String::from("obsidian")];
		session.app().session.apply_settings(next);
		session.app().render();
	}
	run(&mut session, "wait 100");
	assert!(
		url_marks(&mut session) >= 1,
		"adding extra_url_schemes must invalidate phone link marks on an unchanged screen"
	);

	// Remove `obsidian` without writing any new terminal output: marks must
	// clear.
	{
		let mut next = session.app().session.settings.clone();
		next.extra_url_schemes.clear();
		session.app().session.apply_settings(next);
		session.app().render();
	}
	run(&mut session, "wait 100");
	assert_eq!(
		url_marks(&mut session),
		0,
		"removing extra_url_schemes must clear phone link marks on an unchanged screen"
	);
}
