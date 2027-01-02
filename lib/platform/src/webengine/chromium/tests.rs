//! The real browser runs headless with a disposable profile. No desktop
//! window, local debugging listener, page server or user's Chrome data.
use std::{
	fs,
	time::{Duration, Instant},
};

use serde_json::json;

use super::{
	Session, drive, input, install,
	pipe::Incoming,
	protocol::{Client, Stream},
};
use crate::{
	WebCall, WebViewSnapshot,
	webengine::engine::{Input, WheelStep},
};

#[test]
fn trackpad_gain_keeps_the_anchor_and_leaves_notches_and_pinch_alone() {
	let wheel = |step, ctrl| Input::Scroll {
		x: 160.0,
		y: 320.0,
		dx: 5.0,
		dy: -32.0,
		held: stencil_input::Held { ctrl, ..Default::default() },
		step,
	};
	for (step, ctrl, dx, dy) in [
		(WheelStep::Gesture, false, 3.0, -19.2),
		(WheelStep::Notch, false, 2.0, -12.8),
		(WheelStep::Gesture, true, 2.0, -12.8),
	] {
		let (_, params) = input::event(&wheel(step, ctrl), 2.5).unwrap();
		assert_eq!(params["x"], 64.0);
		assert_eq!(params["y"], 128.0);
		assert_eq!(params["deltaX"], dx);
		assert_eq!(params["deltaY"], dy);
	}
	assert!(input::event(&wheel(WheelStep::End, false), 2.5).is_none());
}

#[track_caller]
fn until(
	cdp: &mut Session<'_>,
	method: &str,
	mut accept: impl FnMut(&mut Session<'_>, &mut serde_json::Value) -> bool,
) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let mut message = cdp.client.pending.pop_front().unwrap_or_else(|| {
			match cdp
				.client
				.incoming
				.recv_deadline(deadline)
				.unwrap_or_else(|why| panic!("waiting for {method}: {why}"))
			{
				Incoming::Message(message) => message,
				Incoming::Closed(why) => panic!("{why}"),
			}
		});
		if message["sessionId"] == cdp.target.session && message["method"] == method {
			if accept(cdp, &mut message["params"]) {
				break;
			}
		} else if message["method"] == "Page.screencastFrame" {
			cdp.client
				.post(
					message["sessionId"].as_str(),
					"Page.screencastFrameAck",
					json!({"sessionId":message["params"]["sessionId"]}),
				)
				.unwrap();
		}
	}
}

#[track_caller]
fn until_frame(
	cdp: &mut Session<'_>,
	layout: (u32, u32, f64),
	stream: &mut Stream,
	accept: impl Fn(WebViewSnapshot) -> bool,
) {
	until(cdp, "Page.screencastFrame", |cdp, params| {
		cdp.frame(params, layout, stream)
			.unwrap()
			.and_then(|frame| frame.decode())
			.is_some_and(&accept)
	});
}

fn scroll(cdp: &mut Session<'_>, delta: f64) {
	let event = Input::Scroll {
		x:    240.0,
		y:    240.0,
		dx:   0.0,
		dy:   delta,
		held: Default::default(),
		step: WheelStep::Gesture,
	};
	let (method, params) = input::event(&event, 2.0).unwrap();
	cdp.send(method, params).unwrap();
}

fn click(cdp: &mut Session<'_>, x: u32, y: u32) {
	cdp.send("Input.dispatchMouseEvent", json!({"type":"mouseMoved","x":x,"y":y}))
		.unwrap();
	for ty in ["mousePressed", "mouseReleased"] {
		cdp.send(
			"Input.dispatchMouseEvent",
			json!({"type":ty,"x":x,"y":y,"button":"left","clickCount":1}),
		)
		.unwrap();
	}
}

