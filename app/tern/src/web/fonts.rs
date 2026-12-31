//! On-demand fallback fonts for the characters the tab's built-in faces lack.
//!
//! The text stack reports missing characters ([`FontSystem::on_missing`]).
//! When attached to `tern web serve`, the tab batches them into lookups
//! (`GET /fonts?chars=…`) for the host's installed fonts, caching faces by
//! their digest without the token. A standalone canvas instead selects a
//! pinned public font locally by script; it never sends the characters.
//! Faces arrive in the background and wake the document; [`land`] registers
//! them so the document and terminal grids shape their text again
//! ([`FontSystem::cascade_generation`]).
//!
//! [`FontSystem::on_missing`]: stencil_ui::text::FontSystem::on_missing
//! [`FontSystem::cascade_generation`]: stencil_ui::text::FontSystem::cascade_generation
#![expect(
	clippy::future_not_send,
	reason = "fetches and the Cache API are JS objects of the page's thread"
)]

use std::sync::Arc;

use parking_lot::Mutex;
use serde::Deserialize;
use stencil_hash::HashSet;
use stencil_thread::Wake;
use stencil_ui::text::FaceData;
use wasm_bindgen::{JsCast as _, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Cache, Response};

use super::font_base::FontBase;
use crate::{profile, view::Tern};

mod public;

/// The Cache API cache keeping the faces between visits.
const CACHE: &str = "tern-fonts";
/// Characters per lookup (`tern web serve` takes up to 512).
const BATCH: usize = 256;

/// The tab's font loader, shared with the text stack's missing-character
/// hook once a font source is attached.
#[derive(Clone, Default)]
pub struct Fonts(Arc<Mutex<State>>);

/// What the loader holds.
#[derive(Default)]
struct State {
	/// The server asked, or `None` for the standalone font catalog.
	server:    Option<Server>,
	/// The standalone catalog's base URL.
	base:      FontBase,
	/// Characters told since the last lookup went out.
	wanted:    Vec<char>,
	/// A lookup of `wanted` is on its way out.
	scheduled: bool,
	/// The faces asked for, by id: each loads once.
	asked:     HashSet<String>,
	/// Faces loaded, waiting for [`land`].
	landed:    Vec<Landed>,
	/// Wakes the window when a face lands.
	wake:      Wake,
	/// The families the tab's font settings name
	/// ([`profile::configured_families`]): the server draws a character
	/// from the first of them that has it before its own choice.
	families:  String,
}

/// A face loaded from the server or the cache.
struct Landed {
	/// Its file's id.
	id:    String,
	/// The face in the file.
	index: u32,
	/// The file.
	bytes: FaceData,
}

/// `tern web serve` as the tab reaches it.
#[derive(Clone)]
struct Server {
	/// `http[s]://host[:port]`.
	base:  String,
	/// The page's `?token=`, when it has one (else a tailnet login admits
	/// it).
	token: Option<String>,
}

/// A lookup's answer: the faces of the characters asked for.
#[derive(Deserialize)]
struct Lookup {
	/// One entry per face.
	fonts: Vec<FaceRef>,
}

/// A face a lookup names.
#[derive(Deserialize)]
struct FaceRef {
	/// Its file's id.
	id:    String,
	/// The face in the file.
	index: u32,
}

/// Has `app`'s fonts ask the server behind `wire` (the tab's
/// `ws[s]://…/wire?token=…`) for the characters they lack.
pub fn attach(app: &mut Tern, wire: &str) {
	let Some(server) = Server::behind(wire) else {
		tracing::warn!("no server to ask for fonts behind the wire's address");
		return;
	};
	install(app, Some(server), FontBase::default());
}

/// Uses an explicitly configured daemon or the standalone font catalog.
pub(super) fn attach_embed(app: &mut Tern, font_url: Option<&str>, base: FontBase) {
	let server = font_url.and_then(Server::behind);
	if font_url.is_some() && server.is_none() {
		tracing::warn!("invalid daemon font URL; using standalone fallback fonts");
	}
	install(app, server, base);
}

