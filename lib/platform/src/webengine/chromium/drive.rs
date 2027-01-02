//! Driven pages on the session of the embedded Chromium target. The worker
//! already subscribes to `Page` and `Runtime` before the first call; keep
//! track of execution contexts from then on, but install the app's bridge
//! and report page events only once the page is driven.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{Session, worker::Child};
use crate::{
	DialogKind, ImageEncoding, Modifiers, PointerAction, Rect, WebAnswer, WebCall, WebCookie,
	WebEdit, WebInput, WebPageEvent, WebScript, WebWorld,
	webcall::FIND_SCRIPT,
	webdrive::{
		ARGS, EXTENT, FRAME, MESSAGE,
		cdp::{
			BINDING, HANDLERS, button, clip, decoded, evaluated, held, image, key_event, modifiers,
			posted, wrap,
		},
		eval_body, tagged,
	},
	webview::SCRIPT_WORLD,
};

/// A world of one frame's document. Unlike a numeric execution context id,
/// `unique` can't be reused by a new renderer after cross-process navigation.
struct Context {
	frame:  String,
	world:  WebWorld,
	unique: String,
}

/// The dialog held for the next `WebCall::Dialog`.
struct Dialog {
	default: Option<String>,
}

/// The app's last successful settings belong to the tab, not the target
/// Chromium happens to be using for it.
#[derive(Default)]
struct Settings {
	scripts:  Vec<WebScript>,
	agent:    Option<String>,
	dark:     Option<bool>,
	media:    Option<String>,
	insecure: bool,
}

/// Resume setup after a transient CDP failure without reinstalling the
/// handlers already registered on this target.
#[derive(Default, PartialEq, Eq)]
enum Setup {
	#[default]
	New,
	Bound,
	Page,
	Both,
	Ready,
}

#[derive(Default)]
pub(super) struct Drive {
	driven:             bool,
	settings:           Settings,
	/// Whether the worker should leave JavaScript dialogs for the app to answer.
	pub(super) dialogs: bool,

	buttons:             u32,
	page:                Documents,
	pub(super) children: Vec<Child>,
}

#[derive(Default)]
pub(super) struct Documents {
	subframe:   bool,
	setup:      Setup,
	main:       String,
	urls:       HashMap<String, String>,
	contexts:   HashMap<i64, Context>,
	frames:     HashMap<String, String>,
	script_ids: Vec<String>,
	dialog:     Option<Dialog>,
	chooser:    Option<(String, i64)>,
}

/// Renderer work must not block the worker that delivers input, answers
/// dialogs and acknowledges frames for every tab of this profile.
pub(super) enum Reply {
	Now(WebAnswer),
	Waiting { id: u64, work: Work },
}

pub(super) enum Work {
	Eval(bool),
	Measure { rect: Option<Rect>, full: bool, scale: f64, format: ImageEncoding },
	Capture(ImageEncoding),
	Pdf,
	Files,
	Input { end: u64, remaining: u64 },
}

impl Work {
	pub fn accepts(&self, first: u64, id: u64) -> bool {
		match self {
			Self::Input { end, .. } => (first..*end).contains(&id),
			_ => first == id,
		}
	}

	pub fn finish(
		self,
		cdp: &mut Session<'_>,
		first: u64,
		message: &mut Value,
	) -> Result<Reply, String> {
		use super::protocol::result;
		Ok(Reply::Now(match self {
			Self::Eval(find) => answer(result(message, "Runtime.evaluate"), find)?,
			Self::Measure { rect, full, scale, format } => {
				let text = evaluated(result(message, "Runtime.evaluate"))?;
				return Drive::capture(cdp, &text, rect, full, scale, format);
			},
			Self::Capture(format) => image(&result(message, "Page.captureScreenshot")?, format)?,
			Self::Pdf => WebAnswer::Pdf(decoded(&result(message, "Page.printToPDF")?, "pdf")?),
			Self::Files => {
				result(message, "DOM.setFileInputFiles")?;
				WebAnswer::Done
			},
			Self::Input { end, remaining } => {
				result(message, "Input")?;
				// A batch gets contiguous request ids, but acknowledgements
				// (especially for focus changes) may arrive out of order.
				if remaining > 1 {
					return Ok(Reply::Waiting {
						id:   first,
						work: Self::Input { end, remaining: remaining - 1 },
					});
				}
				WebAnswer::Done
			},
		}))
	}
}

fn answer(value: Result<Value, String>, find: bool) -> Result<WebAnswer, String> {
	let result = tagged(&evaluated(value)?)?;
	if !find {
		return Ok(result);
	}
	match result {
		WebAnswer::Value(Some(found)) if found == "true" => Ok(WebAnswer::Done),
		WebAnswer::Value(Some(found)) if found == "false" => {
			Ok(WebAnswer::Find { count: 0, current: None })
		},
		_ => Err(String::from("find: no result")),
	}
}