#[test]
#[ignore = "downloads Chrome for Testing on first use"]
fn real_chrome_paints_form_pickers_and_intercepts_undriven_uploads() {
	let dir = tempfile::tempdir().unwrap();
	let cache = std::env::var_os("STENCIL_TEST_CHROME_CACHE")
		.map_or_else(|| dir.path().join("cache"), std::path::PathBuf::from);
	let (exe, _lease) = install::install_in(&cache).unwrap();
	let mut chrome = Client::new(&exe, &dir.path().join("profile"), None, false).unwrap();
	let target = chrome.open(None).unwrap();
	let mut cdp = Session { client: &mut chrome, target: &target, focused: true };
	let layout = (400, 400, 2.0);
	cdp.size(layout).unwrap();
	let mut stream = cdp.present(true).unwrap();
	for (kind, control) in [
		("select", "<select><option>One</option><option>Two</option><option>Three</option></select>"),
		("color", "<input type=color>"),
		("date", "<input type=date>"),
		("file", "<input type=file multiple>"),
	] {
		let page = dir.path().join(format!("{kind}.html"));
		fs::write(
			&page,
			format!(
				"<!doctype html><style>body{{background:#333;margin:0}}input,select{{font-size:18px;\
				 width:180px;height:45px}}</style>{control}"
			),
		)
		.unwrap();
		cdp.send("Page.navigate", json!({"url":url::Url::from_file_path(&page).unwrap().as_str()}))
			.unwrap();
		until(&mut cdp, "Page.loadEventFired", |cdp, _| {
			cdp.eval("return location.pathname;")
				.unwrap()
				.as_str()
				.unwrap()
				.ends_with(&format!("{kind}.html"))
		});
		click(&mut cdp, if kind == "date" { 166 } else { 55 }, 21);
		match kind {
			"select" => {
				until_frame(&mut cdp, layout, &mut stream, |image| {
					let offset = (image.width as usize * 166 + 184) * 4;
					image.rgba[offset] > 190
				});
				click(&mut cdp, 54, 82);
				assert_eq!(
					cdp.eval("return document.querySelector('select').value;")
						.unwrap(),
					"Two"
				);
			},
			"file" => {
				until(&mut cdp, "Page.fileChooserOpened", |cdp, p| {
					assert_eq!(p["mode"], "selectMultiple");
					cdp.send(
						"DOM.setFileInputFiles",
						json!({"backendNodeId":p["backendNodeId"],"files":[page]}),
					)
					.unwrap();
					true
				});
				assert_eq!(
					cdp.eval("return document.querySelector('input').files[0].name;")
						.unwrap(),
					"file.html"
				);
			},
			_ => {
				until(&mut cdp, "Runtime.bindingCalled", |_, p| {
					p["name"] == "__stencilView" && p["payload"] == r#"{"picker":true}"#
				});
				let mut result = cdp
					.send("Page.captureScreenshot", json!({"format":"jpeg","quality":94}))
					.unwrap();
				let image = super::protocol::Screencast::picker(&mut result, layout)
					.unwrap()
					.decode()
					.unwrap();
				assert!(
					image.rgba[image.width as usize * 4 * 120..]
						.iter()
						.step_by(4)
						.any(|&red| red > 190),
					"{kind} picker must paint below the field"
				);
			},
		}
	}
}