fn install(app: &mut Tern, server: Option<Server>, base: FontBase) {
	if let Some(server) = server {
		app.web_fonts.0.lock().server = Some(server);
		follow_settings(app);
	} else {
		app.web_fonts.0.lock().base = base;
	}
	let missing = missing_hook(app);
	app.ui.fonts.on_missing(missing);
	figure_fonts(app);
}

fn missing_hook(app: &Tern) -> impl Fn(char) + Send + 'static + use<> {
	let fonts = app.web_fonts.clone();
	let hosted = fonts.0.lock().server.is_some();
	move |ch| {
		if hosted {
			fonts.want(ch);
		} else {
			public::want(&fonts, ch);
		}
	}
}

fn figure_fonts(app: &Tern) {
	stencil_diagram_view::figure::set_web_fonts(&app.ui.fonts, missing_hook(app));
}

/// Takes the font settings' families for the lookups to come (on attach,
/// and when a font setting changed).
pub fn follow_settings(app: &Tern) {
	let families = profile::configured_families(&app.session.settings);
	app.web_fonts.0.lock().families = families;
}

/// Hands the window's wake to the loader: a face landing wakes it.
pub fn set_wake(app: &Tern, wake: Wake) {
	let ready = {
		let mut state = app.web_fonts.0.lock();
		state.wake = wake.clone();
		!state.landed.is_empty()
	};
	if ready {
		wake.wake();
	}
}

/// Registers the faces loaded since the last call; the document and the
/// grids shape their text again with them at the next frame.
pub fn land(app: &mut Tern) {
	let landed = std::mem::take(&mut app.web_fonts.0.lock().landed);
	let before = app.ui.fonts.cascade_generation();
	for face in landed {
		let _span = tracing::debug_span!("web_font_land", id = face.id).entered();
		if let Err(error) = app
			.ui
			.fonts
			.add_fallback_data(&face.id, face.bytes, face.index)
		{
			tracing::warn!(id = face.id, %error, "a fallback font does not parse");
		}
	}
	if app.ui.fonts.cascade_generation() != before {
		figure_fonts(app);
	}
}

impl Fonts {
	/// Notes `ch` for the next lookup, which goes out once the frame
	/// asking ends (a task after it), with every character it needs.
	fn want(&self, ch: char) {
		let first = {
			let mut state = self.0.lock();
			state.wanted.push(ch);
			!std::mem::replace(&mut state.scheduled, true)
		};
		if first {
			spawn_local(self.clone().look_up());
		}
	}

	/// Asks the server for the faces of the characters wanted, then loads
	/// those never asked for before.
	async fn look_up(self) {
		let (chars, server, families) = {
			let mut state = self.0.lock();
			state.scheduled = false;
			(std::mem::take(&mut state.wanted), state.server.clone(), state.families.clone())
		};
		let Some(server) = server else {
			return;
		};
		for batch in chars.chunks(BATCH) {
			let list: Vec<String> = batch
				.iter()
				.map(|&ch| format!("{:x}", u32::from(ch)))
				.collect();
			let faces = match server.lookup(&list.join(","), &families).await {
				Ok(faces) => faces,
				Err(error) => {
					tracing::warn!(%error, "the server named no fonts");
					continue;
				},
			};
			for face in faces {
				if self.0.lock().asked.insert(face.id.clone()) {
					spawn_local(self.clone().load(server.clone(), face));
				}
			}
		}
	}

	/// Loads `face` and wakes the window to [`land`] it.
	async fn load(self, server: Server, face: FaceRef) {
		let bytes = match server.font(&face.id).await {
			Ok(bytes) => bytes,
			Err(error) => {
				tracing::warn!(id = face.id, %error, "a font of the host did not load");
				return;
			},
		};
		self.queue(Landed { id: face.id, index: face.index, bytes: bytes.into() });
	}

	fn queue(&self, face: Landed) {
		let wake = {
			let mut state = self.0.lock();
			state.landed.push(face);
			state.wake.clone()
		};
		wake.wake();
	}
}

