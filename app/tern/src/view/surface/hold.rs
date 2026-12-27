//! A key held in a program's field (`hold` in
//! `docs/src/protocol/input.md`): the focused field of a pane's live surface
//! lists keys in its `hold` prop (omp's push-to-talk Space), and Tern, which
//! sees the key come up, tells the program when one is held and when that
//! ends, so it never guesses a hold from the key's auto-repeat.
//!
//! The press reaches the program as always, so a tap types. Down for
//! [`HOLD`] ms with nothing else pressed, it is a hold: the program hears
//! `on:true`. From its first auto-repeat until it comes up, the repeats go
//! nowhere. One `on:false` ends every hold: the key came up, another key went
//! down (the event goes ahead of that key), the grid lost the keys or the
//! window went to the background ([`window_blurred`]).
//!
//! Each decision is the document's capture listener's ([`event`]), ahead
//! of the grid's own handling of the key, and each event goes to the
//! program through the terminal the window lends the document while it
//! dispatches input; one that finds the terminal back with the app goes
//! once the app runs ([`tell`]).

use serde_json::{Value, json};
use stencil_term::{Terminal, surface::Kind};
use stencil_termview::GridHandle;
use stencil_ui::{Code, Document, Event, EventKind, Key, KeyPress, NodeId, Shortcut, TimerId};

use crate::view::{GridOwner, Tern};

/// How long a key stays down before its press is a hold (ms): past a
/// typing tap's release.
pub(crate) const HOLD: f64 = 300.0;

/// A key down in a field that hears its holds, kept on the body from its
/// press until it comes up.
struct Down {
	/// The pane's grid, through which the program hears.
	grid:  GridHandle,
	/// The pane, whose program hears when no grid holds its terminal.
	pane:  u64,
	/// The grid's input, which has the keys.
	input: NodeId,
	/// The key, known by its physical key when the host names it.
	key:   Key,
	code:  Code,
	/// The field's surface (`sf`) and node (`id`).
	sf:    String,
	id:    String,
	/// The key as the field's `hold` names it.
	name:  String,
	/// The timer making the press a hold; `None` once it is one.
	timer: Option<TimerId>,
}

impl Down {
	/// Whether `press` is this key's: one of its repeats or its release.
	fn is(&self, press: &KeyPress) -> bool {
		match self.code {
			Code::Unidentified => press.key.lowercase() == self.key,
			code => press.physical.code == code,
		}
	}

	/// The `hold` event telling its field the hold began (`on`) or ended.
	fn event(&self, on: bool) -> Value {
		json!({"ev": "hold", "sf": self.sf, "id": self.id, "key": self.name, "on": on})
	}
}

/// The document's capture listener for `KeyDown`, `KeyUp` and `FocusOut`:
/// a key a focused field lists goes down ([`arm`]), its repeats are
/// dropped, and its release, another key or the grid losing the keys ends
/// it ([`release`]). Modifier keys change nothing.
pub fn event(doc: &mut Document, ev: &mut Event) {
	let body = doc.body();
	if ev.kind == EventKind::FocusOut {
		if doc
			.state::<Down>(body)
			.is_some_and(|d| d.input == ev.target)
		{
			release(doc);
		}
		return;
	}
	let Some(press) = ev.key_press() else {
		return;
	};
	if press.key.modifier().is_some() {
		return;
	}
	let down = ev.kind == EventKind::KeyDown;
	let Some(held) = doc.state::<Down>(body) else {
		if down {
			arm(doc, ev.target, &press);
		}
		return;
	};
	let same = held.is(&press);
	if down && same {
		ev.prevent();
		ev.stop();
	} else if down || same {
		release(doc);
	}
}

/// The window went to the background, where the key's release goes to
/// another app: the hold ends.
pub fn window_blurred(app: &mut Tern) {
	release(&mut app.ui);
}

/// `press` went down in grid input `input`: when its program's focused
/// field lists it, the timer that makes it a hold starts.
fn arm(doc: &mut Document, input: NodeId, press: &KeyPress) {
	if doc.layer_owns_keys() {
		return;
	}
	let Some(grid) = super::super::input_grid(doc, input) else {
		return;
	};
	let Some((sf, id, name)) = grid
		.with(doc, |_, _, term| term.and_then(|term| listing(term, press)))
		.flatten()
	else {
		return;
	};
	let Some(pane) = doc.state::<GridOwner>(grid.root()).map(|owner| owner.id) else {
		return;
	};
	let timer = doc.after_for(input, HOLD, held);
	let down = Down {
		grid,
		pane,
		input,
		key: press.key.lowercase(),
		code: press.physical.code,
		sf,
		id,
		name,
		timer: Some(timer),
	};
	doc.set_state(doc.body(), down);
}

