//! Flattened CDP sessions. Live input never waits for an acknowledgement.
//! Only setup, navigation queries and explicit automation commands wait;
//! intervening events are kept in wire order for the profile worker.
use std::{
	collections::VecDeque,
	fs,
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use serde_json::{Value, json};
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_image::Limits;

use super::{
	Output,
	pipe::{Incoming, Pipe},
};
use crate::{Cursor, WebContextMenu, WebViewEvent as Event, WebViewSnapshot};

pub(super) struct Client {
	pipe:         Pipe,
	pub incoming: flume::Receiver<Incoming>,
	pub pending:  VecDeque<Value>,
	next:         u64,
	context:      Option<String>,
	audio_dir:    PathBuf,
	audio:        Option<(Target, String)>,
	agent:        String,
}

impl Client {
	pub fn new(exe: &Path, dir: &Path, proxy: Option<&str>, private: bool) -> Result<Self, String> {
		let (pipe, incoming) = Pipe::launch(exe, dir, proxy)?;
		let mut client = Self {
			pipe,
			incoming,
			pending: VecDeque::new(),
			next: 0,
			context: None,
			audio_dir: dir.join("TabAudio"),
			audio: None,
			agent: String::new(),
		};
		let version = client.send(None, "Browser.getVersion", json!({}))?;
		client.agent = required(&version, "userAgent")?.replace("HeadlessChrome/", "Chrome/");
		if private {
			let result =
				client.send(None, "Target.createBrowserContext", json!({"disposeOnDetach":true}))?;
			client.context = Some(required(&result, "browserContextId")?);
		}
		client.send(
			None,
			"Target.setDiscoverTargets",
			json!({"discover":true,"filter":[{"type":"page"}]}),
		)?;
		Ok(client)
	}

	pub fn open(&mut self, parent: Option<&str>) -> Result<Target, String> {
		let result = if let Some(parent) = parent {
			self.send(None, "Target.openDevTools", json!({"targetId":parent}))?
		} else {
			self.window("about:blank")?
		};
		let id = required(&result, "targetId")?;
		match self.attach(&id, parent.is_some()) {
			Ok(session) => Ok(Target { id, session }),
			Err(why) => {
				let _ = self.post(None, "Target.closeTarget", json!({"targetId":id}));
				Err(why)
			},
		}
	}

	fn window(&mut self, url: &str) -> Result<Value, String> {
		let mut params = json!({"url":url,"newWindow":true});
		if let Some(id) = &self.context {
			params["browserContextId"] = json!(id);
		}
		self.send(None, "Target.createTarget", params)
	}

	// CDP has no tab mute command. Load a permissionless extension only for
	// offstage pages. It has no scripts or site access: the private pipe
	// calls tabs.update in its own blank page, never in the site's world.
	fn audio_target(&mut self) -> Result<(Target, String), String> {
		let dir = &self.audio_dir;
		fs::create_dir_all(dir)
			.and_then(|()| {
				fs::write(
					dir.join("manifest.json"),
					r#"{"manifest_version":3,"name":"Tab audio","version":"1","incognito":"split"}"#,
				)
			})
			.and_then(|()| {
				fs::write(dir.join("audio.html"), "<!doctype html><title>Tab audio</title>")
			})
			.map_err(|e| format!("Cannot prepare Chromium tab audio: {e}"))?;
		let params = json!({"path":dir,"enableInIncognito":self.context.is_some()});
		let result = self.send(None, "Extensions.loadUnpacked", params)?;
		let extension = required(&result, "id")?;
		let origin = format!("chrome-extension://{extension}");
		let window = self.window(&format!("{origin}/audio.html"))?;
		let id = required(&window, "targetId")?;
		match self.audio_context(&id, &origin) {
			Ok((session, context)) => Ok((Target { id, session }, context)),
			Err(why) => {
				let _ = self.post(None, "Target.closeTarget", json!({"targetId":id}));
				Err(why)
			},
		}
	}

	fn audio_context(&mut self, id: &str, origin: &str) -> Result<(String, String), String> {
		let session = self.connect(id)?;
		// The target may still be showing its initial about:blank. Runtime
		// reports both existing and future worlds, independent of timing.
		let request = self.post(Some(&session), "Runtime.enable", json!({}))?;
		let event = self.wait(Some(&session), "tab audio", |message| {
			message["id"] == request && message["error"].is_object()
				|| message["sessionId"] == session
					&& message["method"] == "Runtime.executionContextCreated"
					&& message["params"]["context"]["origin"] == origin
					&& message["params"]["context"]["auxData"]["isDefault"] == true
		})?;
		let context = required(&event["params"]["context"], "uniqueId")?;
		Ok((session, context))
	}

	pub fn mute(&mut self, target: &str, muted: bool) -> Result<(), String> {
		if self.audio.is_none() {
			self.audio = Some(self.audio_target()?);
		}
		// Each hosted page is the first tab of its own Chrome window.
		let result = self.send(None, "Browser.getWindowForTarget", json!({"targetId":target}))?;
		let (audio, context) = self.audio.as_ref().unwrap();
		let session = audio.session.clone();
		let window = result["windowId"]
			.as_i64()
			.ok_or("No Chromium window for tab audio")?;
		let expression = format!(
			"(async () => {{
				const [tab] = await chrome.tabs.query({{windowId:{window}, index:0}});
				const updated = await chrome.tabs.update(tab.id, {{muted:{muted}}});
				return updated.mutedInfo.muted === {muted};
			}})()"
		);
		let params = json!({"expression":expression,"awaitPromise":true,"returnByValue":true,"uniqueContextId":context});
		let result = self.send(Some(&session), "Runtime.evaluate", params)?;
		if result["result"]["value"] != true {
			return Err("Chromium could not change tab audio".into());
		}
		Ok(())
	}

	pub fn retired(&mut self, id: Option<&str>, session: Option<&str>) {
		if self
			.audio
			.as_ref()
			.is_some_and(|(target, _)| target.matches(id, session))
		{
			self.audio = None;
		}
	}

	fn connect(&mut self, id: &str) -> Result<String, String> {
		let attached =
			self.send(None, "Target.attachToTarget", json!({"targetId":id,"flatten":true}))?;
		required(&attached, "sessionId")
	}

	fn attach(&mut self, id: &str, inspector: bool) -> Result<String, String> {
		let session_id = self.connect(id)?;
		let session = Some(session_id.as_str());
		self.send(session, "Page.enable", json!({}))?;
		self.send(session, "Runtime.enable", json!({}))?;
		self.send(session, "Page.setInterceptFileChooserDialog", json!({"enabled":true}))?;
		if !inspector {
			self.set_agent(&session_id, None)?;
		}
		if inspector {
			// Only the bundled DevTools frontend, never the inspected site.
			let result = self.send(
				session,
				"Runtime.evaluate",
				json!({
					"expression": UNDOCK, "awaitPromise": true, "returnByValue": true,
				}),
			)?;
			if result["result"]["value"] != true {
				return Err("Chrome DevTools could not open in a separate window".into());
			}
		} else {
			self.install_select(&session_id)?;
		}
		self.install_bridge(&session_id)?;
		Ok(session_id)
	}

	pub fn install_bridge(&mut self, session: &str) -> Result<(), String> {
		self.send(
			Some(session),
			"Runtime.addBinding",
			json!({"name":"__stencilView","executionContextName":WORLD}),
		)?;
		self.send(
			Some(session),
			"Page.addScriptToEvaluateOnNewDocument",
			json!({"worldName":WORLD,"source":BRIDGE,"runImmediately":true}),
		)?;
		Ok(())
	}

	/// Each out-of-process iframe needs its own copy, just like the
	/// main target. Chrome propagates it to same-process frames.
	pub fn install_select(&mut self, session: &str) -> Result<(), String> {
		self.send(
			Some(session),
			"Page.addScriptToEvaluateOnNewDocument",
			json!({"worldName":WORLD,"source":SELECT_PICKER,"runImmediately":true}),
		)?;
		Ok(())
	}

	// Use the installed desktop engine's version. Chromium populates the
	// optional client hints (brands, full versions, bitness) itself.
	pub fn set_agent(&mut self, session: &str, agent: Option<&str>) -> Result<(), String> {
		let params = if let Some(agent) = agent {
			json!({"userAgent":agent})
		} else {
			let os = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
			let version = format!("{}.{}.{}", os.majorVersion, os.minorVersion, os.patchVersion);
			let architecture = if cfg!(target_arch = "aarch64") {
				"arm"
			} else {
				"x86"
			};
			json!({"userAgent":self.agent, "userAgentMetadata":{
				"platform":"macOS", "platformVersion":version, "architecture":architecture,
				"model":"", "mobile":false,
			}})
		};
		self.send(Some(session), "Emulation.setUserAgentOverride", params)?;
		Ok(())
	}

	pub fn post(
		&mut self,
		session: Option<&str>,
		method: &str,
		params: Value,
	) -> Result<u64, String> {
		self.next += 1;
		let mut message = json!({"id":self.next,"method":method});
		message["params"] = params;
		if let Some(session) = session {
			message["sessionId"] = json!(session);
		}
		self.pipe.write(&message)?;
		Ok(self.next)
	}

	fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value, String> {
		let id = self.post(session, method, params)?;
		let mut message = self.wait(session, method, |message| message["id"] == id)?;
		result(&mut message, method)
	}

	fn wait(
		&mut self,
		session: Option<&str>,
		method: &str,
		accept: impl Fn(&Value) -> bool,
	) -> Result<Value, String> {
		let deadline = Instant::now() + Duration::from_secs(15);
		loop {
			let message = match self.incoming.recv_deadline(deadline) {
				Ok(Incoming::Message(value)) => value,
				Ok(Incoming::Closed(why)) => return Err(why),
				Err(flume::RecvTimeoutError::Disconnected) => return Err("Chrome exited".into()),
				Err(flume::RecvTimeoutError::Timeout) => {
					return Err(format!("Chrome did not answer {method}"));
				},
			};
			if accept(&message) {
				return Ok(message);
			}
			// A dialog can suspend the very script we are waiting for. Let
			// the owner decide it before processing any more requests.
			let blocked = message["method"] == "Page.javascriptDialogOpening"
				&& message["sessionId"].as_str() == session;
			if self.pending.len() >= 4096 {
				return Err(format!("Chrome event backlog while waiting for {method}"));
			}
			self.pending.push_back(message);
			if blocked {
				return Err(format!("{method} interrupted by a dialog"));
			}
		}
	}
}

