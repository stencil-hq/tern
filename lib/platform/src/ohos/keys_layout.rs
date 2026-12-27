use stencil_input::Held;

use crate::{Code, Event, Key, Keymap, conventions, keycodes};

#[derive(Clone, Copy)]
pub(super) struct Stroke {
	device:    i32,
	native:    i32,
	down:      bool,
	pub held:  Held,
	preview:   Option<u64>,
	key:       Key,
	code:      Code,
	unshifted: Option<char>,
}

fn physical(native: i32, num: bool) -> Option<(Key, Code)> {
	use Code as C;
	let key = match native {
		2000..=2009 => Key::Char(char::from(b'0' + (native - 2000) as u8)),
		2010 => Key::Char('*'),
		2011 => Key::Char('#'),
		2012 => Key::Up,
		2013 => Key::Down,
		2014 => Key::Left,
		2015 => Key::Right,
		2016 | 2054 => Key::Enter,
		2017..=2042 => Key::Char(char::from(b'a' + (native - 2017) as u8)),
		2043 => Key::Char(','),
		2044 => Key::Char('.'),
		2045 => Key::Other(C::AltLeft),
		2046 => Key::Other(C::AltRight),
		2047 => Key::Other(C::ShiftLeft),
		2048 => Key::Other(C::ShiftRight),
		2049 => Key::Tab,
		2050 => Key::Space,
		2055 => Key::Backspace,
		2056..=2064 => Key::Char(char::from(b"`-=[]\\;'/"[(native - 2056) as usize])),
		2065 => Key::Char('@'),
		2066 => Key::Char('+'),
		2067 => Key::Other(C::ContextMenu),
		2068 => Key::PageUp,
		2069 => Key::PageDown,
		2070 => Key::Escape,
		2071 => Key::Delete,
		2072 => Key::Other(C::ControlLeft),
		2073 => Key::Other(C::ControlRight),
		2074 => Key::Other(C::CapsLock),
		2076 => Key::Other(C::MetaLeft),
		2077 => Key::Other(C::MetaRight),
		2078 => Key::Other(C::Fn),
		2081 => Key::Home,
		2082 => Key::End,
		2083 => Key::Other(C::Insert),
		2090..=2101 => Key::F((native - 2089) as u8),
		2102 => Key::Other(C::NumLock),
		2103..=2112 => {
			let n = (native - 2103) as usize;
			let code = [
				C::Numpad0,
				C::Numpad1,
				C::Numpad2,
				C::Numpad3,
				C::Numpad4,
				C::Numpad5,
				C::Numpad6,
				C::Numpad7,
				C::Numpad8,
				C::Numpad9,
			][n];
			let key = if num {
				Key::Char(char::from(b'0' + n as u8))
			} else {
				[
					Key::Other(C::Insert),
					Key::End,
					Key::Down,
					Key::PageDown,
					Key::Left,
					Key::Other(code),
					Key::Right,
					Key::Home,
					Key::Up,
					Key::PageUp,
				][n]
			};
			return Some((key, code));
		},
		2113 => return Some((Key::Char('/'), C::NumpadDivide)),
		2114 => return Some((Key::Char('*'), C::NumpadMultiply)),
		2115 => return Some((Key::Char('-'), C::NumpadSubtract)),
		2116 => return Some((Key::Char('+'), C::NumpadAdd)),
		2117 => return Some((if num { Key::Char('.') } else { Key::Delete }, C::NumpadDecimal)),
		2118 => return Some((Key::Char(','), C::NumpadComma)),
		2119 => return Some((Key::Enter, C::NumpadEnter)),
		2120 => return Some((Key::Char('='), C::NumpadEqual)),
		2121 => Key::Char('('),
		2122 => Key::Char(')'),
		2816..=2823 => Key::F((native - 2816 + 13) as u8),
		_ => return None,
	};
	let code = keycodes::pc_roles(key.us_physical().0);
	Some((
		if code.is_modifier() {
			Key::Other(code)
		} else {
			key
		},
		code,
	))
}

impl Stroke {
	pub fn new(
		device: i32,
		native: i32,
		down: bool,
		modifiers: u32,
		unicode: u32,
		caps: bool,
		num: bool,
	) -> Option<Self> {
		let held = Held {
			ctrl:  modifiers & 1 != 0,
			shift: modifiers & 2 != 0,
			alt:   modifiers & 4 != 0,
			meta:  modifiers & 8 != 0,
		};
		let (mut key, code) = physical(native, num)?;
		if let Key::Char(base) = key {
			let layout = char::from_u32(unicode).filter(|c| !c.is_control());
			let shifted = held.shift ^ (caps && base.is_ascii_alphabetic());
			let fallback = if shifted && code.us_char() == Some(base) {
				code.us_shifted().unwrap_or(base)
			} else {
				base
			};
			key = Key::Char(layout.unwrap_or(fallback));
		}
		let unshifted = match key {
			Key::Char(c) if !held.shift && !caps => Some(c),
			Key::Space => Some(' '),
			_ => None,
		};
		Some(Self { device, native, down, held, key, code, unshifted, preview: None })
	}

