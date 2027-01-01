//! [`Shortcut`]: one key chord as keymaps spell it (`ctrl+shift+t`,
//! `cmd+/`, `alt+f5`, `cmd+digit_1`) or a modifier key tapped alone (`cmd`),
//! and the chords a key press may mean, tried as its physical key and
//! characters, then as the layout's own reading of the chord or the US key
//! at its position on layouts typing another alphabet
//! ([`Shortcut::pressed`]).

use std::{
	borrow::Cow,
	fmt::{self, Write as _},
	str::FromStr,
};

use smallvec::SmallVec;

use super::{Code, Key, Modifiers, Physical};

/// Keycaps of the function keys, by number minus one.
const FUNCTION_CAPS: [&str; 20] = [
	"F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
	"F16", "F17", "F18", "F19", "F20",
];

/// Physical keys of the main block: name (W3C `code` in snake case),
/// code and the US character, for the keycap.
const PHYSICAL: [(&str, Code, char); 48] = [
	("key_a", Code::KeyA, 'a'),
	("key_s", Code::KeyS, 's'),
	("key_d", Code::KeyD, 'd'),
	("key_f", Code::KeyF, 'f'),
	("key_h", Code::KeyH, 'h'),
	("key_g", Code::KeyG, 'g'),
	("key_z", Code::KeyZ, 'z'),
	("key_x", Code::KeyX, 'x'),
	("key_c", Code::KeyC, 'c'),
	("key_v", Code::KeyV, 'v'),
	("intl_backslash", Code::IntlBackslash, '§'),
	("key_b", Code::KeyB, 'b'),
	("key_q", Code::KeyQ, 'q'),
	("key_w", Code::KeyW, 'w'),
	("key_e", Code::KeyE, 'e'),
	("key_r", Code::KeyR, 'r'),
	("key_y", Code::KeyY, 'y'),
	("key_t", Code::KeyT, 't'),
	("digit_1", Code::Digit1, '1'),
	("digit_2", Code::Digit2, '2'),
	("digit_3", Code::Digit3, '3'),
	("digit_4", Code::Digit4, '4'),
	("digit_6", Code::Digit6, '6'),
	("digit_5", Code::Digit5, '5'),
	("equal", Code::Equal, '='),
	("digit_9", Code::Digit9, '9'),
	("digit_7", Code::Digit7, '7'),
	("minus", Code::Minus, '-'),
	("digit_8", Code::Digit8, '8'),
	("digit_0", Code::Digit0, '0'),
	("bracket_right", Code::BracketRight, ']'),
	("key_o", Code::KeyO, 'o'),
	("key_u", Code::KeyU, 'u'),
	("bracket_left", Code::BracketLeft, '['),
	("key_i", Code::KeyI, 'i'),
	("key_p", Code::KeyP, 'p'),
	("key_l", Code::KeyL, 'l'),
	("key_j", Code::KeyJ, 'j'),
	("quote", Code::Quote, '\''),
	("key_k", Code::KeyK, 'k'),
	("semicolon", Code::Semicolon, ';'),
	("backslash", Code::Backslash, '\\'),
	("comma", Code::Comma, ','),
	("slash", Code::Slash, '/'),
	("key_n", Code::KeyN, 'n'),
	("key_m", Code::KeyM, 'm'),
	("period", Code::Period, '.'),
	("backquote", Code::Backquote, '`'),
];

/// Keys outside the main block: name, other accepted names, code and keycap.
/// Apple's Help key, which sat where a PC's Insert key does, reports
/// Insert's code.
const EDITING: [(&str, &[&str], Code, Keycap); 1] =
	[("insert", &["ins", "help"], Code::Insert, Keycap::Localized("shortcut.insert"))];

/// Letters, sliced into keycaps.
const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
/// Digits, sliced into keycaps.
const DIGITS: &str = "0123456789";
/// ASCII punctuation (and `§`, the ISO key's) with its keycap.
const SYMBOLS: [(char, &str); 33] = [
	('-', "−"),
	('=', "="),
	('[', "["),
	(']', "]"),
	('\\', "\\"),
	(';', ";"),
	('\'', "'"),
	(',', ","),
	('.', "."),
	('/', "/"),
	('`', "`"),
	('!', "!"),
	('@', "@"),
	('#', "#"),
	('$', "$"),
	('%', "%"),
	('^', "^"),
	('&', "&"),
	('*', "*"),
	('(', "("),
	(')', ")"),
	('_', "_"),
	('+', "+"),
	('{', "{"),
	('}', "}"),
	('|', "|"),
	(':', ":"),
	('"', "\""),
	('<', "<"),
	('>', ">"),
	('?', "?"),
	('~', "~"),
	('§', "§"),
];

