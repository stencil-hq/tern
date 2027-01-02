//! `DevTools` Protocol payloads shared by `WebView2` and macOS Chromium.

use serde_json::{Value, json};
#[cfg(feature = "webview-drive")]
use stencil_encoding::base64::{Engine as _, STANDARD};

#[cfg(feature = "webview-drive")]
use crate::{DRect, ImageEncoding, WebAnswer, WebScript, webdrive::MAX_PIXELS};
use crate::{Modifiers, PointerButton};

/// The `DevTools` binding the driver's script posts messages through.
#[cfg(feature = "webview-drive")]
pub const BINDING: &str = "__stencilPost";

/// The script giving a world the `stencil` and `stencilFrame` message
/// handlers (`__MESSAGE__`, `__FRAME__`), which post through [`BINDING`]
/// (`__BINDING__`) the message's kind (`m`, `f`), whether the frame is the
/// main one (`1`, `0`), its address and the text ([`posted`]).
#[cfg(feature = "webview-drive")]
pub const HANDLERS: &str = r"(() => {
const post = (kind, body) => {
	const binding = globalThis.__BINDING__;
	if (typeof binding === 'function' && typeof body === 'string')
		binding(kind + (window === top ? '1' : '0') + '\n' + location.href + '\n' + body);
};
let kit = globalThis.webkit;
if (kit === undefined) {
	kit = {};
	Object.defineProperty(globalThis, 'webkit', { value: kit, configurable: true, writable: true });
}
if (kit === null || typeof kit !== 'object') return;
const handlers = kit.messageHandlers || (kit.messageHandlers = {});
handlers.__MESSAGE__ = { postMessage: (body) => post('m', body) };
handlers.__FRAME__ = { postMessage: (body) => post('f', body) };
})();";

/// The parts of a message [`HANDLERS`] posted: its kind (`m` a message, `f`
/// a frame's name), whether its frame is the main one, its frame's address
/// and its text.
#[cfg(feature = "webview-drive")]
pub fn posted(payload: &str) -> Option<(char, bool, &str, &str)> {
	let mut chars = payload.chars();
	let kind = chars.next().filter(|k| matches!(k, 'm' | 'f'))?;
	let main = match chars.next()? {
		'1' => true,
		'0' => false,
		_ => return None,
	};
	let (url, body) = chars.as_str().strip_prefix('\n')?.split_once('\n')?;
	Some((kind, main, url, body))
}

/// `script`'s source as registered: in a block run only in the main frame
/// unless it is for every frame, deferred to `DOMContentLoaded` when it
/// runs once the document is parsed.
#[cfg(feature = "webview-drive")]
pub fn wrap(script: &WebScript) -> String {
	let mut source = script.source.clone();
	if script.at_end {
		source = format!(
			"(() => {{\nconst run = () => {{\n{source}\n}};\nif (document.readyState === 'loading') \
			 document.addEventListener('DOMContentLoaded', run, {{ once: true }});\nelse \
			 run();\n}})();"
		);
	}
	if !script.all_frames {
		source = format!("if (window === window.top) {{\n{source}\n}}");
	}
	source
}

/// The string an evaluation answered, or what it threw (only a function
/// that does not parse throws past [`super::eval_body`]).
#[cfg(feature = "webview-drive")]
pub fn evaluated(answer: Result<Value, String>) -> Result<String, String> {
	let answer = answer?;
	if let Some(details) = answer.get("exceptionDetails") {
		let message = details
			.pointer("/exception/description")
			.and_then(Value::as_str)
			.or_else(|| details["text"].as_str())
			.unwrap_or("the script failed");
		tracing::debug!("a web evaluation threw");
		return Err(message.to_owned());
	}
	answer
		.pointer("/result/value")
		.and_then(Value::as_str)
		.map(str::to_owned)
		.ok_or_else(|| String::from("eval: the page gave no result"))
}

/// The bytes of a `DevTools` answer's base64 `data` (`what` names the call
/// in errors).
#[cfg(feature = "webview-drive")]
pub fn decoded(answer: &Value, what: &str) -> Result<Vec<u8>, String> {
	let data = answer["data"]
		.as_str()
		.ok_or_else(|| format!("{what}: the page gave no data"))?;
	STANDARD
		.decode(data)
		.map_err(|e| format!("{what}: the data does not decode ({e})"))
}

