//! A page-driven TSP program in Tern's browser document.

use std::{
	cell::RefCell,
	rc::{Rc, Weak},
	sync::Arc,
};

use js_sys::{Function, Object, Reflect, Uint8Array};
use parking_lot::Mutex;
use stencil_term::{Config, Inbox, Link, RelayedBlob, Screen, TermProgram};
use stencil_thread::Wake;
use stencil_window::web::Mounted;
use tern_surface::{Chat, ChatWidth};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

use super::font_base::FontBase;
use crate::{
	session::Session,
	settings::{Settings, ThemePref},
	view::{Tern, commands::Command, find, phone},
};

const APC: &[u8] = b"\x1b_tsp;";
const ST: &[u8] = b"\x1b\\";
// Leave space for the verb and parameters under the 64 KiB TSP APC limit.
const CHUNK: usize = 60 * 1024;

thread_local! {
	static PENDING: RefCell<(u32, Vec<(u32, PendingEmbed)>)> = RefCell::default();
	static DIRECT: RefCell<Weak<RefCell<EmbedShared>>> = RefCell::default();
}

/// Initial settings and optional page callbacks for an embedded surface.
#[derive(Default)]
pub struct EmbedOptions {
	settings:  Settings,
	font_url:  Option<String>,
	font_base: FontBase,
	callbacks: Callbacks,
}

#[derive(Default)]
struct Callbacks {
	on_event:    Option<Function>,
	on_tsp:      Option<Function>,
	on_write:    Option<Function>,
	on_open_url: Option<Function>,
	on_resize:   Option<Function>,
}

impl Callbacks {
	fn wants_writes(&self) -> bool {
		self.on_event.is_some() || self.on_tsp.is_some() || self.on_write.is_some()
	}
}

impl EmbedOptions {
	fn from_js(options: &Object) -> Result<Self, JsError> {
		let mut opts = Self::default();
		let get = |key| Reflect::get(options, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED);
		let callback = |key| get(key).dyn_into::<Function>().ok();
		if let Some(dark) = get("dark").as_bool() {
			opts.settings.theme = theme(Some(dark));
		}
		if let Some(dark) = get("theme")
			.as_string()
			.and_then(|value| parse_theme(&value))
		{
			opts.settings.theme = theme(dark);
		}
		if let Some(chat) = get("chatStyle")
			.as_string()
			.and_then(|value| chat_style(&value))
		{
			opts.settings.surface_chat = chat;
		}
		if let Some(width) = get("chatWidth")
			.as_string()
			.and_then(|value| chat_width(&value))
		{
			opts.settings.chat_width = width;
		}
		if let Some(fold) = get("foldThinking").as_bool() {
			opts.settings.surface_fold_thinking = fold;
		}
		if let Some(fold) = get("foldWork").as_bool() {
			opts.settings.surface_fold_work = fold;
		}
		if let Some(px) = get("fontSize").as_f64() {
			opts.settings.set_font_size(px as u16);
		}
		opts.font_url = get("fontUrl").as_string();
		if let Some(url) = get("fontBaseUrl").as_string() {
			let base = web_sys::window()
				.and_then(|window| window.document())
				.and_then(|document| document.base_uri().ok().flatten());
			opts.font_base = FontBase::parse(&url, base.as_deref()).ok_or_else(|| {
				JsError::new(
					"fontBaseUrl must be an HTTP(S) directory URL without credentials, a query, or a \
					 fragment",
				)
			})?;
		}
		opts.callbacks = Callbacks {
			on_event:    callback("onEvent"),
			on_tsp:      callback("onTsp"),
			on_write:    callback("onWrite"),
			on_open_url: callback("onOpenUrl"),
			on_resize:   callback("onResize"),
		};
		Ok(opts)
	}

	fn from_args(args: &[String]) -> Self {
		let mut opts = Self::default();
		for arg in args {
			match arg.as_str() {
				"--light" => opts.settings.theme = ThemePref::Light,
				"--dark" => opts.settings.theme = ThemePref::Dark,
				_ => {
					if let Some(chat) = arg.strip_prefix("--chat=").and_then(chat_style) {
						opts.settings.surface_chat = chat;
					} else if let Some(width) = arg.strip_prefix("--width=").and_then(chat_width) {
						opts.settings.chat_width = width;
					} else if let Some(url) = arg.strip_prefix("--font-url=") {
						opts.font_url = Some(url.to_owned());
					}
				},
			}
		}
		opts
	}
}

