//! Standalone canvases fetch unmodified Noto faces only when local shaping
//! needs their script. The built-in fonts are unchanged. Cache Storage can
//! serve faces offline after the first verified download; an uncached face
//! needs a connection. Within a page, canvases using the same source share
//! fetches and bytes but still register the face and reshape independently.
//!
//! URLs are pinned to source commits; both cached and fetched bytes must
//! match the pinned SHA-256. Requests carry no characters or page credentials
//! or referrer. See `tools/licenses/noto-web-OFL.txt` for the upstream license.

use std::{
	cell::RefCell,
	sync::{Arc, Weak},
};

use sha2::{Digest as _, Sha256};
use stencil_hash::HashMap;
use wasm_bindgen::JsCast as _;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
	ReferrerPolicy, Request, RequestCredentials, RequestInit, RequestRedirect, Response,
};

use super::{FaceData, FontBase, Fonts, Landed, State, browser, bytes, open_cache, response, why};

struct Asset {
	id:     &'static str,
	path:   &'static str,
	sha256: &'static str,
}

// The full CJK release face includes kana, Hangul, Bopomofo and Han in one
// file. In particular, this is not the region-specific SC subset.
const CJK: Asset = Asset {
	id:     "notosanscjksc",
	path:   concat!(
		"notofonts/noto-cjk/",
		"523d033d6cb47f4a80c58a35753646f5c3608a78/Sans/OTF/SimplifiedChinese/NotoSansCJKsc-Regular.\
		 otf",
	),
	sha256: "2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b",
};

// The other faces come from the Google Fonts distribution, also unmodified.
macro_rules! noto {
	($id:literal, $file:literal, $sha256:literal) => {
		&Asset {
			id:     $id,
			path:   concat!(
				"google/fonts/",
				"1179807583d55291a13604e30b6affd988d08bb4/ofl/",
				$id,
				"/",
				$file,
				".ttf",
			),
			sha256: $sha256,
		}
	};
}

