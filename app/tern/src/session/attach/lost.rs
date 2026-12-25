//! What a lost host's panes keep of their terminals.

use super::*;

/// The panes of a lost host keep their last screen to be read, another
/// host's run on, and the screen its host sends again replaces the kept one.
#[test]
fn a_lost_hosts_panes_keep_their_text_until_their_screens_come_again() {
	use stencil_term::{Inbox, Screen, Terminal};

	use crate::{
		daemon::{
			client,
			identity::Identity,
			wire::{Reply, Request, VERSION},
		},
		session::tests::Played,
	};

	let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
	s.set_wake(stencil_thread::Wake::Noop);
	let welcome = |layout| Welcome {
		ids: 1,
		layout,
		identity: Identity::local(),
		conn: 1,
		build: None,
		version: VERSION,
		plugins: None,
		window: Some(String::new()),
	};
	let screen = |text: &str| {
		let mut screen = Screen::new(20, 4);
		screen.feed(text.as_bytes());
		screen
	};
	let mut attach = |address: &str| {
		let (client, _) = client::recording(VERSION, None);
		let host = s
			.attach_client(address, client, welcome(None))
			.expect("attaches");
		let pane = s
			.panes
			.iter_mut()
			.find(|p| host_of(p.id) == host)
			.expect("its pane");
		pane.term = Some(Terminal::remote(screen("before"), Played, &Inbox::new()));
		(host, pane.id)
	};
	let ((one, lost), (_, other)) = (attach("me@one"), attach("me@two"));
	let layout = serde_json::to_string(&s.structure(one)).expect("structure serializes");

	s.lose_host(one);
	let pane = s.pane(lost).expect("it stays");
	assert!(pane.term.is_none() && !pane.alive() && pane.error.is_some(), "not a live one");
	let kept = pane.kept().expect("its text stays");
	assert_eq!(kept.screen().scrollback_text(), "before\n");
	let pane = s.pane(other).expect("the other host's");
	assert!(pane.term.is_some() && pane.kept().is_none() && pane.alive());

	let (client, _) = client::recording(VERSION, None);
	s.attach_host(one, client.clone(), welcome(Some(layout)));
	assert!(s.pane(lost).is_some_and(|p| p.kept().is_some()), "until the new screen came");
	client.replay(Reply::Snapshot {
		pane:       native(lost),
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::from(screen("before\r\nafter").save()),
		instance:   1,
		restart_id: 0,
	});
	s.apply_daemon();
	let pane = s.pane(lost).expect("it stays");
	assert!(pane.ended.is_none() && pane.alive(), "the kept one is freed");
	let live = pane.term.as_ref().expect("its live screen");
	assert_eq!(live.screen().scrollback_text(), "before\nafter\n", "nothing twice");

	// Lost again, and its program is gone when the host is back, each time.
	for _ in 0..2 {
		s.lose_host(one);
		let said = s.pane(lost).and_then(|p| p.error.as_deref());
		assert_eq!(said, Some("Lost the connection to one"), "what its bar says");
		s.restart(lost);
		assert!(s.pane(lost).is_some_and(|p| p.kept().is_some()), "nothing can start there");
		let layout = serde_json::to_string(&s.structure(one)).expect("structure serializes");
		let (client, sent) = client::recording(VERSION, None);
		s.attach_host(one, client.clone(), welcome(Some(layout)));
		s.apply_daemon();
		assert!(!s.gone(lost), "the host has not said yet");
		s.retry(lost);
		client.replay(Reply::Panes { epoch: 8, panes: Vec::new() });
		s.apply_daemon();
		s.retry(lost);
		assert!(s.gone(lost));
		let pane = s.pane(lost).expect("it stays");
		assert_eq!(pane.error.as_deref(), Some("The session is gone"));
		let kept = pane.kept().expect("its text stays");
		assert_eq!(kept.screen().scrollback_text(), "before\nafter\n");
		assert!(
			!sent
				.lock()
				.iter()
				.any(|r| matches!(r, Request::Spawn(_) | Request::RestartPane { .. })),
			"nothing starts by itself"
		);
	}
	s.close_pane(lost);
	assert!(s.pane(lost).is_none(), "closing it frees its text");
}

