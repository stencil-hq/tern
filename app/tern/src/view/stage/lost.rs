//! The bar and the text of a pane whose host was lost.

use stencil_ui::{Key, KeyPress, Modifiers};

use super::{
	tests::{
		Asleep, asleep_on, capture_terminal, captured_events, chat_screen, confirm_restart, deliver,
		frame_at, outlast,
	},
	*,
};
use crate::{
	daemon::{
		client::{Client, Welcome},
		identity::Identity,
		wire,
	},
	session::tests::Played,
	settings::Binding,
};

/// A window on a session of the remote host `me@desk`, whose link the test
/// holds.
fn on_desk(settings: Settings) -> (Tern, Client, u64) {
	let client = Client::replaying(wire::VERSION);
	let (mut app, pane) = on_desk_through(settings, client.clone());
	app.session.set_wake(stencil_thread::Wake::Noop);
	(app, client, pane)
}

/// [`on_desk`], its host reached through `client`, which starts nothing in
/// the pane until the window has its wake.
fn on_desk_through(settings: Settings, client: Client) -> (Tern, u64) {
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let welcome = Welcome {
		ids:      1,
		layout:   None,
		identity: Identity::local(),
		conn:     1,
		build:    None,
		version:  wire::VERSION,
		plugins:  None,
		window:   Some(String::new()),
	};
	app.session
		.attach_client("me@desk", client, welcome)
		.expect("attaches");
	let pane = app.session.focus_id().expect("its pane");
	(app, pane)
}

/// `pane` shows `screen`, a program's on its host.
fn plays(app: &mut Tern, pane: u64, screen: stencil_term::Screen) {
	let term = Terminal::remote(screen, Played, &stencil_term::Inbox::new());
	app.session.pane_mut(pane).expect("the pane").term = Some(term);
	app.render();
	frame_at(app, 8.33);
	deliver(app);
}

/// The host is lost for good; the window draws what is left from `t` on.
fn loses(app: &mut Tern, client: &Client, t: f64) {
	client.lose();
	app.session.poll();
	draws(app, t);
}

/// Renders and draws for a second from `t` on.
fn draws(app: &mut Tern, t: f64) {
	app.render();
	for i in 1..=60 {
		frame_at(app, t + f64::from(i) * 16.0);
		deliver(app);
	}
}

/// The kept screen of `pane`.
fn kept(app: &Tern, pane: u64) -> &stencil_term::Screen {
	let pane = app.session.pane(pane).expect("the pane");
	pane.kept().expect("its text stays").screen()
}

/// A full-screen program's rows all stay to be read when the bar takes some
/// of their room and the window then shrinks, though nothing draws them
/// again.
#[test]
fn a_lost_full_screen_programs_rows_outlive_the_bar_and_a_narrower_window() {
	let (mut app, client, pane) = on_desk(Settings::default());
	plays(&mut app, pane, stencil_term::Screen::new(80, 24));
	let (cols, rows) = {
		let screen = app
			.session
			.pane(pane)
			.unwrap()
			.term
			.as_ref()
			.unwrap()
			.screen();
		(screen.cols(), screen.rows())
	};
	let row = |i: u16| format!("{i:03}{:->width$}", "end", width = usize::from(cols) - 3);
	let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
	term.screen_mut().feed(b"$ less notes\r\n\x1b[?1049h");
	for i in 0..rows {
		term
			.screen_mut()
			.feed(format!("\x1b[{};1H{}", i + 1, row(i)).as_bytes());
	}
	loses(&mut app, &client, 100.0);
	assert!(kept(&app, pane).rows() < rows, "the bar takes room from the text");
	let all = |app: &Tern| {
		let text = kept(app, pane).scrollback_text();
		assert!(text.starts_with("$ less notes\n"), "{text}");
		for i in 0..rows {
			assert!(text.contains(&row(i)), "row {i} of {rows} is gone: {text}");
		}
	};
	all(&app);
	app.ui.set_viewport(500.0, 400.0, 1.0);
	draws(&mut app, 2000.0);
	assert!(kept(&app, pane).cols() < cols, "it is narrower");
	all(&app);
}

