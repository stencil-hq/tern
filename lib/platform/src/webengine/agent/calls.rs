//! [`WebCall`]s as the host's ops: the vocabulary is the same (ABKit's
//! `docs/protocol.md`; `stencil-webview`'s `call` module is its JSON form), so
//! a call is one op and its answer one [`WebAnswer`]. The calls that need
//! more than that (the system clipboard, a held dialog or chooser, the
//! keyboard) are the page's ([`super::page`]).

use serde_json::{Value as Json, json};
use stencil_encoding::base64::{Engine as _, STANDARD};

use crate::{
	ImageEncoding, Modifiers, PointerAction, PointerButton, WebAnswer, WebCall, WebCookie, WebInput,
	WebScript, WebWorld,
};

/// What an op's answer becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answers {
	/// [`WebAnswer::Done`].
	Done,
	/// [`WebAnswer::Value`].
	Value,
	/// The native `window.find` result.
	Find,
	/// [`WebAnswer::Image`] of this MIME type.
	Image(&'static str),
	/// [`WebAnswer::Cookies`].
	Cookies,
}

/// A host op: its name, its fields and what its answer becomes.
pub type Op = (&'static str, Json, Answers);

/// The op that carries `call` out.
///
/// # Errors
/// A call no single op stands for, or whose arguments the host could not
/// read.
pub fn op(call: WebCall) -> Result<Op, String> {
	let done = |name, fields| Ok((name, fields, Answers::Done));
	match call {
		WebCall::Find { text, backwards } => Ok((
			"eval",
			json!({
				"function": crate::webcall::FIND_SCRIPT,
				"args": [text, backwards],
				"world": world_name(WebWorld::Isolated),
			}),
			Answers::Find,
		)),
		WebCall::Eval { function, args, world, frame } => {
			let args: Json = serde_json::from_str(&args)
				.ok()
				.filter(Json::is_array)
				.ok_or("eval: `args` must be the text of a JSON array")?;
			let mut fields = json!({ "function": function, "args": args, "world": world_name(world) });
			if let Some(frame) = frame {
				fields["frame"] = json!(frame);
			}
			Ok(("eval", fields, Answers::Value))
		},
		WebCall::Capture { rect, full, scale, format } => {
			let mut fields = json!({ "full": full, "scale": scale });
			match format {
				ImageEncoding::Png => fields["format"] = json!("png"),
				ImageEncoding::Jpeg(quality) => {
					fields["format"] = json!("jpeg");
					fields["quality"] = json!(quality);
				},
			}
			if let Some(rect) = rect {
				fields["rect"] = json!({ "x": rect.x, "y": rect.y, "width": rect.w, "height": rect.h });
			}
			Ok(("capture", fields, Answers::Image(format.file_type().mime())))
		},
		WebCall::Pdf => done("pdf", json!({})),
		WebCall::Input(steps) => {
			let steps = steps.iter().map(step).collect::<Result<Vec<_>, _>>()?;
			done("input", json!({ "events": steps }))
		},
		WebCall::Edit(edit) => done("edit", json!({ "action": super::Edit::from(edit).action() })),
		WebCall::Cookies => Ok(("cookies", json!({}), Answers::Cookies)),
		WebCall::SetCookie(cookie) => done("setCookie", json!({ "cookie": cookie_json(&cookie) })),
		WebCall::DeleteCookie { name, domain, path } => {
			done("deleteCookie", json!({ "name": name, "domain": domain, "path": path }))
		},
		WebCall::Scripts(scripts) => {
			done("scripts", json!({ "scripts": scripts.iter().map(script).collect::<Vec<_>>() }))
		},
		WebCall::Agent(agent) => done("agent", json!({ "value": agent })),
		WebCall::Appearance(dark) => {
			let value = dark.map(|dark| if dark { "dark" } else { "light" });
			done("appearance", json!({ "value": value }))
		},
		WebCall::Media(media) => done("media", json!({ "value": media })),
		#[cfg(target_os = "macos")]
		WebCall::Background(value) => done("background", json!({ "value": value })),
		// An app's page answers dialogs as the engine would unless the app
		// asked to hear of them: the host's `default` holds the ones that
		// ask something.
		WebCall::Dialogs(report) => {
			done("dialogs", json!({ "policy": if report { "default" } else { "dismiss" } }))
		},
		WebCall::Dialog { accept, text } => done("dialog", json!({ "accept": accept, "text": text })),
		WebCall::Files(paths) => {
			let paths = paths.map(|paths| paths.iter().map(|path| shown(path)).collect::<Vec<_>>());
			done("files", json!({ "paths": paths }))
		},
		WebCall::Downloads(dir) => done("downloads", json!({ "dir": dir.as_deref().map(shown) })),
		WebCall::Allow(hosts) => done("allow", json!({ "hosts": hosts })),
		WebCall::Credentials(credentials) => done(
			"credentials",
			credentials.map_or_else(
				|| json!({}),
				|(username, password)| json!({ "username": username, "password": password }),
			),
		),
		WebCall::Insecure(insecure) => done("insecure", json!({ "value": insecure })),
	}
}

/// The [`WebAnswer`] the host's answer `value` to an op stands for.
///
/// # Errors
/// An answer that is not what the op answers.
pub fn answer(answers: Answers, value: &Json) -> Result<WebAnswer, String> {
	match answers {
		Answers::Done => Ok(WebAnswer::Done),
		Answers::Find => match value.get("value").and_then(Json::as_bool) {
			Some(true) => Ok(WebAnswer::Done),
			Some(false) => Ok(WebAnswer::Find { count: 0, current: None }),
			None => Err(String::from("find: no result")),
		},
		Answers::Value => Ok(WebAnswer::Value(value.get("value").map(Json::to_string))),
		Answers::Image(mime) => {
			let data = value
				.get("data")
				.and_then(Json::as_str)
				.and_then(|data| STANDARD.decode(data).ok())
				.ok_or("capture: the host's answer holds no image")?;
			let side = |key| {
				value
					.get(key)
					.and_then(Json::as_u64)
					.and_then(|side| u32::try_from(side).ok())
					.ok_or("capture: the host's answer holds no size")
			};
			Ok(WebAnswer::Image { data, mime, width: side("width")?, height: side("height")? })
		},
		Answers::Cookies => {
			let cookies = value
				.get("cookies")
				.and_then(Json::as_array)
				.ok_or("cookies: the host's answer holds no cookies")?;
			Ok(WebAnswer::Cookies(cookies.iter().map(cookie).collect()))
		},
	}
}

/// Whether `steps` hold a key stroke, which only a page holding the
/// keyboard takes.
pub fn types(steps: &[WebInput]) -> bool {
	steps
		.iter()
		.any(|step| matches!(step, WebInput::Key { .. }))
}

/// `path` as the host takes one: text.
fn shown(path: &std::path::Path) -> String {
	path.to_string_lossy().into_owned()
}

/// `world`'s name.
const fn world_name(world: WebWorld) -> &'static str {
	match world {
		WebWorld::Page => "page",
		WebWorld::Isolated => "isolated",
	}
}

