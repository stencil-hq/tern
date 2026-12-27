mod editor;
mod ffi;

use std::{
	ffi::c_void,
	ptr, slice,
	sync::atomic::{AtomicU64, Ordering},
};

use parking_lot::Mutex;

use self::{
	editor::{Delete, Editor, SelectionSync, Target},
	ffi::*,
};
use crate::{EditCommand, Event, PointerType, TextInput};

#[derive(Default)]
pub(super) struct Ime {
	connection: Option<Connection>,
	focus:      Option<(u64, Target)>,
	raw:        bool,
	focused:    bool,
}

struct Connection {
	id:       u64,
	proxy:    Proxy,
	keyboard: Keyboard,
}

struct Session {
	id:        u64,
	proxy:     usize,
	target:    Target,
	editor:    Editor,
	selection: SelectionSync,
	preview:   bool,
	shown:     bool,
	caret:     [f64; 4],
}

// The controller has one current editor. Attach can call config synchronously.
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

fn events(id: u64) -> impl Fn(Event) {
	move |event| super::post(super::Message::Ime(id, event))
}

pub(super) fn dispatch(app: &mut impl crate::App, host: &mut super::Host, event: Event) {
	if let Some((_, target)) = host.ime.focus {
		target.dispatch(event, |event| app.event(host, event));
	}
}

fn with_session<T>(proxy: Proxy, f: impl FnOnce(&mut Session) -> T) -> Option<T> {
	SESSION
		.lock()
		.as_mut()
		.filter(|s| !proxy.is_null() && s.proxy == proxy.addr())
		.map(f)
}

impl Drop for Ime {
	fn drop(&mut self) {
		if self.focus.is_some() {
			self.clear();
		}
	}
}

impl Ime {
	pub(super) fn composing(&self) -> bool {
		Self::preview_session().is_some_and(|id| self.accepts(id))
	}

	pub(super) fn preview_session() -> Option<u64> {
		SESSION
			.lock()
			.as_ref()
			.filter(|s| s.editor.composing())
			.map(|s| s.id)
	}

	pub(super) fn accepts(&self, id: u64) -> bool {
		self.connection.as_ref().is_some_and(|c| c.id == id)
	}

	fn clear(&mut self) {
		self.connection = None;
		self.focus = None;
		*SESSION.lock() = None;
	}

	pub(super) fn set_text_input(&mut self, input: Option<&TextInput>, scale: f64, inset: [u32; 2]) {
		let Some(input) = input else {
			self.clear();
			return;
		};
		let target = Target::of(input);
		let focus = (input.element, target);
		let changed = self.focus.replace(focus) != Some(focus);
		let shown = SESSION.lock().as_ref().is_some_and(|s| s.shown);
		if changed {
			self.connection = None;
			*SESSION.lock() = Some(Session {
				id: 0,
				proxy: 0,
				target,
				editor: Editor::new(input.multiline),
				selection: SelectionSync::default(),
				preview: target == Target::Field || (target == Target::Terminal && !self.raw),
				shown,
				caret: [0.0; 4],
			});
		}
		if let Some(s) = SESSION.lock().as_mut() {
			s.selection.sync(input, &mut s.editor);
			let r = input.caret;
			s.caret = [r.x, r.y, r.w, r.h].map(|v| f64::from(v) * scale);
			s.caret[0] += f64::from(inset[0]);
			s.caret[1] += f64::from(inset[1]);
		}
		self.connect(shown);
	}

	pub(super) fn set_ime(&mut self, on: bool) {
		self.raw = !on;
		let changed = SESSION.lock().as_mut().is_some_and(|s| {
			s.target == Target::Terminal && std::mem::replace(&mut s.preview, on) != on
		});
		if changed {
			self.end_composition();
		}
	}

	pub(super) fn tapped(&mut self, kind: PointerType) {
		if kind != PointerType::Touch || self.focus.is_none() || !self.focused {
			return;
		}
		if let Some(c) = &self.connection {
			// SAFETY: the current attachment owns the keyboard until detach.
			let code = unsafe { OH_InputMethodProxy_ShowKeyboard(c.keyboard) };
			if code == 0 {
				with_session(c.proxy, |s| s.shown = true);
				return;
			}
			tracing::warn!(code, "IME show failed, reconnecting");
			self.connection = None;
		}
		self.connect(true);
	}