/// A control in the text a sleeping chat left is no way to its program: a
/// click on it does nothing, also once the program is back.
#[test]
fn a_click_in_a_lost_sleeping_chat_never_reaches_its_program() {
	let button = |id: &str, parent: &str| {
		serde_json::json!(["add", id, parent, null, {"id": id, "k": "button", "p": {
			"role": format!("test.{id}"), "text": id, "actions": {"click": id},
		}}])
	};
	let ops = [button("docked", "dock"), button("shown", "main")];
	let Asleep { mut app, pane, client, .. } = asleep_on(Some("me@desk"), &ops);
	let found = |app: &Tern, id: &str| {
		let all = app.ui.query_all(&format!("[data-role='test.{id}']"));
		all.expect("a selector").first().copied()
	};
	assert!(found(&app, "docked").is_some() && found(&app, "shown").is_some(), "asleep, both show");

	loses(&mut app, &client, 100.0);
	assert!(kept(&app, pane).surfaces().hibernated().is_none(), "nothing sleeps there");
	assert_eq!(found(&app, "docked"), None, "the live parts go");
	let node = found(&app, "shown").expect("the transcript stays");
	app.ui.click(node);
	app.stage.reclaim_terms(&mut app.session);
	draws(&mut app, 2000.0);

	let mut screen = chat_screen(1);
	let frame = serde_json::json!({"sf": "s1", "s": 2, "ops": ops});
	screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	let (term, sent) = capture_terminal(screen);
	let p = app.session.pane_mut(pane).expect("the pane");
	p.install_mirror(term);
	p.ended = None;
	p.error = None;
	app.session.poll();
	draws(&mut app, 4000.0);
	let bytes: Vec<u8> = sent.drain().flatten().collect();
	let events = captured_events(&bytes);
	assert!(events.iter().all(|e| e["ev"] != "action"), "{events:?}");
}

/// A chat asleep in a tab out of sight, whose terminal the window let go,
/// shows the last it held of it under the bar like any other.
#[test]
fn a_chat_asleep_out_of_sight_keeps_its_text_when_its_host_is_lost() {
	let Asleep { mut app, pane, other, client, .. } = asleep_on(Some("me@desk"), &[]);
	app.session.focus(other);
	app.render();
	frame_at(&mut app, 16.66);
	let t = outlast(&mut app, 16.66);
	assert!(app.session.pane(pane).unwrap().term.is_none(), "out of sight, its terminal went");

	loses(&mut app, &client, t);
	let built = |app: &Tern| {
		let pane = app.session.pane(pane).expect("the pane");
		assert!(pane.keeps(), "its text stays");
		pane.kept().is_some()
	};
	assert!(!built(&app), "nothing is built out of sight");
	for at in [t + 2000.0, t + 20_000.0] {
		app.session.focus(pane);
		draws(&mut app, at);
		assert!(built(&app));
		let root = app.stage.pane_root(pane).expect("its view");
		let said = app.ui.text_content(root);
		assert!(said.contains("Answer 9 part 2 Needle"), "{said}");
		app.session.focus(other);
		draws(&mut app, at + 2000.0);
		outlast(&mut app, at + 3000.0);
		assert!(!built(&app), "it goes again out of sight");
	}
	app.session.focus(pane);
	draws(&mut app, t + 40_000.0);
	let count = |selector: &str| app.ui.query_all(selector).expect("a selector").len();
	assert_eq!(count(".tn-pane:not(.off) .tn-kept-bar"), 1);
	assert_eq!(count(".tn-pane:not(.off) .tn-card"), 0, "no card over the text");
}

/// What a full-screen app drew stays on screen, its controls dead.
#[test]
fn a_lost_apps_page_stays_and_its_buttons_do_nothing() {
	let (mut app, client, pane) = on_desk(Settings::default());
	let mut screen = chat_screen(0);
	let open = serde_json::json!({"id": "app", "mode": "screen"});
	let frame = serde_json::json!({"sf": "app", "s": 1, "ops": [
		["add", "main", "app", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "text", "p": {"text": "Deploys today"}},
			{"id": "go", "k": "button", "p": {
				"role": "test.go", "text": "Go", "actions": {"click": "go"},
			}},
		]}],
	]});
	screen.feed(format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	plays(&mut app, pane, screen);
	draws(&mut app, 100.0);

	loses(&mut app, &client, 2000.0);
	let page = app
		.ui
		.query_all(".tv.covered .tv-cover")
		.expect("a selector");
	assert_eq!(page.len(), 1, "the page still covers the pane");
	assert!(app.ui.text_content(page[0]).contains("Deploys today"));
	assert!(app.ui.rect_now(page[0]).raw().h > 0.0);
	let go = app
		.ui
		.query_all("[data-role='test.go']")
		.expect("a selector")[0];
	app.ui.click(go);
	app.stage.reclaim_terms(&mut app.session);
	draws(&mut app, 4000.0);
	assert!(app.session.pane(pane).unwrap().wake_input.is_none(), "nothing waits for the program");
}