/// A `Page.captureScreenshot` answer as [`WebAnswer::Image`], its size read
/// from the image itself.
#[cfg(feature = "webview-drive")]
pub fn image(answer: &Value, format: ImageEncoding) -> Result<WebAnswer, String> {
	let data = decoded(answer, "capture")?;
	let info = stencil_image::info(&data).map_err(|e| format!("capture: {e}"))?;
	Ok(WebAnswer::Image {
		data,
		mime: format.file_type().mime(),
		width: info.width,
		height: info.height,
	})
}

/// The `Page.captureScreenshot` clip (document CSS px, and its scale over
/// the device's) of `rect` (viewport CSS px; `None`: the viewport) or of the
/// whole document (`full`) at `scale` device px per CSS px, from the page's
/// `[viewport width, viewport height, device pixel ratio, scroll x, scroll
/// y, document width, document height]`.
#[cfg(feature = "webview-drive")]
pub fn clip(
	metrics: [f64; 7],
	rect: Option<DRect>,
	full: bool,
	scale: f64,
) -> Result<Value, String> {
	let [width, height, ratio, x, y, document_width, document_height] = metrics;
	let area = if full {
		DRect { x: 0.0, y: 0.0, w: document_width, h: document_height }
	} else {
		rect.map_or(DRect { x, y, w: width, h: height }, |r| DRect {
			x: r.x + x,
			y: r.y + y,
			w: r.w,
			h: r.h,
		})
	};
	let (pixels_wide, pixels_high) = ((area.w * scale).round(), (area.h * scale).round());
	if pixels_wide < 1.0 || pixels_high < 1.0 || pixels_wide * pixels_high > MAX_PIXELS {
		return Err(format!("capture: a {pixels_wide}×{pixels_high} px image is out of range"));
	}
	let ratio = if ratio > 0.0 { ratio } else { 1.0 };
	Ok(json!({
		"x": area.x,
		"y": area.y,
		"width": area.w,
		"height": area.h,
		"scale": scale / ratio,
	}))
}

/// `DevTools`' modifier bits: Alt 1, Ctrl 2, Meta (⌘) 4, Shift 8.
pub const fn modifiers(mods: Modifiers) -> u32 {
	(mods.alt as u32)
		| ((mods.secondary as u32) << 1)
		| ((mods.primary as u32) << 2)
		| ((mods.shift as u32) << 3)
}

/// `DevTools`' name and bit for `button`.
pub const fn button(button: PointerButton) -> (&'static str, u32) {
	match button {
		PointerButton::Primary => ("left", 1),
		PointerButton::Secondary => ("right", 2),
		PointerButton::Auxiliary => ("middle", 4),
		PointerButton::Back => ("back", 8),
		PointerButton::Forward => ("forward", 16),
	}
}

/// The button a move holds: the first of `buttons` down, else none.
pub fn held(buttons: u32) -> &'static str {
	[("left", 1_u32), ("right", 2), ("middle", 4), ("back", 8), ("forward", 16)]
		.into_iter()
		.find(|(_, bit)| buttons & bit != 0)
		.map_or("none", |(name, _)| name)
}

/// The `Input.dispatchKeyEvent` parameters of DOM key `key` going down or
/// up: its code (`code`, else the US layout's), its Windows virtual key (so
/// the page's key bindings and Enter's submit apply) and, for a press that
/// types, its text (`text`, else the key's character, `\r` for Enter; none
/// while Ctrl, Alt or ⌘ is held).
pub fn key_event(
	down: bool,
	key: &str,
	code: Option<&str>,
	text: Option<&str>,
	mods: Modifiers,
) -> Value {
	let (known, vk) = key_code(key);
	let code = code.map(str::to_owned).or(known).unwrap_or_default();
	let text = if down {
		text.map(str::to_owned).or_else(|| {
			let typed = if key == "Enter" {
				Some(String::from("\r"))
			} else {
				(key.chars().count() == 1).then(|| key.to_owned())
			};
			typed.filter(|_| !(mods.secondary || mods.alt || mods.primary))
		})
	} else {
		None
	};
	let location = if code.starts_with("Numpad") {
		3
	} else if matches!(key, "Shift" | "Control" | "Alt" | "Meta") {
		if code.ends_with("Right") { 2 } else { 1 }
	} else {
		0
	};
	let kind = match (down, &text) {
		(false, _) => "keyUp",
		(true, Some(_)) => "keyDown",
		(true, None) => "rawKeyDown",
	};
	let mut event = json!({
		"type": kind,
		"modifiers": modifiers(mods),
		"key": key,
		"code": code,
		"windowsVirtualKeyCode": vk,
		"location": location,
		"isKeypad": location == 3,
		"autoRepeat": false,
	});
	#[cfg(windows)]
	{
		event["nativeVirtualKeyCode"] = json!(vk);
	}
	if let Some(text) = text {
		event["unmodifiedText"] = json!(text);
		event["text"] = json!(text);
	}
	event
}

