//! Synthetic keyboard input, gestures and system drags in platform
//! vocabulary.
//!
//! Shared by the headless session and the live window's control channel:
//! Playwright key combos, what macOS's standard key bindings make of a key
//! a single-line field did not consume, the event sequences of the scenario
//! gestures (`pinch`, `rotate`, `swipe`, `force-click`, `touch`) and the
//! events of a scenario `drop`.

use stencil_platform::{
	Code, DragData, DragKinds, DragOps, DropOp, EditCommand, Event, Key, Modifiers, Pointer,
	PointerButton, PointerType, ScrollPhase, SwipeDirection, Vec2,
};

use crate::scenario::{MAX_GESTURE_STEPS, MAX_TAPS, SWIPE_TRAVEL, TouchAction};

/// A gesture's platform events in order, each with the display frames it
/// comes after the previous one (the first: after the command starts).
pub type Script = Vec<(u32, Event)>;

/// Scroll events of an interactive `swipe` (`Began` + `Changed`s).
const SWIPE_STEPS: u32 = 12;

/// The pressure a touch screen without pressure sensing reports while a
/// finger is down (DOM's default for such pointers).
const TOUCH_PRESSURE: f32 = 0.5;

/// Frames a tapping finger stays down (about 70 ms at 120 Hz).
const TAP_DOWN_FRAMES: u32 = 8;

/// Frames between a tap's lift and the next tap of a double tap (about
/// 100 ms at 120 Hz).
const TAP_GAP_FRAMES: u32 = 12;

/// A phased gesture: `Began` (`zero`), `steps` × `step`, `Ended` (`zero`),
/// one frame apart, made into events by `event`.
fn phased(
	steps: u32,
	zero: f64,
	step: impl FnOnce(f64) -> f64,
	event: impl Fn(f64, ScrollPhase) -> Event,
) -> Script {
	let steps = steps.clamp(1, MAX_GESTURE_STEPS);
	let step = step(f64::from(steps));
	let mut script = Vec::with_capacity(steps as usize + 2);
	script.push((0, event(zero, ScrollPhase::Began)));
	script.extend((0..steps).map(|_| (1, event(step, ScrollPhase::Changed))));
	script.push((1, event(zero, ScrollPhase::Ended)));
	script
}

/// A trackpad pinch at `pos` zooming by `scale` in total over `steps`
/// `Changed` magnifications (the scenario's `pinch`).
pub fn pinch(pos: Vec2, scale: f64, steps: u32) -> Script {
	phased(
		steps,
		0.0,
		|steps| scale.powf(1.0 / steps) - 1.0,
		|delta, phase| Event::Magnify { pos, delta, phase },
	)
}

/// A trackpad rotation about `pos` by `degrees` (positive clockwise) in
/// total over `steps` `Changed` events (the scenario's `rotate`).
pub fn rotate(pos: Vec2, degrees: f64, steps: u32) -> Script {
	phased(
		steps,
		0.0,
		|steps| degrees / steps,
		|degrees, phase| Event::Rotate { pos, degrees, phase },
	)
}

/// An interactive navigation swipe at `pos` (the scenario's `swipe`).
///
/// A two-finger precise scroll gesture whose fingers travel
/// [`SWIPE_TRAVEL`] of `width` (the viewport width) horizontally in
/// `direction`, then lift. With natural scrolling, fingers moving right
/// scroll toward the start: a negative `dx`.
pub fn swipe(pos: Vec2, direction: SwipeDirection, width: f64) -> Script {
	let sign = match direction {
		SwipeDirection::Left => 1.0,
		SwipeDirection::Right => -1.0,
		SwipeDirection::Up | SwipeDirection::Down => 0.0,
	};
	let step = sign * width * SWIPE_TRAVEL / f64::from(SWIPE_STEPS);
	let scroll = |dx, phase| Event::Scroll {
		pos,
		dx,
		dy: 0.0,
		precise: true,
		phase,
		momentum: ScrollPhase::None,
		mods: Modifiers::default(),
	};
	let mut script = vec![(0, scroll(step, ScrollPhase::Began))];
	script.extend((1..SWIPE_STEPS).map(|_| (1, scroll(step, ScrollPhase::Changed))));
	script.push((1, scroll(0.0, ScrollPhase::Ended)));
	script
}