/// The phone's Terminal Actions sheet offers a lost host's text to the
/// editor, and Clear, which asks the program, not.
#[test]
fn the_phones_sheet_opens_a_lost_hosts_scrollback() {
	let (mut app, client, pane) = on_desk(Settings::default());
	app.ui.set_viewport(393.0, 852.0, 1.0);
	super::super::phone::Script::Phone(None)
		.run(&mut app)
		.expect("a phone");
	let mut screen = stencil_term::Screen::new(40, 24);
	for i in 0..1500 {
		screen.feed(format!("line {i}\r\n").as_bytes());
	}
	plays(&mut app, pane, screen);
	loses(&mut app, &client, 100.0);
	super::super::term_actions::open(&mut app, pane);
	draws(&mut app, 2000.0);
	let row = |key: &str| {
		let found = app.ui.query_all(&format!(".ta-acts [data-key='{key}']"));
		found.expect("a selector")[0]
	};
	let (open, clear) = (row("open-scrollback"), row("clear"));
	assert!(app.ui.text_content(open).contains("1,5"), "{}", app.ui.text_content(open));
	assert!(app.ui.attr(open, "disabled").is_none(), "its text can be opened");
	assert!(app.ui.attr(clear, "disabled").is_some(), "no program is left to clear it");
}

/// A key bound to scroll a shell to its top scrolls a lost one's text too.
#[test]
fn a_key_bound_to_the_top_scrolls_a_lost_shells_text() {
	let mut settings = Settings::default();
	let bound = Binding::One(String::from("scroll_top_at_shell"));
	settings.keybinds.insert(String::from("home"), bound);
	let (mut app, client, pane) = on_desk(settings);
	super::super::keys::apply(&mut app);
	let mut screen = stencil_term::Screen::new(80, 24);
	for i in 0..200 {
		screen.feed(format!("line {i}\r\n").as_bytes());
	}
	plays(&mut app, pane, screen);
	loses(&mut app, &client, 100.0);
	focus_grid(&mut app);
	assert_eq!(kept(&app, pane).display_offset(), 0);
	let home = KeyPress::new(Key::Home, Modifiers::default());
	super::super::keys::keydown_app(&mut app, &home, Modifiers::default(), 2000.0);
	draws(&mut app, 2000.0);
	let screen = kept(&app, pane);
	assert_eq!(screen.display_offset(), screen.history_len(), "it is at the top");
}

/// A lost host's text reads at full strength under its bar, and typing into
/// it neither moves nor changes it.
#[test]
fn a_lost_hosts_text_is_not_dimmed_and_stays_put_under_typing() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	let id = app.session.focus_id().expect("a pane");
	let mut screen = stencil_term::Screen::new(80, 24);
	for i in 0..100 {
		screen.feed(format!("line {i}\r\n").as_bytes());
	}
	let mut term = Terminal::remote(screen, Played, &stencil_term::Inbox::new());
	term.detach();
	let pane = app.session.pane_mut(id).expect("the pane");
	pane.term = None;
	pane.ended = Some(term);
	pane.error = Some(String::from("Lost the connection to desk"));
	app.render();
	// Past any transition.
	for i in 1..=60 {
		frame_at(&mut app, f64::from(i) * 16.0);
	}

	let bar = app.ui.query_all(".tn-kept-bar").expect("a selector");
	assert_eq!(bar.len(), 1);
	assert!(
		app.ui
			.text_content(bar[0])
			.contains("Lost the connection to desk")
	);
	assert!(app.ui.query_all(".tn-card").expect("a selector").is_empty(), "nothing over the text");
	let root = app.stage.pane_root(id).expect("its view");
	let mut node = Some(app.stage.grid(&app.ui, id).expect("its grid").root());
	while let Some(el) = node {
		assert_eq!(app.ui.node(el).style().computed.number(Property::Opacity), Some(1.0));
		node = (el != root).then(|| app.ui.parent(el)).flatten();
	}

	let handle = app.stage.grid_handle(id).expect("its grid");
	let term = app
		.session
		.pane_mut(id)
		.and_then(Pane::shown_mut)
		.expect("kept");
	handle.with_term(&mut app.ui, Some(term), |grid, ui, term| {
		let term = term.expect("lent");
		grid.scroll_by(ui, term, 10);
		let (at, text) = (term.screen().display_offset(), term.screen().scrollback_text());
		assert!(at > 0, "it scrolls");
		grid.type_bytes(ui, term, b"x");
		assert_eq!((term.screen().display_offset(), term.screen().scrollback_text()), (at, text));
	});
}