/// DOM key `key`'s code on a US keyboard and its Windows virtual key (0 for
/// a key it does not have).
fn key_code(key: &str) -> (Option<String>, u32) {
	let named: (&str, u32) = match key {
		"Enter" => ("Enter", 0x0d),
		"Tab" => ("Tab", 0x09),
		"Backspace" => ("Backspace", 0x08),
		"Escape" => ("Escape", 0x1b),
		" " => ("Space", 0x20),
		"Delete" => ("Delete", 0x2e),
		"Insert" => ("Insert", 0x2d),
		"Home" => ("Home", 0x24),
		"End" => ("End", 0x23),
		"PageUp" => ("PageUp", 0x21),
		"PageDown" => ("PageDown", 0x22),
		"ArrowLeft" => ("ArrowLeft", 0x25),
		"ArrowUp" => ("ArrowUp", 0x26),
		"ArrowRight" => ("ArrowRight", 0x27),
		"ArrowDown" => ("ArrowDown", 0x28),
		"Shift" => ("ShiftLeft", 0x10),
		"Control" => ("ControlLeft", 0x11),
		"Alt" => ("AltLeft", 0x12),
		"Meta" => ("MetaLeft", 0x5b),
		"CapsLock" => ("CapsLock", 0x14),
		"ContextMenu" => ("ContextMenu", 0x5d),
		"Pause" => ("Pause", 0x13),
		"PrintScreen" => ("PrintScreen", 0x2c),
		"NumLock" => ("NumLock", 0x90),
		"ScrollLock" => ("ScrollLock", 0x91),
		_ => ("", 0),
	};
	if named.1 != 0 {
		return (Some(named.0.to_owned()), named.1);
	}
	if let Some(n) = key
		.strip_prefix('F')
		.and_then(|n| n.parse::<u32>().ok())
		.filter(|n| (1..=24).contains(n))
	{
		return (Some(key.to_owned()), 0x6f + n);
	}
	let mut chars = key.chars();
	let (Some(c), None) = (chars.next(), chars.next()) else {
		return (None, 0);
	};
	if c.is_ascii_alphabetic() {
		let upper = c.to_ascii_uppercase();
		return (Some(format!("Key{upper}")), u32::from(upper));
	}
	if c.is_ascii_digit() {
		return (Some(format!("Digit{c}")), u32::from(c));
	}
	let (code, vk) = match c {
		')' => ("Digit0", 0x30),
		'!' => ("Digit1", 0x31),
		'@' => ("Digit2", 0x32),
		'#' => ("Digit3", 0x33),
		'$' => ("Digit4", 0x34),
		'%' => ("Digit5", 0x35),
		'^' => ("Digit6", 0x36),
		'&' => ("Digit7", 0x37),
		'*' => ("Digit8", 0x38),
		'(' => ("Digit9", 0x39),
		';' | ':' => ("Semicolon", 0xba),
		'=' | '+' => ("Equal", 0xbb),
		',' | '<' => ("Comma", 0xbc),
		'-' | '_' => ("Minus", 0xbd),
		'.' | '>' => ("Period", 0xbe),
		'/' | '?' => ("Slash", 0xbf),
		'`' | '~' => ("Backquote", 0xc0),
		'[' | '{' => ("BracketLeft", 0xdb),
		'\\' | '|' => ("Backslash", 0xdc),
		']' | '}' => ("BracketRight", 0xdd),
		'\'' | '"' => ("Quote", 0xde),
		_ => return (None, 0),
	};
	(Some(code.to_owned()), vk)
}

