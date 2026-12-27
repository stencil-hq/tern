use std::{ffi::c_void, path::Path, ptr::NonNull};

use super::{
	OwnedWindow, Proxy,
	geometry::Geometry,
	gesture::{Fingers, Touch},
	ime::Ime,
	send_event,
};
use crate::{
	App, AppPhase, Clipboard, ClipboardData, Contents, DialogId, DialogResult, Display, Event,
	FrameGate, FrameTime, HostError, KeepAwake, Menu, MessageBox, OpenDialog, PointerType, Rect,
	SaveDialog, Size, TextInput, Vec2, menu,
};

/// Window and input state owned by the native event loop.
#[derive(Default)]
pub struct Host {
	pub(super) window:   Option<OwnedWindow>,
	pub(super) geometry: Geometry,
	pub(super) gate:     FrameGate,
	pub(super) frame:    bool,
	pub(super) due:      Option<f64>,
	pub(super) active:   bool,
	pub(super) period:   f64,
	pub(super) dark:     bool,
	pub(super) menu:     Vec<menu::Entry>,
	pub(super) editing:  bool,
	pub(super) ime:      Ime,
	clipboard:           ClipboardData,
	fingers:             Fingers,
	contacts:            Vec<usize>,
	event_time:          Option<f64>,
	presented:           bool,
}

impl Host {
	pub(super) fn owns(&self, id: usize) -> bool {
		self
			.window
			.as_ref()
			.is_some_and(|w| w.0.as_ptr().addr() == id)
	}

	pub(super) fn blur(&mut self, app: &mut impl App) {
		if self.ime.composing() {
			app.event(self, Event::Preedit { text: String::new(), cursor: None });
		}
		self.ime.set_focused(false);
		self.cancel_touches(app);
	}

	/// The retained `XComponent` window, valid through the surface destruction
	/// callback.
	///
	/// # Panics
	/// When no surface is attached.
	pub const fn native_window(&self) -> NonNull<c_void> {
		self.window.as_ref().expect("surface attached").0
	}

	/// Whether the foreground app has a nonempty drawable area.
	pub fn can_present(&self) -> bool {
		self.active && self.window.is_some() && !self.content_rect()[2..].contains(&0)
	}

	/// The entire surface in physical pixels.
	pub const fn surface_size(&self) -> [u32; 2] {
		self.geometry.pixels
	}

	/// Left, top, width and height available for drawing in surface pixels.
	pub fn content_rect(&self) -> [u32; 4] {
		self.geometry.content()
	}

	/// Physical pixels per logical point, including the system font scale.
	pub const fn scale(&self) -> f64 {
		self.geometry.scale
	}

	/// Logical content size after subtracting safe areas and the keyboard.
	pub fn size(&self) -> Size {
		let [_, _, width, height] = self.content_rect();
		Size::new((f64::from(width) / self.scale()) as f32, (f64::from(height) / self.scale()) as f32)
	}

	/// The active window as a single logical display.
	pub fn displays(&self) -> Vec<Display> {
		let frame = Rect::from_origin_size(Vec2::ZERO, self.size());
		vec![Display { frame, work_area: frame, scale: self.scale(), primary: true }]
	}