/// Three fingers moving together on the trackpad over `pos`.
///
/// The scenario's `swipe up|down`: `Began`, [`SWIPE_STEPS`] `Changed` steps
/// travelling `to` of `distance` (the document's
/// [`SwipeTuning::distance`](stencil_ui::SwipeTuning::distance)) in
/// `direction`, then `Ended` unless `hold`.
pub fn finger_swipe(
	pos: Vec2,
	direction: SwipeDirection,
	to: f32,
	distance: f32,
	hold: bool,
) -> Script {
	let travel = f64::from(to * distance) / f64::from(SWIPE_STEPS);
	let (dx, dy) = match direction {
		SwipeDirection::Left => (-travel, 0.0),
		SwipeDirection::Right => (travel, 0.0),
		SwipeDirection::Up => (0.0, -travel),
		SwipeDirection::Down => (0.0, travel),
	};
	let step = |dx, dy, phase| Event::FingerSwipe { pos, dx, dy, phase };
	let mut script = vec![(0, step(0.0, 0.0, ScrollPhase::Began))];
	script.extend((0..SWIPE_STEPS).map(|_| (1, step(dx, dy, ScrollPhase::Changed))));
	if !hold {
		script.push((1, step(0.0, 0.0, ScrollPhase::Ended)));
	}
	script
}

/// A Force Touch click at `pos`: press, pressure stage 1, stage 2, back to
/// stage 1, release (the scenario's `force-click`).
pub fn force_click(pos: Vec2) -> Script {
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	let pressure = |stage| Event::Pressure { pos, stage, pressure: 0.5 };
	vec![
		(0, Event::PointerDown { pos, button, clicks: 1, pointer, mods }),
		(1, pressure(1)),
		(1, pressure(2)),
		(1, pressure(1)),
		(1, Event::PointerUp { pos, button, pointer, mods }),
	]
}

/// The fingers a scenario's `touch` commands hold down on a touch screen.
#[derive(Clone, Debug, Default)]
pub struct Touches {
	/// Each finger down and where it is, in touch-down order.
	down:    Vec<(u32, Vec2)>,
	/// The primary finger: the first one down while none were.
	primary: Option<u32>,
}

impl Touches {
	/// The events of `touch <action> <id>`.
	///
	/// # Errors
	/// `down` for a finger already down; any other action for one that is
	/// not.
	pub fn run(&mut self, id: u32, action: TouchAction) -> Result<Script, String> {
		let (button, mods) = (PointerButton::Primary, Modifiers::default());
		let held = self.down.iter().position(|(i, _)| *i == id);
		let index = || held.ok_or_else(|| stencil_i18n::tr!("scenario.touch_not_down", id = id));
		Ok(match action {
			TouchAction::Down(to) => {
				if held.is_some() {
					return Err(stencil_i18n::tr!("scenario.touch_already_down", id = id));
				}
				if self.down.is_empty() {
					self.primary = Some(id);
				}
				let pos = to;
				self.down.push((id, pos));
				let pointer = self.pointer(id, TOUCH_PRESSURE);
				vec![(0, Event::PointerDown { pos, button, clicks: 1, pointer, mods })]
			},
			TouchAction::Move { to, steps } => {
				let index = index()?;
				let (from, to, steps) = (self.down[index].1, to, steps.clamp(1, MAX_GESTURE_STEPS));
				let pointer = self.pointer(id, TOUCH_PRESSURE);
				self.down[index].1 = to;
				(1..=steps)
					.map(|i| {
						let t = f64::from(i) / f64::from(steps);
						let lerp = |a: f32, b: f32| {
							let a = f64::from(a);
							(a + (f64::from(b) - a) * t) as f32
						};
						let pos = Vec2::new(lerp(from.x, to.x), lerp(from.y, to.y));
						(1, Event::PointerMove { pos, pressed: true, pointer, mods })
					})
					.collect()
			},
			TouchAction::Up(to) => {
				let index = index()?;
				let pointer = self.pointer(id, 0.0);
				self.lift(index);
				vec![(0, Event::PointerUp { pos: to, button, pointer, mods })]
			},
			TouchAction::Cancel => {
				self.lift(index()?);
				vec![(0, Event::PointerCancel { id })]
			},
			TouchAction::Tap { at: to, taps } => {
				if held.is_some() {
					return Err(stencil_i18n::tr!("scenario.touch_already_down", id = id));
				}
				let pos = to;
				let taps = taps.clamp(1, MAX_TAPS);
				let mut script = Vec::with_capacity(taps as usize * 2);
				for clicks in 1..=taps {
					if self.down.is_empty() {
						self.primary = Some(id);
					}
					self.down.push((id, pos));
					let pointer = self.pointer(id, TOUCH_PRESSURE);
					let gap = if clicks == 1 { 0 } else { TAP_GAP_FRAMES };
					script.push((gap, Event::PointerDown { pos, button, clicks, pointer, mods }));
					let pointer = self.pointer(id, 0.0);
					self.lift(self.down.len() - 1);
					script.push((TAP_DOWN_FRAMES, Event::PointerUp { pos, button, pointer, mods }));
				}
				script
			},
		})
	}

