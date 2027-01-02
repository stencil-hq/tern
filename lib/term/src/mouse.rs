//! Mouse and focus reporting: the bytes sent to the child when the pointer
//! moves, a button is pressed or released, or the window gains or loses focus.
//!
//! The embedder owns the pointer: it knows which buttons are held, where the
//! pointer is in pixels and in cells, and when the pointer leaves the window.
//! It calls [`encode_mouse`] for every pointer event whose reporting the child
//! asked for; which events those are is documented on that function.

use std::io::Write as _;

use crate::mods::Mods;

/// CSI, the introducer of every sequence this module emits.
const CSI: &[u8] = b"\x1b[";

/// `Cb` bit set while Shift is held.
const SHIFT: u32 = 4;
/// `Cb` bit set while Alt is held.
const ALT: u32 = 8;
/// `Cb` bit set while Ctrl is held.
const CTRL: u32 = 16;
/// `Cb` bit set for a motion event.
const MOTION: u32 = 32;
/// `Cb` value a motion event carries when no button is held.
const NO_BUTTON: u32 = 3;
/// `Cb` value a release carries in the legacy and UTF-8 encodings.
const RELEASE_3: u32 = 3;
/// Highest 1-based coordinate the legacy encoding can express (single byte).
const LEGACY_LIMIT: u32 = 223;
/// `Cb` of a pointer-leave report, which is only sent in the SGR-pixel
/// encoding: `LEAVE | MOTION`.
const LEAVE: u32 = 256 | MOTION;

/// A mouse button, as the embedder identifies it.
///
/// Wheel and extra buttons are reported as presses only: a wheel notch or an
/// extra-button press is a single event with no matching release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
	/// Primary (left) button.
	Left,
	/// Middle button.
	Middle,
	/// Secondary (right) button.
	Right,
	/// Wheel scrolled up.
	WheelUp,
	/// Wheel scrolled down.
	WheelDown,
	/// Wheel scrolled left.
	WheelLeft,
	/// Wheel scrolled right.
	WheelRight,
	/// Eighth button (usually "back").
	Button8,
	/// Ninth button (usually "forward").
	Button9,
	/// Tenth button.
	Button10,
	/// Eleventh button.
	Button11,
}

impl MouseButton {
	/// The `Cb` value for this button before modifiers: 0–2 for the three real
	/// buttons, 64–67 for the wheel, 128–131 for the four extra buttons.
	const fn encoded(self) -> u32 {
		match self {
			Self::Left => 0,
			Self::Middle => 1,
			Self::Right => 2,
			Self::WheelUp => 64,
			Self::WheelDown => 65,
			Self::WheelLeft => 66,
			Self::WheelRight => 67,
			Self::Button8 => 128,
			Self::Button9 => 129,
			Self::Button10 => 130,
			Self::Button11 => 131,
		}
	}
}

/// What happened to the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseAction {
	/// A button was pressed, or the wheel was turned (the embedder reports a
	/// wheel notch as a press).
	Press,
	/// A button was released.
	Release,
	/// The pointer moved; [`MouseEvent::button`] is the button held during the
	/// movement, or `None` when none is.
	Motion,
}

/// One pointer event to report to the child.
///
/// Coordinates are supplied twice: `col`/`row` are the 0-based cell under the
/// pointer (used by every encoding but SGR-pixel), and `x`/`y` are pixels from
/// the text area's top-left (used by SGR-pixel only). Wheel events keep the
/// current cell under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MouseEvent {
	/// What happened.
	pub action: MouseAction,
	/// The button pressed or released, or the button held during motion.
	/// `None` means a motion with no button held.
	pub button: Option<MouseButton>,
	/// Modifiers held during the event. Only Shift, Alt and Ctrl are
	/// reported; Super, Hyper, Meta, Caps Lock and Num Lock are ignored.
	pub mods:   Mods,
	/// 0-based column of the cell under the pointer.
	pub col:    u16,
	/// 0-based row of the cell under the pointer.
	pub row:    u16,
	/// Horizontal pixel offset from the text area's left edge; a captured
	/// pointer ([`Screen::pointer_capture`](crate::Screen::pointer_capture))
	/// goes past either edge.
	pub x:      i32,
	/// Vertical pixel offset from the text area's top edge, as `x`.
	pub y:      i32,
}

