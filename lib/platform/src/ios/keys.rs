//! Hardware keys (`UIKey`, keyboard HID usages) → logical keys, their
//! `NSEvent.characters` equivalents and physical modifiers, like the macOS
//! host reports them.

use stencil_input::Held;

use crate::{Code, Event, Key, Modifiers, conventions, keycodes};

/// `UIKeyboardHIDUsage` values the host names.
pub mod hid {
	/// Return.
	pub const RETURN: isize = 0x28;
	/// Escape.
	pub const ESCAPE: isize = 0x29;
	/// Delete (backspace).
	pub const BACKSPACE: isize = 0x2a;
	/// Tab.
	pub const TAB: isize = 0x2b;
	/// Space bar.
	pub const SPACE: isize = 0x2c;
	/// F1 (F2–F12 follow).
	pub const F1: isize = 0x3a;
	/// F12.
	pub const F12: isize = 0x45;
	/// Home.
	pub const HOME: isize = 0x4a;
	/// Page Up.
	pub const PAGE_UP: isize = 0x4b;
	/// Forward delete.
	pub const DELETE_FORWARD: isize = 0x4c;
	/// End.
	pub const END: isize = 0x4d;
	/// Page Down.
	pub const PAGE_DOWN: isize = 0x4e;
	/// Right arrow.
	pub const RIGHT: isize = 0x4f;
	/// Left arrow.
	pub const LEFT: isize = 0x50;
	/// Down arrow.
	pub const DOWN: isize = 0x51;
	/// Up arrow.
	pub const UP: isize = 0x52;
	/// Keypad Enter.
	pub const KEYPAD_ENTER: isize = 0x58;
	/// F13 (F14–F20 follow).
	pub const F13: isize = 0x68;
	/// F20.
	pub const F20: isize = 0x6f;
	/// Right Option.
	pub const RIGHT_ALT: isize = 0xe6;
}

/// `UIKeyModifierFlags` bits.
mod flag {
	/// Caps Lock.
	pub const ALPHA_SHIFT: isize = 1 << 16;
	/// Shift.
	pub const SHIFT: isize = 1 << 17;
	/// Control.
	pub const CONTROL: isize = 1 << 18;
	/// Option.
	pub const ALTERNATE: isize = 1 << 19;
	/// Command.
	pub const COMMAND: isize = 1 << 20;
}

/// A key as [`Event::Key`] reports it, apart from its characters and
/// modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
	/// The logical key.
	pub key:       Key,
	/// The physical key.
	pub code:      Code,
	/// What the key types with no modifier held, when known.
	pub unshifted: Option<char>,
}

impl Stroke {
	/// The key going down or up, typing `chars` with `mods` held.
	pub const fn event(self, chars: String, mods: Modifiers, down: bool) -> Event {
		let Self { key, code, unshifted } = self;
		Event::Key { key, code, unshifted, chord: None, chars, mods, repeat: false, down }
	}
}

/// Physical modifiers of `UIKeyModifierFlags`.
pub const fn held(flags: isize) -> Held {
	use flag::{ALTERNATE, COMMAND, CONTROL, SHIFT};
	Held {
		shift: flags & SHIFT != 0,
		ctrl:  flags & CONTROL != 0,
		alt:   flags & ALTERNATE != 0,
		meta:  flags & COMMAND != 0,
	}
}

/// The logical key of HID usage `usage` at physical key `code` whose
/// unmodified text is `unmodified` (`charactersIgnoringModifiers`): named
/// keys, then the printable character (Shift applied, like AppKit's), then
/// the key of `code`.
pub fn key(usage: isize, code: Code, unmodified: &str, shift: bool) -> Key {
	match usage {
		hid::RETURN | hid::KEYPAD_ENTER => Key::Enter,
		hid::ESCAPE => Key::Escape,
		hid::TAB => Key::Tab,
		hid::BACKSPACE => Key::Backspace,
		hid::DELETE_FORWARD => Key::Delete,
		hid::LEFT => Key::Left,
		hid::RIGHT => Key::Right,
		hid::UP => Key::Up,
		hid::DOWN => Key::Down,
		hid::HOME => Key::Home,
		hid::END => Key::End,
		hid::PAGE_UP => Key::PageUp,
		hid::PAGE_DOWN => Key::PageDown,
		hid::SPACE => Key::Space,
		_ => printable(unmodified).map_or_else(
			|| Key::from(code),
			|ch| {
				if shift && ch.is_lowercase() {
					Key::Char(ch.to_uppercase().next().unwrap_or(ch))
				} else {
					Key::Char(ch)
				}
			},
		),
	}
}