	/// Finger `id` as a pointer with `pressure`.
	fn pointer(&self, id: u32, pressure: f32) -> Pointer {
		Pointer {
			kind: PointerType::Touch,
			id,
			pressure,
			tilt: Vec2::ZERO,
			primary: self.primary == Some(id),
			eraser: false,
			activating: false,
		}
	}

	/// Forgets finger `index`; the next finger down after the last lifts is
	/// primary again.
	fn lift(&mut self, index: usize) {
		self.down.remove(index);
		if self.down.is_empty() {
			self.primary = None;
		}
	}
}

/// The events a system drag carrying `data` sends as it enters the window
/// at `pos` and moves over it (the scenario's `drop`, before the drop);
/// the source allows `only` that operation, or any.
pub fn drag_in(pos: Vec2, data: &DragData, only: Option<DropOp>) -> [Event; 2] {
	let kinds = DragKinds {
		files: data.files.len() + data.blobs.len(),
		text:  data.text.is_some(),
		urls:  !data.urls.is_empty(),
	};
	let allowed = only.map_or(DragOps::ALL, DragOps::from);
	let mods = Modifiers::default();
	[Event::DragEnter { pos, kinds, allowed, mods }, Event::DragOver { pos, allowed, mods }]
}

/// The scenario `drop`'s error when the document rejected the drag at `pos`.
pub fn drop_rejected(pos: Vec2) -> String {
	stencil_i18n::tr!("scenario.drop_rejected", x = pos.x.to_string(), y = pos.y.to_string())
}

/// Sets the flags modifier key `code` holds in `mods` (`on`: it is down);
/// other keys change nothing. Hosts report a modifier key itself as
/// [`Key::Other`] (`flagsChanged:`).
const fn hold(mods: &mut Modifiers, code: Code, on: bool) {
	match code {
		Code::ShiftLeft => mods.shift = on,
		Code::ControlLeft => mods.secondary = on,
		Code::AltLeft => mods.alt = on,
		Code::AltRight => {
			mods.alt = on;
			mods.alt_right = on;
		},
		Code::MetaLeft => mods.primary = on,
		_ => {},
	}
}

/// `mods` with the flags of the modifier keys `held` down added, as a host
/// reports keys held through other input.
pub const fn with_held(mods: Modifiers, held: Modifiers) -> Modifiers {
	Modifiers {
		shift:     mods.shift || held.shift,
		secondary: mods.secondary || held.secondary,
		alt:       mods.alt || held.alt,
		primary:   mods.primary || held.primary,
		alt_right: mods.alt_right || held.alt_right,
	}
}

/// The [`Event::Key`] of a scenario `keydown` / `keyup` (`down`: a press).
///
/// The modifier keys `held` down by earlier ones join it: a modifier key alone
/// (`Alt`, `Shift`, …) carries its own flag as `flagsChanged:` does, held
/// on the press ([`parse_combo`]), gone on the release, and stays in `held`
/// until released, so the pointer and key events between report it as a
/// host does ([`with_held`]).
///
/// # Errors
/// The combo names no known key or modifier.
pub fn key_event(combo: &str, down: bool, held: &mut Modifiers) -> Result<Event, String> {
	let (key, mods) = self::combo(combo)?;
	let mut mods = with_held(mods, *held);
	if let Key::Other(code) = key {
		hold(&mut mods, code, down);
		hold(held, code, down);
	}
	let chars = key_text(key, mods).unwrap_or_default();
	let (code, unshifted) = key.us_physical();
	Ok(Event::Key { key, code, unshifted, chars, mods, repeat: false, down })
}