/// The names of the modifiers `mods` holds (⌘ is `meta`).
fn mods(mods: Modifiers) -> Vec<&'static str> {
	[(mods.shift, "shift"), (mods.secondary, "ctrl"), (mods.alt, "alt"), (mods.primary, "meta")]
		.into_iter()
		.filter_map(|(held, name)| held.then_some(name))
		.collect()
}

/// An input step as the host takes it.
fn step(step: &WebInput) -> Result<Json, String> {
	Ok(match step {
		WebInput::Mouse { action, x, y, button, clicks, mods: held } => json!({
			"type": "mouse",
			"action": match action {
				PointerAction::Move => "move",
				PointerAction::Down => "down",
				PointerAction::Up => "up",
			},
			"x": x,
			"y": y,
			"button": match button {
				PointerButton::Primary => "left",
				PointerButton::Secondary => "right",
				PointerButton::Auxiliary => "middle",
				PointerButton::Back | PointerButton::Forward => {
					return Err(String::from(
						"input: ABHost plays the left, right and middle buttons only",
					));
				},
			},
			"clicks": clicks,
			"mods": mods(*held),
		}),
		WebInput::Wheel { x, y, dx, dy, mods: held } => {
			json!({ "type": "wheel", "x": x, "y": y, "dx": dx, "dy": dy, "mods": mods(*held) })
		},
		WebInput::Key { down, key, code, text, mods: held } => {
			let mut step = json!({
				"type": "key",
				"action": if *down { "down" } else { "up" },
				"key": key,
				"mods": mods(*held),
			});
			if let Some(code) = code {
				step["code"] = json!(code);
			}
			if let Some(text) = text {
				step["text"] = json!(text);
			}
			step
		},
		WebInput::Text(text) => json!({ "type": "text", "text": text }),
	})
}

/// A script as the host takes it.
fn script(script: &WebScript) -> Json {
	json!({
		"source": script.source,
		"world": world_name(script.world),
		"frames": if script.all_frames { "all" } else { "main" },
		"at": if script.at_end { "end" } else { "start" },
	})
}

/// A cookie as the host takes it.
fn cookie_json(cookie: &WebCookie) -> Json {
	json!({
		"name": cookie.name,
		"value": cookie.value,
		"domain": cookie.domain,
		"path": cookie.path,
		"expires": cookie.expires,
		"httpOnly": cookie.http_only,
		"secure": cookie.secure,
		"sameSite": cookie.same_site,
	})
}