pub(super) fn call(
	drive: &mut Drive,
	cdp: &mut Session<'_>,
	op: WebCall,
	world: Option<&str>,
) -> Result<Reply, String> {
	if !matches!(op, WebCall::Capture { .. } | WebCall::Pdf | WebCall::Input(_) | WebCall::Edit(_)) {
		drive.start(cdp)?;
	}
	match op {
		WebCall::Find { text, backwards } => {
			let args = json!([text, backwards]).to_string();
			let id = drive
				.page
				.eval(cdp, FIND_SCRIPT, args, WebWorld::Isolated, None)?;
			return Ok(Reply::Waiting { id, work: Work::Eval(true) });
		},
		WebCall::Eval { function, args, world, frame } => {
			let frame = frame.as_deref();
			let id = if let Some(child) = frame.and_then(|name| {
				drive
					.children
					.iter()
					.find(|c| c.documents.frames.contains_key(name))
			}) {
				let mut sub =
					Session { client: cdp.client, target: &child.target, focused: cdp.focused };
				child
					.documents
					.eval(&mut sub, &function, args, world, frame)?
			} else {
				drive.page.eval(cdp, &function, args, world, frame)?
			};
			return Ok(Reply::Waiting { id, work: Work::Eval(false) });
		},
		WebCall::Capture { rect, full, scale, format } => {
			if !(scale.is_finite() && scale > 0.0) {
				return Err(format!("capture: the scale must be positive, not {scale}"));
			}
			let context =
				world.ok_or_else(|| stencil_i18n::tr!("web_error.not_loaded").into_owned())?;
			let measure = format!(
				"[innerWidth, innerHeight, devicePixelRatio, scrollX, scrollY].join() + ',' + {EXTENT}"
			);
			let id = cdp.post(
				"Runtime.evaluate",
				json!({"expression":measure,"uniqueContextId":context,"returnByValue":true}),
			)?;
			return Ok(Reply::Waiting { id, work: Work::Measure { rect, full, scale, format } });
		},
		WebCall::Pdf => {
			let id = cdp.post("Page.printToPDF", json!({ "printBackground": true }))?;
			return Ok(Reply::Waiting { id, work: Work::Pdf });
		},
		WebCall::Input(steps) => {
			if !steps.is_empty() {
				return with_focus(cdp, |cdp| {
					for step in steps {
						drive.play(cdp, step)?;
					}
					Ok(())
				});
			}
		},
		WebCall::Edit(edit) => return with_focus(cdp, |cdp| edit_selection(cdp, edit)),
		WebCall::Cookies => {
			// On the page session Storage uses this target's storage partition.
			let mut answer = cdp.send("Storage.getCookies", json!({}))?;
			let cookies = answer["cookies"]
				.as_array_mut()
				.ok_or("cookies: no cookie list")?;
			return cookies
				.iter_mut()
				.map(cookie)
				.collect::<Result<_, _>>()
				.map(WebAnswer::Cookies)
				.map(Reply::Now);
		},
		WebCall::SetCookie(cookie) => {
			let answer = cdp.send("Network.setCookie", cookie_params(cookie)?)?;
			if answer["success"] != true {
				return Err(String::from("setCookie: Chromium rejected the cookie"));
			}
		},
		WebCall::DeleteCookie { name, domain, path } => {
			cdp.send(
				"Network.deleteCookies",
				json!({ "name": name, "domain": domain, "path": path }),
			)?;
		},
		WebCall::Scripts(scripts) => {
			drive.for_each_session(cdp, |session, docs, _| {
				set_scripts(session, &mut docs.script_ids, &scripts)
			})?;
			drive.settings.scripts = scripts;
		},
		WebCall::Agent(agent) => {
			drive.for_each_session(cdp, |session, _, _| {
				session
					.client
					.set_agent(&session.target.session, agent.as_deref())
			})?;
			drive.settings.agent = agent;
		},
		WebCall::Appearance(dark) => {
			drive.for_each_session(cdp, |session, _, settings| {
				emulate(session, dark, settings.media.as_deref())
			})?;
			drive.settings.dark = dark;
		},
		WebCall::Media(media) => {
			drive.for_each_session(cdp, |session, _, settings| {
				emulate(session, settings.dark, media.as_deref())
			})?;
			drive.settings.media = media;
		},
		WebCall::Dialogs(report) => {
			if !report && drive.page.dialog.is_some() {
				drive.page.answer_dialog(cdp, false, None)?;
			}
			if !report {
				drive.clear_chooser();
			}
			drive.dialogs = report;
		},
		WebCall::Dialog { accept, text } => drive.page.answer_dialog(cdp, accept, text)?,
		WebCall::Files(paths) => {
			let (target, docs) = drive
				.children
				.iter_mut()
				.find(|c| c.documents.chooser.is_some())
				.map_or((cdp.target, &mut drive.page), |c| (&c.target, &mut c.documents));
			let (_, node) = docs
				.chooser
				.as_ref()
				.ok_or_else(|| stencil_i18n::tr!("web_error.no_file_chooser").into_owned())?;
			// Interception suppressed the native chooser. Cancel by releasing
			// the held request, not by clearing an existing selection.
			if let Some(paths) = paths {
				let mut params = json!({ "backendNodeId": node });
				params["files"] = serde_json::to_value(paths).map_err(|e| format!("files: {e}"))?;
				let mut session = Session { client: cdp.client, target, focused: cdp.focused };
				// A change handler can open a dialog. Keep servicing the
				// profile until the page lets the assignment complete.
				let id = session.post("DOM.setFileInputFiles", params)?;
				docs.chooser = None;
				return Ok(Reply::Waiting { id, work: Work::Files });
			}
			docs.chooser = None;
		},
		WebCall::Insecure(ignore) => {
			set_insecure(cdp, ignore)?;
			drive.settings.insecure = ignore;
		},
		// Even Page.setDownloadBehavior changes the whole browser context.
		WebCall::Downloads(_) => {
			return Err(String::from("downloads: Chromium has no per-tab download directory"));
		},
		// A request filter on just this session would miss other processes.
		WebCall::Allow(_) => {
			return Err(String::from("allow: Chromium cannot restrict all requests of this tab"));
		},
		WebCall::Credentials(_) => {
			return Err(String::from(
				"credentials: Chromium authentication interception is unavailable",
			));
		},
	}
	Ok(Reply::Now(WebAnswer::Done))
}

