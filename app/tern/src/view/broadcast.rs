//! Broadcast input: while the shown tab broadcasts
//! ([`crate::session::Session::toggle_broadcast`], palette Broadcast
//! input), what the user types or pastes into its focused terminal goes to
//! its other shown terminals too, each encoded for its own program. Only
//! the user's input goes: a terminal's replies, shell setup, automation and
//! what Tern writes for itself stay with their terminal. Agent chats,
//! sleeping panes and other blocks never take it; showing another tab ends
//! it. Each terminal it reaches wears the `.tn-bcast` chip (stage.css).

use stencil_termview::Sending;

use super::Tern;

/// The shown tab's terminals the window draws now, never every mounted
/// grid: a zoomed tab's hidden siblings, decked floats, panes away on a
/// Workplane's ring and a glimpse's covered tab stay out. A terminal is a
/// running program's grid that is no chat (an agent, a plugin block).
fn terminals(app: &Tern) -> Vec<u64> {
	let Some(tab) = app.session.tab() else {
		return Vec::new();
	};
	let mut shown = tab.visible();
	// A glimpse or an expanded PiP covers the whole tab.
	let front = tab
		.glimpse
		.map(|g| g.pane)
		.or_else(|| shown.iter().copied().find(|&id| app.pip.expanded_is(id)));
	shown.retain(|&id| {
		let hidden = match front {
			Some(front) => id != front,
			None => {
				(app.session.solo && tab.leaf_of(id) != tab.focused_leaf())
					|| (tab.pip(id).is_some() && !app.pip.shows(id) && !app.pip.on_screen(id))
					|| (!tab.sheets.is_empty()
						&& app
							.stage
							.pane_root(id)
							.is_none_or(|root| app.ui.has_class(root, "away")))
			},
		};
		!hidden
			&& app.session.pane(id).is_some_and(|p| {
				p.body.is_program()
					&& p.plugin.is_none()
					&& p.term.is_some()
					&& !p.hibernated
					&& !p.is_agent()
			})
	});
	shown
}

/// Whether Broadcast input can run: a tab with no terminal to reach can't
/// start one, while one under way can always be ended.
pub(super) fn available(app: &Tern) -> bool {
	app.session.broadcasting() || !terminals(app).is_empty()
}

/// The terminals input reaches while the tab broadcasts (none while it
/// doesn't): those wearing the mark.
pub(super) fn members(app: &Tern) -> Vec<u64> {
	if app.session.broadcasting() {
		terminals(app)
	} else {
		Vec::new()
	}
}

/// The terminals besides `source` that its input reaches: none unless
/// `source` is a broadcasting tab's focused terminal (a chat's typing, or
/// input a pane that lost focus sent late, stays its own).
pub(super) fn peers(app: &Tern, source: u64) -> Vec<u64> {
	if !app.session.broadcasting() || app.session.focus_id() != Some(source) {
		return Vec::new();
	}
	let mut panes = terminals(app);
	let Some(at) = panes.iter().position(|&id| id == source) else {
		return Vec::new();
	};
	panes.swap_remove(at);
	panes
}

/// Hands `input`, which went to `source`'s program, to its peers as typed
/// there: text as text, a key encoded for each program's keyboard mode. A
/// paste goes through the paste path instead ([`super::ask::paste`]), after
/// the paste settings had their say.
pub(super) fn typed(app: &mut Tern, source: u64, input: Sending<'_>) {
	if matches!(input, Sending::Paste(_)) {
		return;
	}
	for id in peers(app, source) {
		let Some(handle) = app.stage.grid_handle(id) else {
			continue;
		};
		let term = app.session.term_or_mirror_mut(id);
		handle.with_term(&mut app.ui, term, |grid, doc, term| {
			let Some(term) = term else {
				return;
			};
			match input {
				Sending::Text(text) => grid.type_bytes(doc, term, text.as_bytes()),
				Sending::Key(key, mods, base) => grid.type_key(doc, term, key, mods, base),
				Sending::Paste(_) => {},
			}
		});
	}
}