const fn theme(dark: Option<bool>) -> ThemePref {
	match dark {
		Some(true) => ThemePref::Dark,
		Some(false) => ThemePref::Light,
		None => ThemePref::System,
	}
}

fn parse_theme(value: &str) -> Option<Option<bool>> {
	match value {
		"dark" => Some(Some(true)),
		"light" => Some(Some(false)),
		"system" => Some(None),
		_ => None,
	}
}

fn chat_style(value: &str) -> Option<Chat> {
	match value {
		"reader" => Some(Chat::Reader),
		"spine" => Some(Chat::Spine),
		"console" => Some(Chat::Console),
		_ => None,
	}
}

fn chat_width(value: &str) -> Option<ChatWidth> {
	match value {
		"reading" => Some(ChatWidth::Standard),
		"full" => Some(ChatWidth::Full),
		_ => None,
	}
}

/// Commands the page queues for the canvas document's next turn.
enum EmbedCommand {
	FeedRaw(Vec<u8>),
	FeedTsp { verb: String, params: Vec<(String, String)>, body: Vec<u8> },
	PutBlob(RelayedBlob),
	Reset,
	SetTheme(Option<bool>),
	SetChatStyle(Chat),
	SetChatWidth(ChatWidth),
	SetFoldThinking(bool),
	SetFoldWork(bool),
	SetFontSize(u16),
	OpenFind,
	CloseFind,
	ScrollToBottom,
	ScrollToTop,
	Focus,
	ReportSize,
}

/// The page's share of the bridge; clones address the same canvas.
#[derive(Clone)]
pub struct EmbedHandle(Rc<RefCell<EmbedShared>>);

struct EmbedShared {
	inbox:     Inbox,
	commands:  Vec<EmbedCommand>,
	wake:      Option<Wake>,
	callbacks: Callbacks,
	output:    Arc<Mutex<Output>>,
}

impl EmbedHandle {
	fn callbacks(&self, update: impl FnOnce(&mut Callbacks)) {
		let mut shared = self.0.borrow_mut();
		update(&mut shared.callbacks);
		let mut output = shared.output.lock();
		output.writes = shared.callbacks.wants_writes();
		output.resizes = shared.callbacks.on_resize.is_some();
	}

	fn command(&self, command: EmbedCommand) {
		let wake = {
			let mut shared = self.0.borrow_mut();
			shared.commands.push(command);
			shared.wake.clone()
		};
		if let Some(wake) = wake {
			wake.wake();
		}
	}
}

/// The sendable half of the bridge. JS functions stay on the page thread.
#[derive(Default)]
struct Output {
	events:       Vec<Notice>,
	wake:         Option<Wake>,
	session_wake: Option<Wake>,
	size:         Option<(u16, u16)>,
	writes:       bool,
	resizes:      bool,
}

enum Notice {
	Write(Vec<u8>),
	Resize(u16, u16),
}

struct BridgeLink {
	output: Arc<Mutex<Output>>,
	inbox:  Inbox,
}

impl BridgeLink {
	fn write_bytes(&self, bytes: impl FnOnce() -> Vec<u8>) {
		let wake = {
			let mut output = self.output.lock();
			if !output.writes {
				return;
			}
			output.events.push(Notice::Write(bytes()));
			output.wake.clone()
		};
		if let Some(wake) = wake {
			wake.wake();
		}
	}
}

impl Link for BridgeLink {
	fn write(&mut self, bytes: &[u8]) {
		self.write_bytes(|| bytes.to_vec());
	}

	fn resize(&mut self, cols: u16, rows: u16, _width: u16, _height: u16) {
		let wake = {
			let mut output = self.output.lock();
			output.size = Some((cols, rows));
			if !output.resizes {
				return;
			}
			output.events.push(Notice::Resize(cols, rows));
			output.wake.clone()
		};
		if let Some(wake) = wake {
			wake.wake();
		}
	}

