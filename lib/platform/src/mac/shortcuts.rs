//! Global shortcuts: Carbon hot keys (`RegisterEventHotKey`) on the
//! application event target, each owned by the window that registered it
//! and delivered to it as [`Event::GlobalShortcut`].
//!
//! Hot keys match a physical key (virtual key code) and exact modifiers. A
//! character resolves to the key that types it on the current ASCII-capable
//! keyboard layout at registration (with Shift added when only the shifted
//! key types it), else on the US ANSI layout.

use std::{
	cell::RefCell,
	ffi::c_void,
	mem::ManuallyDrop,
	ptr::{self, NonNull},
};

use objc2::{Message, rc::Retained};

use super::{
	keyboard::{
		InputSourceRef, TISCopyCurrentASCIICapableKeyboardLayoutInputSource,
		TISCopyCurrentKeyboardLayoutInputSource, TISGetInputSourceProperty,
		kTISPropertyUnicodeKeyLayoutData,
	},
	view::StencilView,
};
use crate::{
	Accelerator, Code, Event, HostError, Key, Keymap,
	keycodes::{self, vk},
};

/// `OSStatus`.
pub(super) type OsStatus = i32;
/// `EventTargetRef`.
type EventTargetRef = *mut c_void;
/// `EventHandlerCallRef`.
type EventHandlerCallRef = *mut c_void;
/// `EventRef`.
type EventRef = *mut c_void;
/// `EventHandlerRef`.
type EventHandlerRef = *mut c_void;
/// `EventHotKeyRef`.
type EventHotKeyRef = *mut c_void;
/// `EventHandlerUPP`.
type EventHandler = extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> OsStatus;

/// `EventTypeSpec`.
#[repr(C)]
struct EventTypeSpec {
	/// `eventClass`.
	class: u32,
	/// `eventKind`.
	kind:  u32,
}

/// `EventHotKeyID`.
#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
	/// `signature`: identifies this module's hot keys.
	signature: u32,
	/// `id`: the registration.
	id:        u32,
}

/// `noErr`.
pub(super) const NO_ERR: OsStatus = 0;
/// `eventNotHandledErr`.
const EVENT_NOT_HANDLED_ERR: OsStatus = -9874;
/// `eventHotKeyExistsErr`.
const EVENT_HOT_KEY_EXISTS_ERR: OsStatus = -9878;
/// `kEventClassKeyboard` (`'keyb'`).
const EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
/// `kEventHotKeyPressed`.
const EVENT_HOT_KEY_PRESSED: u32 = 5;
/// `kEventParamDirectObject` (`'----'`).
const EVENT_PARAM_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
/// `typeEventHotKeyID` (`'hkid'`).
const TYPE_EVENT_HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");
/// `kEventHotKeyExclusive`: fails when another app registered the key.
const EVENT_HOT_KEY_EXCLUSIVE: u32 = 1 << 0;
/// Signature of this module's hot keys (`'Stnc'`).
const SIGNATURE: u32 = u32::from_be_bytes(*b"Stnc");

/// Carbon `cmdKey`.
const CMD_KEY: u32 = 1 << 8;
/// Carbon `shiftKey`.
const SHIFT_KEY: u32 = 1 << 9;
/// Carbon `optionKey`.
const OPTION_KEY: u32 = 1 << 11;
/// Carbon `controlKey`.
const CONTROL_KEY: u32 = 1 << 12;