/// [`parse_combo`] with the harness's error message.
///
/// # Errors
/// The combo names no known key or modifier.
pub fn combo(combo: &str) -> Result<(Key, Modifiers), String> {
	parse_combo(combo).ok_or_else(|| stencil_i18n::tr!("scenario.unknown_key", combo = combo))
}

/// Parses a Playwright-style combo (`Meta+k`, `cmd+shift+z`, `Escape`, `F1`,
/// `[`, `Shift++`, `Alt`) into a key and modifiers.
///
/// Modifier words name the shortcut roles of [`Modifiers`], not physical
/// keys, so one script presses each platform's shortcut: `Meta` (`Cmd`) is
/// `primary`, ⌘ on Apple keyboards and Ctrl on PCs; `Ctrl` is `secondary`,
/// ⌃ on Apple keyboards and the Windows/Super key on PCs. On Windows and
/// Linux a terminal program's Ctrl+D is `Meta+d`; `Ctrl+d` presses
/// Windows+D.
///
/// `AltRight+q` holds the right Option key. A modifier key alone (`Alt`,
/// `AltRight`, `Shift`, `Control`, `Meta`) is that key, holding its own
/// flag as when pressed. Like
/// `charactersIgnoringModifiers`, a letter with Shift reports its uppercase
/// form.
pub fn parse_combo(combo: &str) -> Option<(Key, Modifiers)> {
	let (mods_part, key_name) = match combo.rsplit_once('+') {
		// `+` itself as the key (`Shift++` or `+`).
		Some((head, "")) => (head.strip_suffix('+').unwrap_or(head), "+"),
		Some((head, key)) => (head, key),
		None => ("", combo),
	};
	let mut mods = Modifiers::default();
	for part in mods_part.split('+').filter(|p| !p.is_empty()) {
		match part.to_ascii_lowercase().as_str() {
			"meta" | "cmd" | "command" | "controlormeta" => mods.primary = true,
			"ctrl" | "control" => mods.secondary = true,
			"alt" | "option" | "opt" => mods.alt = true,
			"altright" | "ralt" | "rightoption" => {
				mods.alt = true;
				mods.alt_right = true;
			},
			"shift" => mods.shift = true,
			_ => return None,
		}
	}
	let key = match key_name.to_ascii_lowercase().as_str() {
		"enter" | "return" => Key::Enter,
		"escape" | "esc" => Key::Escape,
		"tab" => Key::Tab,
		"backspace" => Key::Backspace,
		"delete" => Key::Delete,
		"arrowleft" | "left" => Key::Left,
		"arrowright" | "right" => Key::Right,
		"arrowup" | "up" => Key::Up,
		"arrowdown" | "down" => Key::Down,
		"home" => Key::Home,
		"end" => Key::End,
		"pageup" => Key::PageUp,
		"pagedown" => Key::PageDown,
		"space" | " " => Key::Space,
		"shift" => Key::Other(Code::ShiftLeft),
		"control" | "ctrl" => Key::Other(Code::ControlLeft),
		"alt" | "option" | "opt" => Key::Other(Code::AltLeft),
		"altright" | "ralt" | "rightoption" => Key::Other(Code::AltRight),
		"meta" | "cmd" | "command" => Key::Other(Code::MetaLeft),
		f if f.len() > 1
			&& let Some(n) = f.strip_prefix('f').and_then(|n| n.parse::<u8>().ok())
			&& (1..=12).contains(&n) =>
		{
			Key::F(n)
		},
		_ => {
			let mut chars = key_name.chars();
			let ch = chars.next()?;
			if chars.next().is_some() {
				return None;
			}
			if ch.is_uppercase() {
				mods.shift = true;
			}
			return Some((shifted(ch, mods), mods));
		},
	};
	if let Key::Other(code) = key {
		hold(&mut mods, code, true);
	}
	Some((key, mods))
}