	fn paste(&mut self, text: &str, _flavors: Vec<(String, Vec<u8>)>) {
		self.write_bytes(|| stencil_term::encode_paste(text, true));
	}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {
		self.inbox.push(b"\x1b[H\x1b[2J\x1b[3J");
		let wake = self.output.lock().session_wake.clone();
		if let Some(wake) = wake {
			wake.wake();
		}
	}

	// Remote terminals discard regular replies. This routes hello and other
	// TSP replies separately, alongside the surface input events they already
	// send.
	fn answers_surfaces(&self) -> bool {
		true
	}
}

/// An embed and its mount settings, until the window runtime takes it.
pub struct PendingEmbed {
	settings:  Settings,
	font_url:  Option<String>,
	font_base: FontBase,
	handle:    EmbedHandle,
}

impl PendingEmbed {
	fn new(options: EmbedOptions) -> Self {
		let EmbedOptions { settings, font_url, font_base, callbacks } = options;
		let output = Output {
			writes: callbacks.wants_writes(),
			resizes: callbacks.on_resize.is_some(),
			..Output::default()
		};
		let handle = EmbedHandle(Rc::new(RefCell::new(EmbedShared {
			inbox: Inbox::new(),
			commands: Vec::new(),
			wake: None,
			callbacks,
			output: Arc::new(Mutex::new(output)),
		})));
		Self { settings, font_url, font_base, handle }
	}
}

/// Parks a bridge for the string-argument window boot.
pub fn park(options: EmbedOptions) -> (u32, EmbedHandle) {
	let pending = PendingEmbed::new(options);
	let handle = pending.handle.clone();
	let id = PENDING.with_borrow_mut(|(next, values)| {
		*next += 1;
		values.push((*next, pending));
		*next
	});
	(id, handle)
}

/// Takes the embed parked under the given id.
pub fn take(id: u32) -> Option<PendingEmbed> {
	PENDING.with_borrow_mut(|(_, values)| {
		let at = values.iter().position(|(key, _)| *key == id)?;
		Some(values.swap_remove(at).1)
	})
}

/// The document's share of the bridge and its outgoing TSP frame parser.
pub struct State {
	handle:  EmbedHandle,
	partial: Vec<u8>,
}

pub(super) fn boot(args: &[String]) -> Tern {
	let parked = args.first().and_then(|id| id.parse().ok()).and_then(take);
	let direct = parked.is_none();
	let PendingEmbed { settings, font_url, font_base, handle } =
		parked.unwrap_or_else(|| PendingEmbed::new(EmbedOptions::from_args(args)));
	let (inbox, link) = {
		let shared = handle.0.borrow();
		(shared.inbox.clone(), link(&shared))
	};
	let screen = blank_screen(80, 24, &settings);
	let mut app = Tern::new(Session::embedded(settings, screen, link, &inbox));
	if direct {
		DIRECT.with_borrow_mut(|slot| *slot = Rc::downgrade(&handle.0));
	}
	app.embed = Some(State { handle, partial: Vec::new() });
	phone::touch_first(&mut app, stencil_platform::touch_first());
	super::fonts::attach_embed(&mut app, font_url.as_deref(), font_base);
	app.render();
	app
}

fn link(shared: &EmbedShared) -> BridgeLink {
	BridgeLink { output: shared.output.clone(), inbox: shared.inbox.clone() }
}

fn blank_screen(cols: u16, rows: u16, settings: &Settings) -> Screen {
	Screen::with_config(cols, rows, Config {
		surfaces: true,
		scrollback_lines: settings.scrollback_lines,
		term_program: Some(TermProgram {
			name:    String::from("tern"),
			version: String::from(crate::VERSION),
		}),
		..Config::default()
	})
}

/// Installs the command and terminal inbox wake routes.
pub fn set_wake(app: &Tern, wake: Wake, session_wake: Wake) {
	if let Some(state) = &app.embed {
		let mut shared = state.handle.0.borrow_mut();
		{
			let mut output = shared.output.lock();
			output.wake = Some(wake.clone());
			output.session_wake = Some(session_wake);
		}
		shared.wake = Some(wake.clone());
		drop(shared);
		wake.wake();
	}
}