impl Drive {
	/// Drop even partially installed target state, but not the app's policy.
	pub(super) fn detach(&mut self) {
		*self = Self {
			driven: self.driven,
			settings: std::mem::take(&mut self.settings),
			dialogs: self.dialogs,
			..Self::default()
		};
	}

	/// A profile conflict or a failed install can precede the app's
	/// initial policy calls. Apply those settings before the first load
	/// on retry, including any resets from a subsequent release.
	pub(super) fn configure_detached(&mut self, op: WebCall) -> Result<WebAnswer, String> {
		match op {
			WebCall::Scripts(scripts) => self.settings.scripts = scripts,
			WebCall::Agent(agent) => self.settings.agent = agent,
			WebCall::Appearance(dark) => self.settings.dark = dark,
			WebCall::Media(media) => self.settings.media = media,
			WebCall::Insecure(ignore) => self.settings.insecure = ignore,
			WebCall::Dialogs(report) => self.dialogs = report,
			_ => return Err("Chromium is not running".into()),
		}
		self.driven = true;
		Ok(WebAnswer::Done)
	}

	/// A replacement target needs its overrides and scripts before navigation.
	/// Don't install a bridge on tabs the app has never driven.
	pub(super) fn restore(&mut self, cdp: &mut Session<'_>) -> Result<(), String> {
		if self.driven {
			self.start(cdp).inspect_err(|_| self.detach())?;
		}
		Ok(())
	}

	fn start(&mut self, cdp: &mut Session<'_>) -> Result<(), String> {
		if !self.driven || self.page.setup != Setup::Ready {
			self.for_each_session(cdp, |session, docs, settings| docs.start(session, settings))?;
			self.driven = true;
		}
		Ok(())
	}