/// On a phone the bar takes its own room over a lost host's text, says why
/// in the host's words, and is the only one: the link's banner stays away.
#[test]
fn a_lost_hosts_bar_covers_none_of_its_text_on_a_phone() {
	let why = "the host key changed: check it before you connect again";
	for width in [320.0, 393.0] {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(width, 852.0, 1.0);
		super::super::phone::Script::Phone(None)
			.run(&mut app)
			.expect("a phone");
		let (client, _) = crate::daemon::client::recording(wire::VERSION, None);
		let welcome = Welcome {
			ids:      1,
			layout:   None,
			identity: Identity::local(),
			conn:     1,
			build:    None,
			version:  wire::VERSION,
			plugins:  None,
			window:   Some(String::new()),
		};
		let host = app
			.session
			.attach_client("me@desk", client, welcome)
			.expect("attaches");
		let id = app.session.focus_id().expect("its pane");
		let mut term =
			Terminal::remote(stencil_term::Screen::new(40, 24), Played, &stencil_term::Inbox::new());
		term.detach();
		let pane = app.session.pane_mut(id).expect("the pane");
		pane.term = None;
		pane.ended = Some(term);
		pane.error = Some(String::from("Lost the connection to desk"));
		app.session
			.set_host_state(host, crate::session::hosts::HostState::Failed(String::from(why)));
		for i in 0..=60 {
			frame_at(&mut app, f64::from(i) * 16.0);
		}
		assert!(app.ui.has_class(app.regions.panel, "lk-lost"), "the phone dims lost panes");
		let shown = app.ui.query_all(".tn-kept-bar").expect("a selector")[0];
		let text = app.stage.grid(&app.ui, id).expect("its grid").root();
		for node in [shown, text] {
			let mut node = Some(node);
			while let Some(el) = node {
				assert_eq!(app.ui.node(el).style().computed.number(Property::Opacity), Some(1.0));
				node = app.ui.parent(el);
			}
		}

		let one = |app: &Tern, selector: &str| {
			let found = app.ui.query_all(selector).expect("a selector");
			assert_eq!(found.len(), 1, "{selector} at {width}");
			found[0]
		};
		let bar = one(&app, ".tn-kept-bar");
		assert!(app.ui.text_content(bar).contains(why));
		let grid = app.stage.grid(&app.ui, id).expect("its grid").root();
		let (bar, grid) = (app.ui.rect_now(bar).raw(), app.ui.rect_now(grid).raw());
		assert!(bar.h > 0.0 && bar.x >= 0.0 && bar.x + bar.w <= width, "{bar:?} at {width}");
		assert!(grid.y >= bar.y + bar.h, "the bar covers the text at {width}");
		assert!(grid.h > 0.0 && grid.y + grid.h <= 852.0, "the last line is in reach at {width}");
		for button in app.ui.query_all(".tn-kept-bar .btn").expect("a selector") {
			let r = app.ui.rect_now(button).raw();
			assert!(r.h >= 44.0 && r.x >= 0.0 && r.x + r.w <= width, "{r:?} at {width}");
		}
		let banner = one(&app, ".lk-fail");
		assert_eq!(app.ui.rect_now(banner).raw().h, 0.0, "one bar at {width}");
	}
}