/// A keycap is a fixed symbol or a translated word.
#[derive(Clone, Copy)]
enum Keycap {
	Symbol(&'static str),
	Localized(&'static str),
}

impl Keycap {
	fn label(self) -> Cow<'static, str> {
		match self {
			Self::Symbol(glyph) => Cow::Borrowed(glyph),
			Self::Localized(key) => stencil_i18n::tr!(key),
		}
	}
}

/// Named keys: canonical name, other accepted names, keycap.
const NAMED: [(Key, &str, &[&str], Keycap); 14] = [
	(Key::Enter, "enter", &["return"], Keycap::Symbol("↵")),
	(Key::Escape, "escape", &["esc"], Keycap::Symbol("⎋")),
	(Key::Tab, "tab", &[], Keycap::Symbol("⇥")),
	(Key::Backspace, "backspace", &[], Keycap::Symbol("⌫")),
	(Key::Delete, "delete", &["del"], Keycap::Symbol("⌦")),
	(Key::Left, "left", &["arrow_left"], Keycap::Symbol("←")),
	(Key::Right, "right", &["arrow_right"], Keycap::Symbol("→")),
	(Key::Up, "up", &["arrow_up"], Keycap::Symbol("↑")),
	(Key::Down, "down", &["arrow_down"], Keycap::Symbol("↓")),
	(Key::Home, "home", &[], Keycap::Symbol("↖")),
	(Key::End, "end", &[], Keycap::Symbol("↘")),
	(Key::PageUp, "page_up", &["pageup"], Keycap::Symbol("⇞")),
	(Key::PageDown, "page_down", &["pagedown"], Keycap::Symbol("⇟")),
	(Key::Space, "space", &[], Keycap::Localized("shortcut.space")),
];

/// No modifier held.
const NONE: Modifiers = Modifiers {
	shift:     false,
	secondary: false,
	alt:       false,
	primary:   false,
	alt_right: false,
};

/// Modifier keys: the flag each sets, the name a tap of it goes by
/// ([`Shortcut::tap`]), the codes of its left and right keys, and its
/// keycap. Hosts report a modifier key by the role it plays, as they do its
/// flag: a PC's Ctrl key is `MetaLeft`, its flag `primary`.
const MODIFIER_KEYS: [(Modifiers, &str, Code, Code, &str); 4] = [
	(Modifiers { secondary: true, ..NONE }, "ctrl", Code::ControlLeft, Code::ControlRight, "⌃"),
	(Modifiers { alt: true, ..NONE }, "alt", Code::AltLeft, Code::AltRight, "⌥"),
	(Modifiers { shift: true, ..NONE }, "shift", Code::ShiftLeft, Code::ShiftRight, "⇧"),
	(Modifiers { primary: true, ..NONE }, "cmd", Code::MetaLeft, Code::MetaRight, "⌘"),
];

/// The [`MODIFIER_KEYS`] row of the key at `code`, on either side.
fn modifier_key(code: Code) -> Option<(Modifiers, &'static str, Code, Code, &'static str)> {
	MODIFIER_KEYS
		.iter()
		.find(|&&(_, _, left, right, _)| code == left || code == right)
		.copied()
}

/// A key with exactly these modifiers held.
///
/// A character (the layout's
/// character, case-folded: [`Key::Char`]), a named key, or a physical key
/// ([`Key::F`] for function keys, else [`Key::Other`] with its [`Code`]:
/// the main block's `digit_1`, `key_a`, `bracket_left`, …). A modifier named
/// alone (`cmd`, `shift`) is a tap of its key ([`Shortcut::tap`]): pressed and
/// released with nothing else, which keymaps put in sequences of taps
/// (`cmd>cmd`, ⌘ twice).
///
/// Parsed from `+`-joined modifiers (`ctrl`/`control`,
/// `alt`/`opt`/`option`, `shift`, `cmd`/`command`/`super`/`meta`) and one
/// key: any single character (`a`, `1`, `/`, `+`, `é`; `plus` names `+`,
/// and `cmd++` is `cmd+plus`), a named key (`enter`, `escape`, `tab`,
/// `backspace`, `delete`, `left`/`right`/`up`/`down`, `home`, `end`,
/// `page_up`, `page_down`, `space`, `insert`), a physical key (`digit_1`,
/// `key_a`, `minus`, `equal`, `bracket_left`, `quote`, `intl_backslash`, …: W3C
/// `code` names in snake case; any other [`Code`] by its
/// name so spelled: `caps_lock`, `numpad_enter`) or `f1`–`f20`;
/// case-insensitive. Characters are what the
/// layout types, never a US reading on a Latin layout: `ctrl+shift+2` is
/// the key typing `2` with ⌃⇧ held, and `cmd+plus` needs a key typing `+`
/// without Shift. Where the layout types a letter of another alphabet
/// (Cyrillic, Greek, …), a press also reads as the Latin character of its
/// key ([`KeyPress::latin_char`]), as browsers and native apps read it:
/// `cmd+t` is ⌘ on the key typing Russian `е`.
/// [`Display`](fmt::Display) prints the canonical form, which parses back.
///
/// # Example
/// ```
/// use stencil_ui::{Code, Key, KeyPress, Modifiers, Physical, Shortcut};
/// let tab: Shortcut = "ctrl+shift+2".parse().unwrap();
/// // Turkish Q: ⌃⇧2 reports `'`, from the key typing `2` alone.
/// let press = KeyPress {
/// 	key:      Key::Char('\''),
/// 	mods:     Modifiers { secondary: true, shift: true, ..Modifiers::default() },
/// 	physical: Physical { code: Code::Digit2, unshifted: Some('2'), chord: None },
/// };
/// assert!(Shortcut::pressed(&press).any(|chord| chord == tab));
/// assert_eq!(tab.caps(), ["⌃", "⇧", "2"]);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Shortcut {
	/// The key (see the type docs).
	pub key:  Key,
	/// The held modifiers; `alt_right` is always false.
	pub mods: Modifiers,
}

/// A key press as keymaps match it ([`Shortcut::pressed`]); a key event's
/// is [`Event::key_press`](super::Event::key_press).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPress {
	/// The key: a character with Shift applied (`charactersIgnoringModifiers`).
	pub key:      Key,
	/// The held modifiers.
	pub mods:     Modifiers,
	/// Which key it was and what it types alone.
	pub physical: Physical,
}

impl KeyPress {
	/// `key` with `mods` held, its physical key unknown (synthesized
	/// presses).
	pub fn new(key: Key, mods: Modifiers) -> Self {
		Self { key, mods, physical: Physical::default() }
	}

	/// The character its key types alone on a US keyboard, where the layout
	/// types a letter of a non-Latin alphabet on it (`t` for the key typing
	/// Russian `е`, `[` for `х`): the reading shortcuts spelled in Latin
	/// characters match on Cyrillic, Greek, Hebrew, … layouts. `None` on
	/// Latin layouts (AZERTY, Dvorak, German, Turkish keep their own
	/// characters) and for keys outside the main block.
	pub fn us_char(&self) -> Option<char> {
		self.non_latin().then(|| self.physical.us()).flatten()
	}