/// The ranges group scripts (including their combining marks and digits),
/// not individual characters or the contents of a run of text.
fn asset(ch: char) -> Option<&'static Asset> {
	Some(match u32::from(ch) {
		0x1100..=0x11ff
		| 0x2e80..=0x2fff
		| 0x3000..=0x318f
		| 0x31a0..=0x33ff
		| 0x3400..=0x4dbf
		| 0x4e00..=0x9fff
		| 0xa960..=0xa97f
		| 0xac00..=0xd7ff
		| 0xf900..=0xfaff
		| 0xfe30..=0xfe4f
		| 0xff00..=0xffef
		| 0x1aff0..=0x1b16f
		| 0x1f200..=0x1f2ff
		| 0x20000..=0x323af => &CJK,
		0x0530..=0x058f | 0xfb13..=0xfb17 => noto!(
			"notosansarmenian",
			"NotoSansArmenian%5Bwdth,wght%5D",
			"0870908d8318435a5daf1cd280ae15063f990cd9ad60f3e94c734ce9e1ffef71"
		),
		0x0590..=0x05ff | 0xfb1d..=0xfb4f => noto!(
			"notosanshebrew",
			"NotoSansHebrew%5Bwdth,wght%5D",
			"7ef36a2c3593758cdb622e1bdef4f84523e92fbc3ccc667438dd80ff54c2de88"
		),
		0x0600..=0x06ff
		| 0x0750..=0x077f
		| 0x0870..=0x08ff
		| 0xfb50..=0xfdff
		| 0xfe70..=0xfeff
		| 0x10ec0..=0x10eff => noto!(
			"notonaskharabic",
			"NotoNaskhArabic%5Bwght%5D",
			"67b5a525a661b607971fbd3f96a81b89d3a768e74534fca84f18ac97e6fab72f"
		),
		0x0900..=0x097f | 0x1cd0..=0x1cff | 0xa8e0..=0xa8ff | 0x11b00..=0x11b5f => noto!(
			"notosansdevanagari",
			"NotoSansDevanagari%5Bwdth,wght%5D",
			"14ec4af41f27482216d1c2229f417ff9b1425e1babb014e57d1d40d03229853e"
		),
		0x0980..=0x09ff => noto!(
			"notosansbengali",
			"NotoSansBengali%5Bwdth,wght%5D",
			"dcd42978094e584a849c84a51450eeac40c8826057d566ea6d4b9627a403a05a"
		),
		0x0a00..=0x0a7f => noto!(
			"notosansgurmukhi",
			"NotoSansGurmukhi%5Bwdth,wght%5D",
			"1e6f728fa620e566f842d81e220265813faa12771214765d289c98e035adc5f2"
		),
		0x0a80..=0x0aff => noto!(
			"notosansgujarati",
			"NotoSansGujarati%5Bwdth,wght%5D",
			"9901d8552f1dd5d2c50dbd4caa6f6e174e74e8264f06594ab259ae6e7b1ac428"
		),
		0x0b00..=0x0b7f => noto!(
			"notosansoriya",
			"NotoSansOriya%5Bwdth,wght%5D",
			"910342275d619081b896b4ed25fd9ad6ff320c25591b810de1fcc4beb153ba82"
		),
		0x0b80..=0x0bff | 0x11fc0..=0x11fff => noto!(
			"notosanstamil",
			"NotoSansTamil%5Bwdth,wght%5D",
			"aa3a9b321f4b0bb2c40203ffbde9af89713227866e0e13f76e5b9eeea727cf88"
		),
		0x0c00..=0x0c7f => noto!(
			"notosanstelugu",
			"NotoSansTelugu%5Bwdth,wght%5D",
			"e618af7bf999df192ed4f388eba2e563f2b5015034e9cbb317b5bd793bd7334d"
		),
		0x0c80..=0x0cff => noto!(
			"notosanskannada",
			"NotoSansKannada%5Bwdth,wght%5D",
			"cca4f3b3a8cb12fb261f1b43baf5d2f7f59d90fe123d41f0065ed3a183997ec9"
		),
		0x0d00..=0x0d7f => noto!(
			"notosansmalayalam",
			"NotoSansMalayalam%5Bwdth,wght%5D",
			"312e0e7c3cc15fa09eb42a8f749eeb246b593ed420e3c81aafe8d910c3a6fb56"
		),
		0x0d80..=0x0dff | 0x111e0..=0x111ff => noto!(
			"notosanssinhala",
			"NotoSansSinhala%5Bwdth,wght%5D",
			"9bd93e407a278075be403324063bc94a7e306c44de4df81214e932330c22eecf"
		),
		0x0e00..=0x0e7f => noto!(
			"notosansthai",
			"NotoSansThai%5Bwdth,wght%5D",
			"5a1c559bb539583c8a1fd99d1c5b9491e5e14478c9cd2bd0970d5c3096cc9ef8"
		),
		0x0e80..=0x0eff => noto!(
			"notosanslao",
			"NotoSansLao%5Bwdth,wght%5D",
			"9608b94603a82d09a8038946f9775242f99e3b3459b7f1e4d5b335b578cd7ab3"
		),
		0x0f00..=0x0fff => noto!(
			"notoseriftibetan",
			"NotoSerifTibetan%5Bwght%5D",
			"060ec022b04c306de3f58d051fb0e1cf81a5b610c5910fbfc43bba154c057cda"
		),
		0x1000..=0x109f | 0xa9e0..=0xa9ff | 0xaa60..=0xaa7f | 0x116d0..=0x116ff => noto!(
			"notosansmyanmar",
			"NotoSansMyanmar%5Bwdth,wght%5D",
			"7abbbfbe2514105d7ce94937aee3feb2ba89b73a256c8b77b5866bd9b83e32ec"
		),
		0x10a0..=0x10ff | 0x1c90..=0x1cbf | 0x2d00..=0x2d2f => noto!(
			"notosansgeorgian",
			"NotoSansGeorgian%5Bwdth,wght%5D",
			"dc591156f36842d38996c4a7a17fee9bb58e45da3e2cac7a31b7d33de700adb9"
		),
		0x1200..=0x139f | 0x2d80..=0x2ddf | 0xab00..=0xab2f | 0x1e7e0..=0x1e7ff => noto!(
			"notosansethiopic",
			"NotoSansEthiopic%5Bwdth,wght%5D",
			"0dbccc00b22d180ebd6a4bd8a733918a29e709fa6798023adc3e6cd40da65077"
		),
		0x1780..=0x17ff | 0x19e0..=0x19ff => noto!(
			"notosanskhmer",
			"NotoSansKhmer%5Bwdth,wght%5D",
			"f37a8431a0c5d5ed2f81a767417546aca576a81fb7eff9c924d46aecf828f2ca"
		),
		_ => return None,
	})
}