/// The text of a session its host runs no more stays to be scrolled and
/// copied; only the bar's Restart starts another program, whose screen then
/// takes its place.
#[test]
fn a_gone_sessions_text_stays_until_restart_is_pressed() {
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let welcome = Welcome {
		ids:      1,
		layout:   None,
		identity: Identity::local(),
		conn:     1,
		build:    None,
		version:  wire::VERSION,
		plugins:  None,
		window:   Some(String::new()),
	};
	let (client, sent) = crate::daemon::client::recording(wire::VERSION, None);
	app.session
		.attach_client("me@desk", client.clone(), welcome)
		.expect("attaches");
	let id = app.session.focus_id().expect("its pane");
	let mut screen = stencil_term::Screen::new(80, 24);
	for i in 0..100 {
		screen.feed(format!("line {i}\r\n").as_bytes());
	}
	let mut term = Terminal::remote(screen, Played, &stencil_term::Inbox::new());
	term.detach();
	let pane = app.session.pane_mut(id).expect("the pane");
	pane.term = None;
	pane.ended = Some(term);
	pane.error = Some(String::from("Lost the connection to desk"));

	// Ready only now: this client started nothing in the pane.
	app.session.set_wake(stencil_thread::Wake::Noop);
	app.render();
	let bar = app.ui.query_all(".tn-kept-bar").expect("a selector");
	let said = app.ui.text_content(bar[0]);
	assert!(!said.contains("Restart") && !said.contains("Retry"), "the host answers: {said}");
	client.replay(wire::Reply::Panes { epoch: 8, panes: Vec::new() });
	app.session.poll();
	app.render();
	for i in 1..=60 {
		frame_at(&mut app, f64::from(i) * 16.0);
	}
	let bar = app.ui.query_all(".tn-kept-bar").expect("a selector");
	let said = app.ui.text_content(bar[0]);
	assert!(said.contains("The session is gone") && said.contains("Restart"), "{said}");
	assert!(!said.contains("Retry"), "{said}");

	let handle = app.stage.grid_handle(id).expect("its grid");
	let term = app
		.session
		.pane_mut(id)
		.and_then(Pane::shown_mut)
		.expect("kept");
	handle.with_term(&mut app.ui, Some(term), |grid, ui, term| {
		let term = term.expect("lent");
		grid.scroll_by(ui, term, 10);
		assert!(term.screen().display_offset() > 0, "it scrolls");
		grid.type_bytes(ui, term, b"x");
		assert!(grid.select_all(ui, term));
		let text = term.screen().selection_text().expect("a selection");
		assert!(text.contains("line 0") && text.contains("line 99"), "it is all there");
	});
	assert!(super::super::keys::copy(&mut app, id), "it copies");

	let enter = KeyPress::new(Key::Enter, Modifiers::default());
	super::super::keys::keydown_app(&mut app, &enter, Modifiers::default(), 1000.0);
	app.session.poll();
	let reaches = |r: &wire::Request| {
		matches!(
			r,
			wire::Request::Spawn(_)
				| wire::Request::RestartPane { .. }
				| wire::Request::Input { .. }
				| wire::Request::Key { .. }
				| wire::Request::Paste { .. }
		)
	};
	assert!(!sent.lock().iter().any(reaches), "Return starts and sends nothing");

	let button = app.ui.query_all(".tn-kept-bar .btn").expect("a selector")[0];
	app.ui.click(button);
	app.drain_deferred();
	assert!(
		sent
			.lock()
			.iter()
			.any(|r| matches!(r, wire::Request::RestartPane { .. })),
		"the button does"
	);
	confirm_restart(&mut app, &client, id);
	let pane = app.session.pane(id).expect("the pane");
	assert!(pane.term.is_some() && pane.ended.is_none(), "the new program's screen replaces it");
}