	pub(super) fn hide_keyboard(&self, inset: u32) -> bool {
		let Some(c) = &self.connection else {
			return false;
		};
		if inset == 0 && !with_session(c.proxy, |s| s.shown).unwrap_or(false) {
			return false;
		}
		// SAFETY: the connection owns the keyboard. Hide can call back into
		// the editor, so the session lock is released before this call.
		if unsafe { OH_InputMethodProxy_HideKeyboard(c.keyboard) } != 0 {
			return false;
		}
		with_session(c.proxy, |s| s.shown = false);
		true
	}

	pub(super) fn end_composition(&mut self) {
		let shown = SESSION.lock().as_ref().is_some_and(|s| s.shown);
		self.connection = None;
		self.connect(shown);
	}

	pub(super) fn set_focused(&mut self, focused: bool) {
		if self.focused == focused {
			return;
		}
		self.focused = focused;
		if focused {
			self.connect(false);
		} else {
			self.connection = None;
			if let Some(s) = SESSION.lock().as_mut() {
				s.editor.cancel(|_| {});
			}
		}
	}

	fn connect(&mut self, show: bool) {
		if self.focus.is_none() || !self.focused {
			return;
		}
		if self.connection.is_none() {
			match Connection::attach(show) {
				Ok(c) => self.connection = Some(c),
				Err(code) => tracing::warn!(code, "IME attach failed"),
			}
		}
		if let Some(c) = &self.connection {
			c.update();
		}
	}
}

impl Connection {
	fn attach(show: bool) -> Result<Self, i32> {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		let id = NEXT.fetch_add(1, Ordering::Relaxed);
		// SAFETY: the editor outlives the attachment. Options are borrowed
		// only by Attach, which initializes keyboard on success.
		unsafe {
			let proxy = OH_TextEditorProxy_Create();
			if proxy.is_null() {
				return Err(NULL_POINTER);
			}
			let mut c = Self { id, proxy, keyboard: ptr::null_mut() };
			register(proxy)?;
			let options = OH_AttachOptions_Create(show);
			if options.is_null() {
				return Err(NULL_POINTER);
			}
			if let Some(s) = SESSION.lock().as_mut() {
				s.id = id;
				s.selection.restart();
				s.editor.cancel(events(id));
				s.proxy = proxy.addr();
				s.shown = show;
			}
			let mut keyboard = ptr::null_mut();
			let code = OH_InputMethodController_Attach(proxy, options, &mut keyboard);
			OH_AttachOptions_Destroy(options);
			if code != 0 || keyboard.is_null() {
				return Err(if code == 0 { NULL_POINTER } else { code });
			}
			c.keyboard = keyboard;
			Ok(c)
		}
	}

	fn update(&self) {
		let Some(([x, y, w, h], selection)) =
			with_session(self.proxy, |s| (s.caret, s.selection.pending(&s.editor)))
		else {
			return;
		};
		// SAFETY: these calls borrow the current connection and synchronous
		// copies only. No callback can invalidate the UI thread's handles.
		unsafe {
			let cursor = OH_CursorInfo_Create(x, y, w.max(1.0), h.max(1.0));
			if !cursor.is_null() {
				check(OH_InputMethodProxy_NotifyCursorUpdate(self.keyboard, cursor));
				OH_CursorInfo_Destroy(cursor);
			}
			if let Some((mut text, range)) = selection {
				let len = text.len();
				if text.is_empty() {
					text.push(0);
				}
				let code = OH_InputMethodProxy_NotifySelectionChange(
					self.keyboard,
					text.as_mut_ptr(),
					len,
					range.start as i32,
					range.end as i32,
				);
				if code == 0 {
					with_session(self.proxy, |s| s.selection.sent());
				} else {
					check(code);
				}
			}
		}
	}
}

impl Drop for Connection {
	fn drop(&mut self) {
		with_session(self.proxy, |s| {
			s.proxy = 0;
			s.shown = false;
		});
		// SAFETY: this is the unique owner. Detach ends the controller's
		// borrow of the editor before it is destroyed.
		unsafe {
			if !self.keyboard.is_null() {
				check(OH_InputMethodController_Detach(self.keyboard));
			}
			OH_TextEditorProxy_Destroy(self.proxy);
		}
	}
}

fn check(code: i32) {
	if code != 0 {
		tracing::warn!(code, "IME operation failed");
	}
}

extern "C" fn config(proxy: Proxy, config: Config) {
	let Some((target, preview, range, multiline)) = with_session(proxy, |s| {
		(s.target, s.preview, s.editor.selection.clone(), s.editor.multiline)
	}) else {
		return;
	};
	// SAFETY: the controller lends a writable config for this callback.
	unsafe {
		check(OH_TextConfig_SetInputType(
			config,
			if target == Target::Secret {
				VISIBLE_PASSWORD
			} else {
				TEXT
			},
		));
		let enter = if multiline || target == Target::Terminal {
			NEWLINE
		} else {
			DONE
		};
		check(OH_TextConfig_SetEnterKeyType(config, enter));
		check(OH_TextConfig_SetPreviewTextSupport(config, preview));
		check(OH_TextConfig_SetSelection(config, range.start as i32, range.end as i32));
	}
}