/// Opens a link through the page, or through the browser for web URLs.
pub fn open_url(app: &mut Tern, url: &str) {
	let callback = app
		.embed
		.as_ref()
		.and_then(|state| state.handle.0.borrow().callbacks.on_open_url.clone());
	if let Some(callback) = callback {
		let _ = callback.call1(&JsValue::UNDEFINED, &JsValue::from_str(url));
	} else if url.starts_with("https://") || url.starts_with("http://") {
		app.system.open_url(url);
	}
}

/// Applies page commands and publishes output from the terminal to the page.
pub fn poll(app: &mut Tern) {
	let Some(state) = &app.embed else { return };
	let handle = state.handle.clone();
	let commands = std::mem::take(&mut handle.0.borrow_mut().commands);
	let mut render = false;
	let mut feed = false;
	let mut report_size = false;
	for command in commands {
		match command {
			EmbedCommand::FeedRaw(bytes) => {
				handle.0.borrow().inbox.push_bytes(bytes.into());
				feed = true;
			},
			EmbedCommand::FeedTsp { verb, params, body } => {
				feed_tsp(&handle.0.borrow().inbox, &verb, &params, &body);
				feed = true;
			},
			EmbedCommand::PutBlob(blob) => {
				handle.0.borrow().inbox.push_blob(blob);
				feed = true;
			},
			EmbedCommand::Reset => {
				reset(app, &handle);
				feed = false;
				render = true;
			},
			EmbedCommand::SetTheme(dark) => {
				app.session.settings.theme = theme(dark);
				app.apply_theme(false);
				render = true;
			},
			EmbedCommand::SetChatStyle(style) => {
				app.session.settings.surface_chat = style;
				render = true;
			},
			EmbedCommand::SetChatWidth(width) => {
				app.session.settings.chat_width = width;
				render = true;
			},
			EmbedCommand::SetFoldThinking(fold) => {
				app.session.settings.surface_fold_thinking = fold;
				render = true;
			},
			EmbedCommand::SetFoldWork(fold) => {
				app.session.settings.surface_fold_work = fold;
				render = true;
			},
			EmbedCommand::SetFontSize(px) => {
				app.session.settings.set_font_size(px);
				render = true;
			},
			EmbedCommand::ReportSize => report_size = true,
			command => {
				// Find and scroll act on what the page fed before calling them.
				if std::mem::take(&mut feed) {
					app.session.set_window_shown(!app.ui.occluded());
					let _ = app.session.poll();
					render = true;
				}
				if std::mem::take(&mut render) {
					app.render();
				}
				match command {
					EmbedCommand::OpenFind => find::open(app),
					EmbedCommand::CloseFind => find::close(app),
					EmbedCommand::ScrollToBottom => Command::ScrollBottom.run(app),
					EmbedCommand::ScrollToTop => Command::ScrollTop.run(app),
					EmbedCommand::Focus => {
						if let Some(grid) = app
							.session
							.focus_id()
							.and_then(|id| app.stage.grid(&app.ui, id))
						{
							app.ui.focus(grid.input());
						}
					},
					_ => unreachable!("only view commands remain"),
				}
			},
		}
	}
	if render {
		app.render();
	}
	if feed {
		let wake = handle.0.borrow().output.lock().session_wake.clone();
		if let Some(wake) = wake {
			wake.wake();
		}
	}
	let Some(state) = &mut app.embed else { return };
	let (notices, size) = {
		let shared = handle.0.borrow();
		let mut output = shared.output.lock();
		(std::mem::take(&mut output.events), output.size)
	};
	let mut resized = false;
	for notice in notices {
		match notice {
			Notice::Write(bytes) => publish_write(state, &bytes),
			Notice::Resize(cols, rows) => {
				publish_resize(&handle, cols, rows);
				resized = true;
			},
		}
	}
	if report_size
		&& !resized
		&& let Some((cols, rows)) = size
	{
		publish_resize(&handle, cols, rows);
	}
}