/// `kUCKeyActionDown`.
const UC_KEY_ACTION_DOWN: u16 = 0;
/// `kUCKeyTranslateNoDeadKeysMask`.
const UC_KEY_TRANSLATE_NO_DEAD_KEYS: u32 = 1 << 0;
/// Highest virtual key code of the main key block (`kVK_ANSI_Grave`):
/// characters are looked up there, never on the keypad.
const LAST_MAIN_KEY: u16 = 0x32;
/// `kVK_ISO_Section`: the extra key of ISO keyboards, looked up last so a
/// character any other key types never lands on a key ANSI keyboards lack.
const ISO_SECTION: u16 = 0x0a;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
	/// The application's event target.
	fn GetApplicationEventTarget() -> EventTargetRef;
	/// Installs `handler` for `count` event types of `list` on `target`.
	fn InstallEventHandler(
		target: EventTargetRef,
		handler: EventHandler,
		count: usize,
		list: *const EventTypeSpec,
		user_data: *mut c_void,
		out: *mut EventHandlerRef,
	) -> OsStatus;
	/// Registers a system-wide hot key.
	fn RegisterEventHotKey(
		code: u32,
		modifiers: u32,
		id: EventHotKeyId,
		target: EventTargetRef,
		options: u32,
		out: *mut EventHotKeyRef,
	) -> OsStatus;
	/// Unregisters a hot key.
	fn UnregisterEventHotKey(hot_key: EventHotKeyRef) -> OsStatus;
	/// Reads a typed parameter of an event.
	fn GetEventParameter(
		event: EventRef,
		name: u32,
		desired: u32,
		actual: *mut u32,
		size: usize,
		actual_size: *mut usize,
		data: *mut c_void,
	) -> OsStatus;
	/// The physical keyboard type.
	fn LMGetKbdType() -> u8;
	/// Translates a virtual key code through a `uchr` keyboard layout.
	fn UCKeyTranslate(
		layout: *const c_void,
		code: u16,
		action: u16,
		modifiers: u32,
		keyboard: u32,
		options: u32,
		dead_keys: *mut u32,
		max: usize,
		len: *mut usize,
		chars: *mut u16,
	) -> OsStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
	/// Releases a Core Foundation object.
	fn CFRelease(object: *const c_void);
	/// The bytes of a `CFData`.
	fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
}

/// A registered hot key.
struct HotKey {
	/// Its `EventHotKeyID::id`.
	id:          u32,
	/// What the window registered.
	accelerator: Accelerator,
	/// Carbon key code and modifiers.
	combo:       (u32, u32),
	/// The window's view it is delivered to.
	owner:       Retained<StencilView>,
	/// Carbon's handle, for unregistering.
	handle:      NonNull<c_void>,
}

/// Hot keys of every window and the shared event handler.
struct Registry {
	/// The `kEventHotKeyPressed` handler is installed.
	handler: bool,
	/// Next `EventHotKeyID::id`.
	next_id: u32,
	/// Registered hot keys.
	keys:    Vec<HotKey>,
}

thread_local! {
	/// Main thread only. Never dropped: the system unregisters hot keys when
	/// the process exits.
	static HOT_KEYS: ManuallyDrop<RefCell<Registry>> = const {
		ManuallyDrop::new(RefCell::new(Registry { handler: false, next_id: 1, keys: Vec::new() }))
	};
}

/// Registers `accelerator` system-wide for `owner`'s window, exclusively
/// (other apps' hot keys on the same keys stop firing while it is held).
/// Fails when this app already registered the same key and modifiers, when
/// another app holds them exclusively, or when no key of the keyboard types
/// the accelerator's character, and for a double tap, which no hot key
/// can be.
pub fn register(owner: &StencilView, accelerator: Accelerator) -> Result<(), HostError> {
	if accelerator.double_tapped().is_some() {
		return Err(HostError::Failed(stencil_i18n::tr!(
			"shortcut_error.double_tap",
			accelerator = accelerator.to_string()
		)));
	}
	let combo = hot_key(accelerator, layout_key).ok_or_else(|| {
		HostError::Failed(stencil_i18n::tr!(
			"shortcut_error.unavailable_key",
			accelerator = accelerator.to_string()
		))
	})?;
	HOT_KEYS.with(|registry| {
		let mut registry = registry.borrow_mut();
		if registry.keys.iter().any(|key| key.combo == combo) {
			return Err(HostError::Failed(stencil_i18n::tr!(
				"shortcut_error.already_registered",
				accelerator = accelerator.to_string()
			)));
		}
		// SAFETY: the application event target exists for the life of the
		// process.
		let target = unsafe { GetApplicationEventTarget() };
		if !registry.handler {
			let spec = EventTypeSpec { class: EVENT_CLASS_KEYBOARD, kind: EVENT_HOT_KEY_PRESSED };
			// SAFETY: `spec` is one valid type spec read during the call; the
			// handler is a `'static` function using no user data; no handler
			// ref is requested (it is never removed).
			let status = unsafe {
				InstallEventHandler(target, hot_key_pressed, 1, &spec, ptr::null_mut(), ptr::null_mut())
			};
			if status != NO_ERR {
				tracing::warn!(status, "cannot install the hot key handler");
				return Err(HostError::Failed(stencil_i18n::tr!(
					"shortcut_error.install_handler",
					status = status
				)));
			}
			registry.handler = true;
		}
		let id = registry.next_id;
		let mut handle = ptr::null_mut();
		// SAFETY: `handle` is a valid out-pointer; the target is the app's.
		let status = unsafe {
			RegisterEventHotKey(
				combo.0,
				combo.1,
				EventHotKeyId { signature: SIGNATURE, id },
				target,
				EVENT_HOT_KEY_EXCLUSIVE,
				&mut handle,
			)
		};
		let handle = match (status, NonNull::new(handle)) {
			(NO_ERR, Some(handle)) => handle,
			(EVENT_HOT_KEY_EXISTS_ERR, _) => {
				tracing::debug!("hot key is taken by another app");
				return Err(HostError::Failed(stencil_i18n::tr!(
					"shortcut_error.taken",
					accelerator = accelerator.to_string()
				)));
			},
			(status, _) => {
				tracing::warn!(status, "cannot register the hot key");
				return Err(HostError::Failed(stencil_i18n::tr!(
					"shortcut_error.register_key",
					status = status
				)));
			},
		};
		tracing::debug!(id, "hot key registered");
		registry.next_id += 1;
		registry
			.keys
			.push(HotKey { id, accelerator, combo, owner: owner.retain(), handle });
		Ok(())
	})
}

