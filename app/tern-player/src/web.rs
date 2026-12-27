//! The page's API (wasm32): [`mount`] and [`TernPlayer`].
//!
//! `stencil_window::web::mount` runs an [`App`] on the canvas and hands the
//! page back only a `Mounted` (its `unmount`), never the document: it boots
//! the app from string arguments. So [`mount`] builds the [`Player`] first,
//! parks it under a fresh id for [`App::web_boot`] to take, and keeps the
//! player's [`Handle`] (shared state the document drains each app frame)
//! for the page, beside the `Mounted`.

use std::cell::RefCell;

use stencil_color::Rgba;
use stencil_window::{App, WindowOptions, web::Mounted};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

use crate::{Handle, Player};

thread_local! {
	/// Players built by [`mount`], until their `web_boot` takes them.
	static BOOTING: RefCell<(u32, Vec<(u32, Player)>)> = RefCell::default();
}

/// Mounts a player on `canvas`: a blank `cols`×`rows` Tern pane.
///
/// # Errors
/// The browser offers no WebGPU (`navigator.gpu`), adapter or device.
#[wasm_bindgen]
#[allow(clippy::future_not_send, reason = "WebGPU handles are JS objects of the page's thread")]
pub async fn mount(
	canvas: HtmlCanvasElement,
	cols: u16,
	rows: u16,
	dark: bool,
) -> Result<TernPlayer, JsError> {
	let scale = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio()) as f32;
	let (player, handle) = Player::new(cols, rows, dark, scale);
	let id = BOOTING.with_borrow_mut(|(next, players)| {
		*next += 1;
		players.push((*next, player));
		*next
	});
	let mounted = stencil_window::web::mount::<Player>(canvas, vec![id.to_string()]).await;
	// Still parked when the GPU did not open.
	drop(take(id));
	Ok(TernPlayer { handle, _mounted: mounted? })
}

impl App for Player {
	const DISPLAY_NAME: &'static str = "Tern Player";
	const ID: &'static str = "so.stencil.tern.player";
	const NAME: &'static str = "tern-player";

	fn window() -> WindowOptions {
		// The page's background until the first frame.
		WindowOptions { background: Rgba::TRANSPARENT, ..WindowOptions::default() }
	}

	#[expect(clippy::future_not_send, reason = "the player's document lives on the page's thread")]
	fn web_boot(args: Vec<String>) -> impl Future<Output = Result<Self, String>> {
		let id = args.first().and_then(|id| id.parse::<u32>().ok());
		let player = id
			.and_then(take)
			.ok_or_else(|| stencil_i18n::tr!("web.no_player").into_owned());
		std::future::ready(player)
	}
}

/// Takes the player parked under `id`.
fn take(id: u32) -> Option<Player> {
	BOOTING.with_borrow_mut(|(_, players)| {
		let at = players.iter().position(|(parked, _)| *parked == id)?;
		Some(players.swap_remove(at).1)
	})
}

/// A player mounted on a canvas. Its generated `free()` stops it and
/// releases the canvas and GPU resources (dropping the mount unmounts it).
#[wasm_bindgen]
pub struct TernPlayer {
	/// The page's hold on the document.
	handle:   Handle,
	/// The running app; dropped, it unmounts.
	_mounted: Mounted,
}

#[wasm_bindgen]
impl TernPlayer {
	/// Replace the screen with a `k` snapshot (base64-decoded bytes); `at` is
	/// the event's ms, which its past moments ("5m ago") count from. Without
	/// it they count from the first output fed after it.
	///
	/// # Errors
	/// A corrupt snapshot.
	pub fn keyframe(&self, snapshot: &[u8], at: Option<f64>) -> Result<(), JsError> {
		self
			.handle
			.keyframe(snapshot, at)
			.map_err(|err| JsError::new(&crate::i18n::corrupt_keyframe(err)))
	}

	/// Replace the screen with a blank `cols`×`rows` screen.
	pub fn clear(&self, cols: u16, rows: u16) {
		self.handle.clear(cols, rows);
	}

	/// Feed output bytes; `at` is the event's ms (TSP surface clock). Empty
	/// bytes only say that playback reached `at`: feed them after a seek into a
	/// quiet stretch, and now and then while one plays. Past moments ("5m
	/// ago") stand still between feeds, as in a paused or finished clip.
	pub fn feed(&self, bytes: &[u8], at: f64) {
		self.handle.feed(bytes, at);
	}

	/// The pane resized (`r`).
	pub fn resize(&self, cols: u16, rows: u16) {
		self.handle.resize(cols, rows);
	}

	/// Natural pane width in CSS px at scale 1 (grid + padding).
	pub fn width(&self) -> f64 {
		f64::from(self.handle.natural().w)
	}

	/// Natural pane height in CSS px at scale 1 (grid + padding).
	pub fn height(&self) -> f64 {
		f64::from(self.handle.natural().h)
	}

	/// Light/dark palette.
	pub fn set_dark(&self, dark: bool) {
		self.handle.set_dark(dark);
	}
}
