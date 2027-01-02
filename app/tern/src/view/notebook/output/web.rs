//! Interactive HTML (fragments carrying scripts or frames) and
//! `application/javascript` outputs in a native web view: the fragment is
//! written as a full page under the runtime directory, with a base style for
//! the theme it was written in, and loaded from there. The page reports its
//! content height through its title ([`HEIGHT_TITLE`]) and the view follows
//! it (360 px until then, and where no page runs), until its bottom grip is
//! dragged; a double-click on the grip goes back to following it.

use std::{cell::Cell, fmt::Write as _, rc::Rc};
#[cfg(native)]
use std::{
	hash::Hasher as _,
	path::{Path, PathBuf},
};

use stencil_i18n::tr;
use stencil_ui::{
	Document, EventKind, InlineStyle, NodeId, PointerButton, Tag, css::Property as P,
};
use stencil_webview::{WebDocument as _, WebEvent};

/// The view's height until resized, in CSS px.
pub const HEIGHT: f32 = 360.0;

/// The shortest it resizes to, in CSS px.
const MIN_HEIGHT: f32 = 40.0;

/// The tallest it follows its page to, in CSS px (taller pages scroll).
const MAX_AUTO_HEIGHT: f32 = 1200.0;

/// The title prefix a page reports its content height with.
pub const HEIGHT_TITLE: &str = "nbo-height:";

/// Keeps the page's title at its content height (`nbo-height:N`).
const HEIGHT_SCRIPT: &str = "<script>(function(){var last=-1;function report(){var \
                             h=Math.ceil(Math.max(document.body.scrollHeight,document.\
                             documentElement.scrollHeight));if(h!==last){last=h;document.title='\
                             nbo-height:'+h;}}window.addEventListener('load',report);if(window.\
                             ResizeObserver){new \
                             ResizeObserver(report).observe(document.body);}setInterval(report,\
                             1000);report();})();</script>";

/// What a page shows.
#[derive(Clone, Copy, Debug)]
pub enum Content<'a> {
	/// An HTML fragment.
	Html(&'a str),
	/// Code run with `element` bound to the output's `div` (classic
	/// notebook's `application/javascript`).
	Script(&'a str),
}

/// The full page for `content`, styled for the dark theme or the light
/// one.
pub fn page(content: Content<'_>, dark: bool) -> String {
	let (ink, dim, line, bg) = if dark {
		("#ececee", "#9a9aa0", "rgba(255,255,255,.1)", "#0a0a0a")
	} else {
		("#1d1d1f", "#6e6e73", "rgba(0,0,0,.08)", "#ffffff")
	};
	let scheme = if dark { "dark" } else { "light" };
	let mut out = String::new();
	let _ = write!(
		out,
		"<!doctype html>\n<html class=\"{scheme}\"><head><meta charset=\"utf-8\"><meta \
		 name=\"viewport\" \
		 content=\"width=device-width,initial-scale=1\"><style>:root{{color-scheme:{scheme}}}html,\
		 body{{margin:0;background:{bg};color:{ink}}}body{{padding:8px 10px;font:13px/1.5 \
		 -apple-system,BlinkMacSystemFont,\"Segoe \
		 UI\",system-ui,sans-serif}}a{{color:#3b6cff}}table{{border-collapse:collapse;\
		 font-variant-numeric:tabular-nums}}th,td{{padding:4px 10px;border-bottom:1px solid \
		 {line};text-align:right}}th{{color:{dim};font-weight:500}}pre,code{{font-family:\
		 ui-monospace,Menlo,monospace;font-size:12px}}</style></head><body>\n"
	);
	match content {
		Content::Html(html) => out.push_str(html),
		Content::Script(js) => {
			let _ = write!(
				out,
				"<div id=\"output\"></div>\n<script>(function(element){{\n{js}\n}})(document.\
				 getElementById(\"output\"));</script>"
			);
		},
	}
	out.push('\n');
	out.push_str(HEIGHT_SCRIPT);
	out.push_str("\n</body></html>\n");
	out
}

/// The content height a page title reports, in CSS px.
pub fn reported_height(title: &str) -> Option<f32> {
	title
		.strip_prefix(HEIGHT_TITLE)?
		.parse::<f32>()
		.ok()
		.filter(|h| h.is_finite() && *h > 0.0)
		.map(|h| h.clamp(MIN_HEIGHT, MAX_AUTO_HEIGHT))
}

/// `path` as a `file://` address.
#[cfg(native)]
pub fn file_url(path: &Path) -> String {
	let raw = path.to_string_lossy().replace('\\', "/");
	let mut out = String::from("file://");
	if !raw.starts_with('/') {
		out.push('/');
	}
	for b in raw.bytes() {
		if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
			out.push(char::from(b));
		} else {
			let _ = write!(out, "%{b:02X}");
		}
	}
	out
}

/// Writes `content`'s page under `runtime` (once per content and theme);
/// its path.
#[cfg(native)]
pub fn write(runtime: &Path, content: Content<'_>, dark: bool) -> std::io::Result<PathBuf> {
	let html = page(content, dark);
	let mut h = stencil_hash::hasher();
	h.write(html.as_bytes());
	let dir = runtime.join("notebook-html");
	std::fs::create_dir_all(&dir)?;
	let path = dir.join(format!("{:016x}.html", h.finish()));
	if !path.exists() {
		std::fs::write(&path, html)?;
	}
	Ok(path)
}

/// A page as a `blob:` URL (a browser tab, where outputs have no files),
/// revoked when dropped with its output.
#[cfg(wasm)]
#[derive(Debug)]
pub struct Blob(String);