/// Unregisters `accelerator` if `owner`'s window registered it.
pub fn unregister(owner: &StencilView, accelerator: Accelerator) {
	release(|key| key.accelerator == accelerator && is_owner(key, owner));
}

/// Unregisters every hot key of `owner`'s window (it is closing).
pub fn window_closed(owner: &StencilView) {
	release(|key| is_owner(key, owner));
}

/// Whether `owner` registered `key`.
fn is_owner(key: &HotKey, owner: &StencilView) -> bool {
	ptr::eq(&*key.owner, owner)
}

/// Unregisters and forgets the hot keys matching `matches`.
fn release(matches: impl Fn(&HotKey) -> bool) {
	let removed: Vec<HotKey> = HOT_KEYS.with(|registry| {
		registry
			.borrow_mut()
			.keys
			.extract_if(.., |key| matches(key))
			.collect()
	});
	for key in removed {
		// SAFETY: the handle came from `RegisterEventHotKey` and is
		// unregistered exactly once (its entry just left the registry).
		unsafe { UnregisterEventHotKey(key.handle.as_ptr()) };
	}
}

/// The `kEventHotKeyPressed` handler: delivers the pressed hot key to the
/// window that registered it.
extern "C" fn hot_key_pressed(
	_call: EventHandlerCallRef,
	event: EventRef,
	_user_data: *mut c_void,
) -> OsStatus {
	let mut id = EventHotKeyId { signature: 0, id: 0 };
	// SAFETY: `event` is the event being handled; `id` is a writable buffer
	// of the size passed, matching `typeEventHotKeyID`.
	let status = unsafe {
		GetEventParameter(
			event,
			EVENT_PARAM_DIRECT_OBJECT,
			TYPE_EVENT_HOT_KEY_ID,
			ptr::null_mut(),
			size_of::<EventHotKeyId>(),
			ptr::null_mut(),
			(&raw mut id).cast(),
		)
	};
	if status != NO_ERR || id.signature != SIGNATURE {
		return EVENT_NOT_HANDLED_ERR;
	}
	// Out of the registry before dispatching: the app may (un)register.
	let target = HOT_KEYS.with(|registry| {
		registry
			.borrow()
			.keys
			.iter()
			.find(|key| key.id == id.id)
			.map(|key| (key.owner.clone(), key.accelerator))
	});
	let Some((owner, accelerator)) = target else {
		return EVENT_NOT_HANDLED_ERR;
	};
	// An `extern "C"` handler: the app's panic must not unwind out of it.
	super::contain(|| owner.dispatch(Event::GlobalShortcut(accelerator)));
	NO_ERR
}