pub(super) fn result(message: &mut Value, method: &str) -> Result<Value, String> {
	if let Some(reason) = message["error"]["message"].as_str() {
		return Err(format!("{method}: {reason}"));
	}
	Ok(message["result"].take())
}

fn required(value: &Value, key: &str) -> Result<String, String> {
	value[key]
		.as_str()
		.map(str::to_owned)
		.ok_or_else(|| format!("Chrome did not return {key}"))
}

pub(super) struct Target {
	pub id:      String,
	pub session: String,
}

impl Target {
	pub fn matches(&self, id: Option<&str>, session: Option<&str>) -> bool {
		id == Some(self.id.as_str()) || session == Some(self.session.as_str())
	}
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stream {
	Off,
	Active,
	Refreshing,
}

pub(super) struct Session<'a> {
	pub client:  &'a mut Client,
	pub target:  &'a Target,
	#[cfg(feature = "webview-drive")]
	pub focused: bool,
}

impl Session<'_> {
	#[cfg(feature = "webview-drive")]
	pub const fn focused(&self) -> bool {
		self.focused
	}

	#[cfg(feature = "webview-drive")]
	pub const fn next_id(&self) -> u64 {
		self.client.next + 1
	}

	pub fn send(&mut self, method: &str, params: Value) -> Result<Value, String> {
		self.client.send(Some(&self.target.session), method, params)
	}

	pub fn post(&mut self, method: &str, params: Value) -> Result<u64, String> {
		self.client.post(Some(&self.target.session), method, params)
	}

	/// Cross-site iframes have their own renderer, even on undriven pages.
	/// This setting isn't inherited by nested frames.
	pub fn watch_frames(&mut self) -> Result<(), String> {
		self.send(
			"Target.setAutoAttach",
			json!({
				"autoAttach":true, "waitForDebuggerOnStart":true, "flatten":true,
				"filter":[{"type":"iframe"}]
			}),
		)?;
		Ok(())
	}

	pub fn size(&mut self, (w, h, scale): (u32, u32, f64)) -> Result<(), String> {
		self.post(
			"Emulation.setDeviceMetricsOverride",
			json!({"width":w,"height":h,"deviceScaleFactor":scale,"mobile":false}),
		)?;
		Ok(())
	}

	/// Chrome can briefly have no active renderer during a navigation.
	/// In that case start the stream when the main frame commits.
	pub fn present(&mut self, visible: bool) -> Result<Stream, String> {
		if !visible {
			self.post("Page.stopScreencast", json!({}))?;
			return Ok(Stream::Off);
		}
		// Keep encoding pipelined without building a backlog of old scroll
		// positions. Chrome retains the final frame even if both slots are full.
		match self.send(
			"Page.startScreencast",
			json!({
				"format":"jpeg","quality":94,"maxFramesInFlight":2,"sendLastFrame":true,
			}),
		) {
			Ok(_) => Ok(Stream::Active),
			Err(e) if e.contains("Not attached to an active page") => Ok(Stream::Off),
			Err(e) => Err(e),
		}
	}

	pub fn frame(
		&mut self,
		params: &mut Value,
		(width, height, scale): (u32, u32, f64),
		stream: &mut Stream,
	) -> Result<Option<Screencast>, String> {
		self.post("Page.screencastFrameAck", json!({"sessionId":params["sessionId"]}))?;
		if *stream == Stream::Off {
			return Ok(None);
		}
		// Chrome can resize the backing surface independently of the CSS
		// viewport when DevTools docks or undocks. Never stretch that crop
		// over the pane. Reassert its layout even if innerWidth didn't change.
		let meta = &params["metadata"];
		if meta["deviceWidth"].as_f64() != Some(f64::from(width))
			|| meta["deviceHeight"].as_f64() != Some(f64::from(height))
		{
			// An unchanged CSS layout doesn't force another paint. Request
			// a fresh frame once, not for every stale JPEG already in flight.
			if *stream == Stream::Active {
				self.size((width, height, scale))?;
				self.present(false)?;
				*stream = match self.present(true)? {
					Stream::Off => Stream::Off,
					_ => Stream::Refreshing,
				};
			}
			return Ok(None);
		}
		*stream = Stream::Active;
		let Value::String(data) = params["data"].take() else {
			return Ok(None);
		};
		Ok(Some(Screencast { data, width, height }))
	}

	#[cfg(all(test, feature = "webview-drive"))]
	pub fn eval(&mut self, body: &str) -> Result<Value, String> {
		let tree = self.send("Page.getFrameTree", json!({}))?;
		let world = self.send(
			"Page.createIsolatedWorld",
			json!({"frameId":tree["frameTree"]["frame"]["id"],"worldName":WORLD}),
		)?;
		let mut reply = self.send("Runtime.evaluate",json!({"contextId":world["executionContextId"],"expression":format!("(() => {{ {body} }})()"),"returnByValue":true}))?;
		Ok(reply["result"]["value"].take())
	}
}