/// The key a typed character presses, with Shift for uppercase letters.
pub fn typed_key(ch: char) -> (Key, Modifiers) {
	let key = match ch {
		' ' => Key::Space,
		'\n' => Key::Enter,
		'\t' => Key::Tab,
		c => Key::Char(c),
	};
	(key, Modifiers { shift: ch.is_uppercase(), ..Modifiers::default() })
}

/// `Key::Char` for `ch` as `charactersIgnoringModifiers` reports it: Shift
/// uppercases letters.
fn shifted(ch: char, mods: Modifiers) -> Key {
	if mods.shift {
		Key::Char(ch.to_uppercase().next().unwrap_or(ch))
	} else {
		Key::Char(ch.to_lowercase().next().unwrap_or(ch))
	}
}

/// The editing command macOS's standard key bindings
/// (`StandardKeyBinding.dict`) map an unconsumed key to.
pub const fn edit_command(key: Key, mods: Modifiers) -> Option<EditCommand> {
	let extend = mods.shift;
	Some(match key {
		Key::Backspace if mods.primary => EditCommand::DeleteToLineStart,
		Key::Backspace if mods.alt => EditCommand::DeleteWordBackward,
		Key::Backspace => EditCommand::DeleteBackward,
		// AppKit sends `noop:` for ⌘⌦; the macOS host reads it as this.
		Key::Delete if mods.primary => EditCommand::DeleteToLineEnd,
		Key::Delete if mods.alt => EditCommand::DeleteWordForward,
		Key::Delete => EditCommand::DeleteForward,
		Key::Left if mods.primary => EditCommand::MoveLineStart { extend },
		Key::Left if mods.alt => EditCommand::MoveWordLeft { extend },
		Key::Left => EditCommand::MoveLeft { extend },
		Key::Right if mods.primary => EditCommand::MoveLineEnd { extend },
		Key::Right if mods.alt => EditCommand::MoveWordRight { extend },
		Key::Right => EditCommand::MoveRight { extend },
		Key::Up => EditCommand::MoveUp { extend },
		Key::Down => EditCommand::MoveDown { extend },
		Key::Home if extend => EditCommand::MoveDocStart { extend },
		Key::End if extend => EditCommand::MoveDocEnd { extend },
		Key::Home => EditCommand::ScrollToStart,
		Key::End => EditCommand::ScrollToEnd,
		Key::PageUp => EditCommand::PageUp { extend },
		Key::PageDown => EditCommand::PageDown { extend },
		Key::Enter => EditCommand::InsertNewline,
		Key::Tab => EditCommand::InsertTab,
		Key::Escape => EditCommand::Cancel,
		Key::Char('a' | 'A') if mods.primary => EditCommand::SelectAll,
		Key::Char('c' | 'C') if mods.primary => EditCommand::Copy,
		Key::Char('x' | 'X') if mods.primary => EditCommand::Cut,
		Key::Char('v' | 'V') if mods.primary => EditCommand::Paste,
		Key::Char('z' | 'Z') if mods.primary && mods.shift => EditCommand::Redo,
		Key::Char('z' | 'Z') if mods.primary => EditCommand::Undo,
		_ => return None,
	})
}