	/// Whether the layout types a letter of a non-Latin alphabet on the
	/// key, which spells no Latin shortcut.
	fn non_latin(&self) -> bool {
		let typed = match self.key {
			Key::Char(c) => Some(c),
			_ => None,
		};
		[typed, self.physical.unshifted]
			.into_iter()
			.flatten()
			.any(non_latin_letter)
	}

	/// The character the layout itself reads this chord's key as
	/// ([`Physical::chord`]). ⌘'s layer is the layout's key equivalents on
	/// every key. ⌃'s own and a bare ⌥'s only replace the US guess: Latin
	/// layouts' ⌃ tables disagree with their own letters (Czech ⌃Z sends
	/// `^Y`).
	fn layout_char(&self) -> Option<char> {
		let chord = self.physical.chord?;
		(self.mods.primary || self.non_latin()).then_some(chord)
	}

	/// The layout's reading of the chord ([`KeyPress::layout_char`]) where
	/// that is not what the key types alone.
	fn chord_char(&self) -> Option<char> {
		self
			.layout_char()
			.filter(|&chord| Some(chord) != self.physical.unshifted)
	}

	/// The Latin character chords read the key as where it types another:
	/// what the layout itself gives the chord when the host knows (⌘ on the
	/// key typing `ц` is `w` on Russian, `,` on a Russian layout keeping
	/// Dvorak's shortcuts), else the US character of a key typing a
	/// non-Latin letter ([`KeyPress::us_char`]). `None` for a key chords
	/// read as what it types alone. The layout's word is final: where it
	/// reads the chord, whatever ⇧ types on the key too, the US character
	/// is no reading beside it.
	pub fn latin_char(&self) -> Option<char> {
		match self.layout_char() {
			Some(_) => self.chord_char(),
			None => self.us_char(),
		}
	}

	/// Whether the layout moves a key typing an ASCII character alone for
	/// this ⌘ chord (⌘ on the key typing `.` is ⌘Z where Dvorak's shortcuts
	/// lie under Russian letters; ⌘ on Dvorak – QWERTY ⌘'s `,` is ⌘W): the
	/// ASCII characters it types are then no reading of the chord.
	pub fn remapped(&self) -> bool {
		self.mods.primary
			&& self.physical.unshifted.is_some_and(|c| c.is_ascii())
			&& self.chord_char().is_some()
	}

	/// The modifier this press is when its key is a modifier key and no
	/// other modifier is held (its own flag either way: hosts report it
	/// before or after its change, on its press and release alike); `None`
	/// for any other press. A modifier released alone after pressed alone
	/// is a tap ([`Shortcut::tap`]).
	pub fn lone_modifier(&self) -> Option<Modifiers> {
		let own = self.key.modifier()?;
		let m = self.mods;
		let other = (m.shift && !own.shift)
			|| (m.secondary && !own.secondary)
			|| (m.alt && !own.alt)
			|| (m.primary && !own.primary);
		(!other).then_some(own)
	}

	/// The key as code matching characters reads it on any layout: a key
	/// chords read as a Latin character becomes it
	/// ([`KeyPress::latin_char`]; upper case where Shift made the letter
	/// so), every other key stays.
	pub fn latin_key(&self) -> Key {
		match (self.key, self.latin_char()) {
			(Key::Char(c), Some(us)) if c.is_uppercase() => Key::Char(us.to_ascii_uppercase()),
			(Key::Char(_), Some(us)) => Key::Char(us),
			(key, _) => key,
		}
	}
}

impl Physical {
	/// What the key types alone on a US ANSI keyboard (`t` for `KeyT`);
	/// `None` outside the main block or when the key is unknown.
	pub fn us(self) -> Option<char> {
		PHYSICAL
			.iter()
			.find(|&&(_, at, _)| at == self.code)
			.map(|&(.., us)| us)
	}
}

/// Whether `c` is a letter of an alphabet other than Latin (Cyrillic `е`,
/// Greek, Hebrew, Arabic, kana, …); Latin letters with diacritics (`é`, `ü`,
/// `ı`) and the accents of dead keys (`ˆ`) are not.
fn non_latin_letter(c: char) -> bool {
	c.is_alphabetic()
		&& !matches!(
			c,
			'\0'..='\u{36f}'
				| '\u{1e00}'..='\u{1eff}'
				| '\u{2c60}'..='\u{2c7f}'
				| '\u{a720}'..='\u{a7ff}'
				| '\u{ab30}'..='\u{ab6f}'
				| '\u{ff21}'..='\u{ff5a}'
		)
}

/// Why a shortcut string does not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutError {
	/// The string names no key (empty, or modifiers ending in one:
	/// `ctrl+shift`).
	MissingKey,
	/// A part before the key is not a modifier.
	UnknownModifier(String),
	/// The last part is not a key name.
	UnknownKey(String),
}

impl fmt::Display for ShortcutError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::MissingKey => f.write_str(&stencil_i18n::tr!("shortcut.missing_key")),
			Self::UnknownModifier(part) => {
				f.write_str(&stencil_i18n::tr!("shortcut.unknown_modifier", part = part.as_str()))
			},
			Self::UnknownKey(part) => {
				f.write_str(&stencil_i18n::tr!("shortcut.unknown_key", part = part.as_str()))
			},
		}
	}
}

impl std::error::Error for ShortcutError {}