/// What covers a chat of twenty turns when its host is lost: the bytes that
/// open it over [`chat_screen`]'s surface.
fn over_a_chat() -> [(&'static str, String); 5] {
	let msg = |verb: &str, body: serde_json::Value| format!("\x1b_tsp;{verb};{body}\x1b\\");
	let filled = |id: &str, text: &str| {
		let main = serde_json::json!(["add", "main", id, null, {"id": "main", "k": "col", "c": [
			{"id": format!("{id}.t"), "k": "text", "p": {"text": text}},
		]}]);
		msg("f", serde_json::json!({"sf": id, "s": 1, "ops": [main]}))
	};
	let page = msg("o", serde_json::json!({"id": "prefs", "mode": "screen"}))
		+ &filled("prefs", "Appearance");
	let agent = msg("o", serde_json::json!({"id": "sub", "mode": "screen", "inline": true}))
		+ &filled("sub", "Subagent");
	let layer = msg(
		"f",
		serde_json::json!({"sf": "s1", "s": 2, "ops": [
			["add", "layer", "s1", null, {"id": "layer", "k": "col", "c": [
				{"id": "ask", "k": "text", "p": {"text": "Appearance"}},
			]}],
		]}),
	);
	[
		("a page", page.clone()),
		("a page on the alternate screen", format!("\x1b[?1049h{page}")),
		("two pages", format!("{page}{}", page.replace("prefs", "git"))),
		("a page over a subagent's chat", format!("{agent}\x1b[?1049h{page}")),
		("a layer", layer),
	]
}

/// Whatever lay over a chat as its host was lost, the chat can be read,
/// scrolled and searched under the bar, on a desktop and on a phone.
#[test]
fn a_lost_chat_is_read_scrolled_and_searched_whatever_lay_over_it() {
	for (width, height) in [(1280.0, 800.0), (393.0, 852.0)] {
		for (what, bytes) in over_a_chat() {
			let what = format!("{what} at {width}");
			let (mut app, client, pane) = on_desk(Settings::default());
			app.ui.set_viewport(width, height, 1.0);
			if width < 600.0 {
				super::super::phone::Script::Phone(None)
					.run(&mut app)
					.expect("a phone");
			}
			let mut screen = chat_screen(20);
			screen.feed(bytes.as_bytes());
			plays(&mut app, pane, screen);
			draws(&mut app, 100.0);
			loses(&mut app, &client, 2000.0);

			let count =
				|app: &Tern, selector: &str| app.ui.query_all(selector).expect("a selector").len();
			let reads = |app: &Tern| {
				assert_eq!(count(app, ".tv.covered"), 0, "nothing covers the chat: {what}");
				let grid = app.stage.grid(&app.ui, pane).expect("its grid").root();
				let area = app.ui.rect_now(grid).raw();
				assert!(area.h > 200.0, "it has room: {what}");
				let blocks = app
					.ui
					.query_all(".tv-blocks [data-id]")
					.expect("a selector");
				blocks
					.into_iter()
					.filter(|&el| {
						let r = app.ui.rect_now(el).raw();
						r.h > 0.0 && r.y < area.y + area.h && r.y + r.h > area.y
					})
					.map(|el| app.ui.text_content(el) + "\n")
					.collect::<String>()
			};
			let said = reads(&app);
			let last = if what.contains("subagent") {
				"Subagent"
			} else {
				"Answer 19 part 2"
			};
			assert!(said.contains(last), "{what}: {said}");
			assert!(!said.contains("Appearance"), "{what}: {said}");

			let scroll = |app: &mut Tern, lines: i32, t: f64| {
				let handle = app.stage.grid_handle(pane).expect("its grid");
				let term = app.session.pane_mut(pane).and_then(Pane::shown_mut);
				handle.with_term(&mut app.ui, term, |grid, ui, term| {
					grid.scroll_by(ui, term.expect("kept"), lines);
				});
				draws(app, t);
			};
			scroll(&mut app, 10_000, 4000.0);
			let said = reads(&app);
			assert!(said.contains("Question 0"), "scrolled to the top, {what}: {said}");

			super::super::find::open(&mut app);
			super::super::find::set_query(&mut app, "part 2 Needle");
			draws(&mut app, 6000.0);
			let bar = app.ui.query_all(".tn-find").expect("a selector")[0];
			let found = app.ui.text_content(bar);
			assert!(found.contains("20"), "{what}: {found}");
			let said = reads(&app);
			assert!(said.contains("Answer 19 part 2"), "the match shows, {what}: {said}");
		}
	}
}

/// A Restart its host could not do says why in the bar, which offers it
/// again; news of other panes does not take the reason away.
#[test]
fn the_bar_says_why_a_gone_session_did_not_restart() {
	let client = Client::replaying(wire::VERSION);
	let (mut app, pane) = on_desk_through(Settings::default(), client.clone());
	let mut screen = stencil_term::Screen::new(80, 24);
	screen.feed(b"the last words");
	let pane_ref = app.session.pane_mut(pane).expect("the pane");
	pane_ref.term = None;
	pane_ref.ended = Some(Terminal::kept(screen));
	pane_ref.error = Some(String::from("Lost the connection to desk"));
	app.session.set_wake(stencil_thread::Wake::Noop);
	client.replay(wire::Reply::Panes { epoch: 8, panes: Vec::new() });
	app.session.poll();
	draws(&mut app, 100.0);
	let bar = |app: &Tern| {
		let bar = app.ui.query_all(".tn-kept-bar").expect("a selector");
		app.ui.text_content(bar[0])
	};
	assert!(bar(&app).contains("The session is gone"), "{}", bar(&app));

	for (why, t) in [("no such shell", 2000.0), ("the disk is full", 6000.0)] {
		app.session.restart(pane);
		let restart_id = app
			.session
			.pane(pane)
			.and_then(|p| p.restart_id)
			.unwrap_or(0);
		client.replay(wire::Reply::Failed {
			pane: crate::session::hosts::native(pane),
			error: why.to_owned(),
			terminal: false,
			restart_id,
		});
		app.session.poll();
		draws(&mut app, t);
		let said = bar(&app);
		assert!(said.contains(why) && said.contains("Restart"), "{said}");
		client.replay(wire::Reply::Panes { epoch: 9, panes: Vec::new() });
		app.session.poll();
		draws(&mut app, t + 2000.0);
		assert!(bar(&app).contains(why), "{}", bar(&app));
	}
	assert!(
		kept(&app, pane)
			.scrollback_text()
			.contains("the last words")
	);
}

/// A plugin's lens reading `demo`: one button.
struct Demo;

impl stencil_term::Lenses for Demo {
	fn open(&self, _: &stencil_term::Invocation<'_>) -> Option<Box<dyn stencil_term::Lens>> {
		Some(Box::new(Self))
	}
}

impl stencil_term::Lens for Demo {
	fn id(&self) -> &'static str {
		"plugin.demo.run"
	}

	fn line(&mut self, _: &stencil_term::OutputLine) {}

	fn finish(&mut self, _: i32) {}

	fn view(&mut self) -> Option<serde_json::Value> {
		Some(serde_json::json!({"k": "button", "id": "go", "p": {
			"role": "test.go", "text": "Go", "actions": {"click": "go"},
		}}))
	}
}