/// A page over a chat as its host was lost is not kept over it, still when
/// the host is back without the session; one that runs it shows the page
/// again.
#[test]
fn a_page_over_a_lost_chat_comes_back_only_with_its_program() {
	use serde_json::{Value, json};
	use stencil_term::{Config, Inbox, Screen, SurfaceEnv, Terminal};

	use crate::{
		daemon::{
			client,
			identity::Identity,
			wire::{Reply, VERSION},
		},
		session::tests::Played,
	};

	let config = Config { surfaces: true, ..Config::default() };
	let mut screen = Screen::with_config(40, 10, config);
	screen.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	for (id, mode, text) in [("chat", "inline", "hello"), ("prefs", "screen", "Appearance")] {
		let mut say = |verb: &str, body: Value| {
			screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		};
		say("o", json!({"id": id, "mode": mode}));
		say(
			"f",
			json!({"sf": id, "s": 1, "ops": [["add", "main", id, null, {"id": "main", "k": "col", "c": [
				{"id": "t", "k": "text", "p": {"text": text}},
			]}]]}),
		);
	}
	let page = |term: &Terminal| {
		let page = term.screen().surfaces().page();
		page.map(|s| s.id().to_owned())
	};
	let snapshot = Bytes::from(screen.save());

	let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
	s.set_wake(stencil_thread::Wake::Noop);
	let welcome = |layout| Welcome {
		ids: 1,
		layout,
		identity: Identity::local(),
		conn: 1,
		build: None,
		version: VERSION,
		plugins: None,
		window: Some(String::new()),
	};
	let (client, _) = client::recording(VERSION, None);
	let host = s
		.attach_client("me@one", client, welcome(None))
		.expect("attaches");
	let id = s.focus_id().expect("its pane");
	let term = Terminal::remote(screen, Played, &Inbox::new());
	assert_eq!(page(&term).as_deref(), Some("prefs"), "the page covers the chat");
	s.pane_mut(id).expect("the pane").term = Some(term);

	for runs in [true, false] {
		s.lose_host(host);
		let kept = |s: &Session| {
			let kept = s.pane(id).and_then(Pane::kept).expect("its text stays");
			assert_eq!(page(kept), None, "nothing covers the chat");
			let mut said = kept.screen().surfaces().iter().map(|s| s.doc().text());
			assert!(said.any(|text| text.contains("hello")), "the chat is there");
		};
		kept(&s);
		let layout = serde_json::to_string(&s.structure(host)).expect("structure serializes");
		let (client, _) = client::recording(VERSION, None);
		s.attach_host(host, client.clone(), welcome(Some(layout)));
		if !runs {
			client.replay(Reply::Panes { epoch: 8, panes: Vec::new() });
			s.apply_daemon();
			assert!(s.gone(id));
			kept(&s);
			continue;
		}
		client.replay(Reply::Snapshot {
			pane:       native(id),
			cols:       40,
			rows:       10,
			exited:     None,
			keep_open:  false,
			screen:     snapshot.clone(),
			instance:   1,
			restart_id: 0,
		});
		s.apply_daemon();
		let live = s.pane(id).and_then(|p| p.term.as_ref()).expect("live");
		assert_eq!(page(live).as_deref(), Some("prefs"));
	}
}