// A failed fetch from one source must not consume another source's attempt.
type FaceKey = (FontBase, &'static str);

thread_local! {
	static FACES: RefCell<HashMap<FaceKey, SharedFace>> = RefCell::default();
}

enum SharedFace {
	Loading(Vec<Weak<parking_lot::Mutex<State>>>),
	// Let the bytes go when the last canvas unmounts. Cache Storage keeps the
	// verified file for the next mount or visit, if available.
	Ready(Weak<dyn AsRef<[u8]> + Send + Sync>),
}

/// Loads the pinned face for `ch` without sending the character to the source.
pub(super) fn want(fonts: &Fonts, ch: char) {
	let Some(asset) = asset(ch) else { return };
	let base = {
		let mut state = fonts.0.lock();
		if state.asked.contains(asset.id) {
			return;
		}
		state.asked.insert(asset.id.to_owned());
		state.base.clone()
	};
	let key = (base, asset.id);
	FACES.with_borrow_mut(|faces| match faces.get_mut(&key) {
		Some(SharedFace::Loading(waiters)) => waiters.push(Arc::downgrade(&fonts.0)),
		Some(SharedFace::Ready(data)) if let Some(data) = data.upgrade() => {
			queue(fonts, asset, data.into());
		},
		_ => {
			faces.insert(key.clone(), SharedFace::Loading(vec![Arc::downgrade(&fonts.0)]));
			spawn_local(load(asset, key));
		},
	});
}

async fn load(asset: &'static Asset, key: FaceKey) {
	let result = font(asset, &key.0.asset_url(asset.path)).await;
	let waiters = FACES.with_borrow_mut(|faces| {
		let Some(SharedFace::Loading(waiters)) = faces.remove(&key) else {
			unreachable!("the font is loading");
		};
		if let Ok(bytes) = &result {
			faces.insert(key, SharedFace::Ready(Arc::downgrade(&bytes.shared())));
		}
		waiters
	});
	match result {
		Ok(bytes) => {
			for state in waiters.into_iter().filter_map(|waiter| waiter.upgrade()) {
				queue(&Fonts(state), asset, bytes.clone());
			}
		},
		Err(error) => {
			tracing::warn!(id = asset.id, %error, "a standalone fallback font did not load");
		},
	}
}

fn queue(fonts: &Fonts, asset: &Asset, bytes: FaceData) {
	fonts.queue(Landed { id: asset.id.into(), index: 0, bytes });
}

async fn font(asset: &Asset, url: &str) -> Result<FaceData, String> {
	let cache = open_cache().await;
	if let Some(cache) = &cache
		&& let Ok(kept) = JsFuture::from(cache.match_with_str(url)).await
		&& let Ok(kept) = kept.dyn_into::<Response>()
		&& let Ok(data) = verified(&kept, asset).await
	{
		return Ok(data);
	}

	let options = RequestInit::new();
	options.set_credentials(RequestCredentials::Omit);
	options.set_referrer_policy(ReferrerPolicy::NoReferrer);
	options.set_redirect(RequestRedirect::Error);
	let request = Request::new_with_str_and_init(url, &options).map_err(why)?;
	let response = response(browser()?.fetch_with_request(&request)).await?;
	let copy = cache.as_ref().and_then(|_| response.clone().ok());
	let data = verified(&response, asset).await?;
	if let (Some(cache), Some(copy)) = (cache, copy)
		&& let Err(error) = JsFuture::from(cache.put_with_str(url, &copy)).await
	{
		tracing::debug!(id = asset.id, error = why(error), "the cache did not keep a font");
	}
	Ok(data)
}

async fn verified(response: &Response, asset: &Asset) -> Result<FaceData, String> {
	let data = bytes(response).await?;
	if stencil_encoding::hex::encode(&Sha256::digest(&data)) != asset.sha256 {
		return Err("font SHA-256 did not match its pin".into());
	}
	Ok(data.into())
}
