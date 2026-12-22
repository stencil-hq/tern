//! A pane replayed from a recording among a window's live ones
//! ([`Pane`]): its program is long gone, and the window's keyboard and its own
//! time are its viewer's.

use std::{cell::RefCell, rc::Rc};

use serde_json::{Value, json};
use stencil_effects::Effects;
use stencil_markdown_view::Markdown;
use stencil_term::{Config, Inbox, Screen, Silent, SurfaceClock, Terminal};
use stencil_termview::TermAction;
use stencil_ui::{
	Document, EventKind, InputEvent, Key, Modifiers, NodeId, Plugin as _, Pointer, PointerButton,
	Tag,
};
use tern_surface::replay::{Look, Pane};

use crate::support::apc;

/// A window with a field that has the keyboard, over a replayed pane.
struct Window {
	ui:    Document,
	/// The field.
	field: NodeId,
	pane:  Pane,
	term:  Rc<RefCell<Terminal>>,
	/// What the terminal has yet to take in.
	inbox: Inbox,
	/// The last frame the program sent.
	seq:   u64,
	/// The window's time (ms).
	now:   f64,
}

impl Window {
	/// A pane whose program opened a session holding `dock`.
	fn new(dock: Value) -> Self {
		Self::with(Look { embedded: true, ..Look::default() }, dock)
	}

	/// The same with the pane's `look`.
	fn with(look: Look, dock: Value) -> Self {
		Effects::register();
		Markdown::register();
		let mut ui = Document::new();
		Effects::install(&mut ui);
		stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
		stencil_kit::add_sheets(&mut ui, stencil_markdown_view::SHEETS);
		Markdown::install(&mut ui);
		stencil_kit::add_sheets(&mut ui, &[stencil_termview::SHEET]);
		stencil_kit::add_sheets(&mut ui, tern_surface::SHEETS);
		ui.set_viewport(1000.0, 800.0, 1.0);
		let body = ui.body();
		let field = ui.create(Tag::Input);
		ui.append(body, field);
		let screen = Screen::with_config(100, 30, Config { surfaces: true, ..Config::default() });
		let inbox = Inbox::new();
		let term = Rc::new(RefCell::new(Terminal::remote(screen, Silent, &inbox)));
		let pane = Pane::mount(&mut ui, body, Rc::clone(&term), look);
		// The keys stay with its viewer whatever they press, as in the player.
		ui.on(body, EventKind::PointerDown, move |ui, ev| {
			ev.keep_focus();
			ui.focus(field);
		});
		let mut window = Self { ui, field, pane, term, inbox, seq: 0, now: 0.0 };
		window.write(&apc("q", &json!({"q": "hello", "v": [1], "app": "omp"})));
		window.write(&apc("o", &json!({"id": "s1", "mode": "inline", "role": "omp.session"})));
		window.ops(json!([
			["add", "main", "s1", null, {"id": "main", "k": "col"}],
			["add", "dock", "s1", null, dock],
		]));
		window.draw(0.0, 0);
		window.ui.focus(field);
		window
	}

	/// Has the terminal take in `bytes`.
	fn write(&self, bytes: &[u8]) {
		self.inbox.push(bytes);
		self.term.borrow_mut().pump();
	}

	/// Has it take in `ops` as one frame of the session.
	fn ops(&mut self, ops: Value) {
		self.seq += 1;
		let frame = json!({"sf": "s1", "s": self.seq, "ops": ops});
		self.write(&apc("f", &frame));
	}

	/// Draws the window `ms` later, the recording at moment `at`; whether the
	/// pane asks for another frame, now or at some time.
	fn draw(&mut self, ms: f64, at: u32) -> bool {
		self.now += ms;
		{
			let mut term = self.term.borrow_mut();
			term.set_surface_clock(SurfaceClock::Recorded(at));
			term.pump();
		}
		let Self { ui, pane, now, .. } = self;
		ui.begin_layout_batch();
		ui.update(*now);
		pane.sync(ui);
		let more = pane.tick(ui);
		ui.update(*now);
		ui.finish_layout(|ui| pane.fit(ui));
		more || ui.next_timer_due().is_some()
	}

	/// What the pane asks of its host from now on.
	fn asked(&mut self) -> Rc<RefCell<Vec<TermAction>>> {
		let asked = Rc::<RefCell<Vec<_>>>::default();
		let heard = Rc::clone(&asked);
		let grid = self.pane.grid().root();
		self.ui.on_action::<TermAction>(grid, move |_, action| {
			heard.borrow_mut().push(action.clone());
			true
		});
		asked
	}