	fn for_each_session(
		&mut self,
		cdp: &mut Session<'_>,
		mut apply: impl FnMut(&mut Session<'_>, &mut Documents, &Settings) -> Result<(), String>,
	) -> Result<(), String> {
		apply(cdp, &mut self.page, &self.settings)?;
		// A renderer may vanish while a previous command is in flight.
		// Its queued detach will remove the child and any held chooser.
		// Don't let that renderer veto a reset for the other documents.
		let mut failed = None;
		for child in &mut self.children {
			let mut sub =
				Session { client: cdp.client, target: &child.target, focused: cdp.focused };
			if let Err(why) = apply(&mut sub, &mut child.documents, &self.settings)
				&& !why.ends_with(": Session with given id not found.")
				&& !sub.client.pending.iter().any(|event| {
					(event["method"] == "Target.detachedFromTarget"
						&& event["params"]["sessionId"] == child.target.session)
						|| (event["method"] == "Inspector.detached"
							&& event["sessionId"] == child.target.session)
				}) {
				failed.get_or_insert(why);
			}
		}
		failed.map_or(Ok(()), Err)
	}

	fn clear_chooser(&mut self) {
		self.page.chooser = None;
		for child in &mut self.children {
			child.documents.chooser = None;
		}
	}

	pub(super) fn hold_chooser(
		&mut self,
		session: &str,
		main: &str,
		frame: String,
		node: i64,
	) -> bool {
		self.clear_chooser();
		let docs = if main == session {
			&mut self.page
		} else if let Some(child) = self
			.children
			.iter_mut()
			.find(|c| c.target.session == session)
		{
			&mut child.documents
		} else {
			return false;
		};
		docs.chooser = Some((frame, node));
		true
	}

	pub(super) fn event(&mut self, method: &str, params: &Value) -> Option<WebPageEvent> {
		if !self.dialogs && method == "Page.javascriptDialogOpening" {
			return None;
		}
		self.page.event(method, params)
	}

	pub(super) fn has_chooser(&self) -> bool {
		self.page.chooser.is_some()
			|| self
				.children
				.iter()
				.any(|child| child.documents.chooser.is_some())
	}

	pub(super) fn child_event(
		&mut self,
		session: &str,
		method: &str,
		params: &Value,
	) -> Option<WebPageEvent> {
		let child = self
			.children
			.iter_mut()
			.find(|c| c.target.session == session)?;
		child.documents.event(method, params)
	}

	pub(super) fn prepare_child(&self, cdp: &mut Session<'_>) -> Result<Documents, String> {
		let mut docs = Documents { subframe: true, ..Documents::default() };
		if self.driven {
			docs.start(cdp, &self.settings)?;
		}
		Ok(docs)
	}
}

impl Documents {
	/// Install the host's scripts separately from replaceable app scripts. A
	/// partial setup must not register duplicate handlers on the next call.
	fn start(&mut self, cdp: &mut Session<'_>, settings: &Settings) -> Result<(), String> {
		if self.setup == Setup::Ready {
			return Ok(());
		}
		let tree = cdp.send("Page.getFrameTree", json!({}))?;
		let root = &tree["frameTree"];
		if !self.subframe {
			root["frame"]["id"]
				.as_str()
				.ok_or("drive: no main frame")?
				.clone_into(&mut self.main);
		}
		self.urls.clear();
		frame_urls(root, &mut self.urls);
		if self.setup == Setup::New {
			cdp.send("Network.enable", json!({}))?;
			cdp.send("Runtime.addBinding", json!({ "name": BINDING }))?;
			self.setup = Setup::Bound;
		}
		if self.setup != Setup::Both {
			let handlers = HANDLERS
				.replace("__BINDING__", BINDING)
				.replace("__MESSAGE__", MESSAGE)
				.replace("__FRAME__", FRAME);
			if self.setup == Setup::Bound {
				register(cdp, handlers.clone(), WebWorld::Page, true)?;
				self.setup = Setup::Page;
			}
			register(cdp, handlers, WebWorld::Isolated, true)?;
			self.setup = Setup::Both;
		}
		if let Some(agent) = &settings.agent {
			cdp.client.set_agent(&cdp.target.session, Some(agent))?;
		}
		if settings.dark.is_some() || settings.media.is_some() {
			emulate(cdp, settings.dark, settings.media.as_deref())?;
		}
		if settings.insecure && !self.subframe {
			set_insecure(cdp, true)?;
		}
		set_scripts(cdp, &mut self.script_ids, &settings.scripts)?;
		self.setup = Setup::Ready;
		Ok(())
	}