impl Shortcut {
	/// The chords `press` may mean, in the order a keymap tries them: its
	/// physical key, the character it typed, then the character its key
	/// types alone; last its Latin reading ([`KeyPress::latin_char`]): what
	/// the layout gives the chord, else the US character of a key typing a
	/// non-Latin letter. A key typing an ASCII character the layout moves
	/// for the chord ([`KeyPress::remapped`]) is not that character; other
	/// keys keep every reading (Estonian `õ`, ⌘] to the layout, is
	/// `cmd+õ` first; Arabic ⇧⌘١ is still `shift+cmd+!`). So on Turkish Q
	/// ⌃⇧3, which types `^`, is `ctrl+shift+^` if bound, else
	/// `ctrl+shift+3`; on AZERTY ⌘ on the key typing `&` is `cmd+digit_1` if
	/// bound, else `cmd+&`; on Russian ⌘ on the key typing `е` is `cmd+е` if
	/// bound, else `cmd+t`. Modifiers stay as held (Shift too); either Option
	/// key is `alt`.
	pub fn pressed(press: &KeyPress) -> impl Iterator<Item = Self> + use<> {
		let mods = Modifiers { alt_right: false, ..press.mods };
		let Physical { code, unshifted, .. } = press.physical;
		let remapped = press.remapped();
		let own = |key: &Key| !(remapped && matches!(key, Key::Char(c) if c.is_ascii()));
		let keys = [
			(code != Code::Unidentified).then(|| Key::from(code)),
			Some(fold(press.key)).filter(own),
			unshifted.map(|c| fold(Key::Char(c))).filter(own),
			press.latin_char().map(Key::Char),
		];
		let mut chords = SmallVec::<[Self; 4]>::new();
		for key in keys.into_iter().flatten() {
			let chord = Self { key, mods };
			if !chords.contains(&chord) {
				chords.push(chord);
			}
		}
		chords.into_iter()
	}

	/// The chord a shortcut recorder writes for `press`: the modifiers as
	/// held (either Option key is `alt`) with the character the key types
	/// alone, so ⌃⇧2 records `ctrl+shift+2` whatever ⇧2 types, else the key
	/// pressed. A key chords read as a Latin character records that
	/// ([`KeyPress::latin_char`]: `cmd+t`, not `cmd+е`), which it matches on
	/// every layout. A modifier key with no modifier held is its tap, as a
	/// recorder passes a modifier released alone; held (going down) it is
	/// `None`, as is a non-character key without a keycap, which no binding
	/// can name.
	pub fn recorded(press: &KeyPress) -> Option<Self> {
		if let Some(flag) = press.key.modifier() {
			let held = Modifiers { alt_right: false, ..press.mods };
			return if held == NONE { Self::tap(flag) } else { None };
		}
		let key = match (press.key, press.latin_char().or(press.physical.unshifted)) {
			(Key::Char(_), Some(c)) => fold(Key::Char(c)),
			(key, _) => fold(key),
		};
		if !matches!(key, Key::Char(_)) {
			keycap(key)?;
		}
		Some(Self { key, mods: Modifiers { alt_right: false, ..press.mods } })
	}

	/// The chord as keycaps in macOS order (`["⌃", "⇧", "T"]`); a physical
	/// key shows its US keycap. A character no keycap is known for shows as
	/// `?`.
	pub fn caps(&self) -> Vec<Cow<'static, str>> {
		let m = self.mods;
		let mut caps: Vec<_> = [(m.secondary, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.primary, "⌘")]
			.into_iter()
			.filter_map(|(held, glyph)| held.then_some(Cow::Borrowed(glyph)))
			.collect();
		caps.push(keycap(self.key).unwrap_or(Keycap::Symbol("?")).label());
		caps
	}

	/// A tap of modifier `flag` (one of ⌃ ⌥ ⇧ ⌘ held): its key pressed and
	/// released with nothing else, which a binding names by the modifier
	/// alone (`cmd`). Its left key's code stands for either side's. `None`
	/// for no modifier or several.
	pub fn tap(flag: Modifiers) -> Option<Self> {
		let flag = Modifiers { alt_right: false, ..flag };
		MODIFIER_KEYS
			.iter()
			.find(|&&(f, ..)| f == flag)
			.map(|&(_, _, left, ..)| Self { key: Key::Other(left), mods: NONE })
	}

	/// The modifier this chord taps ([`Shortcut::tap`]); `None` for a chord
	/// on a key of its own.
	pub fn tapped(&self) -> Option<Modifiers> {
		if self.mods == NONE {
			self.key.modifier()
		} else {
			None
		}
	}
}

/// `key` as bindings spell it: characters case-folded, a typed space the
/// Space key.
fn fold(key: Key) -> Key {
	match key {
		Key::Char(' ') => Key::Space,
		Key::Char(c) => {
			let mut lower = c.to_lowercase();
			match (lower.next(), lower.next()) {
				(Some(l), None) => Key::Char(l),
				_ => Key::Char(c),
			}
		},
		other => other,
	}
}

/// The W3C name of `code` in snake case, as bindings spell physical keys
/// (`KeyA` is `key_a`, `Numpad1` is `numpad_1`).
fn snake(code: Code) -> impl Iterator<Item = char> {
	let mut prev = None;
	code.name().chars().flat_map(move |c| {
		let split = prev.is_some_and(|p: char| {
			c.is_ascii_uppercase() || (c.is_ascii_digit() && !p.is_ascii_digit())
		});
		prev = Some(c);
		split
			.then_some('_')
			.into_iter()
			.chain([c.to_ascii_lowercase()])
	})
}