/// Which pointer events the child asked for (DECSET 1000/1002/1003).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MouseTracking {
	/// No tracking mode is set: nothing is reported.
	Off,
	/// 1000: press and release, including the wheel.
	Normal,
	/// 1002: as `Normal`, plus motion while a button is held.
	Button,
	/// 1003: as `Normal`, plus all motion.
	Any,
}

impl MouseTracking {
	/// Whether an event of `action` with a button present or not is reported
	/// in this mode.
	const fn reports(self, action: MouseAction, button_held: bool) -> bool {
		match self {
			Self::Off => false,
			Self::Normal => !matches!(action, MouseAction::Motion),
			Self::Button => button_held || !matches!(action, MouseAction::Motion),
			Self::Any => true,
		}
	}
}

/// How the child asked for events to be encoded (DECSET 1005/1006/1015/1016).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MouseEncoding {
	/// No encoding mode set: `CSI M` plus three bytes, coordinates limited to
	/// 223 and releases reported as button 3.
	Legacy,
	/// 1005: as `Legacy`, but coordinates (and only coordinates) are UTF-8
	/// encoded.
	Utf8,
	/// 1006: `CSI < Cb ; x ; y M` (press, motion) or `m` (release), with
	/// 1-based cell coordinates.
	Sgr,
	/// 1015: `CSI Cb+32 ; x ; y M` with 1-based cell coordinates.
	Urxvt,
	/// 1016: as `Sgr`, but `x` and `y` are pixel offsets and are sent as is
	/// (not shifted to 1-based).
	SgrPixel,
}

impl MouseEncoding {
	/// Whether a release is reported as button 3. True for the legacy and
	/// UTF-8 encodings; SGR, URXVT and SGR-pixel report the released button
	/// instead.
	const fn release_is_three(self) -> bool {
		matches!(self, Self::Legacy | Self::Utf8)
	}
}

/// The bytes to send for `event`, or `None` when the tracking mode does not
/// report it.
///
/// The caller must filter further before calling this:
///
/// * Motion is only reported when the cell under the pointer changed, except in
///   the SGR-pixel encoding, where every motion is reported (the pixel position
///   is meaningful even within one cell).
/// * Motion is never reported while the pointer is outside the text area.
/// * Presses and releases are reported wherever the pointer is, including
///   outside the text area only if the caller clamps the cell it passes in
///   (kitty clamps a drag to the window edge).
/// * Wheel notches are presses of `WheelUp`/`WheelDown`/`WheelLeft`/
///   `WheelRight`; they have no release, and turning the wheel once may be
///   reported as several presses.
/// * In the legacy encoding, an event whose 1-based coordinate exceeds 223 is
///   silently dropped; this function returns `None` for it. The UTF-8 encoding
///   has no such limit: kitty encodes any coordinate it is given, so the 2015
///   limit of xterm's UTF-8 mode (the largest coordinate that fits in two UTF-8
///   bytes) does not apply to kitty, and coordinates past it are sent as
///   three-byte sequences that xterm-style parsers cannot read.
#[must_use]
pub(crate) fn encode_mouse(
	event: &MouseEvent,
	tracking: MouseTracking,
	encoding: MouseEncoding,
) -> Option<Vec<u8>> {
	if !tracking.reports(event.action, event.button.is_some()) {
		return None;
	}
	let mut cb = match event.action {
		MouseAction::Motion => MOTION | event.button.map_or(NO_BUTTON, MouseButton::encoded),
		MouseAction::Press | MouseAction::Release => {
			let code = event.button?.encoded();
			if event.action == MouseAction::Release && encoding.release_is_three() {
				RELEASE_3
			} else {
				code
			}
		},
	};
	if event.mods.contains(Mods::SHIFT) {
		cb |= SHIFT;
	}
	if event.mods.contains(Mods::ALT) {
		cb |= ALT;
	}
	if event.mods.contains(Mods::CTRL) {
		cb |= CTRL;
	}
	let mut out = Vec::with_capacity(16);
	out.extend_from_slice(CSI);
	match encoding {
		MouseEncoding::Legacy => {
			let x = u32::from(event.col) + 1;
			let y = u32::from(event.row) + 1;
			if x > LEGACY_LIMIT || y > LEGACY_LIMIT {
				return None;
			}
			out.push(b'M');
			out.push((cb + 32) as u8);
			out.push((x + 32) as u8);
			out.push((y + 32) as u8);
		},
		MouseEncoding::Utf8 => {
			out.push(b'M');
			out.push((cb + 32) as u8);
			push_utf8(&mut out, u32::from(event.col) + 33);
			push_utf8(&mut out, u32::from(event.row) + 33);
		},
		MouseEncoding::Sgr => {
			let x = i32::from(event.col) + 1;
			let y = i32::from(event.row) + 1;
			push_sgr(&mut out, cb, x, y, event.action);
		},
		MouseEncoding::SgrPixel => push_sgr(&mut out, cb, event.x, event.y, event.action),
		MouseEncoding::Urxvt => {
			let x = u32::from(event.col) + 1;
			let y = u32::from(event.row) + 1;
			let _ = write!(out, "{};{x};{y}M", cb + 32);
		},
	}
	Some(out)
}