#[cfg(wasm)]
impl Blob {
	/// `content`'s page, styled for the dark theme or the light one.
	///
	/// # Errors
	///
	/// The browser made no blob or URL for it.
	pub fn new(content: Content<'_>, dark: bool) -> Result<Self, String> {
		use wasm_bindgen::JsValue;
		let why = |e: JsValue| {
			e.as_string()
				.unwrap_or_else(|| tr!("blocks.notebook.e", e = format!("{e:?}")))
		};
		let parts = js_sys::Array::of1(&JsValue::from_str(&page(content, dark)));
		let options = web_sys::BlobPropertyBag::new();
		options.set_type(stencil_filetype::mime::TEXT_HTML);
		let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &options).map_err(why)?;
		web_sys::Url::create_object_url_with_blob(&blob)
			.map(Self)
			.map_err(why)
	}

	/// Its URL.
	pub fn url(&self) -> &str {
		&self.0
	}
}

#[cfg(wasm)]
impl Drop for Blob {
	fn drop(&mut self) {
		let _ = web_sys::Url::revoke_object_url(&self.0);
	}
}

/// Mounts a web view showing the page at `url` under `parent`;
/// `isolated`: its page runs apart from the app's (a sandboxed frame with
/// an opaque origin in a browser tab).
pub fn mount(doc: &mut Document, parent: NodeId, url: &str, isolated: bool) {
	let root = doc.create(Tag::Div);
	doc.add_class(root, "nbo-web");
	doc.append(parent, root);
	let page = doc.create(Tag::Div);
	doc.add_class(page, "nbo-web-page");
	doc.set_style(page, InlineStyle::new().with(P::Height, HEIGHT));
	// Shown where no web view draws (headless) and while one loads.
	let note = doc.create(Tag::Div);
	doc.add_class(note, "nbo-web-note");
	doc.append_text(note, &tr!("blocks.notebook.interactive_output"));
	doc.append(page, note);
	doc.append(root, page);
	// Notebook HTML can fetch remote resources; keep the document's proxy.
	#[cfg(target_os = "macos")]
	doc.set_web_needs(page, stencil_webview::WebNeeds::WebKit);
	doc.embed_web(page, url);
	doc.set_web_isolated(page, isolated);
	// The grip took over the height (the page's reports are ignored).
	let manual: Rc<Cell<bool>> = Rc::default();
	// The page's last reported height.
	let reported: Rc<Cell<Option<f32>>> = Rc::default();
	let (fixed, last) = (Rc::clone(&manual), Rc::clone(&reported));
	doc.on_event(page, EventKind::Native, move |doc, ev| {
		let Some(WebEvent::Title(title)) = WebEvent::of(ev) else {
			return;
		};
		let Some(h) = reported_height(title) else {
			return;
		};
		ev.stop();
		last.set(Some(h));
		if !fixed.get() {
			doc.set_style(page, InlineStyle::new().with(P::Height, h));
		}
	});
	let grip = doc.create(Tag::Div);
	doc.add_class(grip, "nbo-grip");
	doc.set_attr(grip, "role", "separator");
	doc.set_attr(grip, "aria-orientation", "horizontal");
	doc.set_attr(grip, "aria-label", tr!("blocks.notebook.resize_output"));
	doc.set_attr(grip, "title", tr!("blocks.notebook.drag_to_resize_double_click_to_reset"));
	doc.append(root, grip);
	// The press: its y and the page height then.
	let drag: Rc<Cell<Option<(f32, f32)>>> = Rc::default();
	let held = Rc::clone(&drag);
	let held_manual = Rc::clone(&manual);
	doc.on_event(grip, EventKind::PointerDown, move |doc, ev| {
		if ev.button != PointerButton::Primary {
			return;
		}
		let height = doc.rect(page).raw().h;
		held.set(Some((ev.y, height)));
		held_manual.set(true);
		doc.set_pointer_capture(grip);
		// The page lets the pointer through while the grip drags.
		doc.add_class(root, "dragging");
		ev.prevent();
		ev.stop();
	});
	let moving = Rc::clone(&drag);
	doc.on_event(grip, EventKind::PointerMove, move |doc, ev| {
		let Some((y, height)) = moving.get() else {
			return;
		};
		let h = (height + ev.y - y).max(MIN_HEIGHT);
		doc.set_style(page, InlineStyle::new().with(P::Height, h));
	});
	let up = Rc::clone(&drag);
	let release = move |doc: &mut Document, _: &mut stencil_ui::Event| {
		if up.take().is_some() {
			doc.release_pointer_capture();
			doc.remove_class(root, "dragging");
		}
	};
	doc.on_event(grip, EventKind::PointerUp, release.clone());
	doc.on_event(grip, EventKind::LostPointerCapture, release);
	doc.on_event(grip, EventKind::DblClick, move |doc, ev| {
		manual.set(false);
		let h = reported.get().unwrap_or(HEIGHT);
		doc.set_style(page, InlineStyle::new().with(P::Height, h));
		ev.stop();
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn pages_report_their_height() {
		assert_eq!(reported_height("nbo-height:212"), Some(212.0));
		assert_eq!(reported_height("nbo-height:5"), Some(MIN_HEIGHT));
		assert_eq!(reported_height("nbo-height:99999"), Some(MAX_AUTO_HEIGHT));
		assert_eq!(reported_height("My plot"), None);
	}

	#[test]
	fn file_urls_escape_what_they_must() {
		assert_eq!(file_url(Path::new("/tmp/a b/x.html")), "file:///tmp/a%20b/x.html");
		assert_eq!(file_url(Path::new("C:\\rt\\x.html")), "file:///C:/rt/x.html");
	}
}