/// A click in the kept UI of a plugin's block goes nowhere, neither to the
/// plugin nor through a capability the user approved, also once its host is
/// attached again and the plugin still runs there; the block's live screen
/// brings a UI that reaches both.
#[test]
fn a_kept_plugin_ui_reaches_its_plugin_only_once_live_again() {
	use stencil_term::Screen;
	use tern_plugins::{
		catalog::{BlockType, Catalog, Entry, MAIN_UI, Status, UiBundle},
		replica::Frame,
	};

	use crate::{
		daemon::{
			client,
			identity::Identity,
			wire::{Reply, Request, VERSION},
		},
		session::file::Where,
		view::Tern,
	};

	let bundle = UiBundle {
		name: MAIN_UI.into(),
		source: r#"return {
			mount=function(ui) ui.el("go","","button"); ui.text("go","Go"); ui.bind("go","click") end,
			event=function(ui)
				ui.send("go","click","")
				pcall(ui.cap.call,"git","stage",{paths={"a"}})
			end,
		}"#
		.into(),
		capabilities: vec!["git".into(), "git.write".into()],
		..UiBundle::default()
	}
	.sealed();
	let hash = bundle.hash.clone();
	let catalog = Catalog {
		plugins: vec![Entry {
			id: "hello".into(),
			status: Status::Ready,
			host: true,
			blocks: vec![BlockType {
				id: "counter".into(),
				title: "Counter".into(),
				..BlockType::default()
			}],
			ui: vec![bundle],
			..Entry::default()
		}],
		..Catalog::default()
	}
	.to_json();
	let welcome = |layout| Welcome {
		ids: 1,
		layout,
		identity: Identity::local(),
		conn: 1,
		build: None,
		version: VERSION,
		plugins: Some(catalog.clone()),
		window: Some(String::new()),
	};
	let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
	s.set_wake(stencil_thread::Wake::Noop);
	let (client, sent) = client::recording(VERSION, None);
	let host = s
		.attach_client("me@one", client.clone(), welcome(None))
		.expect("attaches");
	let id = s
		.new_plugin_block(host, "hello.counter", Vec::new(), None, Where::Below)
		.expect("its block");
	let frame = Frame {
		headless: false,
		plugin:   "hello".into(),
		bundle:   hash,
		epoch:    7,
		base:     0,
		revision: 1,
		data:     serde_json::json!({}),
		ops:      Vec::new(),
	};
	client.replay(Reply::UiFrame {
		pane:   native(id),
		packet: frame.encode().expect("encodes").into(),
	});
	let approved = || Reply::HostSettings {
		settings: serde_json::json!({"plugin_grants": {"hello/main": ["git", "git.write"]}})
			.to_string(),
		error:    String::new(),
	};
	client.replay(approved());
	s.apply_daemon();

	let mut app = Tern::new(s);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	let click = |app: &mut Tern| {
		app.render();
		let go = app
			.ui
			.query_all(".plugin-mount button")
			.expect("a selector");
		assert_eq!(go.len(), 1, "its UI shows");
		app.ui.click(go[0]);
		app.drain_deferred();
		crate::caps::window::poll(app);
	};
	let heard = |sent: &parking_lot::Mutex<Vec<Request>>| {
		let sent = sent.lock();
		let count = |of: fn(&Request) -> bool| sent.iter().filter(|r| of(r)).count();
		(
			count(|r| matches!(r, Request::PluginUiInput { .. })),
			count(|r| matches!(r, Request::CapCall { .. })),
		)
	};
	click(&mut app);
	assert_eq!(heard(&sent), (1, 1), "a live one's click reaches the plugin and its files");

	app.session.lose_host(host);
	click(&mut app);
	let layout = serde_json::to_string(&app.session.structure(host)).expect("structure serializes");
	let (client, sent) = client::recording(VERSION, None);
	app.session
		.attach_host(host, client.clone(), welcome(Some(layout)));
	client.replay(approved());
	app.session.apply_daemon();
	assert!(app.session.pane(id).is_some_and(|p| p.kept().is_some()), "its screen is still to come");
	click(&mut app);
	assert_eq!(heard(&sent), (0, 0), "the kept one's goes nowhere");

	client.replay(Reply::Snapshot {
		pane:       native(id),
		cols:       20,
		rows:       4,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::from(Screen::new(20, 4).save()),
		instance:   1,
		restart_id: 0,
	});
	app.session.apply_daemon();
	assert!(app.session.pane(id).is_some_and(|p| p.kept().is_none()), "live again");
	app.render();
	assert_eq!(heard(&sent), (0, 0), "nor does it later");
	click(&mut app);
	assert_eq!(heard(&sent), (1, 1));
}