/// The bytes of a pointer-leave report, or `None` when `encoding` is not
/// SGR-pixel: only mode 1016 reports the pointer leaving the window, as
/// `CSI < 288 ; x ; y M` with pixel coordinates. `x`/`y` are the last known
/// pixel position in the text area.
#[must_use]
pub(crate) fn encode_mouse_leave(
	mods: Mods,
	x: i32,
	y: i32,
	encoding: MouseEncoding,
) -> Option<Vec<u8>> {
	if encoding != MouseEncoding::SgrPixel {
		return None;
	}
	let mut cb = LEAVE;
	if mods.contains(Mods::SHIFT) {
		cb |= SHIFT;
	}
	if mods.contains(Mods::ALT) {
		cb |= ALT;
	}
	if mods.contains(Mods::CTRL) {
		cb |= CTRL;
	}
	let mut out = Vec::with_capacity(16);
	out.extend_from_slice(CSI);
	push_sgr(&mut out, cb, x, y, MouseAction::Motion);
	Some(out)
}

/// Appends the SGR and SGR-pixel body: `< Cb ; x ; y M`, with `m` instead of
/// `M` for a release.
fn push_sgr(out: &mut Vec<u8>, cb: u32, x: i32, y: i32, action: MouseAction) {
	out.push(b'<');
	out.extend_from_slice(cb.format_into(&mut std::fmt::NumBuffer::new()).as_bytes());
	let mut buf = std::fmt::NumBuffer::new();
	out.push(b';');
	out.extend_from_slice(x.format_into(&mut buf).as_bytes());
	out.push(b';');
	out.extend_from_slice(y.format_into(&mut buf).as_bytes());
	out.push(if action == MouseAction::Release {
		b'm'
	} else {
		b'M'
	});
}

/// Appends `ch` as UTF-8, one to four bytes. Values outside the Unicode range
/// append nothing, as kitty's encoder does; cell coordinates are far below
/// that, so in practice one to three bytes are written.
fn push_utf8(out: &mut Vec<u8>, ch: u32) {
	if ch < 0x80 {
		out.push(ch as u8);
	} else if ch < 0x800 {
		out.push(((ch >> 6) | 0xc0) as u8);
		out.push(((ch & 0x3f) | 0x80) as u8);
	} else if ch < 0x1_0000 {
		out.push(((ch >> 12) | 0xe0) as u8);
		out.push((((ch >> 6) & 0x3f) | 0x80) as u8);
		out.push(((ch & 0x3f) | 0x80) as u8);
	} else if ch < 0x11_0000 {
		out.push(((ch >> 18) | 0xf0) as u8);
		out.push((((ch >> 12) & 0x3f) | 0x80) as u8);
		out.push((((ch >> 6) & 0x3f) | 0x80) as u8);
		out.push(((ch & 0x3f) | 0x80) as u8);
	}
}

/// The focus report for mode 1004: `CSI I` when the window gains focus,
/// `CSI O` when it loses it. The caller must only send it while focus
/// tracking is enabled.
#[must_use]
pub(crate) const fn encode_focus(focused: bool) -> &'static [u8] {
	if focused { b"\x1b[I" } else { b"\x1b[O" }
}