unsafe fn read_text<T>(
	text: *const u16,
	length: usize,
	read: impl FnOnce(&[u16]) -> Option<T>,
) -> Option<T> {
	if length == 0 {
		return read(&[]);
	}
	if text.is_null() || length > isize::MAX as usize / 2 {
		return None;
	}
	// SAFETY: the IME lends length UTF-16 units until the callback returns.
	read(unsafe { slice::from_raw_parts(text, length) })
}

extern "C" fn insert(proxy: Proxy, text: *const u16, length: usize) {
	// SAFETY: InsertText provides the buffer for this call.
	unsafe {
		read_text(text, length, |units| {
			with_session(proxy, |s| s.editor.insert(s.target, units, events(s.id)))
		});
	}
}

extern "C" fn preview(proxy: Proxy, text: *const u16, length: usize, start: i32, end: i32) -> i32 {
	// SAFETY: SetPreviewText provides the buffer for this call.
	let accepted = unsafe {
		read_text(text, length, |units| {
			with_session(proxy, |s| s.preview && s.editor.preview(units, start, end, events(s.id)))
		})
	};
	if accepted == Some(true) { 0 } else { 401 }
}

extern "C" fn finish(proxy: Proxy) {
	with_session(proxy, |s| s.editor.finish(s.target, events(s.id)));
}

extern "C" fn status(proxy: Proxy, status: i32) {
	with_session(proxy, |s| match status {
		1 => {
			s.shown = false;
			s.editor.cancel(events(s.id));
		},
		2 => s.shown = true,
		_ => {},
	});
}

extern "C" fn delete_forward(proxy: Proxy, count: i32) {
	with_session(proxy, |s| {
		s.editor
			.delete(s.target, Delete::Forward, count, events(s.id));
	});
}

extern "C" fn delete_backward(proxy: Proxy, count: i32) {
	with_session(proxy, |s| {
		s.editor
			.delete(s.target, Delete::Backward, count, events(s.id));
	});
}

extern "C" fn enter(proxy: Proxy, _: i32) {
	with_session(proxy, |s| s.editor.enter(s.target, events(s.id)));
}

extern "C" fn move_cursor(proxy: Proxy, direction: i32) {
	with_session(proxy, |s| s.editor.move_cursor(direction, events(s.id)));
}

extern "C" fn select(proxy: Proxy, start: i32, end: i32) {
	with_session(proxy, |s| {
		if s.target == Target::Field || !s.editor.text.is_empty() {
			s.editor.select(start, end, events(s.id));
		}
	});
}

extern "C" fn action(proxy: Proxy, action: i32) {
	with_session(proxy, |s| {
		let command = match action {
			0 => EditCommand::SelectAll,
			3 if s.target != Target::Secret => EditCommand::Cut,
			4 if s.target != Target::Secret => EditCommand::Copy,
			5 => EditCommand::Paste,
			_ => return,
		};
		events(s.id)(Event::Command(command));
	});
}

extern "C" fn index(proxy: Proxy) -> i32 {
	with_session(proxy, |s| s.editor.caret() as i32).unwrap_or_default()
}

extern "C" fn left(proxy: Proxy, n: i32, out: *mut u16, len: *mut usize) {
	surrounding(proxy, n, out, len, true);
}

extern "C" fn right(proxy: Proxy, n: i32, out: *mut u16, len: *mut usize) {
	surrounding(proxy, n, out, len, false);
}

fn surrounding(proxy: Proxy, n: i32, out: *mut u16, len: *mut usize, left: bool) {
	if len.is_null() {
		return;
	}
	// SAFETY: the IME provides a length output and room for n UTF-16 units.
	// The source belongs to the snapshot, disjoint from both outputs.
	unsafe {
		*len = 0;
		if n > 0 && !out.is_null() {
			with_session(proxy, |s| {
				let units = s.editor.surrounding(left, n as usize);
				ptr::copy_nonoverlapping(units.as_ptr(), out, units.len());
				*len = units.len();
			});
		}
	}
}

const extern "C" fn private_command(_: Proxy, _: *mut *mut c_void, _: usize) -> i32 {
	1
}

#[cfg(test)]
mod tests;
