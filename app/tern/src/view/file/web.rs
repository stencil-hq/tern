//! The web images a rendered Markdown file shows (`![badge](https://…)`,
//! `<img src="https://…">`): downloaded off the UI thread (in a browser
//! tab, by the browser) and handed to the file's view as its own images
//! are ([`super::answer_asset`]), whichever host the file is on.

use std::sync::Arc;

use crate::view::Tern;

/// A finished download: the block asking, the address as written, its
/// bytes or why there are none.
type Landed = (u64, String, Result<Vec<u8>, String>);

/// The downloads under way, landing through a channel ([`land`]).
pub struct Downloads {
	/// Given to each download.
	tx: flume::Sender<Landed>,
	/// What [`land`] drains.
	rx: flume::Receiver<Landed>,
}

impl Default for Downloads {
	fn default() -> Self {
		let (tx, rx) = flume::unbounded();
		Self { tx, rx }
	}
}

/// Whether `src`, an image's source or a link, is an `http(s)` address.
pub fn is_web(src: &str) -> bool {
	["http://", "https://"].iter().any(|scheme| {
		src.get(..scheme.len())
			.is_some_and(|s| s.eq_ignore_ascii_case(scheme))
	})
}

/// Downloads web image `url` for block `id`'s view; the window wakes when
/// it lands.
#[cfg_attr(
	wasm,
	expect(clippy::needless_pass_by_ref_mut, reason = "native answers a failed start in place")
)]
pub fn start(app: &mut Tern, id: u64, url: &str) {
	let tx = app.files.web.tx.clone();
	let wake = app.files.waker.clone();
	let address = url.to_owned();
	#[cfg(native)]
	{
		let spawned = stencil_thread::Builder::new("tern-web-image", stencil_thread::Qos::User)
			.spawn(move || {
				let bytes = crate::view::notebook::output::images::fetch(&address);
				let _ = tx.send((id, address, bytes));
				wake.wake();
			});
		if let Err(error) = spawned {
			tracing::error!(%error, "cannot start a web image download");
			super::answer_asset(app, id, url, Err(error.to_string()));
		}
	}
	#[cfg(wasm)]
	wasm_bindgen_futures::spawn_local(async move {
		let bytes = crate::view::notebook::output::images::browser_get(&address).await;
		let _ = tx.send((id, address, bytes));
		wake.wake();
	});
}

/// Hands the downloads that finished to their views.
pub fn land(app: &mut Tern) {
	let landed: Vec<Landed> = app.files.web.rx.try_iter().collect();
	for (id, url, bytes) in landed {
		if let Err(error) = &bytes {
			tracing::debug!(url, %error, "a web image is unavailable");
		}
		super::answer_asset(app, id, &url, bytes.map(Arc::from));
	}
}