#[cfg(test)]
mod tests {
	use super::*;

	/// An event with no modifiers at cell (0, 0) and pixel (0, 0).
	fn ev(action: MouseAction, button: Option<MouseButton>) -> MouseEvent {
		MouseEvent { action, button, mods: Mods::EMPTY, col: 0, row: 0, x: 0, y: 0 }
	}

	/// Encode at cell (col, row) with no modifiers, expecting a report.
	fn at(
		action: MouseAction,
		button: Option<MouseButton>,
		col: u16,
		row: u16,
		encoding: MouseEncoding,
	) -> Vec<u8> {
		let mut event = ev(action, button);
		event.col = col;
		event.row = row;
		encode_mouse(&event, MouseTracking::Any, encoding).expect("reported")
	}

	#[test]
	fn tracking_modes_filter_events() {
		let press = ev(MouseAction::Press, Some(MouseButton::Left));
		let release = ev(MouseAction::Release, Some(MouseButton::Left));
		let drag = ev(MouseAction::Motion, Some(MouseButton::Left));
		let plain = ev(MouseAction::Motion, None);
		let wheel = ev(MouseAction::Press, Some(MouseButton::WheelUp));
		for encoding in [
			MouseEncoding::Legacy,
			MouseEncoding::Sgr,
			MouseEncoding::Urxvt,
			MouseEncoding::Utf8,
			MouseEncoding::SgrPixel,
		] {
			for event in [&press, &release, &drag, &plain, &wheel] {
				assert_eq!(encode_mouse(event, MouseTracking::Off, encoding), None);
			}
			assert!(encode_mouse(&press, MouseTracking::Normal, encoding).is_some());
			assert!(encode_mouse(&release, MouseTracking::Normal, encoding).is_some());
			assert!(encode_mouse(&wheel, MouseTracking::Normal, encoding).is_some());
			assert_eq!(encode_mouse(&drag, MouseTracking::Normal, encoding), None);
			assert_eq!(encode_mouse(&plain, MouseTracking::Normal, encoding), None);

			assert!(encode_mouse(&drag, MouseTracking::Button, encoding).is_some());
			assert_eq!(encode_mouse(&plain, MouseTracking::Button, encoding), None);
			assert!(encode_mouse(&press, MouseTracking::Button, encoding).is_some());

			assert!(encode_mouse(&plain, MouseTracking::Any, encoding).is_some());
			assert!(encode_mouse(&drag, MouseTracking::Any, encoding).is_some());
		}
	}

	#[test]
	fn press_or_release_without_a_button_is_not_reported() {
		for action in [MouseAction::Press, MouseAction::Release] {
			for encoding in [
				MouseEncoding::Legacy,
				MouseEncoding::Sgr,
				MouseEncoding::Urxvt,
				MouseEncoding::Utf8,
				MouseEncoding::SgrPixel,
			] {
				assert_eq!(encode_mouse(&ev(action, None), MouseTracking::Any, encoding), None);
			}
		}
	}

	#[test]
	fn legacy_buttons() {
		let enc = MouseEncoding::Legacy;
		// Left: Cb 0 -> 32, Middle: 1 -> 33, Right: 2 -> 34.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Left), 0, 0, enc), b"\x1b[M !!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Middle), 0, 0, enc), b"\x1b[M!!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Right), 0, 0, enc), b"\x1b[M\"!!");
		// Wheel: 64..67 -> 96..99.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelUp), 0, 0, enc), b"\x1b[M`!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelDown), 0, 0, enc), b"\x1b[Ma!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelLeft), 0, 0, enc), b"\x1b[Mb!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelRight), 0, 0, enc), b"\x1b[Mc!!");
		// Extras: 128..131 -> 160..163.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button8), 0, 0, enc), b"\x1b[M\xa0!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button9), 0, 0, enc), b"\x1b[M\xa1!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button10), 0, 0, enc), b"\x1b[M\xa2!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button11), 0, 0, enc), b"\x1b[M\xa3!!");
	}