fn reset(app: &mut Tern, handle: &EmbedHandle) {
	let (cols, rows) = app
		.session
		.focused()
		.and_then(|pane| pane.term.as_ref())
		.map_or((80, 24), |term| (term.screen().cols(), term.screen().rows()));
	let (inbox, link) = {
		let mut shared = handle.0.borrow_mut();
		shared.inbox = Inbox::new();
		shared.output.lock().events.clear();
		(shared.inbox.clone(), link(&shared))
	};
	if let Some(state) = &mut app.embed {
		state.partial.clear();
	}
	let screen = blank_screen(cols, rows, &app.session.settings);
	app.session.replace_embedded_screen(screen, link, &inbox);
	if let Some(handle) = app
		.session
		.focus_id()
		.and_then(|id| app.stage.grid_handle(id))
	{
		handle.with_grid(&mut app.ui, |grid, ui| grid.reset(ui));
	}
	find::close(app);
}

fn feed_tsp(inbox: &Inbox, verb: &str, params: &[(String, String)], body: &[u8]) {
	let write = |piece: &[u8], chunk: Option<bool>| {
		let mut bytes = Vec::with_capacity(APC.len() + ST.len() + verb.len() + 1 + piece.len());
		bytes.extend_from_slice(APC);
		bytes.extend_from_slice(verb.as_bytes());
		bytes.push(b';');
		for (key, value) in params {
			bytes.extend_from_slice(key.as_bytes());
			bytes.push(b'=');
			bytes.extend_from_slice(value.as_bytes());
			bytes.push(b';');
		}
		if let Some(more) = chunk {
			bytes.extend_from_slice(if more {
				b"c=embed;m=1;"
			} else {
				b"c=embed;m=0;"
			});
		}
		bytes.extend_from_slice(piece);
		bytes.extend_from_slice(ST);
		inbox.push_bytes(bytes.into());
	};
	if body.len() <= CHUNK {
		write(body, None);
	} else {
		let mut pieces = stencil_term::tsp_chunks(body, CHUNK).peekable();
		while let Some(piece) = pieces.next() {
			write(piece, Some(pieces.peek().is_some()));
		}
	}
}

fn publish_resize(handle: &EmbedHandle, cols: u16, rows: u16) {
	let callback = handle.0.borrow().callbacks.on_resize.clone();
	if let Some(callback) = callback {
		let _ = callback.call2(&JsValue::UNDEFINED, &JsValue::from(cols), &JsValue::from(rows));
	}
}

fn publish_write(state: &mut State, bytes: &[u8]) {
	let (on_write, on_tsp, on_event) = {
		let shared = state.handle.0.borrow();
		let callbacks = &shared.callbacks;
		(callbacks.on_write.clone(), callbacks.on_tsp.clone(), callbacks.on_event.clone())
	};
	if let Some(callback) = on_write {
		let _ = callback.call1(&JsValue::UNDEFINED, &Uint8Array::from(bytes));
	}
	if on_tsp.is_none() && on_event.is_none() {
		state.partial.clear();
		return;
	}
	let mut buffered = std::mem::take(&mut state.partial);
	let mut rest = if buffered.is_empty() {
		bytes
	} else {
		buffered.extend_from_slice(bytes);
		&buffered
	};
	while let Some(start) = rest.windows(APC.len()).position(|window| window == APC) {
		let inner = &rest[start + APC.len()..];
		let Some(end) = inner.windows(ST.len()).position(|window| window == ST) else {
			rest = &rest[start..];
			break;
		};
		if let Some(semi) = inner[..end].iter().position(|&byte| byte == b';') {
			let verb = &inner[..semi];
			let body = &inner[semi + 1..end];
			let body = if verb == b"e" || on_tsp.is_some() {
				Some(JsValue::from_str(&String::from_utf8_lossy(body)))
			} else {
				None
			};
			if let Some(body) = body {
				if verb == b"e"
					&& let Some(callback) = &on_event
				{
					let _ = callback.call1(&JsValue::UNDEFINED, &body);
				}
				if let Some(callback) = &on_tsp {
					let verb = JsValue::from_str(&String::from_utf8_lossy(verb));
					let _ = callback.call2(&JsValue::UNDEFINED, &verb, &body);
				}
			}
		}
		rest = &inner[end + ST.len()..];
	}
	if !rest.starts_with(APC) {
		let keep = (1..APC.len())
			.rev()
			.find(|&len| rest.ends_with(&APC[..len]))
			.unwrap_or(0);
		rest = &rest[rest.len() - keep..];
	}
	if buffered.is_empty() {
		state.partial.extend_from_slice(rest);
	} else {
		let consumed = buffered.len() - rest.len();
		buffered.drain(..consumed);
		state.partial = buffered;
	}
}