/// The keycap of `key`, when it has one.
fn keycap(key: Key) -> Option<Keycap> {
	let slice = |set: &'static str, c: char| {
		let upper = c.to_ascii_uppercase();
		set.find(upper)
			.map(|i| Keycap::Symbol(&set[i..i + upper.len_utf8()]))
	};
	match key {
		Key::Char(c) if c.is_ascii_alphabetic() => slice(LETTERS, c),
		Key::Char(c) if c.is_ascii_digit() => slice(DIGITS, c),
		Key::Char(c) => SYMBOLS
			.iter()
			.find(|&&(s, _)| s == c)
			.map(|&(_, cap)| Keycap::Symbol(cap)),
		Key::F(n) => FUNCTION_CAPS
			.get(usize::from(n).checked_sub(1)?)
			.map(|&cap| Keycap::Symbol(cap)),
		Key::Other(code) => PHYSICAL
			.iter()
			.find(|&&(_, at, _)| at == code)
			.and_then(|&(.., us)| keycap(Key::Char(us)))
			.or_else(|| {
				EDITING
					.iter()
					.find(|&&(.., at, _)| at == code)
					.map(|&(.., cap)| cap)
			})
			.or_else(|| modifier_key(code).map(|(.., cap)| Keycap::Symbol(cap))),
		named => NAMED
			.iter()
			.find(|&&(k, ..)| k == named)
			.map(|&(.., cap)| cap),
	}
}

/// The key named `name` (lowercase).
fn parse_key(name: &str) -> Option<Key> {
	let mut chars = name.chars();
	if let (Some(c), None) = (chars.next(), chars.next()) {
		return Some(fold(Key::Char(c)));
	}
	if name == "plus" {
		return Some(Key::Char('+'));
	}
	if let Some((key, ..)) = NAMED
		.iter()
		.find(|(_, canonical, aliases, _)| *canonical == name || aliases.contains(&name))
	{
		return Some(*key);
	}
	if let Some(&(_, code, _)) = PHYSICAL.iter().find(|&&(physical, ..)| physical == name) {
		return Some(Key::Other(code));
	}
	if let Some(&(_, _, code, _)) = EDITING
		.iter()
		.find(|(canonical, aliases, ..)| *canonical == name || aliases.contains(&name))
	{
		return Some(Key::Other(code));
	}
	if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse().ok()) {
		return Code::function_key(n).map(|_| Key::F(n));
	}
	Code::ALL
		.iter()
		.copied()
		.find(|&code| code != Code::Unidentified && snake(code).eq(name.chars()))
		.map(Key::from)
}

/// The flag of `held` that modifier name `part` (lowercase) sets.
fn modifier<'a>(held: &'a mut Modifiers, part: &str) -> Option<&'a mut bool> {
	Some(match part {
		"ctrl" | "control" => &mut held.secondary,
		"alt" | "opt" | "option" => &mut held.alt,
		"shift" => &mut held.shift,
		"cmd" | "command" | "super" | "meta" => &mut held.primary,
		_ => return None,
	})
}

impl FromStr for Shortcut {
	type Err = ShortcutError;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		let s = s.trim().to_lowercase();
		// `cmd++` names the `+` key like `cmd+plus`.
		let (mods, key) = match s.strip_suffix("++") {
			Some(rest) => (rest, "+"),
			None if s == "+" => ("", "+"),
			None => s.rsplit_once('+').unwrap_or(("", s.as_str())),
		};
		let mut held = Modifiers::default();
		for part in mods.split('+').filter(|part| !part.is_empty()) {
			let flag = modifier(&mut held, part)
				.ok_or_else(|| ShortcutError::UnknownModifier(part.to_owned()))?;
			*flag = true;
		}
		if key.is_empty() {
			return Err(ShortcutError::MissingKey);
		}
		// A modifier alone is a tap of its key; after others it names none.
		let mut tapped = NONE;
		if let Some(flag) = modifier(&mut tapped, key) {
			*flag = true;
			return match held {
				NONE => Self::tap(tapped).ok_or(ShortcutError::MissingKey),
				_ => Err(ShortcutError::MissingKey),
			};
		}
		let key = parse_key(key).ok_or_else(|| ShortcutError::UnknownKey(key.to_owned()))?;
		Ok(Self { key, mods: held })
	}
}