/// A cookie of the host's `cookies` answer.
fn cookie(value: &Json) -> WebCookie {
	let text = |key| {
		value
			.get(key)
			.and_then(Json::as_str)
			.unwrap_or_default()
			.to_owned()
	};
	let flag = |key| value.get(key).and_then(Json::as_bool).unwrap_or(false);
	WebCookie {
		name:      text("name"),
		value:     text("value"),
		domain:    text("domain"),
		path:      text("path"),
		expires:   value.get("expires").and_then(Json::as_f64),
		http_only: flag("httpOnly"),
		secure:    flag("secure"),
		same_site: value
			.get("sameSite")
			.and_then(Json::as_str)
			.map(str::to_owned),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{Rect, WebEdit};

	#[test]
	fn calls_are_the_hosts_ops() {
		let eval = op(WebCall::Eval {
			function: "(a) => a".into(),
			args:     "[1]".into(),
			world:    WebWorld::Isolated,
			frame:    Some("side".into()),
		});
		assert_eq!(
			eval,
			Ok((
				"eval",
				json!({ "function": "(a) => a", "args": [1], "world": "isolated", "frame": "side" }),
				Answers::Value
			))
		);
		let bad = op(WebCall::Eval {
			function: String::new(),
			args:     "{}".into(),
			world:    WebWorld::Page,
			frame:    None,
		});
		assert!(bad.is_err_and(|why| why.starts_with("eval:")));
		let capture = op(WebCall::Capture {
			rect:   Some(Rect::new(1.0, 2.0, 30.0, 40.0)),
			full:   false,
			scale:  2.0,
			format: ImageEncoding::Jpeg(70),
		});
		assert_eq!(
			capture,
			Ok((
				"capture",
				json!({
					"full": false, "scale": 2.0, "format": "jpeg", "quality": 70,
					"rect": { "x": 1.0, "y": 2.0, "width": 30.0, "height": 40.0 },
				}),
				Answers::Image("image/jpeg")
			))
		);
		assert_eq!(
			op(WebCall::Edit(WebEdit::SelectAll)),
			Ok(("edit", json!({ "action": "selectAll" }), Answers::Done))
		);
		assert_eq!(
			op(WebCall::Dialogs(false)),
			Ok(("dialogs", json!({ "policy": "dismiss" }), Answers::Done))
		);
		#[cfg(target_os = "macos")]
		for value in [true, false] {
			assert_eq!(
				op(WebCall::Background(value)),
				Ok(("background", json!({ "value": value }), Answers::Done))
			);
		}
		assert_eq!(op(WebCall::Credentials(None)), Ok(("credentials", json!({}), Answers::Done)));
		assert_eq!(
			op(WebCall::Appearance(Some(true))),
			Ok(("appearance", json!({ "value": "dark" }), Answers::Done))
		);
	}

	#[test]
	fn input_steps_are_the_hosts() {
		let held = Modifiers { shift: true, primary: true, ..Modifiers::default() };
		let input = WebCall::Input(vec![
			WebInput::Mouse {
				action: PointerAction::Down,
				x:      3.0,
				y:      4.0,
				button: PointerButton::Secondary,
				clicks: 2,
				mods:   held,
			},
			WebInput::Key {
				down: true,
				key:  "a".into(),
				code: Some("KeyA".into()),
				text: None,
				mods: Modifiers::default(),
			},
			WebInput::Text("日本".into()),
		]);
		let WebCall::Input(steps) = &input else {
			unreachable!("an input call");
		};
		assert!(types(steps));
		assert_eq!(
			op(input),
			Ok((
				"input",
				json!({ "events": [
					{
						"type": "mouse", "action": "down", "x": 3.0, "y": 4.0, "button": "right",
						"clicks": 2, "mods": ["shift", "meta"],
					},
					{ "type": "key", "action": "down", "key": "a", "mods": [], "code": "KeyA" },
					{ "type": "text", "text": "日本" },
				] }),
				Answers::Done
			))
		);
		let side = op(WebCall::Input(vec![WebInput::Mouse {
			action: PointerAction::Down,
			x:      0.0,
			y:      0.0,
			button: PointerButton::Back,
			clicks: 1,
			mods:   Modifiers::default(),
		}]));
		assert!(side.is_err());
	}

	#[test]
	fn answers_are_the_engines() {
		assert_eq!(answer(Answers::Done, &json!({})), Ok(WebAnswer::Done));
		assert_eq!(answer(Answers::Value, &json!({})), Ok(WebAnswer::Value(None)));
		assert_eq!(
			answer(Answers::Value, &json!({ "value": { "a": [1, "b"] } })),
			Ok(WebAnswer::Value(Some(r#"{"a":[1,"b"]}"#.into())))
		);
		assert_eq!(
			answer(
				Answers::Image("image/png"),
				&json!({ "data": "AQID", "mime": "image/png", "width": 2, "height": 1 })
			),
			Ok(WebAnswer::Image { data: vec![1, 2, 3], mime: "image/png", width: 2, height: 1 })
		);
		assert!(answer(Answers::Image("image/png"), &json!({ "data": "?" })).is_err());
		let cookies = answer(
			Answers::Cookies,
			&json!({ "cookies": [{
				"name": "a", "value": "1", "domain": ".example.com", "path": "/", "expires": null,
				"httpOnly": true, "secure": false, "sameSite": "Lax",
			}] }),
		);
		assert_eq!(
			cookies,
			Ok(WebAnswer::Cookies(vec![WebCookie {
				name:      "a".into(),
				value:     "1".into(),
				domain:    ".example.com".into(),
				path:      "/".into(),
				expires:   None,
				http_only: true,
				secure:    false,
				same_site: Some("Lax".into()),
			}]))
		);
	}
}