	fn event(&mut self, method: &str, params: &Value) -> Option<WebPageEvent> {
		match method {
			"Runtime.executionContextCreated" => {
				let context = &params["context"];
				let aux = &context["auxData"];
				let world = if aux["isDefault"] == true {
					WebWorld::Page
				} else if context["name"] == SCRIPT_WORLD {
					WebWorld::Isolated
				} else {
					return None;
				};
				self.contexts.insert(context["id"].as_i64()?, Context {
					frame: aux["frameId"].as_str()?.to_owned(),
					world,
					unique: context["uniqueId"].as_str()?.to_owned(),
				});
			},
			"Runtime.executionContextDestroyed" => {
				self
					.contexts
					.remove(&params["executionContextId"].as_i64()?);
			},
			"Runtime.executionContextsCleared" => self.clear_contexts(),
			_ if self.setup != Setup::Ready => return None,
			"Runtime.bindingCalled" if params["name"] == BINDING => {
				let context = self.contexts.get(&params["executionContextId"].as_i64()?)?;
				let (kind, _, _, body) = posted(params["payload"].as_str()?)?;
				// A page can call the binding directly. Only CDP can vouch for
				// the sender's frame, world and document URL.
				let url = self.urls.get(&context.frame)?.clone();
				let main = context.frame == self.main;
				let body = body.to_owned();
				if kind == 'f' {
					self.frames.insert(body.clone(), context.frame.clone());
					return Some(WebPageEvent::Frame { name: body, main, url });
				}
				return Some(WebPageEvent::Message { body, world: context.world, main, url });
			},
			"Page.frameDetached" => self.forget_frame(params["frameId"].as_str()?),
			"Page.frameNavigated" => {
				let frame = &params["frame"];
				let id = frame["id"].as_str()?;
				let main = !self.subframe && !frame["parentId"].is_string();
				if main {
					self.clear_contexts();
					self.urls.clear();
					id.clone_into(&mut self.main);
				} else {
					self.forget_frame(id);
				}
				let url = frame_url(frame)?;
				let committed = main.then(|| WebPageEvent::Committed(url.clone()));
				self.urls.insert(id.to_owned(), url);
				return committed;
			},
			"Page.navigatedWithinDocument" => {
				let url = self.urls.get_mut(params["frameId"].as_str()?)?;
				params["url"].as_str()?.clone_into(url);
			},
			"Page.loadEventFired" => {
				return Some(WebPageEvent::Loaded(self.urls.get(&self.main)?.clone()));
			},
			"Page.javascriptDialogOpening" if !self.subframe => {
				let kind = match params["type"].as_str()? {
					"alert" => DialogKind::Alert,
					"confirm" => DialogKind::Confirm,
					"prompt" => DialogKind::Prompt,
					"beforeunload" => DialogKind::BeforeUnload,
					_ => return None,
				};
				let default = (kind == DialogKind::Prompt).then(|| {
					params["defaultPrompt"]
						.as_str()
						.unwrap_or_default()
						.to_owned()
				});
				self.dialog = Some(Dialog { default: default.clone() });
				return Some(WebPageEvent::Dialog {
					kind,
					message: params["message"].as_str()?.to_owned(),
					default,
					url: params["url"].as_str()?.to_owned(),
				});
			},
			"Page.javascriptDialogClosed" => self.dialog = None,
			"Network.responseReceived" if params["type"] == "Document" => {
				let response = &params["response"];
				let headers = response["headers"]
					.as_object()?
					.iter()
					.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
					.collect();
				return Some(WebPageEvent::Response {
					url: response["url"].as_str()?.to_owned(),
					status: u16::try_from(response["status"].as_u64()?).ok()?,
					mime: response["mimeType"].as_str()?.to_owned(),
					headers,
					main: params["frameId"] == self.main,
				});
			},
			_ => {},
		}
		None
	}

	fn clear_contexts(&mut self) {
		self.contexts.clear();
		self.frames.clear();
		self.chooser = None;
	}

	fn forget_frame(&mut self, id: &str) {
		self.urls.remove(id);
		self.contexts.retain(|_, context| context.frame != id);
		self.frames.retain(|_, frame| frame != id);
		if self.chooser.as_ref().is_some_and(|(frame, _)| frame == id) {
			self.chooser = None;
		}
	}

	fn answer_dialog(
		&mut self,
		cdp: &mut Session<'_>,
		accept: bool,
		text: Option<String>,
	) -> Result<(), String> {
		let dialog = self
			.dialog
			.as_ref()
			.ok_or_else(|| stencil_i18n::tr!("web_error.no_open_dialog").into_owned())?;
		let mut params = json!({ "accept": accept });
		if accept && let Some(text) = text.as_ref().or(dialog.default.as_ref()) {
			params["promptText"] = json!(text);
		}
		cdp.send("Page.handleJavaScriptDialog", params)?;
		self.dialog = None;
		Ok(())
	}

	fn eval(
		&self,
		cdp: &mut Session<'_>,
		function: &str,
		args: String,
		world: WebWorld,
		frame: Option<&str>,
	) -> Result<u64, String> {
		let expression = format!(
			"(async () => {{\nconst {ARGS} = {};\n{}\n}})()",
			Value::String(args),
			eval_body(function)
		);
		let params = self.eval_params(cdp, expression, world, frame)?;
		cdp.post("Runtime.evaluate", params)
	}

	fn eval_params(
		&self,
		cdp: &mut Session<'_>,
		expression: String,
		world: WebWorld,
		frame: Option<&str>,
	) -> Result<Value, String> {
		let mut params = json!({ "awaitPromise": true, "returnByValue": true });
		params["expression"] = Value::String(expression);
		if frame.is_some() || world == WebWorld::Isolated {
			let id = match frame {
				Some(name) => self
					.frames
					.get(name)
					.ok_or_else(|| format!("eval: no frame named {name:?}"))?,
				None => &self.main,
			};
			if let Some(context) = self
				.contexts
				.values()
				.find(|c| c.world == world && c.frame == *id)
			{
				params["uniqueContextId"] = json!(context.unique);
			} else if world == WebWorld::Isolated {
				// The first call can precede the context-created event for the
				// freshly installed script. Chromium reuses the named world.
				let world = cdp.send(
					"Page.createIsolatedWorld",
					json!({ "frameId": id, "worldName": SCRIPT_WORLD }),
				)?;
				let context = world["executionContextId"]
					.as_i64()
					.ok_or("eval: no isolated world")?;
				params["contextId"] = json!(context);
			} else {
				return Err(String::from("eval: the frame is no longer in this page session"));
			}
		}
		Ok(params)
	}
}

impl Drive {
	fn capture(
		cdp: &mut Session<'_>,
		text: &str,
		rect: Option<Rect>,
		full: bool,
		scale: f64,
		format: ImageEncoding,
	) -> Result<Reply, String> {
		let mut metrics = [0.0; 7];
		let mut fields = text.split(',');
		for metric in &mut metrics {
			*metric = fields
				.next()
				.and_then(|s| s.parse().ok())
				.ok_or("capture: unknown page size")?;
		}
		let area = clip(metrics, rect.map(Rect::as_drect), full, scale)?;
		let mut params = json!({ "captureBeyondViewport": full, "fromSurface": true });
		params["clip"] = area;
		match format {
			ImageEncoding::Png => params["format"] = json!("png"),
			ImageEncoding::Jpeg(quality) => {
				params["format"] = json!("jpeg");
				params["quality"] = json!(quality.clamp(1, 100));
			},
		}
		let id = cdp.post("Page.captureScreenshot", params)?;
		Ok(Reply::Waiting { id, work: Work::Capture(format) })
	}

