//! Native positions and wheel deltas arrive in device pixels; Chrome takes
//! both in CSS pixels, including after a per-page zoom.
use serde_json::{Value, json};
use stencil_input::Held;

use super::super::{
	engine::{Input, TouchPhase, WheelStep},
	keys,
};
use crate::{Code, Keymap, keycodes, webdrive::cdp};

pub(super) fn event(input: &Input, scale: f64) -> Option<(&'static str, Value)> {
	let mods = |held: Held| cdp::modifiers(held.modifiers(Keymap::Apple));
	let mouse = "Input.dispatchMouseEvent";
	Some(match input {
		Input::Motion { x, y, buttons, held } => (
			mouse,
			json!({
				"type":"mouseMoved", "x":x/scale, "y":y/scale, "buttons":buttons,
				"button":cdp::held(u32::from(*buttons)), "modifiers":mods(*held),
			}),
		),
		Input::Button { x, y, button, pressed, buttons, clicks, held } => (
			mouse,
			json!({
				"type":if *pressed {"mousePressed"} else {"mouseReleased"},
				"x":x/scale, "y":y/scale, "button":cdp::button(*button).0, "buttons":buttons,
				"clickCount":clicks, "modifiers":mods(*held),
			}),
		),
		Input::Leave => (mouse, json!({"type":"mouseMoved", "x":-1,"y":-1})),
		Input::Scroll { step: WheelStep::End, .. } => return None,
		Input::Scroll { x, y, dx, dy, held, step } => {
			if *dx == 0.0 && *dy == 0.0 {
				return None;
			}
			// Give trackpad travel and its momentum the same gain. A pinch
			// is also a gesture, but its Ctrl+wheel delta encodes zoom.
			let gain = if *step == WheelStep::Gesture && !held.ctrl {
				1.5
			} else {
				1.0
			};
			(
				mouse,
				json!({"type":"mouseWheel", "x":x/scale,"y":y/scale,
				"deltaX":dx*gain/scale,"deltaY":dy*gain/scale,"modifiers":mods(*held)}),
			)
		},
		Input::Key { code, sym, pressed, text, held } => {
			if let Some(text) = text.as_deref().filter(|s| s.chars().nth(1).is_some()) {
				return pressed.then(|| ("Input.insertText", json!({"text":text})));
			}
			let key = keys::dom_key(*sym)?;
			let code = keycodes::from_evdev(*code);
			let code = (code != Code::Unidentified).then(|| code.name());
			let text = text
				.as_deref()
				.filter(|t| !held.meta && !held.ctrl && !t.is_empty());
			let params = cdp::key_event(*pressed, &key, code, text, held.modifiers(Keymap::Apple));
			("Input.dispatchKeyEvent", params)
		},
		Input::Touch { id, phase, x, y } => {
			let kind = match phase {
				TouchPhase::Down => "touchStart",
				TouchPhase::Motion => "touchMove",
				TouchPhase::Up => "touchEnd",
			};
			let points = if matches!(phase, TouchPhase::Up) {
				json!([])
			} else {
				json!([{"id":id,"x":x/scale,"y":y/scale}])
			};
			("Input.dispatchTouchEvent", json!({"type":kind,"touchPoints":points}))
		},
	})
}
