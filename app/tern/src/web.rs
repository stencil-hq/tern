//! Tern in a browser tab (wasm32): the native window's document.
//!
//! It attaches through `tern web serve`'s WebSocket
//! ([`crate::daemon::websocket`]) to the session daemon of the machine
//! serving the page, so the tab shows the same sessions, tabs and panes as
//! every window attached there, live.
//!
//! The tab runs no programs and reads no files of its own: its panes, their
//! directories and the listings pickers browse are the daemon's machine's,
//! and its settings live in the page's local storage. Its fonts beyond the
//! ones built in are the daemon's machine's too ([`fonts`]).
//!
//! In a phone's or tablet's browser (touch-first) the tab is the phone
//! client, as the iOS app is: the phone shell and software-keyboard rules,
//! and every window's sessions of the machine at once rather than the first
//! window's.

#[cfg(wasm)]
pub mod embed;
mod font_base;
#[cfg(wasm)]
pub mod fonts;

#[cfg(wasm)]
use crate::{
	daemon::websocket::{self, Dial},
	session::Session,
	settings::Settings,
	view::{Tern, phone},
};

/// Tern's web boot (`#[app(web_boot)]`, [`crate::view::app`]).
///
/// Connects to the daemon at the page's one argument, its address
/// (`ws[s]://…/wire?token=…`), and boots Tern over the sessions it keeps
/// (their screens arrive before this resolves).
/// With `--surface` or `tsp`, boots a page-driven surface instead.
///
/// # Errors
/// When the page passed no single address, or the daemon cannot be
/// reached, refuses the tab or the handshake breaks.
#[cfg(wasm)]
#[expect(clippy::future_not_send, reason = "the socket is a JS object of the page's thread")]
#[tracing::instrument(level = "debug", skip_all, name = "web_boot")]
pub async fn boot(args: Vec<String>) -> Result<Tern, String> {
	if matches!(args.first().map(String::as_str), Some("--surface" | "tsp")) {
		return Ok(embed::boot(&args[1..]));
	}
	let [url] = args.as_slice() else {
		return Err(String::from("expected the daemon's address (ws[s]://…/wire?token=…)"));
	};
	let touch_first = stencil_platform::touch_first();
	let dial = Dial { url: url.clone(), every: touch_first };
	let (client, welcome) = websocket::connect(dial).await?;
	let mut session = Session::new(Settings::load(), crate::session::home_dir(), false);
	session.attach(client, welcome);
	let mut app = Tern::new(session);
	phone::touch_first(&mut app, touch_first);
	fonts::attach(&mut app, url);
	Ok(app)
}