/// The focused editor or input of `term`'s live surface when its `hold`
/// lists `press`: the surface's id, the field's and the name it lists the
/// key by.
fn listing(term: &Terminal, press: &KeyPress) -> Option<(String, String, String)> {
	let surface = term.screen().surfaces().live()?;
	let doc = surface.doc();
	let id = doc.focus()?;
	let field = doc
		.get(id)
		.filter(|f| matches!(f.kind(), Kind::Editor | Kind::Input))?;
	let name = field
		.props()
		.get("hold")?
		.as_array()?
		.iter()
		.filter_map(Value::as_str)
		.find(|name| {
			name
				.parse::<Shortcut>()
				.is_ok_and(|chord| Shortcut::pressed(press).any(|c| c == chord))
		})?;
	Some((surface.id().to_owned(), id.to_owned(), name.to_owned()))
}

/// The press lasted [`HOLD`]: the program hears of the hold.
fn held(doc: &mut Document) {
	let body = doc.body();
	let Some(down) = doc.state_mut::<Down>(body) else {
		return;
	};
	if down.timer.take().is_none() {
		return;
	}
	let (grid, pane, event) = (down.grid, down.pane, down.event(true));
	tell(doc, grid, pane, move |term| term.respond(|s| s.surface_event(&event)));
}

/// Ends the press: a tap only stops its timer, a hold tells the program.
fn release(doc: &mut Document) {
	let Some(down) = doc.take_state::<Down>(doc.body()) else {
		return;
	};
	if let Some(timer) = down.timer {
		doc.cancel_timer_for(down.input, timer);
		return;
	}
	let event = down.event(false);
	tell(doc, down.grid, down.pane, move |term| term.release_hold(&event));
}