/// A page's handle to a chrome-free Tern surface on its canvas.
#[wasm_bindgen]
pub struct TernSurface {
	mounted: Option<Mounted>,
	handle:  EmbedHandle,
}

/// Mounts a blank embedded surface, with optional settings and callbacks.
///
/// `fontBaseUrl` mirrors the standalone pinned fonts. A valid `fontUrl` instead
/// selects a trusted daemon and sends it missing Unicode codepoints.
///
/// # Errors
/// `fontBaseUrl` is not a valid HTTP(S) directory URL, or the browser cannot
/// initialize WebGPU or mount Tern.
#[wasm_bindgen(js_name = mountSurface)]
#[expect(clippy::future_not_send, reason = "the surface and canvas live on the page thread")]
pub async fn mount_surface(
	canvas: HtmlCanvasElement,
	options: Option<Object>,
) -> Result<TernSurface, JsError> {
	let options = options
		.as_ref()
		.map(EmbedOptions::from_js)
		.transpose()?
		.unwrap_or_default();
	let (id, handle) = park(options);
	let mounted =
		stencil_window::web::mount::<Tern>(canvas, vec!["--surface".into(), id.to_string()]).await;
	drop(take(id));
	Ok(TernSurface { mounted: Some(mounted?), handle })
}

/// Takes the bridge for the latest direct `mount(canvas, ["--surface", …])`.
/// Keep the `Mounted` returned by `mount` to own and later unmount the canvas.
#[wasm_bindgen(js_name = takeSurface)]
pub fn take_surface() -> Option<TernSurface> {
	DIRECT.with_borrow_mut(|slot| {
		let handle = std::mem::take(slot).upgrade()?;
		Some(TernSurface { mounted: None, handle: EmbedHandle(handle) })
	})
}

#[wasm_bindgen]
impl TernSurface {
	/// Feeds terminal output bytes, including already framed TSP messages.
	#[wasm_bindgen(js_name = feedRaw)]
	pub fn feed_raw(&self, bytes: Vec<u8>) {
		self.handle.command(EmbedCommand::FeedRaw(bytes));
	}

	/// Feeds a TSP message with a text body.
	#[wasm_bindgen(js_name = feedTsp)]
	pub fn feed_tsp(&self, verb: String, body: String) {
		self.feed_tsp_bytes(verb, body.into_bytes());
	}

	/// Feeds a TSP message with a byte body.
	#[wasm_bindgen(js_name = feedTspBytes)]
	pub fn feed_tsp_bytes(&self, verb: String, body: Vec<u8>) {
		self
			.handle
			.command(EmbedCommand::FeedTsp { verb, params: Vec::new(), body });
	}

	/// Stores a binary blob under its TSP content id.
	#[wasm_bindgen(js_name = putBlob)]
	pub fn put_blob(&self, id: String, mime: String, bytes: Vec<u8>) {
		self
			.handle
			.command(EmbedCommand::PutBlob(RelayedBlob { id, mime, bytes: bytes.into() }));
	}

	/// Starts again with a blank terminal and no surfaces or scrollback.
	pub fn reset(&self) {
		self.handle.command(EmbedCommand::Reset);
	}

	/// Chooses light or dark appearance.
	#[wasm_bindgen(js_name = setDark)]
	pub fn set_dark(&self, dark: bool) {
		self.handle.command(EmbedCommand::SetTheme(Some(dark)));
	}

	/// Sets `light`, `dark` or `system` appearance.
	#[wasm_bindgen(js_name = setTheme)]
	pub fn set_theme(&self, value: &str) {
		if let Some(dark) = parse_theme(value) {
			self.handle.command(EmbedCommand::SetTheme(dark));
		}
	}