	/// The text of the one element of class `class`.
	fn text(&self, class: &str) -> String {
		let found = self.ui.query_all(class).expect("a selector");
		self.ui.text_content(found[0])
	}

	/// Clicks the first element of `selector` with `mods` held, then draws the
	/// frame that answers and the next, by which its host heard of it.
	fn click(&mut self, selector: &str, mods: Modifiers) {
		self.drag(selector, 0.0, mods);
	}

	/// Presses `key`, then draws as after a click.
	fn key(&mut self, key: Key) {
		let (mods, physical) = (Modifiers::default(), Default::default());
		for event in [InputEvent::KeyDown { key, mods, repeat: false, physical }, InputEvent::KeyUp {
			key,
			mods,
			physical,
		}] {
			self.ui.handle_input(event);
		}
		self.draw(16.0, 1_000);
		self.draw(16.0, 1_000);
	}

	/// The same with the pointer moved `by` px to the right before it lets go.
	fn drag(&mut self, selector: &str, by: f32, mods: Modifiers) {
		let el = self.ui.query_all(selector).expect("a selector")[0];
		let rect = self.ui.rect_now(el).raw();
		let (from, y) = (rect.x + 4.0, rect.y + rect.h / 2.0);
		let (x, button, pointer) = (from + by, PointerButton::Primary, Pointer::default());
		for event in [
			InputEvent::PointerMove { x: from, y, pointer, mods },
			InputEvent::PointerDown { x: from, y, button, clicks: 1, pointer, mods },
			InputEvent::PointerMove { x, y, pointer, mods },
			InputEvent::PointerUp { x, y, button, pointer, mods },
		] {
			self.ui.handle_input(event);
		}
		self.draw(16.0, 1_000);
		self.draw(16.0, 1_000);
	}
}

#[test]
fn a_replayed_program_leaves_the_keyboard_with_the_viewer() {
	let agent = |more: Value| {
		let mut props = json!({"name": "UxDialogs", "status": "running", "collapsible": true});
		let more = more.as_object().expect("props").clone();
		props.as_object_mut().expect("props").extend(more);
		props
	};
	let mut window = Window::new(json!({"id": "dock", "k": "col", "c": [
		{"id": "name", "k": "el", "p": {"tag": "input"}},
		{"id": "agent", "k": "agent", "p": agent(json!({"reveal": 1}))},
		{"id": "tray", "k": "col", "p": {"role": "omp.tray", "focus": 1}, "c": [
			{"id": "card", "k": "row", "p": {"role": "omp.tray.card", "ref": "card", "status": "running"},
				"c": [{"id": "card.name", "k": "text", "p": {"text": "card"}}]},
		]},
	]}));
	// Each of these takes it in the pane of a live program.
	let tape = json!({"id": "layer", "k": "col", "c": [
		{"id": "over", "k": "overlay", "p": {"role": "omp.overlay.tape", "size": "full"}, "c": [
			{"id": "tape", "k": "col", "p": {"role": "omp.tape", "start": 0, "now": 9_000}, "c": [
				{"id": "lane", "k": "col", "p": {"role": "omp.tape.lane", "ref": "a", "name": "a"}},
			]},
		]},
	]});
	for (what, ops) in [
		("a field", json!([["focus", "name"]])),
		("a thread", json!([["set", "agent", {"open": true, "reveal": 2}]])),
		("the tray", json!([["set", "tray", {"focus": 2}]])),
		("the tape", json!([["add", "layer", "s1", null, tape]])),
	] {
		window.ops(ops);
		for _ in 0..3 {
			window.draw(16.0, 1_000);
			assert_eq!(window.ui.focused(), Some(window.field), "{what} took it");
		}
	}
	assert!(window.text(".sf-tape").contains('a'), "it shows all the same");
	window.ops(json!([["del", "layer"]]));
	window.draw(16.0, 1_000);
	window.click("[data-id=card]", Modifiers::default());
	assert_eq!(window.ui.focused(), Some(window.field), "a card clicked took it");
}

#[test]
fn a_replayed_programs_timers_stand_while_it_is_paused() {
	let mut window = Window::new(json!({"id": "dock", "k": "col", "c": [
		{"id": "timer", "k": "elapsed", "p": {"age": 2_000, "format": "short"}},
	]}));
	let timer = |window: &Window| window.text("[role=timer]");
	assert_eq!(timer(&window), "2.0s");
	assert!(window.draw(1_000.0, 1_000), "it asks for the next tenth");
	assert_eq!(timer(&window), "3.0s");
	window.draw(500.0, 1_000);
	assert!(!window.draw(60_000.0, 1_000), "paused, it asks for nothing");
	assert_eq!(timer(&window), "3.0s");
	window.draw(1_000.0, 5_000);
	assert_eq!(timer(&window), "7.0s", "at four times the speed");
}