impl fmt::Display for Shortcut {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let m = self.mods;
		for (held, name) in
			[(m.secondary, "ctrl+"), (m.alt, "alt+"), (m.shift, "shift+"), (m.primary, "cmd+")]
		{
			if held {
				f.write_str(name)?;
			}
		}
		match self.key {
			Key::Char('+') => f.write_str("plus"),
			Key::Char(c) => write!(f, "{c}"),
			Key::F(n) => write!(f, "f{n}"),
			Key::Other(code) => {
				if let Some(&(name, ..)) = PHYSICAL.iter().find(|&&(_, at, _)| at == code) {
					f.write_str(name)
				} else if let Some(&(name, ..)) = EDITING.iter().find(|&&(.., at, _)| at == code) {
					f.write_str(name)
				} else if let Some((_, name, ..)) = modifier_key(code) {
					f.write_str(name)
				} else {
					snake(code).try_for_each(|c| f.write_char(c))
				}
			},
			ref named => {
				let name = NAMED
					.iter()
					.find(|(k, ..)| k == named)
					.map_or("?", |&(_, name, ..)| name);
				f.write_str(name)
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parse(s: &str) -> Shortcut {
		s.parse().unwrap_or_else(|err| panic!("{s}: {err}"))
	}

	#[expect(clippy::fn_params_excessive_bools, reason = "one flag per modifier key")]
	const fn mods(ctrl: bool, alt: bool, shift: bool, meta: bool) -> Modifiers {
		Modifiers { shift, secondary: ctrl, alt, primary: meta, alt_right: false }
	}

	/// The chords of a press of `key` at `code` typing `unshifted` alone.
	fn chords(key: char, mods: Modifiers, code: Code, unshifted: char) -> Vec<String> {
		let physical = Physical { code, unshifted: Some(unshifted), chord: None };
		Shortcut::pressed(&KeyPress { key: Key::Char(key), mods, physical })
			.map(|s| s.to_string())
			.collect()
	}

	/// A press of the key at `code` typing `key` alone, a chord on it read
	/// as `chord` by the layout.
	fn layered(key: char, mods: Modifiers, code: Code, chord: char) -> KeyPress {
		let physical = Physical { code, unshifted: Some(key), chord: Some(chord) };
		KeyPress { key: Key::Char(key), mods, physical }
	}

	#[test]
	fn the_layouts_own_reading_of_a_chord_replaces_the_us_guess() {
		let chords = |key, mods, code, chord| {
			Shortcut::pressed(&layered(key, mods, code, chord))
				.map(|s| s.to_string())
				.collect::<Vec<_>>()
		};
		let cmd = mods(false, false, false, true);
		let ctrl = mods(true, false, false, false);
		let alt = mods(false, true, false, false);
		// The key typing `ц` (US W): ⌘W on Russian, ⌘, on a Russian layout
		// keeping Dvorak's shortcuts, which is never ⌘W too.
		assert_eq!(chords('ц', cmd, Code::KeyW, 'w'), ["cmd+key_w", "cmd+ц", "cmd+w"]);
		assert_eq!(chords('ц', cmd, Code::KeyW, ','), ["cmd+key_w", "cmd+ц", "cmd+,"]);
		assert_eq!(chords('ц', mods(false, true, true, true), Code::KeyW, ','), [
			"alt+shift+cmd+key_w",
			"alt+shift+cmd+ц",
			"alt+shift+cmd+,"
		]);
		// ⌃ and a bare ⌥ read it where the key types no Latin letter.
		assert_eq!(chords('с', ctrl, Code::KeyC, 'j'), ["ctrl+key_c", "ctrl+с", "ctrl+j"]);
		assert_eq!(chords('с', alt, Code::KeyC, 'j'), ["alt+key_c", "alt+с", "alt+j"]);
		// A key typing a Latin character that ⌘ moves is not that character:
		// `.` on Dvorak's Z under Russian letters, Dvorak – QWERTY ⌘'s `,`.
		assert_eq!(chords('.', cmd, Code::Slash, 'z'), ["cmd+slash", "cmd+z"]);
		assert_eq!(chords(',', cmd, Code::KeyW, 'w'), ["cmd+key_w", "cmd+w"]);
		// A key typing no ASCII character keeps every reading: Estonian
		// `õ`, ⌘] to the layout, and Arabic `١`, whose ⇧ types `!`.
		assert_eq!(chords('õ', cmd, Code::BracketRight, ']'), [
			"cmd+bracket_right",
			"cmd+õ",
			"cmd+]"
		]);
		let arabic_one = KeyPress {
			key:      Key::Char('!'),
			mods:     mods(false, false, true, true),
			physical: Physical { code: Code::Digit1, unshifted: Some('١'), chord: Some('1') },
		};
		let read: Vec<_> = Shortcut::pressed(&arabic_one)
			.map(|s| s.to_string())
			.collect();
		assert_eq!(read, ["shift+cmd+digit_1", "shift+cmd+!", "shift+cmd+١", "shift+cmd+1"]);
		// ⌃ and ⌥ leave Latin keys alone: Czech ⌃Z sends ^Y, and ⌥ on
		// Dvorak – QWERTY ⌘'s Z is no ⌘ chord.
		assert_eq!(chords('z', ctrl, Code::KeyZ, 'y'), ["ctrl+key_z", "ctrl+z"]);
		assert_eq!(chords('z', alt, Code::Slash, '/'), ["alt+slash", "alt+z"]);
		// A layer agreeing with the key changes nothing.
		assert_eq!(chords(',', cmd, Code::Comma, ','), ["cmd+comma", "cmd+,"]);
	}

	/// The key at US W typing `ц` alone and `,` with ⇧ and with ⌘: ⇧⌘ on it
	/// types what the layout reads the chord as, which is still its reading.
	#[test]
	fn a_chord_the_shifted_key_also_types_is_the_layouts_not_the_us_guess() {
		let press = KeyPress {
			key:      Key::Char(','),
			mods:     mods(false, false, true, true),
			physical: Physical { code: Code::KeyW, unshifted: Some('ц'), chord: Some(',') },
		};
		let read: Vec<_> = Shortcut::pressed(&press).map(|s| s.to_string()).collect();
		assert_eq!(read, ["shift+cmd+key_w", "shift+cmd+,", "shift+cmd+ц"]);
		assert_eq!(press.latin_key(), Key::Char(','));
		let recorded = Shortcut::recorded(&press).map(|s| s.to_string());
		assert_eq!(recorded.as_deref(), Some("shift+cmd+,"));
	}

	#[test]
	fn code_and_recorders_read_the_layouts_chord_too() {
		let cmd = mods(false, false, false, true);
		// ⌘C copies on the key the layout gives C, not on US C.
		assert_eq!(layered('ш', cmd, Code::KeyI, 'c').latin_key(), Key::Char('c'));
		assert_eq!(layered('с', cmd, Code::KeyC, 'j').latin_key(), Key::Char('j'));
		assert!(!layered('ц', cmd, Code::KeyW, ',').remapped());
		assert!(layered('.', cmd, Code::Slash, 'z').remapped());
		let recorded = |press: &KeyPress| Shortcut::recorded(press).map(|s| s.to_string());
		assert_eq!(recorded(&layered('ц', cmd, Code::KeyW, ',')).as_deref(), Some("cmd+,"));
		assert_eq!(recorded(&layered('.', cmd, Code::Slash, 'z')).as_deref(), Some("cmd+z"));
	}

	#[test]
	fn presses_try_the_physical_key_then_the_typed_then_the_unshifted_character() {
		let cs = mods(true, false, true, false);
		// US: ⌃⇧1 types `!` on the key typing `1`.
		assert_eq!(chords('!', cs, Code::Digit1, '1'), [
			"ctrl+shift+digit_1",
			"ctrl+shift+!",
			"ctrl+shift+1"
		]);
		// Turkish Q: ⌃⇧3 types `^` on the same key; never read as US ⇧6.
		assert_eq!(chords('^', cs, Code::Digit3, '3'), [
			"ctrl+shift+digit_3",
			"ctrl+shift+^",
			"ctrl+shift+3"
		]);
		// AZERTY: ⌘ on the key typing `&` alone.
		assert_eq!(chords('&', mods(false, false, false, true), Code::Digit1, '&'), [
			"cmd+digit_1",
			"cmd+&"
		]);
		// Letters fold; Shift stays held.
		assert_eq!(chords('T', cs, Code::KeyT, 't'), ["ctrl+shift+key_t", "ctrl+shift+t"]);
		// Either Option key; a typed space is the Space key.
		let right = Modifiers { alt_right: true, ..mods(false, true, false, false) };
		assert_eq!(chords('z', right, Code::KeyZ, 'z'), ["alt+key_z", "alt+z"]);
		let space = KeyPress::new(Key::Char(' '), mods(true, false, false, false));
		assert_eq!(Shortcut::pressed(&space).collect::<Vec<_>>(), [parse("ctrl+space")]);
	}

	#[test]
	fn non_latin_letters_also_read_as_the_us_key_after_the_layouts_own() {
		let cmd = mods(false, false, false, true);
		// Russian: ⌘ on the key typing `е` (US T), ⌘⇧ on the one typing `х`
		// (US [).
		assert_eq!(chords('е', cmd, Code::KeyT, 'е'), ["cmd+key_t", "cmd+е", "cmd+t"]);
		assert_eq!(chords('Х', mods(false, false, true, true), Code::BracketLeft, 'х'), [
			"shift+cmd+bracket_left",
			"shift+cmd+х",
			"shift+cmd+["
		]);
		// Greek ⌃⇧ on the key typing `κ` (US K), as PCs report Ctrl.
		assert_eq!(chords('Κ', mods(false, false, true, true), Code::KeyK, 'κ'), [
			"shift+cmd+key_k",
			"shift+cmd+κ",
			"shift+cmd+k"
		]);
		// Latin layouts keep their own characters: AZERTY's `a` on US Q,
		// Dvorak's `y` on US T, German `ü` on US [, Turkish `ı` on US I.
		assert_eq!(chords('a', cmd, Code::KeyQ, 'a'), ["cmd+key_q", "cmd+a"]);
		assert_eq!(chords('y', cmd, Code::KeyT, 'y'), ["cmd+key_t", "cmd+y"]);
		assert_eq!(chords('ü', cmd, Code::BracketLeft, 'ü'), ["cmd+bracket_left", "cmd+ü"]);
		assert_eq!(chords('ı', cmd, Code::KeyI, 'ı'), ["cmd+key_i", "cmd+ı"]);
		// Without a physical key there is no US reading.
		let synthesized = KeyPress::new(Key::Char('е'), cmd);
		assert_eq!(Shortcut::pressed(&synthesized).collect::<Vec<_>>(), [parse("cmd+е")]);
	}

	#[test]
	fn a_binding_spelled_in_the_layouts_letter_wins_over_the_us_reading() {
		let cmd = mods(false, false, false, true);
		let press = KeyPress {
			key:      Key::Char('е'),
			mods:     cmd,
			physical: Physical { code: Code::KeyT, unshifted: Some('е'), chord: None },
		};
		let bound = [(parse("cmd+t"), "us"), (parse("cmd+е"), "russian")];
		let first = Shortcut::pressed(&press).find_map(|chord| {
			bound
				.iter()
				.find(|(s, _)| *s == chord)
				.map(|&(_, name)| name)
		});
		assert_eq!(first, Some("russian"));
		let us_only =
			Shortcut::pressed(&press).find_map(|chord| (chord == bound[0].0).then_some("us"));
		assert_eq!(us_only, Some("us"));
	}

	#[test]
	fn latin_key_reads_non_latin_letters_as_their_us_keys() {
		let press = |key, code, unshifted| KeyPress {
			key,
			mods: mods(false, false, false, true),
			physical: Physical { code, unshifted: Some(unshifted), chord: None },
		};
		assert_eq!(press(Key::Char('с'), Code::KeyC, 'с').latin_key(), Key::Char('c'));
		assert_eq!(press(Key::Char('С'), Code::KeyC, 'с').latin_key(), Key::Char('C'));
		assert_eq!(press(Key::Char('х'), Code::BracketLeft, 'х').us_char(), Some('['));
		assert_eq!(
			press(Key::Char('q'), Code::KeyA, 'q').latin_key(),
			Key::Char('q'),
			"AZERTY Q on US A"
		);
		assert_eq!(press(Key::Char('ö'), Code::Semicolon, 'ö').us_char(), None);
		assert_eq!(press(Key::Enter, Code::Enter, 'е').latin_key(), Key::Enter);
	}

	#[test]
	fn recording_keeps_the_unshifted_character_and_taps_modifiers_released_alone() {
		let record = |key, mods, code, unshifted| {
			let physical = Physical { code, unshifted, chord: None };
			Shortcut::recorded(&KeyPress { key, mods, physical }).map(|s| s.to_string())
		};
		let cs = mods(true, false, true, false);
		// Turkish Q ⌃⇧2 types `'`: the binding names the digit, as the defaults
		// do.
		assert_eq!(
			record(Key::Char('\''), cs, Code::Digit2, Some('2')).as_deref(),
			Some("ctrl+shift+2")
		);
		assert_eq!(
			record(Key::Char('T'), cs, Code::KeyT, Some('t')).as_deref(),
			Some("ctrl+shift+t")
		);
		// Russian: the key typing `е` records as US T, which it matches on
		// every layout.
		assert_eq!(
			record(Key::Char('Е'), cs, Code::KeyT, Some('е')).as_deref(),
			Some("ctrl+shift+t")
		);
		assert_eq!(record(Key::Left, cs, Code::ArrowLeft, None).as_deref(), Some("ctrl+shift+left"));
		// ⌘ held alone (MetaLeft) names no key; released alone it taps.
		let meta = mods(false, false, false, true);
		assert_eq!(record(Key::Other(Code::MetaLeft), meta, Code::MetaLeft, None), None);
		let right = record(Key::Other(Code::MetaRight), NONE, Code::MetaRight, None);
		assert_eq!(right.as_deref(), Some("cmd"));
	}

	#[test]
	fn characters_are_the_layouts_never_a_us_reading() {
		assert_ne!(parse("cmd+plus"), parse("cmd+shift+="));
		assert_eq!(parse("cmd+plus"), parse("cmd++"));
		assert_eq!(parse("ctrl+shift+é").key, Key::Char('é'));
		// Where only ⇧ types `+`, ⇧⌘ on it is not `cmd+plus`.
		let bigger = parse("cmd+plus");
		assert!(
			!chords('+', mods(false, false, true, true), Code::Digit4, '4')
				.contains(&bigger.to_string())
		);
	}

	#[test]
	fn modifiers_must_match_exactly() {
		let pressed =
			|mods| Shortcut::pressed(&KeyPress::new(Key::Char('a'), mods)).collect::<Vec<_>>();
		assert_eq!(pressed(mods(true, false, false, true)), [parse("ctrl+cmd+a")]);
		assert!(!pressed(mods(false, false, false, false)).contains(&parse("ctrl+a")));
	}

	#[test]
	fn names_aliases_and_case_parse_to_one_shortcut_that_prints_back() {
		assert_eq!(parse("Control+Option+Return"), parse("ctrl+alt+enter"));
		assert_eq!(parse("Super+Arrow_Left"), parse("cmd+left"));
		assert_eq!(parse("F5").key, Key::F(5));
		assert_eq!(parse("cmd+Digit_1").key, Key::Other(Code::Digit1));
		assert_eq!(parse("caps_lock").key, Key::Other(Code::CapsLock));
		for s in [
			"ctrl+alt+shift+cmd+f12",
			"cmd+/",
			"shift+enter",
			"ctrl+page_down",
			"alt+-",
			"shift+cmd+=",
			"cmd+plus",
			"cmd+digit_1",
			"ctrl+minus",
			"alt+numpad_enter",
			"shift+context_menu",
		] {
			assert_eq!(parse(s).to_string(), s);
			assert_eq!(parse(&parse(s).to_string()), parse(s));
		}
	}

	#[test]
	fn bad_strings_say_what_is_wrong() {
		assert_eq!("".parse::<Shortcut>(), Err(ShortcutError::MissingKey));
		assert_eq!("ctrl+shift".parse::<Shortcut>(), Err(ShortcutError::MissingKey));
		assert_eq!(
			"hyper+a".parse::<Shortcut>(),
			Err(ShortcutError::UnknownModifier("hyper".into()))
		);
		assert_eq!("ctrl+f21".parse::<Shortcut>(), Err(ShortcutError::UnknownKey("f21".into())));
		assert_eq!(
			"ctrl+digit_x".parse::<Shortcut>(),
			Err(ShortcutError::UnknownKey("digit_x".into()))
		);
	}

	#[test]
	fn a_modifier_alone_is_a_tap_of_either_of_its_keys() {
		for s in ["ctrl", "alt", "shift", "cmd"] {
			assert_eq!(parse(s).to_string(), s);
			assert_eq!(parse(s).tapped(), parse(&format!("{s}+a")).mods.into());
		}
		assert_eq!(parse("Command"), parse("cmd"));
		assert_eq!(parse("cmd").caps(), ["⌘"]);
		// Hosts report either ⌘ key (and a PC's Ctrl) as ⌘'s role.
		let right = Shortcut { key: Key::Other(Code::MetaRight), mods: NONE };
		assert_eq!(right.tapped(), parse("cmd").tapped());
		assert_eq!(Key::Other(Code::CapsLock).modifier(), None, "Caps Lock taps nothing");
		// A modifier after others, or a chord, taps nothing; nor do several.
		assert_eq!("shift+cmd".parse::<Shortcut>(), Err(ShortcutError::MissingKey));
		assert_eq!(parse("cmd+t").tapped(), None);
		assert_eq!(Shortcut::tap(mods(false, false, true, true)), None);
	}

	#[test]
	fn keycaps_follow_macos_modifier_order() {
		assert_eq!(parse("cmd+alt+shift+b").caps(), ["⌥", "⇧", "⌘", "B"]);
		assert_eq!(parse("ctrl+shift+-").caps(), ["⌃", "⇧", "−"]);
		assert_eq!(parse("ctrl+shift+f2").caps(), ["⌃", "⇧", "F2"]);
		assert_eq!(parse("cmd+digit_1").caps(), ["⌘", "1"]);
		assert_eq!(parse("cmd+plus").caps(), ["⌘", "+"]);
		assert_eq!(parse("home").caps(), ["↖"]);
	}

	#[test]
	fn insert_is_the_help_keys_code_every_host_reports() {
		assert_eq!(parse("shift+insert"), parse("Shift+Ins"));
		assert_eq!(parse("ctrl+insert").key, Key::Other(Code::Insert));
		assert_eq!(parse("shift+insert").to_string(), "shift+insert");
		assert_eq!(parse("shift+insert").caps(), ["⇧", "Ins"]);
		let press = KeyPress {
			key:      Key::Other(Code::Insert),
			mods:     mods(false, false, true, false),
			physical: Physical { code: Code::Insert, unshifted: None, chord: None },
		};
		assert!(Shortcut::pressed(&press).any(|chord| chord == parse("shift+insert")));
	}
}