	/// Sets `reader`, `spine` or `console` chat style.
	#[wasm_bindgen(js_name = setChatStyle)]
	pub fn set_chat_style(&self, value: &str) {
		if let Some(style) = chat_style(value) {
			self.handle.command(EmbedCommand::SetChatStyle(style));
		}
	}

	/// Sets `reading` or `full` chat width.
	#[wasm_bindgen(js_name = setChatWidth)]
	pub fn set_chat_width(&self, value: &str) {
		if let Some(width) = chat_width(value) {
			self.handle.command(EmbedCommand::SetChatWidth(width));
		}
	}

	/// Sets whether thinking starts folded in chat.
	#[wasm_bindgen(js_name = setFoldThinking)]
	pub fn set_fold_thinking(&self, fold: bool) {
		self.handle.command(EmbedCommand::SetFoldThinking(fold));
	}

	/// Sets whether work starts folded in chat.
	#[wasm_bindgen(js_name = setFoldWork)]
	pub fn set_fold_work(&self, fold: bool) {
		self.handle.command(EmbedCommand::SetFoldWork(fold));
	}

	/// Changes the terminal font size in CSS pixels.
	#[wasm_bindgen(js_name = setFontSize)]
	pub fn set_font_size(&self, px: u16) {
		self.handle.command(EmbedCommand::SetFontSize(px));
	}

	/// Opens the canvas find bar.
	#[wasm_bindgen(js_name = openFind)]
	pub fn open_find(&self) {
		self.handle.command(EmbedCommand::OpenFind);
	}

	/// Closes the canvas find bar.
	#[wasm_bindgen(js_name = closeFind)]
	pub fn close_find(&self) {
		self.handle.command(EmbedCommand::CloseFind);
	}

	/// Scrolls to the latest terminal output.
	#[wasm_bindgen(js_name = scrollToBottom)]
	pub fn scroll_to_bottom(&self) {
		self.handle.command(EmbedCommand::ScrollToBottom);
	}

	/// Scrolls to the oldest terminal output.
	#[wasm_bindgen(js_name = scrollToTop)]
	pub fn scroll_to_top(&self) {
		self.handle.command(EmbedCommand::ScrollToTop);
	}

	/// Focuses the terminal grid.
	pub fn focus(&self) {
		self.handle.command(EmbedCommand::Focus);
	}

	/// Receives the JSON body of each outgoing TSP event.
	#[wasm_bindgen(js_name = onEvent)]
	pub fn on_event(&self, callback: Option<Function>) {
		self
			.handle
			.callbacks(|callbacks| callbacks.on_event = callback);
	}

	/// Receives the verb and body of outgoing TSP messages, including replies.
	#[wasm_bindgen(js_name = onTsp)]
	pub fn on_tsp(&self, callback: Option<Function>) {
		self
			.handle
			.callbacks(|callbacks| callbacks.on_tsp = callback);
	}

	/// Receives all bytes written to the program, including framed TSP messages.
	#[wasm_bindgen(js_name = onWrite)]
	pub fn on_write(&self, callback: Option<Function>) {
		self
			.handle
			.callbacks(|callbacks| callbacks.on_write = callback);
	}

	/// Receives URLs opened from terminal content instead of opening them.
	#[wasm_bindgen(js_name = onOpenUrl)]
	pub fn on_open_url(&self, callback: Option<Function>) {
		self
			.handle
			.callbacks(|callbacks| callbacks.on_open_url = callback);
	}

	/// Receives the current and subsequent grid sizes as `(cols, rows)`.
	#[wasm_bindgen(js_name = onResize)]
	pub fn on_resize(&self, callback: Option<Function>) {
		let report = callback.is_some();
		self
			.handle
			.callbacks(|callbacks| callbacks.on_resize = callback);
		if report {
			self.handle.command(EmbedCommand::ReportSize);
		}
	}

	/// Stops a surface mounted by `mountSurface` and releases its canvas.
	pub fn unmount(self) {
		if let Some(mounted) = self.mounted {
			mounted.unmount();
		}
	}
}