pub(super) struct Screencast {
	data:   String,
	width:  u32,
	height: u32,
}

impl Screencast {
	pub fn picker(result: &mut Value, (width, height, _): (u32, u32, f64)) -> Option<Self> {
		let Value::String(data) = result["data"].take() else {
			return None;
		};
		Some(Self { data, width, height })
	}

	pub fn decode(self) -> Option<WebViewSnapshot> {
		let bytes = STANDARD.decode(self.data).ok()?;
		let limits = Limits { side: 16384, pixels: 40_000_000 };
		let image = stencil_image::decode_system(&bytes, limits)?;
		// During a resize the first JPEG can still have the old aspect
		// ratio even when its metadata already names the new surface.
		let w = u64::from(image.width) * u64::from(self.height);
		let h = u64::from(image.height) * u64::from(self.width);
		if w.abs_diff(h) > u64::from(self.width.max(self.height)) {
			return None;
		}
		Some(WebViewSnapshot {
			width:  image.width,
			height: image.height,
			rgba:   bytemuck::allocation::cast_vec(image.pixels),
		})
	}
}

// Target.openDevTools defaults to docking inside Chrome's headless window.
// The native inspector has its own surface. Use the bundled frontend's dock
// controller after it initializes, not the initial HTML's "undocked" class.
const UNDOCK: &str = r"(async () => {
 if (location.protocol !== 'devtools:') return false;
 const {DockController} = await import('./ui/legacy/legacy.js');
 if (!document.querySelector('.root-view')) await new Promise(resolve => {
   const observer = new MutationObserver(() => {
     if (document.querySelector('.root-view')) { observer.disconnect(); resolve(); }
   });
   observer.observe(document, {childList:true, subtree:true});
 });
 const controller = DockController.DockController.instance();
 if (controller.dockSide() !== 'undocked') {
   const done = controller.once('AfterDockSideChanged');
   controller.setDockSide('undocked');
   await done;
 }
 return controller.dockSide() === 'undocked';
})()";