/// A window on `me@one`, reached at protocol level `level`, whose pane shows
/// `screen`; its host and the pane.
fn window(level: u32, screen: stencil_term::Screen) -> (Session, HostId, u64) {
	let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
	s.set_wake(stencil_thread::Wake::Noop);
	let (client, _) = crate::daemon::client::recording(level, None);
	let host = s
		.attach_client("me@one", client, welcomed(level, None))
		.expect("attaches");
	let id = s.focus_id().expect("its pane");
	let term = stencil_term::Terminal::remote(
		screen,
		crate::session::tests::Played,
		&stencil_term::Inbox::new(),
	);
	s.pane_mut(id).expect("the pane").term = Some(term);
	(s, host, id)
}

fn welcomed(level: u32, layout: Option<String>) -> Welcome {
	Welcome {
		ids: 1,
		layout,
		identity: crate::daemon::identity::Identity::local(),
		conn: 1,
		build: None,
		version: level,
		plugins: None,
		window: Some(String::new()),
	}
}

/// Host `host` is reached again at `level`; its client and what is sent.
fn returns(
	s: &mut Session,
	host: HostId,
	level: u32,
) -> (Client, std::sync::Arc<parking_lot::Mutex<Vec<crate::daemon::wire::Request>>>) {
	let layout = serde_json::to_string(&s.structure(host)).expect("structure serializes");
	let (client, sent) = crate::daemon::client::recording(level, None);
	s.attach_host(host, client.clone(), welcomed(level, Some(layout)));
	(client, sent)
}