	fn play(&mut self, cdp: &mut Session<'_>, step: WebInput) -> Result<(), String> {
		let mut buttons = self.buttons;
		let (method, params) = match step {
			WebInput::Mouse { action, x, y, button: pressed, clicks, mods } => {
				let (name, bit) = button(pressed);
				let (kind, name, clicks) = match action {
					PointerAction::Move => ("mouseMoved", held(buttons), 0),
					PointerAction::Down => {
						buttons |= bit;
						("mousePressed", name, clicks)
					},
					PointerAction::Up => {
						buttons &= !bit;
						("mouseReleased", name, clicks)
					},
				};
				(
					"Input.dispatchMouseEvent",
					json!({
						"type": kind, "x": x, "y": y, "button": name, "buttons": buttons,
						"clickCount": clicks, "modifiers": modifiers(mods),
					}),
				)
			},
			WebInput::Wheel { x, y, dx, dy, mods } => (
				"Input.dispatchMouseEvent",
				json!({
					"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy,
					"buttons": buttons, "modifiers": modifiers(mods),
				}),
			),
			WebInput::Key { down, key, code, text, mods } => (
				"Input.dispatchKeyEvent",
				key_event(down, &key, code.as_deref(), text.as_deref(), mods),
			),
			WebInput::Text(text) => {
				let mut params = json!({});
				params["text"] = Value::String(text);
				("Input.insertText", params)
			},
		};
		cdp.post(method, params)?;
		self.buttons = buttons;
		Ok(())
	}
}

/// Frames that predate the first call won't send another navigation event
/// until their next document.
fn frame_urls(tree: &Value, urls: &mut HashMap<String, String>) {
	let frame = &tree["frame"];
	if let Some(id) = frame["id"].as_str()
		&& let Some(url) = frame_url(frame)
	{
		urls.insert(id.to_owned(), url);
	}
	if let Some(children) = tree["childFrames"].as_array() {
		for child in children {
			frame_urls(child, urls);
		}
	}
}

fn frame_url(frame: &Value) -> Option<String> {
	// Chromium also commits and fires load for its own network error page.
	if frame["unreachableUrl"].is_string() {
		return None;
	}
	let mut url = frame["url"].as_str()?.to_owned();
	if let Some(fragment) = frame["urlFragment"].as_str() {
		url.push_str(fragment);
	}
	Some(url)
}

fn set_scripts(
	cdp: &mut Session<'_>,
	ids: &mut Vec<String>,
	scripts: &[WebScript],
) -> Result<(), String> {
	while let Some(id) = ids.last() {
		cdp.send("Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": id }))?;
		ids.pop();
	}
	for script in scripts {
		ids.push(register(cdp, wrap(script), script.world, false)?);
	}
	Ok(())
}

fn register(
	cdp: &mut Session<'_>,
	source: String,
	world: WebWorld,
	now: bool,
) -> Result<String, String> {
	let mut params = json!({ "runImmediately": now });
	params["source"] = Value::String(source);
	if world == WebWorld::Isolated {
		params["worldName"] = json!(SCRIPT_WORLD);
	}
	let mut answer = cdp.send("Page.addScriptToEvaluateOnNewDocument", params)?;
	match answer["identifier"].take() {
		Value::String(id) => Ok(id),
		_ => Err(String::from("scripts: no identifier")),
	}
}

fn set_insecure(cdp: &mut Session<'_>, ignore: bool) -> Result<(), String> {
	// The page session's Security handler answers only for its own
	// WebContents. Never send this to the browser endpoint.
	cdp.send("Security.setIgnoreCertificateErrors", json!({ "ignore": ignore }))?;
	Ok(())
}

