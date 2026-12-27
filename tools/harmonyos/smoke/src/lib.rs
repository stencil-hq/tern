//! Small on-device check of the native window, text input and surface lifetime.
#![cfg(any(target_env = "ohos", all(test, not(target_arch = "wasm32"))))]

use stencil_ui::{Document, EventKind, NodeId, css, ui};
use stencil_window::Mode;

#[cfg(target_env = "ohos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn stencil_ohos_init(
	files: *const std::ffi::c_char,
	cache: *const std::ffi::c_char,
	on_failure: extern "C" fn(),
) {
	use std::{
		ffi::{CStr, OsStr},
		os::unix::ffi::OsStrExt as _,
	};

	if files.is_null() || cache.is_null() {
		return;
	}
	// SAFETY: the ability lends both NUL-terminated paths until this call
	// returns.
	let (files, cache) = unsafe { (CStr::from_ptr(files), CStr::from_ptr(cache)) };
	let path = |s: &CStr| OsStr::from_bytes(s.to_bytes()).to_owned();
	stencil_os::user::set_sandbox(path(files), path(cache));
	stencil_platform::ohos::start(
		|| {
			let _ = main();
		},
		on_failure,
	);
}

#[expect(clippy::unnecessary_wraps, reason = "the app macro requires a fallible boot function")]
#[cfg_attr(target_env = "ohos", stencil_window::app(
	name = "stencil-ohos", id = "org.stencil.ohos.example", window = stencil_platform::WindowOptions::default
))]
fn boot(_: &[String], _: Mode) -> Result<Document, String> {
	let mut doc = Document::new();
	doc.add_style(css!(
		r#"
		@media (prefers-color-scheme: dark) { :root { color-scheme: dark } }
		body {
			--paper: light-dark(#fafafa, #101013);
			--ink: light-dark(#18181b, #fafafa);
			--control: light-dark(#e8e8eb, #262629);
			background: var(--paper); color: var(--ink);
			font: 400 17px/1.5 system-ui;
			margin: 0; padding: 32px 20px;
		}
		main { display: flex; flex-direction: column; gap: 16px }
		h1 { margin: 0; font-size: 24px; font-weight: 600 }
		textarea, button {
			background: var(--control); color: var(--ink); border: 0;
			font: inherit; padding: 12px; border-radius: 10px;
		}
		textarea { height: 132px; box-sizing: border-box; width: 100% }
		button { align-self: flex-start; min-width: 96px }
		button:active { opacity: .65 }
	"#
	));
	let (mut field, mut clear) = (NodeId::default(), NodeId::default());
	let body = doc.body();
	ui!(retain &mut doc, body =>
		<main>
			<h1>"Stencil"</h1>
			<textarea ref={&mut field} id="input" aria-label="Text" placeholder="Type here…" />
			<button ref={&mut clear} id="clear">"Clear"</button>
		</main>
	);
	doc.on(clear, EventKind::Click, move |doc, _| doc.set_input_value(field, ""));
	Ok(doc)
}

#[test]
fn clear_removes_committed_text_after_a_resize() {
	use stencil_ui::{EditCommand, InputEvent, Pointer, PointerButton, PointerType};

	fn tap(doc: &mut Document, node: NodeId) {
		let rect = doc.rect(node).raw();
		let (x, y) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
		let pointer = Pointer { kind: PointerType::Touch, id: 1, primary: true, ..Pointer::MOUSE };
		let button = PointerButton::Primary;
		let mods = Default::default();
		doc.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		doc.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
	}

	let mut doc = boot(&[], Mode::Headless).unwrap();
	doc.set_viewport(390.0, 844.0, 1.0);
	doc.update(0.0);
	let field = doc.get_element_by_id("input").unwrap();
	tap(&mut doc, field);
	assert_eq!(doc.focused(), Some(field));
	doc.handle_input(InputEvent::Preedit { text: "nihao".into(), cursor: None });
	doc.handle_input(InputEvent::Text("你好".into()));
	doc.handle_input(InputEvent::Command(EditCommand::SelectAll));
	doc.handle_input(InputEvent::Command(EditCommand::Cut));
	assert_eq!(doc.input_value(field), "");
	assert_eq!(doc.copied(), Some("你好"));
	doc.handle_input(InputEvent::Paste(doc.copied().unwrap().to_owned()));
	doc.set_viewport(390.0, 500.0, 1.0);
	doc.update(16.0);
	assert_eq!(doc.input_value(field), "你好");
	let clear = doc.get_element_by_id("clear").unwrap();
	tap(&mut doc, clear);
	assert_eq!(doc.input_value(field), "");
}