/// The Carbon key code and modifier flags of `accelerator`. A character
/// resolves through `layout` (its key and whether Shift types it), then
/// the US ANSI layout; Shift joins the modifiers when the key types the
/// character only with it. `None` when no key matches.
fn hot_key(
	accelerator: Accelerator,
	layout: impl FnOnce(char) -> Option<(u16, bool)>,
) -> Option<(u32, u32)> {
	let (code, shifted) = match accelerator.key {
		Key::Char(ch) => layout(ch).or_else(|| us_key(ch))?,
		Key::Enter => (vk::RETURN, false),
		Key::Escape => (vk::ESCAPE, false),
		Key::Tab => (vk::TAB, false),
		Key::Backspace => (vk::DELETE, false),
		Key::Delete => (vk::FORWARD_DELETE, false),
		Key::Left => (vk::LEFT, false),
		Key::Right => (vk::RIGHT, false),
		Key::Up => (vk::UP, false),
		Key::Down => (vk::DOWN, false),
		Key::Home => (vk::HOME, false),
		Key::End => (vk::END, false),
		Key::PageUp => (vk::PAGE_UP, false),
		Key::PageDown => (vk::PAGE_DOWN, false),
		Key::Space => (vk::SPACE, false),
		Key::F(n) => (keycodes::to_mac(Code::function_key(n)?)?, false),
		Key::Other(code) => (keycodes::to_mac(code)?, false),
	};
	let mods = accelerator.modifiers(Keymap::Apple);
	let mut flags = 0;
	for (held, flag) in [
		(mods.primary, CMD_KEY),
		(mods.shift || shifted, SHIFT_KEY),
		(mods.alt, OPTION_KEY),
		(mods.secondary, CONTROL_KEY),
	] {
		if held {
			flags |= flag;
		}
	}
	Some((u32::from(code), flags))
}

/// The key typing `ch` on the US ANSI layout (`kVK_ANSI_*`) and whether it
/// needs Shift.
const fn us_key(ch: char) -> Option<(u16, bool)> {
	let code = match ch {
		'a' => 0x00,
		's' => 0x01,
		'd' => 0x02,
		'f' => 0x03,
		'h' => 0x04,
		'g' => 0x05,
		'z' => 0x06,
		'x' => 0x07,
		'c' => 0x08,
		'v' => 0x09,
		'b' => 0x0b,
		'q' => 0x0c,
		'w' => 0x0d,
		'e' => 0x0e,
		'r' => 0x0f,
		'y' => 0x10,
		't' => 0x11,
		'1' => 0x12,
		'2' => 0x13,
		'3' => 0x14,
		'4' => 0x15,
		'6' => 0x16,
		'5' => 0x17,
		'=' => 0x18,
		'9' => 0x19,
		'7' => 0x1a,
		'-' => 0x1b,
		'8' => 0x1c,
		'0' => 0x1d,
		']' => 0x1e,
		'o' => 0x1f,
		'u' => 0x20,
		'[' => 0x21,
		'i' => 0x22,
		'p' => 0x23,
		'l' => 0x25,
		'j' => 0x26,
		'\'' => 0x27,
		'k' => 0x28,
		';' => 0x29,
		'\\' => 0x2a,
		',' => 0x2b,
		'/' => 0x2c,
		'n' => 0x2d,
		'm' => 0x2e,
		'.' => 0x2f,
		' ' => 0x31,
		'`' => 0x32,
		_ => {
			let unshifted = match ch {
				'!' => '1',
				'@' => '2',
				'#' => '3',
				'$' => '4',
				'%' => '5',
				'^' => '6',
				'&' => '7',
				'*' => '8',
				'(' => '9',
				')' => '0',
				'_' => '-',
				'+' => '=',
				'{' => '[',
				'}' => ']',
				'|' => '\\',
				':' => ';',
				'"' => '\'',
				'<' => ',',
				'>' => '.',
				'?' => '/',
				'~' => '`',
				_ => return None,
			};
			return match us_key(unshifted) {
				Some((code, _)) => Some((code, true)),
				None => None,
			};
		},
	};
	Some((code, false))
}