#[test]
#[ignore = "downloads Chrome for Testing on first use"]
fn real_chrome_renders_receives_input_inspects_and_isolates_profiles() {
	let dir = tempfile::tempdir().unwrap();
	let cache = std::env::var_os("STENCIL_TEST_CHROME_CACHE")
		.map_or_else(|| dir.path().join("cache"), std::path::PathBuf::from);
	let (exe, _lease) = install::install_in(&cache).unwrap();
	let page = dir.path().join("page.html");
	fs::write(
		&page,
		"<!doctype html><title>Renderer</title><style>body{font-size:24px;height:4000px;background:\
		 linear-gradient(green 500px,blue 500px)}</style><input autofocus>",
	)
	.unwrap();
	let url = url::Url::from_file_path(&page).unwrap();
	let open = |cdp: &mut Session<'_>| {
		cdp.size((640, 360, 2.0)).unwrap();
		cdp.send("Page.navigate", json!({"url":url.as_str()}))
			.unwrap();
	};
	let profile = dir.path().join("profile");
	let mut chrome = Client::new(&exe, &profile, None, false).unwrap();
	let first = chrome.open(None).unwrap();
	let mut cdp = Session { client: &mut chrome, target: &first, focused: false };
	// The pane starts presenting its initial blank target before it
	// receives the real size and URL. A blank frame is not a loaded page.
	cdp.size((800, 600, 1.0)).unwrap();
	let mut stream = cdp.present(true).unwrap();
	open(&mut cdp);
	until_frame(&mut cdp, (640, 360, 2.0), &mut stream, |image| {
		if (image.width, image.height) != (1280, 720) {
			return false;
		}
		let px = &image.rgba[1280 * 4 * 300..][..4];
		px[1] > 100 && px[0] < 20 && px[2] < 20
	});
	cdp.send("Input.insertText", json!({"text":"typed"}))
		.unwrap();
	let mut drive = drive::Drive::default();
	assert_eq!(
		cdp.eval("return [document.title, document.querySelector('input').value];")
			.unwrap(),
		json!(["Renderer", "typed"])
	);
	let desktop = "return navigator.userAgent.includes(' Chrome/') && \
	               navigator.userAgentData.platform === 'macOS' && \
	               navigator.userAgentData.brands.some(b => b.brand === 'Chromium' && \
	               navigator.userAgent.includes(' Chrome/' + b.version + '.'));";
	assert_eq!(cdp.eval(desktop).unwrap(), true);
	drive::call(&mut drive, &mut cdp, WebCall::Agent(Some("Fixture".into())), None).unwrap();
	assert_eq!(cdp.eval("return navigator.userAgent;").unwrap(), "Fixture");
	drive::call(&mut drive, &mut cdp, WebCall::Agent(None), None).unwrap();
	assert_eq!(cdp.eval(desktop).unwrap(), true);
	for delta in [800.0, -800.0] {
		scroll(&mut cdp, delta);
		until(&mut cdp, "Runtime.bindingCalled", |_, p| {
			let event: serde_json::Value =
				serde_json::from_str(p["payload"].as_str().unwrap()).unwrap();
			event["y"].as_f64().is_some_and(|y| {
				event["down"] == (delta > 0.0)
					&& (y - if delta > 0.0 { 600.0 } else { 0.0 }).abs() <= 1.0
			})
		});
	}
	cdp.eval("localStorage.shared = 'yes'; return true;")
		.unwrap();
	let second = chrome.open(None).unwrap();
	let mut cdp = Session { client: &mut chrome, target: &second, focused: false };
	open(&mut cdp);
	until(&mut cdp, "Page.loadEventFired", |_, _| true);
	assert_eq!(cdp.eval("return localStorage.shared;").unwrap(), "yes");
	let inspector = chrome.open(Some(&first.id)).unwrap();
	let mut devtools = Session { client: &mut chrome, target: &inspector, focused: false };
	assert_eq!(devtools.eval("return location.protocol;").unwrap(), "devtools:");
	let tools_size = (900, 560, 2.0);
	devtools.size(tools_size).unwrap();
	let mut tools_stream = devtools.present(true).unwrap();
	until_frame(&mut devtools, tools_size, &mut tools_stream, |image| {
		// Check for painted controls on both sides, not just a devtools:
		// document loaded in a blank or cropped side panel.
		assert_eq!((image.width, image.height), (1800, 1120));
		let stride = image.width as usize * 4;
		let toolbar = &image.rgba[..stride * 56];
		[0, stride / 2].into_iter().all(|x| {
			toolbar.chunks_exact(stride).any(|row| {
				row[x..x + stride / 2]
					.iter()
					.step_by(4)
					.any(|red| red.abs_diff(toolbar[0]) > 100)
			})
		})
	});
	let tools = devtools
		.send("Browser.getWindowForTarget", json!({}))
		.unwrap();
	let mut cdp = Session { client: &mut chrome, target: &first, focused: false };
	let page = cdp.send("Browser.getWindowForTarget", json!({})).unwrap();
	assert_ne!(tools["windowId"], page["windowId"]);
	for inspecting in [true, false] {
		if inspecting {
			// Reproduce the compositor-only resize that can arrive late,
			// after Chrome has already reported the correct CSS viewport.
			cdp.send("Emulation.setVisibleSize", json!({"width":500,"height":169}))
				.unwrap();
		} else {
			cdp.send("Target.closeTarget", json!({"targetId":inspector.id}))
				.unwrap();
		}
		scroll(&mut cdp, if inspecting { 800.0 } else { -800.0 });
		until_frame(&mut cdp, (640, 360, 2.0), &mut stream, |image| {
			assert_eq!((image.width, image.height), (1280, 720));
			let px = &image.rgba[1280 * 4 * 300..][..4];
			if inspecting {
				px[2] > 220
			} else {
				px[1] > 100 && px[2] < 20
			}
		});
		assert_eq!(
			cdp.eval(
				"return [innerWidth, innerHeight, devicePixelRatio, \
				 getComputedStyle(document.body).fontSize];"
			)
			.unwrap(),
			json!([640, 360, 2, "24px"])
		);
	}
	drop(chrome);
	let mut chrome = Client::new(&exe, &profile, None, true).unwrap();
	let isolated = chrome.open(None).unwrap();
	chrome.mute(&isolated.id, true).unwrap();
	chrome.mute(&isolated.id, false).unwrap();
	let mut cdp = Session { client: &mut chrome, target: &isolated, focused: false };
	open(&mut cdp);
	until(&mut cdp, "Page.loadEventFired", |_, _| true);
	assert!(
		cdp.eval("return localStorage.getItem('shared');")
			.unwrap()
			.is_null()
	);
}