/// A click on a plugin's block in kept text goes nowhere, though its host
/// is attached again.
#[test]
fn a_click_on_a_kept_plugin_block_never_reaches_its_host() {
	for lost in [false, true] {
		let (client, sent) = crate::daemon::client::recording(wire::VERSION, None);
		let (mut app, pane) = on_desk_through(Settings::default(), client);
		app.session.set_wake(stencil_thread::Wake::Noop);
		let config = stencil_term::Config {
			surfaces: true,
			lenses: Some(std::sync::Arc::new(Demo)),
			..stencil_term::Config::default()
		};
		let mut screen = stencil_term::Screen::with_config(80, 24, config);
		screen.set_surface_env(stencil_term::SurfaceEnv {
			enabled: true,
			lenses: true,
			..stencil_term::SurfaceEnv::default()
		});
		screen.feed(b"$ demo\r\n\x1b]133;C;cmdline=demo\x07out\r\n\x1b]133;D;0\x07$ ");
		if lost {
			let p = app.session.pane_mut(pane).expect("the pane");
			p.term = None;
			p.ended = Some(Terminal::kept(screen));
			p.error = Some(String::from("Lost the connection to desk"));
		} else {
			plays(&mut app, pane, screen);
		}
		draws(&mut app, 100.0);
		let go = app
			.ui
			.query_all("[data-role='test.go']")
			.expect("a selector")[0];
		app.ui.click(go);
		app.stage.reclaim_terms(&mut app.session);
		draws(&mut app, 2000.0);
		let reached = sent
			.lock()
			.iter()
			.any(|r| matches!(r, wire::Request::BlockEvent { .. }));
		assert_eq!(reached, !lost, "a live one's does");
	}
}

/// A remote program whose link is lost for now: what is written waits.
struct Waiting;

