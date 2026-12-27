use super::{
	Host, Message,
	ime::Ime,
	keys_layout::{Pressed, Stroke},
	post,
};
use crate::{App, Event, Key, Keymap, menu, mobile};

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_key(
	device: i32,
	code: i32,
	down: bool,
	modifiers: u32,
	unicode: u32,
	caps: bool,
	num: bool,
) -> bool {
	let Some(stroke) = Stroke::new(device, code, down, modifiers, unicode, caps, num) else {
		return false;
	};
	post(Message::Key(stroke.capture_preview(Ime::preview_session)));
	true
}

pub(super) fn command(command: menu::Command) -> Option<Event> {
	match command {
		menu::Command::Id(id) => Some(Event::Menu(id)),
		menu::Command::Role(role) => mobile::edit_role(role).map(Event::Command),
	}
}

impl Pressed {
	pub(super) fn dispatch(&mut self, app: &mut impl App, host: &mut Host, stroke: Stroke) {
		let Some(event) = self.input(stroke, |id| {
			if host.ime.accepts(id) && host.ime.composing() {
				host.ime.end_composition();
			}
		}) else {
			return;
		};
		let Event::Key { key, code, mods, down, repeat, .. } = event else {
			return;
		};
		if app.event(host, event) || !down {
			return;
		}
		let chord = crate::input::latin_key(key, code);
		let accelerator = menu::find_accelerator(&host.menu, chord, mods, Keymap::Pc).cloned();
		if repeat && accelerator.is_some() {
			return;
		}
		let typed = match key {
			Key::Char(c) => Some(c),
			Key::Space => Some(' '),
			_ => None,
		};
		let _ = mobile::fallback(chord, stroke.held, typed, host.editing, accelerator, |event| {
			app.event(host, event)
		});
	}
}