pub(super) const WORLD: &str = "stencilChrome";

// macOS's native select menu has no window in a headless target.
// Ask Blink to paint its own picker in the document's top layer.
const SELECT_PICKER: &str = r#"(() => {
   const sheet = new CSSStyleSheet();
   sheet.replaceSync(`
     :where(select:not([multiple]):is(:not([size]),[size="0"],[size="1"])),
     :where(select)::picker(select) { appearance: base-select; }
     :where(select:not([multiple]):is(:not([size]),[size="0"],[size="1"])) {
       background-color: Field; color: FieldText;
     }
   `);
   document.adoptedStyleSheets.push(sheet);
})()"#;

// The binding exists only in this isolated world. Only presentation
// metadata comes back through it, never commands or navigation requests.
const BRIDGE: &str = r#"(() => {
 const post = value => __stencilView(JSON.stringify(value));
 // A date or color picker is a separate widget. It is included only
 // in compositor snapshots, not the page's ordinary screencast.
 let picker;
 const watch = e => {
   const el = e.composedPath()[0];
   if (!e.isTrusted || !(el instanceof HTMLInputElement) ||
       !/^(date|datetime-local|month|week|time|color)$/.test(el.type) || picker) return;
   requestAnimationFrame(function tick() {
     if (!el.matches(':open')) {
       if (picker === el) { picker = null; post({picker:false}); }
       return;
     }
     if (picker && picker !== el) return;
     picker = el;
     post({picker:true});
     setTimeout(() => requestAnimationFrame(tick), 50);
   });
 };
 addEventListener('click', watch, true);
 addEventListener('keydown', watch, true);
 let last;
 addEventListener('pointerover', e => {
   const cursor = getComputedStyle(e.target).cursor.split(',').pop().trim();
   if (cursor !== last) post({cursor:last=cursor});
 }, true);
 addEventListener('contextmenu', e => {
   if (e.defaultPrevented || !e.isTrusted) return;
   e.preventDefault();
   const el = e.target;
   post({menu:true, link:el.closest('a[href]')?.href, image:el.closest('img')?.src,
         editable:el.isContentEditable || el.matches('input,textarea'),
         selection:!getSelection().isCollapsed || el.selectionStart < el.selectionEnd});
 });
 if (top !== window) return;
 // The headless compositor reports a zero screencast offset even when
 // the document has scrolled. Use the document's CSS pixels instead.
 let y = scrollY;
 addEventListener('scroll', () => {
   const next = scrollY;
   if (next !== y) post({y:next, down:next > y});
   y = next;
 }, {passive:true});
 let icon;
 const update = () => {
   const url = document.querySelector('link[rel~="icon"]')?.href || new URL('/favicon.ico',location.href).href;
   if (url !== icon) post({icon:icon=url});
 };
 addEventListener('DOMContentLoaded', () => {
   if (!/^https?:$/.test(location.protocol)) return;
   update();
   if (document.head) new MutationObserver(update).observe(document.head,{childList:true,subtree:true,attributes:true,attributeFilter:['href','rel']});
 }, {once:true});
})()"#;

pub(super) fn binding(
	output: &Output,
	params: &Value,
	(back, forward): (bool, bool),
) -> Option<bool> {
	if params["name"] != "__stencilView" {
		return None;
	}
	let value = serde_json::from_str::<Value>(params["payload"].as_str()?).ok()?;
	if let Some(name) = value["cursor"].as_str() {
		let cursor = Cursor::ALL
			.iter()
			.copied()
			.find(|c| c.name() == name)
			.unwrap_or_default();
		output.post(move |view| (view.cursor)(cursor));
	} else if let Some(y) = value["y"].as_f64() {
		output.report(Event::Scrolled { y, down: value["down"] == true });
	} else if let Some(url) = value["icon"].as_str() {
		output.report(Event::Icon(url.to_owned()));
	} else if value["menu"] == true {
		output.report(Event::ContextMenu(WebContextMenu {
			link: value["link"].as_str().map(str::to_owned),
			image: value["image"].as_str().map(str::to_owned),
			editable: value["editable"] == true,
			selection: value["selection"] == true,
			back,
			forward,
			..WebContextMenu::default()
		}));
	}
	value["picker"].as_bool()
}