impl stencil_term::Link for Waiting {
	fn write(&mut self, _: &[u8]) {}

	fn holds_input(&self) -> bool {
		true
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

/// A prompt typed into an awake chat while its host reconnects is kept once
/// the host is lost for good, with what was typed after its Return, whether
/// or not the chat was in sight; the chat, back, is sent none of it.
#[test]
fn a_prompt_typed_while_a_host_reconnects_outlives_the_host() {
	use stencil_ui::InputEvent;

	use super::super::draft;

	const HELLO: &[u8] =
		b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\";
	for in_sight in [true, false] {
		let (mut app, client, pane) = on_desk(Settings::default());
		let mut screen = chat_screen(1);
		screen.feed(HELLO);
		let term = Terminal::remote(screen, Waiting, &stencil_term::Inbox::new());
		app.session.pane_mut(pane).expect("the pane").term = Some(term);
		app.render();
		frame_at(&mut app, 8.33);
		deliver(&mut app);
		focus_grid(&mut app);
		draws(&mut app, 100.0);
		for event in [
			InputEvent::Text(String::from("fix the login page")),
			InputEvent::KeyDown {
				key:      Key::Enter,
				mods:     Modifiers::default(),
				repeat:   false,
				physical: Default::default(),
			},
			InputEvent::Text(String::from("then the tests")),
		] {
			super::super::keys::publish(&mut app);
			app.stage.lend_terms(&mut app.session);
			app.ui.handle_input(event);
			app.stage.reclaim_terms(&mut app.session);
			app.drain_deferred();
		}
		draws(&mut app, 2000.0);
		assert!(app.stage.surfaces(pane).expect("its views").unsent(), "it waits for the link");

		if !in_sight {
			app.session.new_tab();
			draws(&mut app, 4000.0);
		}
		loses(&mut app, &client, 6000.0);
		app.session.focus(pane);
		draws(&mut app, 8000.0);
		let kept = "fix the login page\nthen the tests";
		assert_eq!(draft::state(&mut app)["text"], kept, "in sight: {in_sight}");
		assert!(draft::close(&mut app));

		let mut screen = chat_screen(1);
		screen.feed(HELLO);
		let (term, sent) = capture_terminal(screen);
		let p = app.session.pane_mut(pane).expect("the pane");
		p.install_mirror(term);
		p.ended = None;
		p.error = None;
		draws(&mut app, 10_000.0);
		let bytes: Vec<u8> = sent.drain().flatten().collect();
		assert!(!String::from_utf8_lossy(&bytes).contains("login"), "nothing goes by itself");
		assert!(draft::open(&mut app, pane));
		assert_eq!(draft::state(&mut app)["text"], kept);
	}
}

/// A prompt the program showed and one edited on while its host reconnects
/// are one draft once the host is lost for good, not the text twice.
#[test]
fn a_shown_prompt_edited_while_a_host_reconnects_is_kept_once() {
	use stencil_ui::InputEvent;

	use super::super::draft;

	let (mut app, client, pane) = on_desk(Settings::default());
	let mut screen = chat_screen(1);
	screen.feed(
		b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\",
	);
	screen.feed(
		b"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":2,\"ops\":[[\"set\",\"ed\",{\"text\":\"fix the login\",\"cursor\":13}]]}\x1b\\",
	);
	let term = Terminal::remote(screen, Waiting, &stencil_term::Inbox::new());
	app.session.pane_mut(pane).expect("the pane").term = Some(term);
	app.render();
	frame_at(&mut app, 8.33);
	deliver(&mut app);
	focus_grid(&mut app);
	draws(&mut app, 100.0);
	super::super::keys::publish(&mut app);
	app.stage.lend_terms(&mut app.session);
	app.ui.handle_input(InputEvent::Text(String::from(" page")));
	app.stage.reclaim_terms(&mut app.session);
	app.drain_deferred();
	draws(&mut app, 2000.0);
	loses(&mut app, &client, 4000.0);
	assert_eq!(draft::state(&mut app)["text"], "fix the login page");
	assert!(draft::close(&mut app));
	let pane = app.session.pane(pane).expect("the pane");
	assert_eq!(pane.unsent.as_deref(), Some("fix the login page"));
	assert!(pane.composed.is_none());
}