/// Changing one override must not clear the other.
fn emulate(cdp: &mut Session<'_>, dark: Option<bool>, media: Option<&str>) -> Result<(), String> {
	let mut params = json!({ "media": media.unwrap_or_default(), "features": [] });
	if let Some(dark) = dark {
		let scheme = if dark { "dark" } else { "light" };
		params["features"] = json!([{ "name": "prefers-color-scheme", "value": scheme }]);
	}
	cdp.send("Emulation.setEmulatedMedia", params)?;
	Ok(())
}

/// Emulate focus only for the duration of played input into an unfocused
/// page, restoring the view's policy even if Chromium refuses a step.
fn with_focus(
	cdp: &mut Session<'_>,
	play: impl FnOnce(&mut Session<'_>) -> Result<(), String>,
) -> Result<Reply, String> {
	let id = cdp.next_id();
	let focus = !cdp.focused();
	let method = "Emulation.setFocusEmulationEnabled";
	if focus {
		cdp.post(method, json!({"enabled":true}))?;
	}
	let result = play(cdp);
	if focus {
		cdp.post(method, json!({"enabled":false}))?;
	}
	result?;
	let end = cdp.next_id();
	Ok(Reply::Waiting { id, work: Work::Input { end, remaining: end - id } })
}

/// On macOS the embedding application normally supplies the editing commands
/// associated with a chord. Send them with the down event, as a native view
/// does.
fn edit_selection(cdp: &mut Session<'_>, edit: WebEdit) -> Result<(), String> {
	let (key, command) = match edit {
		WebEdit::Copy => ("c", "copy"),
		WebEdit::Cut => ("x", "cut"),
		WebEdit::Paste => ("v", "paste"),
		WebEdit::SelectAll => ("a", "selectAll"),
		WebEdit::Undo => ("z", "undo"),
		WebEdit::Redo => ("Z", "redo"),
	};
	let mods = Modifiers { primary: true, shift: edit == WebEdit::Redo, ..Modifiers::default() };
	let mut down = key_event(true, key, None, None, mods);
	down["commands"] = json!([command]);
	cdp.post("Input.dispatchKeyEvent", down)?;
	cdp.post("Input.dispatchKeyEvent", key_event(false, key, None, None, mods))?;
	Ok(())
}

/// Session cookies have a negative `expires` sentinel in the protocol.
fn cookie(value: &mut Value) -> Result<WebCookie, String> {
	let mut text = |key: &str| match value.get_mut(key).map(Value::take) {
		Some(Value::String(text)) => Ok(text),
		_ => Err(format!("cookies: missing {key}")),
	};
	Ok(WebCookie {
		name:      text("name")?,
		value:     text("value")?,
		domain:    text("domain")?,
		path:      text("path")?,
		expires:   if value["session"]
			.as_bool()
			.ok_or("cookies: missing session flag")?
		{
			None
		} else {
			Some(value["expires"].as_f64().ok_or("cookies: missing expiry")?)
		},
		http_only: value["httpOnly"]
			.as_bool()
			.ok_or("cookies: missing HTTP-only flag")?,
		secure:    value["secure"]
			.as_bool()
			.ok_or("cookies: missing secure flag")?,
		same_site: value["sameSite"].as_str().map(str::to_owned),
	})
}

fn cookie_params(cookie: WebCookie) -> Result<Value, String> {
	let mut params = json!({ "httpOnly": cookie.http_only, "secure": cookie.secure });
	params["name"] = Value::String(cookie.name);
	params["value"] = Value::String(cookie.value);
	params["domain"] = Value::String(cookie.domain);
	params["path"] = Value::String(cookie.path);
	if let Some(expires) = cookie.expires {
		params["expires"] = json!(expires);
	}
	if let Some(site) = cookie.same_site {
		let site = ["Lax", "Strict", "None"]
			.into_iter()
			.find(|s| s.eq_ignore_ascii_case(&site))
			.ok_or("setCookie: expected SameSite Lax, Strict or None")?;
		params["sameSite"] = json!(site);
	}
	Ok(params)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_binding_cannot_claim_another_document_or_world_or_survive_frame_detachment() {
		let mut drive = Documents { main: "top".into(), ..Documents::default() };
		frame_urls(
			&json!({
				"frame": { "id": "top", "url": "https://top.test/" },
				"childFrames": [{
					"frame": { "id": "parent", "url": "about:blank" },
					"childFrames": [{
						"frame": { "id": "child", "url": "https://child.test/", "urlFragment": "#one" }
					}]
				}]
			}),
			&mut drive.urls,
		);
		// The current document's contexts predate the first call.
		drive.event(
			"Runtime.executionContextCreated",
			&json!({ "context": {
				"id": 8, "uniqueId": "page-8", "name": "",
				"auxData": { "frameId": "child", "isDefault": true }
			}}),
		);
		drive.setup = Setup::Ready;
		let mut message = json!({
			"name": BINDING, "executionContextId": 8,
			"payload": "m1\nhttps://top.test/\nfrom child"
		});
		assert_eq!(
			drive.event("Runtime.bindingCalled", &message),
			Some(WebPageEvent::Message {
				body:  "from child".into(),
				world: WebWorld::Page,
				main:  false,
				url:   "https://child.test/#one".into(),
			})
		);
		drive.event(
			"Runtime.executionContextCreated",
			&json!({ "context": {
				"id": 9, "uniqueId": "other-9", "name": "other",
				"auxData": { "frameId": "top", "isDefault": false }
			}}),
		);
		message["executionContextId"] = json!(9);
		assert_eq!(drive.event("Runtime.bindingCalled", &message), None);
		drive.event(
			"Page.navigatedWithinDocument",
			&json!({
				"frameId": "child", "url": "https://child.test/#two"
			}),
		);
		message["executionContextId"] = json!(8);
		message["payload"] = json!("f1\nhttps://top.test/\nside");
		assert_eq!(
			drive.event("Runtime.bindingCalled", &message),
			Some(WebPageEvent::Frame {
				name: "side".into(),
				main: false,
				url:  "https://child.test/#two".into(),
			})
		);
		drive.event("Page.frameDetached", &json!({ "frameId": "child" }));
		assert!(!drive.frames.contains_key("side"));
		assert_eq!(drive.event("Runtime.bindingCalled", &message), None);
	}

	#[test]
	fn unreachable_documents_do_not_commit_or_load_and_a_later_navigation_recovers() {
		let mut drive = Documents { setup: Setup::Ready, ..Documents::default() };
		let navigate = "Page.frameNavigated";
		let load = "Page.loadEventFired";
		let page = json!({ "frame": { "id": "top", "url": "https://top.test/" } });
		let mut error = json!({ "frame": {
			"id": "top", "url": "chrome-error://chromewebdata/", "unreachableUrl": "https://bad.test/"
		}});
		drive.event(navigate, &page);
		assert_eq!(drive.event(navigate, &error), None);
		drive.event(
			"Page.navigatedWithinDocument",
			&json!({
				"frameId": "top", "url": "chrome-error://chromewebdata/#details"
			}),
		);
		assert_eq!(drive.event(load, &json!({})), None);
		assert_eq!(
			drive.event(navigate, &page),
			Some(WebPageEvent::Committed("https://top.test/".into()))
		);
		error["frame"]["id"] = json!("child");
		error["frame"]["parentId"] = json!("top");
		assert_eq!(drive.event(navigate, &error), None);
		assert_eq!(
			drive.event(load, &json!({})),
			Some(WebPageEvent::Loaded("https://top.test/".into()))
		);
	}

	#[test]
	fn detaching_keeps_tab_policy_but_drops_target_handles() {
		let script = WebScript {
			source:     "window.test = true".into(),
			world:      WebWorld::Isolated,
			all_frames: true,
			at_end:     false,
		};
		let mut drive = Drive {
			driven: true,
			settings: Settings {
				scripts:  vec![script.clone()],
				agent:    Some("Test".into()),
				dark:     Some(false),
				media:    Some("print".into()),
				insecure: true,
			},
			dialogs: true,
			page: Documents {
				setup: Setup::Ready,
				dialog: Some(Dialog { default: None }),
				chooser: Some(("top".into(), 1)),
				script_ids: vec!["old".into()],
				main: "top".into(),
				urls: HashMap::from([("top".into(), "https://top.test/".into())]),
				frames: HashMap::from([("named".into(), "top".into())]),
				..Documents::default()
			},
			buttons: 1,
			..Drive::default()
		};
		drive.detach();
		drive.detach();
		assert!(drive.driven && drive.dialogs && drive.settings.insecure);
		assert_eq!(drive.settings.scripts, [script]);
		assert_eq!(drive.settings.agent.as_deref(), Some("Test"));
		assert_eq!(drive.settings.dark, Some(false));
		assert_eq!(drive.settings.media.as_deref(), Some("print"));
		assert!(drive.page.setup == Setup::New && drive.page.script_ids.is_empty());
		assert!(drive.page.dialog.is_none() && drive.page.chooser.is_none());
		assert!(drive.page.frames.is_empty() && drive.page.urls.is_empty());
		assert_eq!(drive.buttons, 0);
	}

	#[test]
	fn session_and_unspecified_same_site_survive_cookie_export_and_import() {
		let mut data = json!({
			"name": "session", "value": "v", "path": "/app", "domain": ".example.test",
			"httpOnly": true, "secure": true, "session": true, "expires": -1
		});
		let session = cookie(&mut data).unwrap();
		assert_eq!(session.expires, None);
		assert_eq!(session.same_site, None);
		let params = cookie_params(session).unwrap();
		assert!(params.get("expires").is_none());
		assert!(params.get("sameSite").is_none());
		assert_eq!(params["domain"], ".example.test");
		assert_eq!(params["path"], "/app");
	}
}