/// Sends `bytes` a keymap `text:` binding types into `source`, and into
/// its peers while the tab broadcasts.
pub(super) fn type_bytes(app: &mut Tern, source: u64, bytes: &[u8]) {
	for id in std::iter::once(source).chain(peers(app, source)) {
		let Some(handle) = app.stage.grid_handle(id) else {
			continue;
		};
		let term = app.session.term_or_mirror_mut(id);
		handle.with_term(&mut app.ui, term, |grid, doc, term| {
			if let Some(term) = term {
				grid.type_bytes(doc, term, bytes);
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::{super::commands::Command, *};
	use crate::{
		layout::Axis,
		session::{Session, file::Where},
		settings::Settings,
	};

	/// A program whose input the test reads.
	struct Input(flume::Sender<Vec<u8>>);

	impl stencil_term::Link for Input {
		fn write(&mut self, bytes: &[u8]) {
			self.0.send(bytes.to_vec()).unwrap();
		}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, text: &str, _: Vec<(String, Vec<u8>)>) {
			self.write(text.as_bytes());
		}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	/// A window whose shown tab holds shells `a` (focused) and `b`, a
	/// shell running an agent (`c`) and a browser block; another tab holds
	/// shell `o`. Each terminal runs a program whose input the test reads.
	struct Window {
		app:   Tern,
		a:     u64,
		b:     u64,
		c:     u64,
		o:     u64,
		input: Vec<(u64, flume::Receiver<Vec<u8>>)>,
	}

	impl Window {
		fn new() -> Self {
			let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
			let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
			app.session.set_wake(stencil_thread::Wake::Noop);
			app.ui.set_viewport(1280.0, 800.0, 1.0);
			let s = &mut app.session;
			let a = s.focus_id().expect("the first tab's shell");
			s.split(Axis::Row);
			let b = s.focus_id().expect("a second shell");
			s.split(Axis::Column);
			let c = s.focus_id().expect("a third shell");
			s.pane_mut(c).expect("c").agent.command = Some(String::from("omp"));
			s.new_browser("", Where::Beside);
			s.new_tab();
			let o = s.focus_id().expect("the other tab's shell");
			s.select_tab(0);
			s.focus(a);
			let mut w = Self { app, a, b, c, o, input: Vec::new() };
			for id in [a, b, c, o] {
				w.run(id, stencil_term::Screen::new(80, 24));
			}
			w.app.render();
			w
		}

		/// Gives pane `id` a program showing `screen`.
		fn run(&mut self, id: u64, screen: stencil_term::Screen) {
			let (tx, rx) = flume::unbounded();
			let mut term =
				stencil_term::Terminal::remote(screen, Input(tx), &stencil_term::Inbox::new());
			term.respond(|_| {});
			rx.drain().for_each(drop);
			self.app.session.pane_mut(id).expect("the pane").term = Some(term);
			self.input.retain(|(pane, _)| *pane != id);
			self.input.push((id, rx));
		}

		/// What pane `id`'s program received since last asked.
		fn sent(&self, id: u64) -> String {
			let (_, rx) = self
				.input
				.iter()
				.find(|(pane, _)| *pane == id)
				.expect("a program");
			String::from_utf8(rx.drain().flatten().collect()).expect("UTF-8")
		}

		/// `event` as the window delivers it to the focused grid.
		fn deliver(&mut self, event: InputEvent) {
			let app = &mut self.app;
			let input = app.stage.grid(&app.ui, self.a).expect("a's grid").input();
			app.ui.focus(input);
			super::super::keys::publish(app);
			app.stage.lend_terms(&mut app.session);
			app.ui.handle_input(event);
			app.stage.reclaim_terms(&mut app.session);
			app.drain_deferred();
		}
	}

	#[test]
	fn broadcast_reaches_the_shown_tabs_other_terminals_until_the_tab_changes() {
		let mut w = Window::new();
		assert!(peers(&w.app, w.a).is_empty(), "off until asked");
		Command::BroadcastInput.run(&mut w.app);
		assert_eq!(members(&w.app), [w.a, w.b], "no agent, page or other tab's shell");
		assert_eq!(peers(&w.app, w.a), [w.b]);
		assert!(peers(&w.app, w.b).is_empty(), "only the focused terminal broadcasts");
		w.app.session.toggle_zoom();
		assert!(peers(&w.app, w.a).is_empty(), "zoom hides the other terminals");
		w.app.session.toggle_zoom();
		assert_eq!(peers(&w.app, w.a), [w.b]);
		w.app.session.select_tab(1);
		assert!(!w.app.session.broadcasting(), "showing another tab ends it");
		w.app.session.select_tab(0);
		assert!(!w.app.session.broadcasting(), "coming back doesn't restart it");
	}

	#[test]
	fn typed_text_and_keys_reach_each_broadcast_terminal_once() {
		let mut w = Window::new();
		Command::BroadcastInput.run(&mut w.app);
		w.deliver(InputEvent::Text(String::from("ls")));
		w.deliver(InputEvent::KeyDown {
			key:      Key::Enter,
			mods:     Modifiers::default(),
			repeat:   false,
			physical: Default::default(),
		});
		assert_eq!(w.sent(w.a), "ls\r");
		assert_eq!(w.sent(w.b), "ls\r");
		assert_eq!(w.sent(w.c), "", "the agent chat keeps its own input");
		assert_eq!(w.sent(w.o), "", "another tab's shell hears nothing");
		Command::BroadcastInput.run(&mut w.app);
		w.deliver(InputEvent::Text(String::from("pwd")));
		assert_eq!(w.sent(w.a), "pwd");
		assert_eq!(w.sent(w.b), "", "turned off, the focused terminal types alone");
	}

	/// Ctrl on the key typing `с` (US C) of a layout whose own Ctrl layer
	/// sends ^J there: each terminal encodes it for its own program, the
	/// control code for one reading keys the old way, the US base layout key
	/// for one told the kitty protocol's alternate keys.
	#[test]
	fn a_broadcast_key_is_encoded_in_each_terminals_own_keyboard_mode() {
		use stencil_ui::{Code, Held, Physical};
		let keymap = stencil_termview::Keyboard::HOST.keymap();
		for kitty in [0, 1] {
			let mut w = Window::new();
			let panes = [w.a, w.b];
			let mut screen = stencil_term::Screen::new(80, 24);
			screen.feed(b"\x1b[>5u");
			w.run(panes[kitty], screen);
			Command::BroadcastInput.run(&mut w.app);
			w.deliver(InputEvent::KeyDown {
				key:      Key::Char('с'),
				mods:     Held { ctrl: true, ..Held::default() }.modifiers(keymap),
				repeat:   false,
				physical: Physical {
					code:      Code::KeyC,
					unshifted: Some('с'),
					chord:     Some('j'),
				},
			});
			assert_eq!(w.sent(panes[kitty]), "\x1b[1089::99;5u", "pane {kitty} reads kitty keys");
			assert_eq!(w.sent(panes[1 - kitty]), "\n", "the other reads them the old way");
		}
	}

	#[test]
	fn a_broadcast_paste_asks_once_for_the_terminal_it_would_endanger() {
		let mut w = Window::new();
		// `a` reads pastes bracketed, so its newlines are text; `b` would
		// run each line as it arrives.
		let mut bracketed = stencil_term::Screen::new(80, 24);
		bracketed.feed(b"\x1b[?2004h");
		w.run(w.a, bracketed);
		Command::BroadcastInput.run(&mut w.app);
		super::super::ask::paste(&mut w.app, w.a, "echo one", Vec::new());
		assert!(w.sent(w.a).contains("echo one"));
		assert!(w.sent(w.b).contains("echo one"));
		super::super::ask::paste(&mut w.app, w.a, "ls\npwd", Vec::new());
		assert_eq!(w.sent(w.a), "", "nothing goes before the question is answered");
		assert_eq!(w.sent(w.b), "");
	}
}