/// The main-block key typing `ch` on the current ASCII-capable keyboard
/// layout, unshifted or else with Shift (`true`). `None` when the layout
/// has no key for it or no Unicode layout data.
fn layout_key(ch: char) -> Option<(u16, bool)> {
	// SAFETY: called on the main thread (host methods run there), as the
	// Text Input Sources API requires; `read_layout` releases the source.
	let source = unsafe { TISCopyCurrentASCIICapableKeyboardLayoutInputSource() };
	read_layout(source, |types| {
		[false, true].into_iter().find_map(|shift| {
			let held = if shift { SHIFT_KEY } else { 0 };
			(0..=LAST_MAIN_KEY)
				.filter(|&code| code != ISO_SECTION)
				.chain([ISO_SECTION])
				.find(|&code| types(code, held) == Some(ch))
				.map(|code| (code, shift))
		})
	})
}

/// Whether the active keyboard layout arranges its ⌘ layer itself
/// ([`rearranges_command`]); false without Unicode layout data.
pub(super) fn command_rearranged() -> bool {
	// SAFETY: called on the main thread (key events arrive there), as the
	// Text Input Sources API requires; `read_layout` releases the source.
	let source = unsafe { TISCopyCurrentKeyboardLayoutInputSource() };
	read_layout(source, |types| {
		let keys = (0..=LAST_MAIN_KEY)
			.map(|code| (keycodes::from_mac(code).us_char(), types(code, 0), types(code, CMD_KEY)));
		Some(rearranges_command(keys))
	})
	.unwrap_or(false)
}

/// Whether a layout gives a letter key another ⌘ letter than its own: the
/// mark of one that arranges its ⌘ layer on purpose (Dvorak – QWERTY ⌘, a
/// Russian layout keeping Dvorak's shortcuts), whose keys typing ASCII
/// characters ⌘ moves too. `keys` are each key's US character, what it
/// types alone and what it types with ⌘. Most layouts' ⌘ layer is their
/// own letters, or plain US under another alphabet's, and US symbols
/// beneath whatever their symbol keys type (Estonian `+` over US `-`),
/// which apps read by the keycap.
fn rearranges_command(
	keys: impl IntoIterator<Item = (Option<char>, Option<char>, Option<char>)>,
) -> bool {
	keys.into_iter().any(|(us, alone, command)| {
		let (Some(alone), Some(command)) = (alone, command) else {
			return false;
		};
		command.is_ascii_alphabetic()
			&& alone.is_alphabetic()
			&& if alone.is_ascii() {
				alone != command
			} else {
				us != Some(command)
			}
	})
}

/// Looks keys up in the `uchr` data of `source` (+1 retained, released
/// here): `lookup` gets what a key code types with Carbon modifier flags
/// held. `None` for no source or one without Unicode layout data.
fn read_layout<T>(
	source: InputSourceRef,
	lookup: impl FnOnce(&dyn Fn(u16, u32) -> Option<char>) -> Option<T>,
) -> Option<T> {
	if source.is_null() {
		return None;
	}
	// SAFETY: `source` is a live input source and the key an immutable
	// HIToolbox constant; the result is borrowed from `source`.
	let data = unsafe { TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) };
	let found = (!data.is_null())
		.then(|| {
			// SAFETY: `data` is the layout's `CFData`, alive while `source`
			// is.
			let layout = unsafe { CFDataGetBytePtr(data) }.cast::<c_void>();
			// SAFETY: plain getter.
			let keyboard = u32::from(unsafe { LMGetKbdType() });
			lookup(&|code, held| translate(layout, keyboard, code, held))
		})
		.flatten();
	// SAFETY: releases the +1 reference the caller's copy holds; `data` and
	// `layout` are not used after this.
	unsafe { CFRelease(source.cast_const()) };
	found
}

/// The single character key `code` types with the Carbon modifier flags
/// `held` under the `uchr` `layout`; a dead key yields its own character.
fn translate(layout: *const c_void, keyboard: u32, code: u16, held: u32) -> Option<char> {
	let mut dead_keys = 0;
	let mut chars = [0_u16; 4];
	let mut len = 0;
	// SAFETY: `layout` points at valid `uchr` data; every out-pointer is
	// valid and `chars` holds `chars.len()` units. Modifier state is the
	// Carbon flags shifted right by 8 (`EventRecord.modifiers >> 8`).
	let status = unsafe {
		UCKeyTranslate(
			layout,
			code,
			UC_KEY_ACTION_DOWN,
			held >> 8,
			keyboard,
			UC_KEY_TRANSLATE_NO_DEAD_KEYS,
			&mut dead_keys,
			chars.len(),
			&mut len,
			chars.as_mut_ptr(),
		)
	};
	if status != NO_ERR || len != 1 {
		return None;
	}
	char::from_u32(u32::from(chars[0]))
}