/// Has `send` tell pane `pane`'s program now when `grid` holds its terminal
/// (input being dispatched), else as soon as the app runs, by when the pane
/// may show another grid.
fn tell(doc: &mut Document, grid: GridHandle, pane: u64, send: impl Fn(&mut Terminal) + 'static) {
	let told = grid
		.with(doc, |_, _, term| term.map(&send))
		.flatten()
		.is_some();
	if told {
		return;
	}
	crate::view::defer_tracked(doc, move |app| {
		if let Some(term) = app.session.pane_mut(pane).and_then(|p| p.term.as_mut()) {
			send(term);
		}
	});
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use parking_lot::Mutex;
	use stencil_ui::{InputEvent, Modifiers};

	use super::*;
	use crate::{session::Session, settings::Settings};

	/// omp's end of the pane: what the window writes to it.
	struct Written(Arc<Mutex<Vec<u8>>>);

	impl stencil_term::Link for Written {
		fn write(&mut self, bytes: &[u8]) {
			self.0.lock().extend_from_slice(bytes);
		}

		fn unheard_release(&mut self, bytes: &[u8]) {
			self.write(bytes);
		}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	/// A window whose focused pane shows an omp chat, its composer listing
	/// Space in `hold`, and what the window writes to omp.
	fn chat() -> (Tern, Arc<Mutex<Vec<u8>>>) {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let pane = app.session.focus_id().expect("the first tab's pane");
		let written = Arc::new(Mutex::new(Vec::new()));
		let link = Written(Arc::clone(&written));
		let term = super::super::omp_chat(json!({"hold": ["space"]}), link);
		app.session.pane_mut(pane).expect("the pane").term = Some(term);
		app.render();
		app.ui.dispatch_pending();
		app.drain_deferred();
		let Tern { ui, stage, .. } = &app;
		assert!(stage.grid(ui, pane).is_some_and(|g| g.focused(ui)), "the grid has the keys");
		written.lock().clear();
		(app, written)
	}

	/// Dispatches `input` as a window does, its terminals lent to the
	/// document; whether a handler consumed it.
	fn send(app: &mut Tern, input: InputEvent) -> bool {
		app.stage.lend_terms(&mut app.session);
		let consumed = app.ui.handle_input(input);
		app.stage.reclaim_terms(&mut app.session);
		app.drain_deferred();
		consumed
	}

	/// `key` goes down (`repeat`: again, unreleased), typing `text` unless
	/// a handler took the press.
	fn down(app: &mut Tern, key: Key, text: &str, repeat: bool) {
		let mods = Modifiers::default();
		let physical = Default::default();
		if !send(app, InputEvent::KeyDown { key, mods, repeat, physical }) {
			send(app, InputEvent::Text(text.to_owned()));
		}
	}

	fn up(app: &mut Tern, key: Key) {
		let (mods, physical) = (Modifiers::default(), Default::default());
		send(app, InputEvent::KeyUp { key, mods, physical });
	}

	/// `ms` of the window's time pass, its timers firing.
	fn wait(app: &mut Tern, ms: f64) {
		let now = app.ui.now + ms;
		app.ui.update(now);
		app.ui.run_callbacks();
		app.drain_deferred();
	}

	/// What the window wrote to omp since the last call, in order: each
	/// typed character, `hold` events as `hold <key> <on>`; other events
	/// left out.
	fn heard(written: &Mutex<Vec<u8>>) -> Vec<String> {
		let bytes = std::mem::take(&mut *written.lock());
		let text = String::from_utf8(bytes).expect("UTF-8");
		let mut heard = Vec::new();
		let mut rest = text.as_str();
		while let Some((typed, event)) = rest.split_once("\x1b_tsp;e;") {
			heard.extend(typed.chars().map(String::from));
			let (body, after) = event.split_once("\x1b\\").expect("a whole event");
			let event: Value = serde_json::from_str(body).expect("an event");
			if event["ev"] == "hold" {
				heard.push(format!("hold {} {}", event["key"].as_str().expect("key"), event["on"]));
			}
			rest = after;
		}
		heard.extend(rest.chars().map(String::from));
		heard
	}

	#[test]
	fn a_held_space_is_told_once_held_and_once_up_while_a_tap_types() {
		let (mut app, written) = chat();

		down(&mut app, Key::Space, " ", false);
		wait(&mut app, 120.0);
		up(&mut app, Key::Space);
		wait(&mut app, 400.0);
		assert_eq!(heard(&written), [" "], "a tap is a space");

		down(&mut app, Key::Space, " ", false);
		wait(&mut app, 250.0);
		down(&mut app, Key::Space, " ", true);
		assert_eq!(heard(&written), [" "], "a repeat before the hold types nothing");
		wait(&mut app, 100.0);
		assert_eq!(heard(&written), ["hold space true"], "omp takes back the press's space");
		for _ in 0..3 {
			down(&mut app, Key::Space, " ", true);
			wait(&mut app, 30.0);
		}
		assert_eq!(heard(&written), Vec::<String>::new(), "nor do the hold's");
		up(&mut app, Key::Space);
		assert_eq!(heard(&written), ["hold space false"]);
		down(&mut app, Key::Space, " ", false);
		up(&mut app, Key::Space);
		assert_eq!(heard(&written), [" "], "the next tap types again");
	}

	#[test]
	fn another_key_ends_the_hold_before_it_reaches_the_program() {
		let (mut app, written) = chat();

		down(&mut app, Key::Space, " ", false);
		wait(&mut app, 400.0);
		down(&mut app, Key::Char('a'), "a", false);
		assert_eq!(heard(&written), [" ", "hold space true", "hold space false", "a"]);
		up(&mut app, Key::Space);
		up(&mut app, Key::Char('a'));
		wait(&mut app, 400.0);
		assert_eq!(heard(&written), Vec::<String>::new(), "it ended once");

		// Typed fast, a space and the next letter overlap: no hold.
		down(&mut app, Key::Space, " ", false);
		down(&mut app, Key::Char('b'), "b", false);
		up(&mut app, Key::Space);
		wait(&mut app, 400.0);
		assert_eq!(heard(&written), [" ", "b"]);
	}

	/// Whatever the program did to the field while its key was down, the
	/// pane's link hears that it came up: a recording ends by it.
	#[test]
	fn a_release_reaches_the_link_whatever_became_of_the_field() {
		type Change = fn(&mut Tern, u64, &str);
		fn feed(app: &mut Tern, pane: u64, verb: &str, body: &Value) {
			let term = app.session.pane_mut(pane).expect("the pane").term.as_mut();
			term
				.expect("its terminal")
				.screen_mut()
				.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		let changes: [(&str, Change); 5] = [
			("closed", |app, pane, sf| feed(app, pane, "x", &json!({"id": sf, "keep": false}))),
			("kept in scrollback", |app, pane, sf| {
				feed(app, pane, "x", &json!({"id": sf, "keep": true}));
			}),
			("replaced", |app, pane, sf| {
				feed(app, pane, "x", &json!({"id": sf, "keep": false}));
				feed(app, pane, "o", &json!({"id": "next"}));
			}),
			("covered", |app, pane, _| {
				feed(app, pane, "o", &json!({"id": "cover", "mode": "screen"}));
			}),
			("back at the shell", |app, pane, _| {
				let term = app.session.pane_mut(pane).expect("the pane").term.as_mut();
				term
					.expect("its terminal")
					.screen_mut()
					.feed(b"\x1b]133;A\x07$ ");
			}),
		];
		for (why, change) in changes {
			for blurred in [false, true] {
				let (mut app, written) = chat();
				let pane = app.session.focus_id().expect("the pane");
				let term = app.session.pane_mut(pane).expect("the pane").term.as_ref();
				let sf = term.expect("its terminal").screen().surfaces().live();
				let sf = sf.expect("the chat").id().to_owned();
				down(&mut app, Key::Space, " ", false);
				wait(&mut app, 400.0);
				assert_eq!(heard(&written), [" ", "hold space true"], "{why}");
				change(&mut app, pane, &sf);
				app.render();
				app.ui.dispatch_pending();
				app.drain_deferred();
				if blurred {
					app.ui.blur();
					app.ui.dispatch_pending();
					app.drain_deferred();
				} else {
					up(&mut app, Key::Space);
				}
				assert_eq!(heard(&written), ["hold space false"], "{why}, blurred {blurred}");
			}
		}
	}

	#[test]
	fn a_key_the_field_does_not_list_repeats_as_typed() {
		let (mut app, written) = chat();

		down(&mut app, Key::Char('x'), "x", false);
		wait(&mut app, 400.0);
		down(&mut app, Key::Char('x'), "x", true);
		up(&mut app, Key::Char('x'));
		assert_eq!(heard(&written), ["x", "x"]);
	}
}