	pub fn capture_preview(mut self, session: impl FnOnce() -> Option<u64>) -> Self {
		if self.down && !self.held.ctrl && !self.held.meta {
			self.preview = session();
		}
		self
	}

	fn one_shot(self) -> bool {
		matches!(self.key, Key::Escape | Key::Tab)
			|| self.code.is_modifier()
			|| conventions::clipboard_command(crate::input::latin_key(self.key, self.code), self.held)
				.is_some()
	}
}

#[derive(Default)]
pub(super) struct Pressed {
	keys:    Vec<Stroke>,
	focused: Option<bool>,
}

impl Pressed {
	pub fn focused(&self) -> bool {
		self.focused == Some(true)
	}

	pub fn focus(&mut self, on: bool) -> Option<Event> {
		if self.focused.replace(on) == Some(on) {
			return None;
		}
		if !on {
			self.keys.clear();
		}
		Some(Event::WindowFocus(on))
	}

	pub fn input(&mut self, stroke: Stroke, cancel: impl FnOnce(u64)) -> Option<Event> {
		let Stroke { device, native, down, held, .. } = stroke;
		let index = self
			.keys
			.iter()
			.position(|s| s.device == device && s.native == native);
		let repeat = down && index.is_some();
		let first = match (down, index) {
			(true, None) => {
				self.keys.push(stroke);
				if let Some(id) = stroke.preview
					&& stroke.key == Key::Escape
				{
					cancel(id);
				}
				stroke
			},
			(true, Some(i)) => self.keys[i],
			(false, Some(i)) => self.keys.swap_remove(i),
			(false, None) => return None,
		};
		if first.preview.is_some()
			|| (repeat && (stroke.preview.is_some() || first.one_shot() || stroke.one_shot()))
		{
			return None;
		}
		let Stroke { key, code, unshifted, .. } = if down { stroke } else { first };
		let mut mods = held.modifiers(Keymap::Pc);
		mods.alt_right = held.alt
			&& self
				.keys
				.iter()
				.any(|s| s.device == device && s.code == Code::AltRight);
		let chars = match key {
			Key::Char(c) => Some(c),
			Key::F(n) => conventions::function_key_characters(u32::from(n)),
			_ => conventions::named_characters(key),
		}
		.map_or_default(String::from);
		Some(Event::Key { key, code, unshifted, chars, mods, down, repeat })
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	impl Pressed {
		fn event(&mut self, stroke: Stroke) -> Option<Event> {
			self.input(stroke, |_| panic!("unexpected composition cancellation"))
		}
	}

	#[test]
	fn layout_is_logical_while_physical_keys_and_releases_are_stable() {
		let mut keys = Pressed::default();
		let stroke = Stroke::new(7, 2033, true, 0, 'a' as u32, false, false).unwrap();
		assert!(matches!(
			keys.event(stroke),
			Some(Event::Key {
				key: Key::Char('a'),
				code: Code::KeyQ,
				unshifted: Some('a'),
				down: true,
				repeat: false,
				..
			})
		));
		let up = Stroke::new(7, 2033, false, 0, 0, false, false).unwrap();
		assert!(matches!(
			keys.event(up),
			Some(Event::Key { key: Key::Char('a'), down: false, repeat: false, .. })
		));
		assert!(keys.event(up).is_none());
	}

	#[test]
	fn repeated_backspace_is_scoped_to_one_device_and_focus() {
		let mut keys = Pressed::default();
		let down = Stroke::new(5, 2055, true, 0, 0, false, false).unwrap();
		for (device, repeat) in [(5, false), (5, true), (8, false)] {
			assert!(matches!(keys.event(Stroke{device,..down}), Some(Event::Key {
				key: Key::Backspace, down:true, repeat:r,..}) if r == repeat));
		}
		assert!(matches!(keys.focus(false), Some(Event::WindowFocus(false))));
		assert!(keys.event(Stroke { down: false, ..down }).is_none());
		assert!(matches!(keys.event(down), Some(Event::Key { repeat: false, .. })));
	}

	#[test]
	fn surface_loss_reports_blur_once_and_resets_held_keys_before_refocus() {
		let mut keys = Pressed::default();
		let down = Stroke::new(5, 2072, true, 1, 0, false, false).unwrap();
		assert!(matches!(keys.focus(true), Some(Event::WindowFocus(true))));
		assert!(matches!(keys.event(down), Some(Event::Key { down: true, .. })));
		assert!(matches!(keys.focus(false), Some(Event::WindowFocus(false))));
		assert!(!keys.focused());
		assert!(keys.focus(false).is_none());
		assert!(matches!(keys.focus(true), Some(Event::WindowFocus(true))));
		assert!(keys.event(Stroke { down: false, ..down }).is_none());
		assert!(matches!(keys.event(down), Some(Event::Key { repeat: false, .. })));
	}

	#[test]
	fn cancelling_composition_consumes_escape_until_its_own_release() {
		let mut keys = Pressed::default();
		let esc = Stroke::new(5, 2070, true, 0, 0, false, false).unwrap();
		let other = Stroke { device: 8, ..esc };
		let marked = esc.capture_preview(|| Some(7));
		let mut cancellations = Vec::new();
		assert!(keys.input(marked, |id| cancellations.push(id)).is_none());
		assert!(keys.input(esc, |id| cancellations.push(id)).is_none());
		assert!(matches!(
			keys.input(other, |id| cancellations.push(id)),
			Some(Event::Key { key: Key::Escape, down: true, .. })
		));
		assert!(matches!(
			keys.input(Stroke { down: false, ..other }, |id| cancellations.push(id)),
			Some(Event::Key { down: false, .. })
		));
		assert!(keys.input(marked, |id| cancellations.push(id)).is_none());
		assert!(
			keys
				.input(Stroke { down: false, ..esc }, |id| cancellations.push(id))
				.is_none()
		);
		assert_eq!(cancellations, [7]);
		assert!(matches!(
			keys.event(esc),
			Some(Event::Key { key: Key::Escape, down: true, repeat: false, .. })
		));
	}

	#[test]
	fn focus_loss_rearms_escape_even_without_release() {
		let mut keys = Pressed::default();
		let esc = Stroke::new(5, 2070, true, 0, 0, false, false).unwrap();
		assert!(keys.focus(true).is_some());
		assert!(
			keys
				.input(esc.capture_preview(|| Some(7)), |_| {})
				.is_none()
		);
		assert!(keys.focus(false).is_some());
		assert!(keys.focus(true).is_some());
		assert!(matches!(
			keys.event(esc),
			Some(Event::Key { key: Key::Escape, down: true, repeat: false, .. })
		));
	}

	#[test]
	fn control_characters_keep_shortcut_identity_and_named_keys_ignore_unicode() {
		let mut keys = Pressed::default();
		let ctrl_c = Stroke::new(3, 2019, true, 1, 3, false, false).unwrap();
		assert!(matches!(keys.event(ctrl_c),Some(Event::Key {
			key:Key::Char('c'),code:Code::KeyC,mods,..}) if mods.primary && !mods.secondary));
		for (native, key, code) in [
			(2049, Key::Tab, Code::Tab),
			(2070, Key::Escape, Code::Escape),
			(2119, Key::Enter, Code::NumpadEnter),
			(2816, Key::F(13), Code::F13),
			(2823, Key::F(20), Code::F20),
			(2104, Key::End, Code::Numpad1),
		] {
			let s = Stroke::new(3, native, true, 0, 49, false, false).unwrap();
			assert!(matches!(keys.event(s),Some(Event::Key{key:k,code:c,..}) if (k,c)==(key,code)));
		}
		assert!(Stroke::new(3, 2, true, 0, 0, false, false).is_none());
	}

	#[test]
	fn one_shot_keys_rearm_only_after_release() {
		let mut keys = Pressed::default();
		for (native, mods) in [(2019, 1), (2049, 0), (2070, 0)] {
			let key = Stroke::new(3, native, true, mods, 0, false, false).unwrap();
			assert!(matches!(keys.event(key), Some(Event::Key { down: true, repeat: false, .. })));
			assert!(keys.event(key).is_none());
			assert!(matches!(
				keys.event(Stroke { down: false, ..key }),
				Some(Event::Key { down: false, .. })
			));
			assert!(matches!(keys.event(key), Some(Event::Key { down: true, repeat: false, .. })));
		}
	}

	#[test]
	fn releasing_ctrl_before_c_cannot_repeat_as_plain_text() {
		let mut keys = Pressed::default();
		let copy = Stroke::new(3, 2019, true, 1, 3, false, false).unwrap();
		let plain = Stroke::new(3, 2019, true, 0, 99, false, false).unwrap();
		assert!(
			matches!(keys.event(copy.capture_preview(|| Some(7))), Some(Event::Key { mods, .. }) if mods.primary)
		);
		assert!(keys.event(plain).is_none());
		assert!(matches!(
			keys.event(Stroke { down: false, ..plain }),
			Some(Event::Key { down: false, .. })
		));
		assert!(matches!(
			keys.event(plain),
			Some(Event::Key { key: Key::Char('c'), repeat: false, .. })
		));
	}

	#[test]
	fn committing_a_candidate_never_replays_the_held_key_into_the_draft() {
		for native in [2054, 2050, 2001, 2049, 2055] {
			let mut keys = Pressed::default();
			let key = Stroke::new(3, native, true, 0, 0, false, false).unwrap();
			assert!(keys.event(key.capture_preview(|| Some(7))).is_none());
			assert!(keys.event(key).is_none());
			assert!(keys.event(Stroke { down: false, ..key }).is_none());
			assert!(matches!(keys.event(key), Some(Event::Key { down: true, repeat: false, .. })));
		}
	}

	#[test]
	fn shift_caps_and_keypad_fallback_when_unicode_is_missing() {
		for (native, mods, caps, c) in
			[(2017, 0, true, 'A'), (2017, 2, true, 'a'), (2002, 2, false, '@'), (2104, 2, false, '1')]
		{
			let s = Stroke::new(3, native, true, mods, 0, caps, true).unwrap();
			assert_eq!(s.key, Key::Char(c));
		}
	}
}