impl Server {
	/// The server behind a wire or HTTP address: same host and token,
	/// switching WebSocket schemes to HTTP.
	fn behind(address: &str) -> Option<Self> {
		let url = web_sys::Url::new(address).ok()?;
		let scheme = match url.protocol().as_str() {
			"wss:" | "https:" => "https",
			"ws:" | "http:" => "http",
			_ => return None,
		};
		Some(Self {
			base:  format!("{scheme}://{}", url.host()),
			token: url.search_params().get("token"),
		})
	}

	/// The address of `path` (with its query) on the server, carrying the
	/// token.
	fn address(&self, path: &str) -> String {
		match &self.token {
			Some(token) if path.contains('?') => format!("{}{path}&token={token}", self.base),
			Some(token) => format!("{}{path}?token={token}", self.base),
			None => format!("{}{path}", self.base),
		}
	}

	/// The faces drawing `chars` (hex codepoints separated by commas), from
	/// `families` (a CSS family list) first.
	async fn lookup(&self, chars: &str, families: &str) -> Result<Vec<FaceRef>, String> {
		let mut path = format!("/fonts?chars={chars}");
		if !families.is_empty() {
			path.push_str("&families=");
			path.push_str(&String::from(js_sys::encode_uri_component(families)));
		}
		let response = fetch(&self.address(&path)).await?;
		let text = JsFuture::from(response.text().map_err(why)?)
			.await
			.map_err(why)?
			.as_string()
			.unwrap_or_default();
		serde_json::from_str::<Lookup>(&text)
			.map(|lookup| lookup.fonts)
			.map_err(|error| error.to_string())
	}

	/// The font file `id`: the cache's copy, else the server's, which the
	/// cache then keeps.
	async fn font(&self, id: &str) -> Result<Vec<u8>, String> {
		let key = format!("{}/fonts/{id}", self.base);
		let cache = open_cache().await;
		if let Some(cache) = &cache
			&& let Ok(kept) = JsFuture::from(cache.match_with_str(&key)).await
			&& let Ok(kept) = kept.dyn_into::<Response>()
		{
			tracing::debug!(id, "a font of the host from the cache");
			return bytes(&kept).await;
		}
		let response = fetch(&self.address(&format!("/fonts/{id}"))).await?;
		if let Some(cache) = &cache
			&& let Ok(copy) = response.clone()
			&& let Err(error) = JsFuture::from(cache.put_with_str(&key, &copy)).await
		{
			tracing::debug!(id, error = why(error), "the cache did not keep a font");
		}
		bytes(&response).await
	}
}

/// The tab's font cache; `None` where the browser keeps none (the Cache
/// API is for secure pages, as WebGPU is, and a private window may refuse
/// it).
async fn open_cache() -> Option<Cache> {
	let storage = web_sys::window()?.caches().ok()?;
	JsFuture::from(storage.open(CACHE))
		.await
		.ok()?
		.dyn_into()
		.ok()
}

/// The response the browser's `fetch` gets for `url`, when it is a success.
async fn fetch(url: &str) -> Result<Response, String> {
	response(browser()?.fetch_with_str(url)).await
}

fn browser() -> Result<web_sys::Window, String> {
	web_sys::window().ok_or_else(|| stencil_i18n::tr!("cli.web_fonts.no_window").into_owned())
}

async fn response(fetch: js_sys::Promise) -> Result<Response, String> {
	let response: Response = JsFuture::from(fetch)
		.await
		.map_err(why)?
		.dyn_into()
		.map_err(why)?;
	if !response.ok() {
		return Err(stencil_i18n::tr!(
			"cli.web_fonts.status",
			value_1 = stencil_i18n::Arg::display(&(response.status())),
		));
	}
	Ok(response)
}

/// The body of `response`.
async fn bytes(response: &Response) -> Result<Vec<u8>, String> {
	let buffer = JsFuture::from(response.array_buffer().map_err(why)?)
		.await
		.map_err(why)?;
	Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// A JS error as text.
fn why(error: JsValue) -> String {
	error.as_string().unwrap_or_else(|| format!("{error:?}"))
}