	#[test]
	fn legacy_release_and_motion() {
		let enc = MouseEncoding::Legacy;
		// A release is reported as button 3 no matter which button it was.
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Left), 0, 0, enc), b"\x1b[M#!!");
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Right), 0, 0, enc), b"\x1b[M#!!");
		// Motion: button code | 32, plus 32 once more for the byte itself.
		assert_eq!(at(MouseAction::Motion, Some(MouseButton::Left), 0, 0, enc), b"\x1b[M@!!");
		assert_eq!(at(MouseAction::Motion, Some(MouseButton::Middle), 0, 0, enc), b"\x1b[MA!!");
		assert_eq!(at(MouseAction::Motion, None, 0, 0, enc), b"\x1b[MC!!");
	}

	#[test]
	fn legacy_modifier_bits() {
		let enc = MouseEncoding::Legacy;
		let with = |mods: Mods| {
			let mut event = ev(MouseAction::Press, Some(MouseButton::Left));
			event.mods = mods;
			encode_mouse(&event, MouseTracking::Any, enc).expect("reported")
		};
		// Shift 4 -> '$', Alt 8 -> '(', Ctrl 16 -> '0', all three 28 -> '<'.
		assert_eq!(with(Mods::SHIFT), b"\x1b[M$!!");
		assert_eq!(with(Mods::ALT), b"\x1b[M(!!");
		assert_eq!(with(Mods::CTRL), b"\x1b[M0!!");
		assert_eq!(with(Mods::SHIFT | Mods::ALT | Mods::CTRL), b"\x1b[M<!!");
		// Modifiers kitty never reports in Cb.
		for ignored in [Mods::SUPER, Mods::HYPER, Mods::META, Mods::CAPS_LOCK, Mods::NUM_LOCK] {
			assert_eq!(with(ignored), b"\x1b[M !!");
			assert_eq!(with(ignored | Mods::SHIFT), b"\x1b[M$!!");
		}
	}

	#[test]
	fn legacy_coordinate_limit() {
		let enc = MouseEncoding::Legacy;
		let big = |col, row| {
			let mut event = ev(MouseAction::Press, Some(MouseButton::Left));
			event.col = col;
			event.row = row;
			encode_mouse(&event, MouseTracking::Any, enc)
		};
		// 1-based coordinates 223 (single byte 255) are the last ones sent.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Left), 222, 0, enc), b"\x1b[M \xff!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Left), 0, 222, enc), b"\x1b[M !\xff");
		assert_eq!(big(223, 0), None);
		assert_eq!(big(0, 223), None);
		assert_eq!(big(u16::MAX, u16::MAX), None);
	}
	#[test]
	fn sgr_press_release_motion() {
		let enc = MouseEncoding::Sgr;
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Left), 0, 0, enc), b"\x1b[<0;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Middle), 0, 0, enc), b"\x1b[<1;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Right), 0, 0, enc), b"\x1b[<2;1;1M");
		// A release names the button and switches the terminator to 'm'.
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Left), 0, 0, enc), b"\x1b[<0;1;1m");
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Middle), 0, 0, enc), b"\x1b[<1;1;1m");
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Right), 0, 0, enc), b"\x1b[<2;1;1m");
		// Motion sets 32.
		assert_eq!(at(MouseAction::Motion, Some(MouseButton::Left), 0, 0, enc), b"\x1b[<32;1;1M");
		assert_eq!(at(MouseAction::Motion, Some(MouseButton::Right), 0, 0, enc), b"\x1b[<34;1;1M");
		assert_eq!(at(MouseAction::Motion, None, 0, 0, enc), b"\x1b[<35;1;1M");
		// Wheel and extra buttons.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelUp), 0, 0, enc), b"\x1b[<64;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelDown), 0, 0, enc), b"\x1b[<65;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelLeft), 0, 0, enc), b"\x1b[<66;1;1M");
		assert_eq!(
			at(MouseAction::Press, Some(MouseButton::WheelRight), 0, 0, enc),
			b"\x1b[<67;1;1M"
		);
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button8), 0, 0, enc), b"\x1b[<128;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button9), 0, 0, enc), b"\x1b[<129;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button10), 0, 0, enc), b"\x1b[<130;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button11), 0, 0, enc), b"\x1b[<131;1;1M");
		// Large cell coordinates are no problem.
		assert_eq!(
			at(MouseAction::Press, Some(MouseButton::Left), 10_000, 999, enc),
			b"\x1b[<0;10001;1000M"
		);
	}

	#[test]
	fn sgr_modifiers_and_release_terminator() {
		let enc = MouseEncoding::Sgr;
		let mut event = ev(MouseAction::Release, Some(MouseButton::Left));
		event.mods = Mods::SHIFT | Mods::ALT | Mods::CTRL;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<28;1;1m".to_vec()));
		event.action = MouseAction::Motion;
		event.button = Some(MouseButton::Left);
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<60;1;1M".to_vec()));
		event.button = None;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<63;1;1M".to_vec()));
	}

	#[test]
	fn sgr_pixel_uses_pixels() {
		let enc = MouseEncoding::SgrPixel;
		let mut event = ev(MouseAction::Press, Some(MouseButton::Left));
		event.x = 5;
		event.y = 7;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<0;5;7M".to_vec()));
		event.action = MouseAction::Release;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<0;5;7m".to_vec()));
		event.action = MouseAction::Motion;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<32;5;7M".to_vec()));
		event.button = None;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<35;5;7M".to_vec()));
		// Pixels are 0-based, so the origin is 0, not 1.
		let mut origin = ev(MouseAction::Press, Some(MouseButton::Left));
		origin.x = 0;
		origin.y = 0;
		assert_eq!(encode_mouse(&origin, MouseTracking::Any, enc), Some(b"\x1b[<0;0;0M".to_vec()));
	}

	#[test]
	fn urxvt_encoding() {
		let enc = MouseEncoding::Urxvt;
		// Cb is shifted by 32 and always terminated by 'M'.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Left), 0, 0, enc), b"\x1b[32;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Middle), 0, 0, enc), b"\x1b[33;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Right), 0, 0, enc), b"\x1b[34;1;1M");
		// A release keeps the button number (unlike legacy and UTF-8).
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Right), 0, 0, enc), b"\x1b[34;1;1M");
		// Motion with and without a button.
		assert_eq!(at(MouseAction::Motion, Some(MouseButton::Left), 0, 0, enc), b"\x1b[64;1;1M");
		assert_eq!(at(MouseAction::Motion, None, 0, 0, enc), b"\x1b[67;1;1M");
		// Wheel up 64 -> 96; extra button 128 -> 160.
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelUp), 0, 0, enc), b"\x1b[96;1;1M");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button11), 0, 0, enc), b"\x1b[163;1;1M");
		let mut event = ev(MouseAction::Press, Some(MouseButton::Left));
		event.mods = Mods::SHIFT;
		event.col = 224;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[36;225;1M".to_vec()));
	}

	#[test]
	fn utf8_small_coordinates_match_legacy() {
		let enc = MouseEncoding::Utf8;
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Left), 0, 0, enc), b"\x1b[M !!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::WheelUp), 0, 0, enc), b"\x1b[M`!!");
		assert_eq!(at(MouseAction::Press, Some(MouseButton::Button8), 0, 0, enc), b"\x1b[M\xa0!!");
		// Releases are button 3, like legacy.
		assert_eq!(at(MouseAction::Release, Some(MouseButton::Left), 0, 0, enc), b"\x1b[M#!!");
		assert_eq!(at(MouseAction::Motion, None, 0, 0, enc), b"\x1b[MC!!");
	}

	#[test]
	fn utf8_coordinates_are_encoded() {
		let enc = MouseEncoding::Utf8;
		let press =
			|col: u16, row: u16| at(MouseAction::Press, Some(MouseButton::Left), col, row, enc);
		// col 95 -> x 96 -> x+32 = 128, just past ASCII: two bytes.
		assert_eq!(press(95, 0), b"\x1b[M \xc2\x80!");
		// The largest coordinate that fits in two UTF-8 bytes is x = 2015
		// (value 2047): col 2014.
		assert_eq!(press(2014, 0), b"\x1b[M \xdf\xbf!");
		// Kitty keeps going: 2016 (value 2048) becomes three bytes, which
		// xterm-style parsers cannot read.
		assert_eq!(press(2015, 0), b"\x1b[M \xe0\xa0\x80!");
		assert_eq!(press(0, 2015), b"\x1b[M !\xe0\xa0\x80");
		// A four-byte coordinate is only reachable beyond a u16 cell index and
		// cannot happen; the encoder still handles it.
	}

	#[test]
	fn utf8_push_edge_cases() {
		let mut out = Vec::new();
		push_utf8(&mut out, 0);
		push_utf8(&mut out, 0x7f);
		push_utf8(&mut out, 0x80);
		push_utf8(&mut out, 0x7ff);
		push_utf8(&mut out, 0x800);
		push_utf8(&mut out, 0xffff);
		push_utf8(&mut out, 0x1_0000);
		push_utf8(&mut out, 0x10_ffff);
		push_utf8(&mut out, 0x11_0000);
		assert_eq!(
			out,
			b"\x00\x7f\xc2\x80\xdf\xbf\xe0\xa0\x80\xef\xbf\xbf\xf0\x90\x80\x80\xf4\x8f\xbf\xbf"
		);
	}

	#[test]
	fn leave_is_sgr_pixel_only() {
		assert_eq!(
			encode_mouse_leave(Mods::EMPTY, 3, 4, MouseEncoding::SgrPixel),
			Some(b"\x1b[<288;3;4M".to_vec())
		);
		assert_eq!(
			encode_mouse_leave(Mods::SHIFT | Mods::CTRL, 3, 4, MouseEncoding::SgrPixel),
			Some(b"\x1b[<308;3;4M".to_vec())
		);
		for encoding in
			[MouseEncoding::Legacy, MouseEncoding::Utf8, MouseEncoding::Sgr, MouseEncoding::Urxvt]
		{
			assert_eq!(encode_mouse_leave(Mods::EMPTY, 3, 4, encoding), None);
		}
	}

	#[test]
	fn utf8_modifiers_wheel_and_drag() {
		let enc = MouseEncoding::Utf8;
		// cb 0 | 4 | 16 = 20 -> '4'.
		let mut event = ev(MouseAction::Press, Some(MouseButton::Left));
		event.mods = Mods::SHIFT | Mods::CTRL;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[M4!!".to_vec()));
		// A release keeps the modifier bits: cb 3 | 8 = 11 -> '+'.
		event.action = MouseAction::Release;
		event.mods = Mods::ALT;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[M+!!".to_vec()));
		// Motion with the left button held: (0 | 32) + 32 = '@'.
		event.action = MouseAction::Motion;
		event.mods = Mods::EMPTY;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[M@!!".to_vec()));
		// Wheel down: 65 + 32 = 'a', with the coordinate in UTF-8.
		let mut wheel = ev(MouseAction::Press, Some(MouseButton::WheelDown));
		wheel.col = 95;
		assert_eq!(encode_mouse(&wheel, MouseTracking::Any, enc), Some(b"\x1b[Ma\xc2\x80!".to_vec()));
		// Extra button 10 with Ctrl: (130 | 16) + 32 = 178 = 0xb2.
		let mut extra = ev(MouseAction::Press, Some(MouseButton::Button10));
		extra.mods = Mods::CTRL;
		assert_eq!(encode_mouse(&extra, MouseTracking::Any, enc), Some(b"\x1b[M\xb2!!".to_vec()));
	}

	#[test]
	fn sgr_pixel_wheel_extras_and_modifiers() {
		let enc = MouseEncoding::SgrPixel;
		let mut event = ev(MouseAction::Press, Some(MouseButton::WheelUp));
		event.x = 12;
		event.y = 34;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<64;12;34M".to_vec()));
		event.button = Some(MouseButton::Button11);
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<131;12;34M".to_vec()));
		// Right with Alt and Ctrl: 2 | 8 | 16 = 26, and 'm' on release.
		event.button = Some(MouseButton::Right);
		event.mods = Mods::ALT | Mods::CTRL;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<26;12;34M".to_vec()));
		event.action = MouseAction::Release;
		assert_eq!(encode_mouse(&event, MouseTracking::Any, enc), Some(b"\x1b[<26;12;34m".to_vec()));
	}

	#[test]
	fn focus_reports() {
		assert_eq!(encode_focus(true), b"\x1b[I");
		assert_eq!(encode_focus(false), b"\x1b[O");
	}
}