	/// Monotonic seconds on the native `VSync` clock.
	pub fn now(&self) -> f64 {
		let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
		// SAFETY: time is writable for the duration of this call.
		unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut time) };
		time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
	}

	/// Time of the touch currently being dispatched.
	pub const fn event_time(&self) -> Option<f64> {
		self.event_time
	}

	/// The current display rate, or 60 Hz before the first `VSync`.
	pub const fn refresh_hz(&self) -> f64 {
		self.period.recip()
	}

	/// A thread-safe handle to this event loop.
	pub const fn proxy(&self) -> Proxy {
		Proxy
	}

	/// Schedules the next display tick.
	pub const fn request_frame(&mut self) {
		self.frame = true;
	}

	/// Keeps a frame pending while the window is hidden.
	pub const fn request_frame_when_presentable(&mut self) {
		self.request_frame();
	}

	/// Caps drawing without changing the display rate.
	pub fn set_frame_limit(&mut self, hz: Option<f64>) {
		self.gate.set_limit(hz);
	}

	/// Schedules a redraw unless an earlier deadline is pending.
	pub fn request_frame_after(&mut self, seconds: f64) {
		if !(seconds.is_finite() && seconds > 0.0) {
			self.request_frame();
			return;
		}
		let due = self.now() + seconds;
		self.due = Some(self.due.map_or(due, |current| current.min(due)));
	}

	/// Reports the first successful swap and retries missed frames.
	pub fn startup_frame(&mut self, presented: bool) {
		if !self.presented {
			if presented {
				self.presented = true;
				tracing::info!("first frame presented");
			} else {
				self.request_frame();
			}
		}
	}

	pub(super) const fn phase(&self) -> AppPhase {
		if self.active {
			AppPhase::Active
		} else {
			AppPhase::Background
		}
	}

	pub(super) fn draw(&mut self, app: &mut impl App, target: f64) {
		self.frame = false;
		self.gate.ran(target);
		let now = self.now();
		app.frame(self, FrameTime { now, target });
	}

	pub(super) fn touch(&mut self, app: &mut impl App, action: i32, touches: &[Touch]) {
		let touch = touches[0];
		let id = touch.key;
		let events = match action {
			0 if !self.contacts.contains(&id) => {
				self.contacts.push(id);
				self.fingers.down(touch)
			},
			1 => {
				self.contacts.retain(|key| *key != id);
				self.fingers.up(&touch)
			},
			2 => self
				.fingers
				.moved(touches)
				.into_iter()
				.map(|(event, _)| event)
				.collect(),
			3 => return self.cancel_touches(app),
			_ => return,
		};
		self.event_time = Some(touch.time);
		for event in events {
			app.event(self, event);
		}
		self.event_time = None;
	}

	pub(super) fn cancel_touches(&mut self, app: &mut impl App) {
		while let Some(id) = self.contacts.pop() {
			for event in self.fingers.cancel(id) {
				app.event(self, event);
			}
		}
	}

	/// Sends individual pointers instead of interpreting two-finger gestures.
	pub const fn set_raw_touches(&mut self, raw: bool) {
		self.fingers.set_raw(raw);
	}

	/// Whether the ability uses the dark color mode.
	pub const fn dark_appearance(&self) -> bool {
		self.dark
	}

	/// Synchronizes the IME with the focused editor.
	pub fn set_text_input(&mut self, input: Option<&TextInput>) {
		self.editing = input.is_some();
		let [x, y, ..] = self.content_rect();
		self.ime.set_text_input(input, self.scale(), [x, y]);
	}

	/// Requests the keyboard after a tap in an editor.
	pub fn tapped(&mut self, kind: PointerType) {
		self.ime.tapped(kind);
	}

	/// The native IME reads surrounding text from the focused field.
	pub const fn reads_text_fields(&self) -> bool {
		true
	}

	/// Switches between composed and raw input.
	pub fn set_ime(&mut self, on: bool) {
		self.ime.set_ime(on);
	}

	/// Detaches the current editor to discard its marked text.
	pub fn end_composition(&mut self) {
		self.ime.end_composition();
	}

	/// Native edit menus are unavailable.
	pub const fn show_edit_menu(&mut self, _menu: &crate::EditMenu) {}

	/// The platform has no magnifier for a custom editor.
	pub const fn show_loupe(&mut self, _at: Option<Vec2>) {}

	/// The renderer fills the entire drawable area.
	pub const fn set_background(&mut self, _color: stencil_color::Rgba) {}

	/// Text copied inside this app, without reading the system clipboard.
	pub fn clipboard_text(&self) -> Option<String> {
		self.clipboard.text()
	}

	/// Replaces the app's clipboard with plain text.
	pub fn set_clipboard_text(&mut self, text: &str) {
		self.clipboard = ClipboardData { text: Some(text.into()), ..Default::default() };
	}

	/// Standard clipboard data from the last copy or cut in this app.
	pub fn clipboard(&self) -> ClipboardData {
		self.clipboard.data()
	}

	/// Standard clipboard data without images.
	pub fn clipboard_undecoded(&self) -> ClipboardData {
		self.clipboard.data_undecoded()
	}

	/// Custom types copied by this app.
	pub fn clipboard_types(&self) -> Vec<String> {
		self.clipboard.types()
	}

	/// Custom clipboard representations in the requested formats.
	pub fn clipboard_flavors(&self, types: &[&str]) -> Vec<(String, Vec<u8>)> {
		self.clipboard.flavors(types)
	}

	/// Keeps a copy for subsequent pastes in this app.
	pub fn set_clipboard(&mut self, data: &ClipboardData) {
		self.clipboard.clone_from(data);
	}

	/// Installs accelerators for an external keyboard.
	pub fn set_menu(&mut self, menu: Option<&Menu>) {
		self.menu = menu
			.map_or_default(|m| menu::resolve(m, menu::Target::Linux, &crate::app_identity().name));
	}

	/// Closes unsupported native popups without choosing an item.
	pub fn popup_menu(&mut self, _menu: &Menu, _at: Vec2) {
		self.end_drawn_menu(None);
	}

	/// Native popups are unavailable.
	pub const fn close_popup_menu(&mut self) {}

	/// Dispatches a selection from a menu drawn by the app.
	pub fn end_drawn_menu(&mut self, chosen: Option<menu::Command>) {
		if let Some(event) = chosen.and_then(super::keys::command) {
			send_event(event);
		}
		send_event(Event::MenuClosed);
	}

	fn answer(result: DialogResult) -> DialogId {
		let id = DialogId::next();
		send_event(Event::Dialog { id, result });
		id
	}

	/// No document picker is available.
	pub fn open_dialog(&mut self, _dialog: &OpenDialog) -> DialogId {
		Self::answer(DialogResult::Open { files: Vec::new(), blobs: Vec::new() })
	}

	/// Cancels native save requests until export is supported.
	pub fn save_dialog(&mut self, _dialog: &SaveDialog) -> DialogId {
		Self::answer(DialogResult::Save(None))
	}

	/// Reports that writing through a native save picker is unavailable.
	pub fn save_file(&mut self, _dialog: &SaveDialog, _contents: Contents) -> DialogId {
		Self::answer(DialogResult::Written(Err(HostError::Unsupported.to_string())))
	}

	/// Let the caller draw its own alert.
	pub fn message_box(&mut self, _message: &MessageBox) -> DialogId {
		Self::answer(DialogResult::Unshown)
	}

	/// External URL handling is unavailable.
	pub const fn open_url(&mut self, _url: &str) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// Opening sandbox paths in other apps is unsupported.
	pub const fn open_path(&mut self, _path: &Path) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// The system file manager cannot reveal sandbox paths.
	pub const fn reveal_path(&mut self, _path: &Path) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// There is no trash for sandbox files.
	pub const fn trash_path(&mut self, _path: &Path) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	#[cfg(feature = "share")]
	/// Native sharing is unavailable.
	pub const fn share(&mut self, _data: &crate::ShareData, _anchor: Rect) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// Screen wake locks are unavailable.
	pub const fn prevent_sleep(&mut self, _keep: Option<KeepAwake>) {}

	/// Touch devices have no persistent cursor position.
	pub const fn cursor_position(&self) -> Option<Vec2> {
		None
	}

	#[cfg(feature = "webview")]
	/// Reports that embedded pages cannot be inspected.
	pub fn inspect_webview(&mut self, _id: crate::WebViewId) -> Option<crate::WebInspector> {
		Some(crate::WebInspector::Unavailable(HostError::Unsupported.to_string()))
	}
}

#[cfg(feature = "notifications")]
impl Host {
	/// System notifications are unavailable.
	pub const fn notify(&mut self, _notification: &crate::Notification) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// No notifications can be posted.
	pub const fn remove_notification(&mut self, _id: &str) {}

	/// No notification permission is requested.
	pub const fn request_notification_permission(&mut self) {}

	/// No push service is registered.
	pub const fn register_push(&mut self) {}

	/// No pushed payloads are received.
	pub const fn set_push_keys(&mut self, _keys: &[crate::PushKey]) {}

	/// Live activities are unavailable.
	pub const fn live_activities(&self) -> bool {
		false
	}

	/// Live activities are unavailable.
	pub const fn live_activity(
		&mut self,
		_activity: &crate::LiveActivity,
	) -> Result<(), crate::LiveActivityError> {
		Err(crate::LiveActivityError::Unsupported)
	}

	/// No live activities can be running.
	pub const fn end_live_activity(
		&mut self,
		_id: &str,
		_state: Option<&str>,
		_end: crate::LiveActivityEnd,
	) {
	}
}