#[cfg(all(test, feature = "webview-drive"))]
mod tests {
	use super::*;
	use crate::WebWorld;

	#[test]
	fn keys_carry_their_virtual_key_and_type_only_without_shortcut_modifiers() {
		let none = Modifiers::default();
		let a = key_event(true, "a", None, None, none);
		assert_eq!((a["type"].as_str(), a["code"].as_str()), (Some("keyDown"), Some("KeyA")));
		assert_eq!((a["windowsVirtualKeyCode"].as_u64(), a["text"].as_str()), (Some(65), Some("a")));
		let enter = key_event(true, "Enter", None, None, none);
		assert_eq!(enter["text"].as_str(), Some("\r"), "Enter types a return, which submits");
		let left = key_event(true, "ArrowLeft", None, None, none);
		assert_eq!((left["type"].as_str(), left["location"].as_u64()), (Some("rawKeyDown"), Some(0)));
		let ctrl = Modifiers { secondary: true, ..none };
		let select = key_event(true, "a", None, None, ctrl);
		assert_eq!(select["type"].as_str(), Some("rawKeyDown"), "a chord types nothing");
		assert_eq!(select["modifiers"].as_u64(), Some(2));
		let shift = key_event(true, "Shift", Some("ShiftRight"), None, none);
		assert_eq!(shift["location"].as_u64(), Some(2));
		let up = key_event(false, "a", None, Some("a"), none);
		assert_eq!((up["type"].as_str(), up.get("text")), (Some("keyUp"), None));
		assert_eq!(key_code("F5"), (Some(String::from("F5")), 0x74));
		assert_eq!(key_code("?"), (Some(String::from("Slash")), 0xbf));
		assert_eq!(key_code("é"), (None, 0));
	}

	#[test]
	fn posted_messages_split_into_kind_frame_address_and_text() {
		assert_eq!(
			posted("m1\nhttps://a.test/\nhello\nworld"),
			Some(('m', true, "https://a.test/", "hello\nworld"))
		);
		assert_eq!(posted("f0\nabout:blank\nside"), Some(('f', false, "about:blank", "side")));
		assert_eq!(posted("x1\nu\nb"), None, "an unknown kind");
		assert_eq!(posted("m1https://a.test/"), None, "no address line");
	}

	#[test]
	fn captures_clip_in_document_pixels_at_the_scale_over_the_device_ratio() {
		let metrics = [800.0, 600.0, 2.0, 10.0, 300.0, 1200.0, 5000.0];
		let viewport = clip(metrics, None, false, 2.0).expect("viewport");
		assert_eq!(
			viewport,
			json!({ "x": 10.0, "y": 300.0, "width": 800.0, "height": 600.0, "scale": 1.0 })
		);
		let area = DRect { x: 5.0, y: 5.0, w: 20.0, h: 10.0 };
		let part = clip(metrics, Some(area), false, 1.0).expect("area");
		assert_eq!(
			(part["x"].as_f64(), part["y"].as_f64(), part["scale"].as_f64()),
			(Some(15.0), Some(305.0), Some(0.5))
		);
		let whole = clip(metrics, Some(area), true, 1.0).expect("document");
		assert_eq!((whole["x"].as_f64(), whole["height"].as_f64()), (Some(0.0), Some(5000.0)));
		assert!(clip(metrics, Some(DRect { w: 0.0, ..area }), false, 1.0).is_err());
		assert!(clip(metrics, None, true, 100.0).is_err(), "past the most pixels");
	}

	#[test]
	fn scripts_for_the_main_frame_or_the_parsed_document_are_wrapped() {
		let script = |all_frames, at_end| WebScript {
			source: String::from("go();"),
			world: WebWorld::Page,
			all_frames,
			at_end,
		};
		assert_eq!(wrap(&script(true, false)), "go();");
		assert!(wrap(&script(false, false)).starts_with("if (window === window.top) {"));
		let late = wrap(&script(true, true));
		assert!(late.contains("DOMContentLoaded") && late.contains("go();"));
	}
}