/// What the key types with no modifier held, from its
/// `charactersIgnoringModifiers` `unmodified` under `UIKeyModifierFlags`
/// `flags`: that applies Shift (and Caps Lock), so it is known only while
/// neither is on.
pub fn unshifted(unmodified: &str, flags: isize) -> Option<char> {
	if flags & (flag::SHIFT | flag::ALPHA_SHIFT) != 0 {
		return None;
	}
	printable(unmodified)
}

/// `NSEvent.characters` of a press of `key` that typed `typed`
/// (`UIKey.characters`): the typed character, the control character of
/// Return/Tab/Delete/Escape, or the `NSFunctionKey` private-use character
/// of navigation and function keys; empty for modifiers.
pub fn characters(usage: isize, key: Key, typed: &str) -> String {
	printable(typed)
		.or_else(|| conventions::named_characters(key))
		.or_else(|| function_number(usage).and_then(conventions::function_key_characters))
		.map_or_default(String::from)
}

/// Whether HID usage `usage` is the right Option key.
pub const fn is_right_alt(usage: isize) -> bool {
	usage == hid::RIGHT_ALT
}

/// The physical key at HID usage `usage`, whatever the layout.
pub fn physical(usage: isize) -> Code {
	u32::try_from(usage).map_or(Code::Unidentified, keycodes::from_hid)
}

/// The F-key number (1–20) of HID usage `usage`.
const fn function_number(usage: isize) -> Option<u32> {
	match usage {
		hid::F1..=hid::F12 => Some((usage - hid::F1) as u32 + 1),
		hid::F13..=hid::F20 => Some((usage - hid::F13) as u32 + 13),
		_ => None,
	}
}

/// The single printable character of `text`.
fn printable(text: &str) -> Option<char> {
	let mut chars = text.chars();
	let ch = chars.next()?;
	(chars.next().is_none() && !ch.is_control() && !is_private_use(ch)).then_some(ch)
}

/// Whether `ch` is one of the private-use characters `UIKit` (like AppKit)
/// reports for function and navigation keys.
const fn is_private_use(ch: char) -> bool {
	matches!(ch, '\u{f700}'..='\u{f8ff}')
}

#[cfg(test)]
mod tests {
	use super::*;

	/// [`key`] of HID usage `usage` at its physical key.
	fn key_at(usage: isize, unmodified: &str, shift: bool) -> Key {
		key(usage, physical(usage), unmodified, shift)
	}

	#[test]
	fn named_printable_and_other_keys() {
		assert_eq!(key_at(hid::RETURN, "\r", false), Key::Enter);
		assert_eq!(key_at(hid::KEYPAD_ENTER, "\u{3}", false), Key::Enter);
		assert_eq!(key_at(0x04, "a", false), Key::Char('a'));
		// Shift applies to letters like AppKit's `charactersIgnoringModifiers`.
		assert_eq!(key_at(0x1d, "z", true), Key::Char('Z'));
		assert_eq!(key_at(0xe3, "", false), Key::Other(Code::MetaLeft), "left Command");
		assert_eq!(key_at(hid::F1 + 4, "\u{f708}", false), Key::F(5));
		assert_eq!(key_at(hid::F13 + 7, "", false), Key::F(20));
		assert_eq!(key_at(0x99, "", false), Key::Other(Code::Unidentified));
	}

	#[test]
	fn physical_codes_follow_the_hid_position() {
		assert_eq!(physical(0x04), Code::KeyA);
		assert_eq!(physical(0x1e), Code::Digit1, "main-row 1");
		assert_eq!(physical(0x59), Code::Numpad1);
		assert_eq!(physical(0x64), Code::IntlBackslash);
		assert_eq!(physical(0xe0), Code::ControlLeft);
		assert_eq!(physical(-1), Code::Unidentified);
	}

	#[test]
	fn unshifted_is_known_only_without_shift() {
		assert_eq!(unshifted("a", 0), Some('a'));
		assert_eq!(unshifted("a", flag::COMMAND), Some('a'));
		assert_eq!(unshifted("A", flag::SHIFT), None);
		assert_eq!(unshifted("A", flag::ALPHA_SHIFT), None);
		assert_eq!(unshifted("\u{f700}", 0), None, "private-use arrow character");
		assert_eq!(unshifted("\r", 0), None);
	}

	#[test]
	fn characters_follow_the_mac_host() {
		assert_eq!(characters(0x04, Key::Char('a'), "a"), "a");
		assert_eq!(characters(hid::ESCAPE, Key::Escape, "\u{1b}"), "\u{1b}");
		assert_eq!(characters(hid::UP, Key::Up, "\u{f700}"), "\u{f700}");
		assert_eq!(characters(hid::F1, Key::F(1), ""), "\u{f704}");
		assert_eq!(characters(0xe1, Key::Other(Code::ShiftLeft), ""), "", "left Shift");
	}
}