/// A chat whose composer shows `text`, as its program drew it with `props`.
fn composing(text: &str, props: serde_json::Value) -> stencil_term::Screen {
	use serde_json::json;
	use stencil_term::{Config, Screen, SurfaceEnv};

	let mut screen = Screen::with_config(40, 10, Config { surfaces: true, ..Config::default() });
	screen.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	let mut field = props;
	field["text"] = json!(text);
	let ops = json!([
		["add", "main", "chat", null, {"id": "main", "k": "col", "c": [
			{"id": "t", "k": "text", "p": {"text": "hello"}},
		]}],
		["add", "dock", "chat", null, {"id": "dock", "k": "col", "c": [
			{"id": "composer", "k": "col", "p": {"composerPart": "composer"}, "c": [
				{"id": "ed", "k": "editor", "p": field},
			]},
		]}],
	]);
	let open = json!({"id": "chat", "mode": "inline", "chat": true});
	let frame = json!({"sf": "chat", "s": 1, "ops": ops});
	screen.feed(format!("\x1b_tsp;o;{open}\x1b\\\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	screen
}

/// A prompt its program had shown before the host was lost is kept as a
/// draft once the host is back without that program; an empty composer and a
/// secret field leave none.
#[test]
fn a_shown_prompt_outlives_its_gone_session() {
	use serde_json::json;

	use crate::{
		daemon::wire::{Reply, VERSION},
		view::Tern,
	};

	for (text, props, kept) in [
		("fix the login page", json!({}), Some("fix the login page")),
		("", json!({}), None),
		("hunter2", json!({"secret": true}), None),
	] {
		let (s, host, id) = window(VERSION, composing(text, props));
		let mut app = Tern::new(s);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		app.session.lose_host(host);
		app.render();
		let unsent = |app: &Tern| app.session.pane(id).expect("the pane").unsent.clone();
		assert_eq!(unsent(&app), None, "its program may still run");
		let (client, _) = returns(&mut app.session, host, VERSION);
		client.replay(Reply::Panes { epoch: 8, panes: Vec::new() });
		app.session.apply_daemon();
		assert!(app.session.gone(id));
		app.render();
		assert_eq!(unsent(&app).as_deref(), kept);
	}
}

/// What a host says of its pane `id`, whose chat fell asleep as `screen`
/// shows it.
fn sleeping(id: u64, screen: &stencil_term::Screen) -> crate::daemon::wire::Reply {
	use stencil_term::{Config, FrozenSurfaceArchive, Screen, SurfaceEnv};

	let chat = screen.surfaces().active_inline().expect("its chat");
	let heights = std::collections::HashMap::<String, f32>::new();
	let archive = FrozenSurfaceArchive::from_surface(chat, &heights, 6).expect("a main region");
	let loaded: Vec<u32> = archive.header.chunks.iter().map(|c| c.index).collect();
	let chunks: Vec<_> = loaded
		.iter()
		.map(|&chunk| archive.decode_chunk(chunk).expect("a chunk"))
		.collect();
	let mut tail = Screen::with_config(40, 10, Config { surfaces: true, ..Config::default() });
	tail.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	tail.load_hibernated_surface(&archive.header, &chunks);
	crate::daemon::wire::Reply::Hibernated {
		pane:             native(id),
		snapshot:         17,
		title:            String::new(),
		cwd:              String::new(),
		cols:             40,
		rows:             10,
		omp_session_file: None,
		keep_awake:       false,
		header:           Bytes::from(archive.encode_header()),
		tail_screen:      Bytes::from(tail.save()),
		tail_chunks:      0,
		loaded_chunks:    loaded,
		wake_error:       None,
		instance:         1,
		history_lines:    0,
	}
}

/// A prompt its host still has as it is back, in a chat awake or asleep, is
/// that chat's again: no draft repeats it, also when one was made of it
/// meanwhile or is open in the editor just then, and nothing is sent. One
/// edited there is the user's and stays, as does an older draft.
#[test]
fn a_shown_prompt_is_its_running_programs_again() {
	use serde_json::json;
	use stencil_ui::InputEvent;

	use crate::{
		daemon::wire::{Reply, Request, VERSION},
		view::{Tern, draft},
	};

	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	enum Draft {
		Unopened,
		Closed,
		Open,
		Edited,
		Older,
	}

	const PROMPT: &str = "fix the login page";
	let shown = || {
		let mut screen = composing(PROMPT, json!({}));
		let hello = json!({"q": "hello", "v": [1], "app": "omp", "features": ["edit"]});
		screen.feed(format!("\x1b_tsp;q;{hello}\x1b\\").as_bytes());
		screen
	};
	let drafts = [Draft::Open, Draft::Unopened, Draft::Closed, Draft::Edited, Draft::Older];
	for (was, asleep) in drafts
		.into_iter()
		.flat_map(|was| [(was, false), (was, true)])
	{
		let (s, host, id) = window(VERSION, shown());
		let mut app = Tern::new(s);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		if was == Draft::Older {
			let pane = app.session.pane_mut(id).expect("the pane");
			pane.keep_unsent(String::from("an older one"));
		}
		app.session.lose_host(host);
		app.render();
		let pane = app.session.pane(id).expect("the pane");
		assert!(pane.composed.is_some(), "held until the host says");
		if was != Draft::Unopened {
			assert!(draft::open(&mut app, id));
		}
		if was == Draft::Closed {
			assert!(draft::close(&mut app));
			let pane = app.session.pane(id).expect("the pane");
			assert_eq!(pane.unsent.as_deref(), Some(PROMPT));
		}

		let (client, sent) = returns(&mut app.session, host, VERSION);
		client.replay(if asleep {
			sleeping(id, &shown())
		} else {
			Reply::Snapshot {
				pane:       native(id),
				cols:       40,
				rows:       10,
				exited:     None,
				keep_open:  false,
				screen:     Bytes::from(shown().save()),
				instance:   1,
				restart_id: 0,
			}
		});
		app.session.apply_daemon();
		app.render();
		if was == Draft::Edited {
			app.ui
				.handle_input(InputEvent::Text(String::from("please ")));
			app.drain_deferred();
		}
		if draft::is_open(&app) {
			assert!(draft::close(&mut app));
		}

		let pane = app.session.pane(id).expect("the pane");
		assert!(pane.kept().is_none() && pane.hibernated == asleep, "its host has it");
		let kept = match was {
			Draft::Unopened | Draft::Closed | Draft::Open => None,
			Draft::Edited => Some("please fix the login page"),
			Draft::Older => Some("an older one"),
		};
		assert_eq!(pane.unsent.as_deref(), kept, "{was:?}, asleep: {asleep}");
		assert!(pane.composed.is_none());
		assert!(!sent.lock().iter().any(|r| matches!(
			r,
			Request::Input { .. } | Request::Key { .. } | Request::Paste { .. }
		)));
		if !asleep && kept.is_none() {
			assert!(draft::open(&mut app, id));
			assert_eq!(draft::state(&mut app)["node"], "ed", "the live composer's, {was:?}");
		}
	}
}

/// A prompt open in the editor while its host comes back, is lost again and
/// then runs its program no more is one draft, not the text twice.
#[test]
fn a_prompt_open_through_two_losses_is_kept_once() {
	use serde_json::json;

	use crate::{
		daemon::wire::{Reply, VERSION},
		view::{Tern, draft},
	};

	const PROMPT: &str = "fix the login page";
	let (s, host, id) = window(VERSION, composing(PROMPT, json!({})));
	let mut app = Tern::new(s);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app.session.lose_host(host);
	app.render();
	assert!(draft::open(&mut app, id));

	let (client, _) = returns(&mut app.session, host, VERSION);
	client.replay(Reply::Snapshot {
		pane:       native(id),
		cols:       40,
		rows:       10,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::from(composing(PROMPT, json!({})).save()),
		instance:   1,
		restart_id: 0,
	});
	app.session.apply_daemon();
	app.render();
	app.session.lose_host(host);
	app.render();
	let (client, _) = returns(&mut app.session, host, VERSION);
	client.replay(Reply::Panes { epoch: 8, panes: Vec::new() });
	app.session.apply_daemon();
	assert!(app.session.gone(id));
	app.render();

	assert!(draft::close(&mut app));
	app.drain_deferred();
	assert!(!draft::is_open(&app), "it does not open again by itself");
	let pane = app.session.pane(id).expect("the pane");
	assert_eq!(pane.unsent.as_deref(), Some(PROMPT));
}

/// A host too old to replace a program in one step may fail to start the new
/// one: the text is back then, with why, and Restart is offered again.
#[test]
fn a_failed_restart_on_an_older_host_keeps_the_text() {
	use crate::daemon::wire::{HIBERNATE_LEVEL, PULL_LEVEL, Reply};

	for level in [PULL_LEVEL, HIBERNATE_LEVEL - 1] {
		let mut screen = stencil_term::Screen::new(20, 4);
		screen.feed(b"before");
		let (mut s, host, id) = window(level, screen);
		s.lose_host(host);
		let (client, _) = returns(&mut s, host, level);
		client.replay(Reply::Panes { epoch: 8, panes: Vec::new() });
		s.apply_daemon();
		for _ in 0..2 {
			assert!(s.gone(id), "Restart is offered");
			s.restart(id);
			assert!(s.pane(id).is_some_and(|p| p.term.is_some()), "it starts");
			client.replay(Reply::Failed {
				pane:       native(id),
				error:      String::from("no such shell"),
				terminal:   false,
				restart_id: 0,
			});
			s.apply_daemon();
			let pane = s.pane(id).expect("the pane");
			assert_eq!(pane.error.as_deref(), Some("no such shell"));
			let kept = pane.kept().expect("its text is back");
			assert_eq!(kept.screen().scrollback_text(), "before\n");
		}
	}
}

/// The bar over the focused pane says that its host is lost; only a loss out
/// of sight has a toast.
#[test]
fn a_lost_host_has_a_toast_only_out_of_sight() {
	use crate::daemon::wire::VERSION;

	for in_sight in [true, false] {
		let (mut s, host, _) = window(VERSION, stencil_term::Screen::new(20, 4));
		if !in_sight {
			let (client, _) = crate::daemon::client::recording(VERSION, None);
			let other = s
				.attach_client("me@two", client, welcomed(VERSION, None))
				.expect("attaches");
			s.switch_host(other);
		}
		s.out.toasts.clear();
		s.lose_host(host);
		assert_eq!(s.out.toasts.is_empty(), in_sight);
	}
}