/// The text a printable key inserts (none with ⌘ or ⌃ held):
/// `NSEvent.characters`.
pub fn key_text(key: Key, mods: Modifiers) -> Option<String> {
	if mods.primary || mods.secondary {
		return None;
	}
	match key {
		Key::Space => Some(" ".to_owned()),
		Key::Char(c) if mods.shift => Some(c.to_uppercase().collect()),
		Key::Char(c) => Some(c.to_string()),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn combos_parse_like_playwright() {
		let cmd = Modifiers { primary: true, ..Modifiers::default() };
		assert_eq!(parse_combo("Meta+k"), Some((Key::Char('k'), cmd)));
		let shift = Modifiers { shift: true, ..Modifiers::default() };
		assert_eq!(parse_combo("Shift++"), Some((Key::Char('+'), shift)));
		assert_eq!(parse_combo("K"), Some((Key::Char('K'), shift)));
		let redo = parse_combo("cmd+shift+z").and_then(|(k, m)| edit_command(k, m));
		assert_eq!(redo, Some(EditCommand::Redo));
		assert_eq!(parse_combo("Hyper+k"), None);
		assert_eq!(parse_combo("Escape"), Some((Key::Escape, Modifiers::default())));
	}

	#[test]
	fn home_end_and_page_keys_follow_the_mac_bindings() {
		let command = |combo| parse_combo(combo).and_then(|(k, m)| edit_command(k, m));
		assert_eq!(command("Home"), Some(EditCommand::ScrollToStart));
		assert_eq!(command("End"), Some(EditCommand::ScrollToEnd));
		assert_eq!(command("Shift+Home"), Some(EditCommand::MoveDocStart { extend: true }));
		assert_eq!(command("Shift+End"), Some(EditCommand::MoveDocEnd { extend: true }));
		assert_eq!(command("PageUp"), Some(EditCommand::PageUp { extend: false }));
		assert_eq!(command("Shift+PageDown"), Some(EditCommand::PageDown { extend: true }));
		assert_eq!(command("Meta+Delete"), Some(EditCommand::DeleteToLineEnd));
		assert_eq!(command("Meta+Backspace"), Some(EditCommand::DeleteToLineStart));
	}

	#[test]
	fn a_bare_modifier_holds_its_flag_until_released() {
		let alt = Modifiers { alt: true, ..Modifiers::default() };
		assert_eq!(parse_combo("Alt"), Some((Key::Other(Code::AltLeft), alt)));
		let shift_alt = Modifiers { shift: true, ..alt };
		assert_eq!(parse_combo("Alt+Shift"), Some((Key::Other(Code::ShiftLeft), shift_alt)));
		let release = |mods| Event::Key {
			key: Key::Other(Code::AltLeft),
			code: Code::AltLeft,
			unshifted: None,
			chars: String::new(),
			mods,
			repeat: false,
			down: false,
		};
		let mut held = Modifiers::default();
		assert_eq!(key_event("Alt", false, &mut held), Ok(release(Modifiers::default())));
		assert_eq!(
			key_event("Shift+Alt", false, &mut held),
			Ok(release(Modifiers { shift: true, ..Modifiers::default() }))
		);
	}

	#[test]
	fn a_modifier_key_down_stays_held_until_its_key_up() {
		let mods = |event: Result<Event, String>| match event {
			Ok(Event::Key { mods, .. }) => mods,
			other => panic!("not a key event: {other:?}"),
		};
		let meta = Modifiers { primary: true, ..Modifiers::default() };
		let mut held = Modifiers::default();
		assert_eq!(mods(key_event("Meta", true, &mut held)), meta);
		assert_eq!(held, meta);
		// Another key pressed meanwhile reports ⌘ with it.
		let meta_shift = Modifiers { shift: true, ..meta };
		assert_eq!(mods(key_event("Shift", true, &mut held)), meta_shift);
		assert_eq!(mods(key_event("Shift", false, &mut held)), meta);
		assert_eq!(mods(key_event("k", true, &mut held)), meta);
		// A click's own modifiers join the held ones.
		let alt = Modifiers { alt: true, ..Modifiers::default() };
		assert_eq!(with_held(alt, held), Modifiers { alt: true, ..meta });
		assert_eq!(mods(key_event("Meta", false, &mut held)), Modifiers::default());
		assert_eq!(held, Modifiers::default());
	}

	/// The pointer of a touch script's only event.
	fn touch_pointer(script: &Script) -> Pointer {
		match script.as_slice() {
			[(_, Event::PointerDown { pointer, .. } | Event::PointerUp { pointer, .. })] => *pointer,
			other => panic!("not one press or release: {other:?}"),
		}
	}

	#[test]
	fn the_first_finger_down_stays_primary_until_all_lift() {
		let mut touches = Touches::default();
		let first = touches
			.run(4, TouchAction::Down(Vec2::new(1.0, 1.0)))
			.unwrap();
		assert!(touch_pointer(&first).primary);
		assert_eq!(touch_pointer(&first).kind, PointerType::Touch);
		let second = touches
			.run(9, TouchAction::Down(Vec2::new(5.0, 5.0)))
			.unwrap();
		assert!(!touch_pointer(&second).primary);
		// The primary lifting does not promote the other finger.
		assert!(
			touch_pointer(
				&touches
					.run(4, TouchAction::Up(Vec2::new(1.0, 1.0)))
					.unwrap()
			)
			.primary
		);
		let third = touches
			.run(2, TouchAction::Down(Vec2::new(3.0, 3.0)))
			.unwrap();
		assert!(!touch_pointer(&third).primary);
		assert_eq!(touches.run(9, TouchAction::Cancel).unwrap(), vec![(0, Event::PointerCancel {
			id: 9,
		})]);
		touches
			.run(2, TouchAction::Up(Vec2::new(3.0, 3.0)))
			.unwrap();
		// All lifted: the next finger down is primary again.
		assert!(
			touch_pointer(
				&touches
					.run(9, TouchAction::Down(Vec2::new(0.0, 0.0)))
					.unwrap()
			)
			.primary
		);
		assert_eq!(
			touches
				.run(9, TouchAction::Down(Vec2::new(0.0, 0.0)))
				.unwrap_err(),
			"touch: 9 is already down"
		);
		assert_eq!(touches.run(3, TouchAction::Cancel).unwrap_err(), "touch: 3 is not down");
	}

	#[test]
	fn a_double_tap_counts_its_taps_as_a_finger_does() {
		let mut touches = Touches::default();
		let tap = TouchAction::Tap { at: Vec2::new(4.0, 6.0), taps: 2 };
		let script = touches.run(1, tap).unwrap();
		let seen: Vec<_> = script
			.iter()
			.map(|(frames, event)| match event {
				Event::PointerDown { clicks, pointer, .. } => {
					assert_eq!((pointer.kind, pointer.primary), (PointerType::Touch, true));
					(*frames, "down", *clicks)
				},
				Event::PointerUp { pointer, .. } => {
					assert_eq!(pointer.pressure, 0.0);
					(*frames, "up", 0)
				},
				other => panic!("not a tap: {other:?}"),
			})
			.collect();
		assert_eq!(seen, [
			(0, "down", 1),
			(TAP_DOWN_FRAMES, "up", 0),
			(TAP_GAP_FRAMES, "down", 2),
			(TAP_DOWN_FRAMES, "up", 0)
		]);
		// The finger is up again: it may go down, and a held one can't tap.
		touches
			.run(1, TouchAction::Down(Vec2::new(0.0, 0.0)))
			.unwrap();
		assert_eq!(touches.run(1, tap).unwrap_err(), "touch: 1 is already down");
	}

	#[test]
	fn touch_moves_interpolate_from_the_finger_one_frame_apart() {
		let mut touches = Touches::default();
		touches
			.run(1, TouchAction::Down(Vec2::new(0.0, 10.0)))
			.unwrap();
		let moves = touches
			.run(1, TouchAction::Move { to: Vec2::new(30.0, 40.0), steps: 3 })
			.unwrap();
		let points: Vec<_> = moves
			.iter()
			.map(|(frames, event)| match event {
				Event::PointerMove { pos, pressed: true, pointer, .. } if pointer.id == 1 => {
					(*frames, pos.x, pos.y)
				},
				other => panic!("not a touch move: {other:?}"),
			})
			.collect();
		assert_eq!(points, [(1, 10.0, 20.0), (1, 20.0, 30.0), (1, 30.0, 40.0)]);
		// The next move starts where this one ended.
		let next = touches
			.run(1, TouchAction::Move { to: Vec2::new(30.0, 50.0), steps: 1 })
			.unwrap();
		assert!(matches!(next[..], [(1, Event::PointerMove { pos: Vec2 { x: 30.0, y: 50.0 }, .. })]));
	}

	#[test]
	fn pinch_steps_multiply_to_the_scale_between_began_and_ended() {
		let script = pinch(Vec2::default(), 2.0, 4);
		let phases: Vec<_> = script
			.iter()
			.map(|(_, e)| match e {
				Event::Magnify { phase, .. } => *phase,
				other => panic!("not a magnify: {other:?}"),
			})
			.collect();
		assert_eq!(phases, [
			ScrollPhase::Began,
			ScrollPhase::Changed,
			ScrollPhase::Changed,
			ScrollPhase::Changed,
			ScrollPhase::Changed,
			ScrollPhase::Ended
		]);
		let total: f64 = script
			.iter()
			.map(|(_, e)| match e {
				Event::Magnify { delta, .. } => 1.0 + delta,
				_ => 1.0,
			})
			.product();
		assert!((total - 2.0).abs() < 1e-9, "{total}");
	}

	#[test]
	fn a_rightward_swipe_scrolls_back_by_most_of_the_width() {
		let script = swipe(Vec2::default(), SwipeDirection::Right, 1000.0);
		let dx: f64 = script
			.iter()
			.map(|(_, e)| match e {
				Event::Scroll { dx, dy: 0.0, precise: true, .. } => *dx,
				other => panic!("not a precise horizontal scroll: {other:?}"),
			})
			.sum();
		assert!((dx + 600.0).abs() < 1e-9, "{dx}");
		assert!(matches!(script.first(), Some((0, Event::Scroll { phase: ScrollPhase::Began, .. }))));
		assert!(matches!(script.last(), Some((1, Event::Scroll { phase: ScrollPhase::Ended, .. }))));
	}

	#[test]
	fn default_gesture_and_tap_counts_keep_exact_scripts() {
		let pinch_script = pinch(Vec2::ZERO, 2.0, crate::scenario::GESTURE_STEPS);
		assert_eq!(pinch_script.len(), crate::scenario::GESTURE_STEPS as usize + 2);
		let mut touches = Touches::default();
		let tap_script = touches
			.run(1, TouchAction::Tap { at: Vec2::new(4.0, 6.0), taps: 1 })
			.unwrap();
		assert_eq!(tap_script.len(), 2);
		assert!(matches!(tap_script.as_slice(), [
			(0, Event::PointerDown { clicks: 1, .. }),
			(TAP_DOWN_FRAMES, Event::PointerUp { .. })
		]));
	}

	#[test]
	fn synth_clamps_excessive_steps_and_taps_while_preserving_totals() {
		let pinch_script = pinch(Vec2::ZERO, 2.0, MAX_GESTURE_STEPS + 1);
		assert_eq!(pinch_script.len(), MAX_GESTURE_STEPS as usize + 2);
		let total_scale: f64 = pinch_script
			.iter()
			.map(|(_, e)| match e {
				Event::Magnify { delta, .. } => 1.0 + delta,
				_ => 1.0,
			})
			.product();
		assert!((total_scale - 2.0).abs() < 1e-6, "{total_scale}");

		let rotate_script = rotate(Vec2::ZERO, 90.0, MAX_GESTURE_STEPS + 1);
		assert_eq!(rotate_script.len(), MAX_GESTURE_STEPS as usize + 2);
		let total_degrees: f64 = rotate_script
			.iter()
			.map(|(_, e)| match e {
				Event::Rotate { degrees, .. } => *degrees,
				_ => 0.0,
			})
			.sum();
		assert!((total_degrees - 90.0).abs() < 1e-6, "{total_degrees}");

		let mut touches = Touches::default();
		touches
			.run(1, TouchAction::Down(Vec2::new(0.0, 0.0)))
			.unwrap();
		let target = Vec2::new(40.0, 60.0);
		let moves = touches
			.run(1, TouchAction::Move { to: target, steps: MAX_GESTURE_STEPS + 1 })
			.unwrap();
		assert_eq!(moves.len(), MAX_GESTURE_STEPS as usize);
		assert!(matches!(moves.last(), Some((1, Event::PointerMove { pos, .. })) if *pos == target));
		touches.run(1, TouchAction::Up(target)).unwrap();

		let taps = touches
			.run(1, TouchAction::Tap { at: Vec2::new(5.0, 6.0), taps: MAX_TAPS + 1 })
			.unwrap();
		assert_eq!(taps.len(), MAX_TAPS as usize * 2);
		assert!(matches!(
			taps[taps.len() - 2],
			(TAP_GAP_FRAMES, Event::PointerDown { clicks, .. }) if clicks == MAX_TAPS
		));
	}
}