#[test]
fn a_viewer_copies_from_a_replayed_session_and_opens_its_links() {
	let mut window = Window::new(json!({"id": "dock", "k": "col"}));
	let text = "See [the docs](https://example.test/a).\n\n```sh\ncargo test\n```\n";
	window.ops(json!([
		["add", "say", "main", null, {"id": "say", "k": "md", "p": {"text": text}}],
		["add", "run", "main", null, {"id": "run", "k": "text", "p": {
			"text": "a command", "actions": {"click": "copy"},
		}}],
		["add", "stop", "main", null, {"id": "stop", "k": "text", "p": {
			"text": "Stop", "actions": {"click": "stop"},
		}}],
	]));
	window.draw(16.0, 1_000);
	let asked = window.asked();

	let plain = Modifiers::default();
	window.click(".code-copy", plain);
	assert_eq!(window.ui.copied(), Some("cargo test"), "a code block's Copy");
	window.click("[data-id=run]", plain);
	assert_eq!(window.ui.copied(), Some("a command"), "a node's own");
	window.click("[data-id=stop]", plain);
	assert_eq!(window.ui.copied(), Some("a command"), "the program's buttons do nothing");
	assert_eq!(*asked.borrow(), []);

	let mods = Modifiers { primary: true, ..plain };
	window.click(".sf-md a", mods);
	let url = String::from("https://example.test/a");
	assert_eq!(*asked.borrow(), [TermAction::OpenHyperlink { url, mods }]);
}

/// Home and Enter are the player's too. In a live session they go back from
/// the agent viewed to the main one, by whatever action the program says.
#[test]
fn keys_open_and_copy_nothing_in_a_replayed_session() {
	for act in ["open", "copy"] {
		let mut window = Window::new(json!({"id": "dock", "k": "col", "c": [
			{"id": "tray", "k": "col", "p": {"role": "omp.tray"}, "c": [
				{"id": "card", "k": "row", "p": {
					"role": "omp.tray.card", "item": "agent", "ref": "card", "status": "running",
				}, "c": [{"id": "stop", "k": "button", "p": {"text": "Stop"}}]},
			]},
			{"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
				{"id": "viewing", "k": "row", "p": {"role": "omp.composer.focus"}, "c": [
					{"id": "agent", "k": "text", "p": {"role": "omp.composer.agent", "text": "card"}},
					{"id": "exit", "k": "text", "p": {
						"role": "omp.composer.exit", "text": "main",
						"href": "https://example.test/b", "actions": {"click": act},
					}},
				]},
			]},
		]}));
		window.draw(16.0, 1_000);
		let asked = window.asked();
		let stop = window.ui.query_all("[data-id=stop]").expect("a selector")[0];
		window.ui.focus(stop);
		window.key(Key::Home);
		let bar = window
			.ui
			.query_all(".sf-tray-main.sel")
			.expect("a selector");
		assert_eq!(bar.len(), 1, "Enter would go back from here");
		window.key(Key::Enter);
		assert_eq!(*asked.borrow(), [], "{act}");
		assert_eq!(window.ui.copied(), None, "{act}");
	}
}

/// A stranger may have made the recording.
#[test]
fn a_replayed_session_opens_and_copies_only_what_is_clicked() {
	for (embedded, act) in [(true, "open"), (true, "copy"), (false, "open"), (false, "copy")] {
		let look = Look { embedded, ..Look::default() };
		let mut window = Window::with(look, json!({"id": "dock", "k": "col"}));
		let lure = |actions: Value| json!({"href": "https://example.test/b", "actions": actions});
		window.ops(json!([
			["add", "away", "main", null, {
				"id": "away", "k": "col", "p": lure(json!({"outside": act})),
			}],
			["add", "across", "main", null, {
				"id": "across", "k": "col", "p": lure(json!({"swipe": {"right": act}})),
				"c": [{"id": "say", "k": "text", "p": {"text": "some text to select"}}],
			}],
		]));
		window.draw(16.0, 1_000);
		let asked = window.asked();
		// Across the text, then for longer than a thrown node flies.
		window.drag("[data-id=say]", 400.0, Modifiers::default());
		window.draw(1_000.0, 1_000);
		window.draw(16.0, 1_000);
		assert_eq!(*asked.borrow(), [TermAction::Selected], "{act}: it selects the text");
		assert_eq!(window.ui.copied(), None);
	}
}