#[cfg(test)]
mod tests {
	use super::*;

	/// `hot_key` against the US ANSI layout only.
	fn us(accelerator: &str) -> Option<(u32, u32)> {
		hot_key(accelerator.parse().unwrap(), |_| None)
	}

	#[test]
	fn letters_and_modifiers_map_to_carbon_flags() {
		assert_eq!(us("CmdOrCtrl+Shift+Z"), Some((0x06, CMD_KEY | SHIFT_KEY)));
		assert_eq!(us("Ctrl+Alt+A"), Some((0x00, CONTROL_KEY | OPTION_KEY)));
		assert_eq!(us("Super+Q"), Some((0x0c, CMD_KEY)));
		assert_eq!(us("Cmd+CmdOrCtrl+1"), Some((0x12, CMD_KEY)));
	}

	#[test]
	fn named_and_function_keys_use_virtual_key_codes() {
		assert_eq!(us("Cmd+Space"), Some((u32::from(vk::SPACE), CMD_KEY)));
		assert_eq!(us("Alt+Backspace"), Some((u32::from(vk::DELETE), OPTION_KEY)));
		assert_eq!(us("Alt+Delete"), Some((u32::from(vk::FORWARD_DELETE), OPTION_KEY)));
		assert_eq!(us("Shift+F5"), Some((u32::from(vk::F5), SHIFT_KEY)));
		assert_eq!(us("F20"), Some((u32::from(vk::F20), 0)));
		assert_eq!(us("Ctrl+Unidentified"), None);
	}

	#[test]
	fn shifted_symbols_add_shift() {
		assert_eq!(us("CmdOrCtrl+Plus"), Some((0x18, CMD_KEY | SHIFT_KEY)));
		assert_eq!(us("CmdOrCtrl+="), Some((0x18, CMD_KEY)));
		assert_eq!(us("Shift+Cmd+?"), Some((0x2c, CMD_KEY | SHIFT_KEY)));
		assert_eq!(us("Cmd+é"), None);
	}

	#[test]
	fn only_a_layout_moving_letters_rearranges_command() {
		let key = |us, alone, command| (Some(us), Some(alone), Some(command));
		// US, Estonian `+` over US `-`, Hebrew `/` over Q, Russian.
		let plain = [key('a', 'a', 'a'), key('-', '+', '-'), key('q', '/', 'q'), key('w', 'ц', 'w')];
		assert!(!rearranges_command(plain));
		// Dvorak – QWERTY ⌘: Dvorak's O is ⌘S.
		assert!(rearranges_command([key('a', 'a', 'a'), key('s', 'o', 's')]));
		// Russian letters over Dvorak's shortcuts: `ы` on US S is ⌘O.
		assert!(rearranges_command([key('w', 'ц', ','), key('s', 'ы', 'o')]));
		// Keys typing nothing (dead keys) say nothing.
		assert!(!rearranges_command([(Some('e'), None, Some('e')), (Some('`'), Some('e'), None)]));
	}

	#[test]
	fn the_keyboard_layout_wins_over_the_us_table() {
		// AZERTY: A is the key at the US Q position; 1 needs Shift.
		let azerty = |ch| match ch {
			'a' => Some((0x0c, false)),
			'1' => Some((0x12, true)),
			_ => None,
		};
		assert_eq!(hot_key("Cmd+A".parse().unwrap(), azerty), Some((0x0c, CMD_KEY)));
		assert_eq!(hot_key("Cmd+1".parse().unwrap(), azerty), Some((0x12, CMD_KEY | SHIFT_KEY)));
		assert_eq!(hot_key("Cmd+Z".parse().unwrap(), azerty), Some((0x06, CMD_KEY)));
	}
}
