use std::path::Path;

use stencil_input::Held;

use crate::{
	Accelerator, Backdrop, Cursor, DropOp, Event, Host, HostError, Key, Keymap, Progress, Size,
	TextFieldFrame,
	conventions::{self, Binding, TextInput},
	menu,
};
#[cfg(feature = "tray")]
use crate::{Menu, Tray};
#[cfg(feature = "webview")]
use crate::{Rect, WebNav, WebViewId};

impl Host {
	/// No-op: the system sizes the activity's window.
	pub const fn set_content_size(&mut self, _size: Size) {}

	/// No-op: the window has no material to trade for a blur.
	pub const fn set_backdrop(&mut self, _backdrop: Backdrop) {}

	/// Always `false`: the window is not resized live by a pointer.
	pub const fn live_resizing(&self) -> bool {
		false
	}

	/// Always `false`: the window has no full-screen mode of its own.
	pub const fn is_fullscreen(&self) -> bool {
		false
	}

	/// Always 0: there are no traffic lights.
	pub const fn traffic_lights_inset(&self) -> f64 {
		0.0
	}

	/// No-op: there is no titlebar.
	pub const fn set_titlebar_height(&mut self, _height: f64) {}

	/// No-op: the system draws the mouse pointer.
	pub const fn set_cursor(&mut self, _cursor: Cursor) {}

	/// No-op: see [`Self::set_cursor`].
	pub const fn hide_pointer(&mut self) {}

	/// No-op: the system places the window.
	pub const fn begin_window_drag(&mut self) {}

	/// No-op: there is no titlebar.
	pub const fn titlebar_double_click(&mut self) {}

	/// No-op: nothing asks for handwriting targets
	/// ([`Event::FindTextFields`](crate::Event::FindTextFields)).
	pub const fn set_text_fields(&mut self, _fields: &[TextFieldFrame]) {}

	/// No-op: the window stops above the navigation bar.
	pub const fn set_under_home_indicator(&mut self, _under: bool) {}

	/// Always 0: see [`Self::set_under_home_indicator`].
	pub const fn home_indicator(&self) -> f64 {
		0.0
	}

	/// No-op: the window starts below the status bar.
	pub const fn set_under_status_bar(&mut self, _under: bool) {}

	/// Always 0: see [`Self::set_under_status_bar`].
	pub const fn status_bar(&self) -> f64 {
		0.0
	}

	/// Always `false`: the system's animation scale is not read yet.
	pub const fn reduce_motion(&self) -> bool {
		false
	}

	/// Always `true`: surfaces draw opaque, without backdrop blur. A blurred
	/// surface blurs what scrolls under it again every frame, which costs a
	/// phone's GPU more than a refresh leaves it once the phone is warm.
	/// Requires `reduce-transparency`.
	#[cfg(feature = "reduce-transparency")]
	pub const fn reduce_transparency(&self) -> bool {
		true
	}

	/// Always `false`: the system's high-contrast text is not read yet.
	pub const fn increase_contrast(&self) -> bool {
		false
	}

	/// Always `false`.
	pub const fn differentiate_without_color(&self) -> bool {
		false
	}

	/// Always `false`: the host has no accessibility adapter.
	pub const fn accessibility_active(&self) -> bool {
		false
	}

	/// Ignored: see [`accessibility_active`](Self::accessibility_active).
	pub fn update_accessibility(&mut self, update: accesskit::TreeUpdate) {
		drop(update);
	}

	/// No-op: The host has no Dock.
	#[cfg(feature = "tray")]
	pub const fn set_dock_menu(&mut self, _menu: Option<&Menu>) {}

	/// No-op: the window always takes touches.
	pub const fn set_click_through(&mut self, _on: bool) {}

	/// No-op: The host has no status items.
	#[cfg(feature = "tray")]
	pub const fn set_tray(&mut self, _tray: Option<&Tray>) {}

	/// No-op: the window takes no system drops.
	pub const fn set_drop_operation(&mut self, _op: Option<DropOp>) {}

	/// There is no system beep.
	pub const fn beep(&mut self) {}

	/// Only the system can bring this app to the front.
	pub const fn activate_app(&mut self) {}

	/// No-op: Home sends the app to the background.
	pub const fn hide_app(&mut self) {}

	/// No-op: the system ends the activity.
	pub const fn quit(&mut self) {}

	/// No-op: the activity's one window is the system's to close.
	pub const fn close(&mut self) {}

	/// No-op: launchers badge apps from their notifications.
	pub const fn set_badge(&mut self, _text: Option<&str>) {}

	/// No-op: The host has no attention request.
	pub const fn request_attention(&mut self, _critical: bool) {}

	/// No-op: the app icon shows no progress.
	pub const fn set_progress(&mut self, _progress: Progress) {}

	/// No-op: the task's label is the manifest's.
	pub const fn set_title(&mut self, _title: &str) {}

	/// No-op: The host has no proxy icon.
	pub const fn set_represented_path(&mut self, _path: Option<&Path>) {}

	/// No-op: The host has no edited dot.
	pub const fn set_edited(&mut self, _edited: bool) {}

	/// No-op: The host keeps no recent documents per app.
	pub const fn add_recent_document(&mut self, _path: &Path) {}

	/// No-op: see [`add_recent_document`](Self::add_recent_document).
	pub const fn clear_recent_documents(&mut self) {}

	/// Global shortcuts do not exist on this host.
	///
	/// # Errors
	/// Always [`HostError::Unsupported`].
	pub const fn register_global_shortcut(
		&mut self,
		_accelerator: Accelerator,
	) -> Result<(), HostError> {
		Err(HostError::Unsupported)
	}

	/// No-op: see [`register_global_shortcut`](Self::register_global_shortcut).
	pub const fn unregister_global_shortcut(&mut self, _accelerator: Accelerator) {}

	/// Always `None`: The host does not tell apps how long the user has been
	/// idle.
	pub const fn idle_seconds(&self) -> Option<f64> {
		None
	}

	/// Always `None`: the theme's accent is not read yet.
	pub const fn accent_color(&self) -> Option<stencil_color::Rgba> {
		None
	}

	/// No-op: The host has no system-wide keyboard monitoring to guard
	/// against.
	pub const fn set_secure_input(&mut self, _on: bool) {}

	/// An id for a web view that never shows: web views are not embedded
	/// yet.
	#[cfg(feature = "webview")]
	pub fn create_webview(
		&mut self,
		_url: &str,
		_rect: Rect,
		_store: crate::WebStore<'_>,
		_proxy: Option<crate::WebProxy<'_>>,
		_needs: crate::WebNeeds,
	) -> WebViewId {
		WebViewId::next()
	}

	/// Nothing: The host offers apps no connecting to a server
	/// ahead of a page.
	#[cfg(feature = "webview")]
	pub const fn warm_web(&mut self, _store: crate::WebStore<'_>, _url: &str) {}

	/// No-op: no page keeps website data here ([`Self::create_webview`]).
	#[cfg(feature = "webview")]
	pub const fn clear_web_data(&mut self, _store: crate::WebStore<'_>) {}

	/// Answers at once that this host cannot drive pages
	/// ([`WebCall`](crate::WebCall)).
	#[cfg(feature = "webview-drive")]
	pub fn webview_call(
		&mut self,
		_id: WebViewId,
		_call: u64,
		_op: crate::WebCall,
	) -> Option<Result<crate::WebAnswer, String>> {
		Some(crate::webcall::unsupported())
	}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn set_webview_visible(&mut self, _id: WebViewId, _visible: bool) {}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn webview_navigate(&mut self, _id: WebViewId, _url: &str) {}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn webview_go(&mut self, _id: WebViewId, _nav: WebNav) {}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn focus_webview(&mut self, _id: WebViewId, _on: bool) {}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn destroy_webview(&mut self, _id: WebViewId) {}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn place_webview(
		&mut self,
		_id: WebViewId,
		_rect: Rect,
		_look: Option<&crate::WebViewLook>,
	) {
	}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn order_webviews(&mut self, _order: &[WebViewId]) {}

	/// No-op: see [`Self::create_webview`].
	#[cfg(feature = "webview")]
	pub const fn webview_snapshot(&mut self, _id: WebViewId) {}

	/// No-op: there is no compositor transaction to open.
	pub const fn begin_geometry(&mut self) {}

	/// No-op: see [`Self::begin_geometry`].
	pub const fn commit_geometry(&mut self) {}

	/// Always `false`: no web view shows.
	#[cfg(feature = "webview")]
	pub const fn webviews_in_step(&self) -> bool {
		false
	}

	/// Always `false`: no web view shows.
	#[cfg(feature = "webview")]
	pub const fn webview_transforms(&self) -> bool {
		false
	}

	/// Always `false`: no web view shows.
	#[cfg(feature = "webview")]
	pub const fn webview_alpha(&self) -> bool {
		false
	}

	/// Always `false`: no web view shows.
	#[cfg(feature = "webview")]
	pub const fn webview_stills(&self) -> bool {
		false
	}

	/// Embedded pages are unavailable.
	#[cfg(feature = "webview")]
	pub const fn webview_in_scene(&self, _id: crate::WebViewId) -> bool {
		false
	}

	/// Always empty: The host predicts no samples.
	pub const fn predicted(&self) -> Vec<crate::PointerSample> {
		Vec::new()
	}
}

pub fn fallback(
	chord: Key,
	held: Held,
	typed: Option<char>,
	editing: bool,
	command: Option<menu::Command>,
	mut dispatch: impl FnMut(Event) -> bool,
) -> Option<bool> {
	if let Some(command) = command {
		match command {
			menu::Command::Id(id) => dispatch(Event::Menu(id)),
			menu::Command::Role(role) => {
				edit_role(role).is_some_and(|edit| dispatch(Event::Command(edit)))
			},
		};
		return Some(true);
	}
	if let Some(command) = conventions::clipboard_command(chord, held) {
		return Some(dispatch(Event::Command(command)));
	}
	let text_input = if editing {
		TextInput::On
	} else {
		TextInput::Off
	};
	match conventions::binding(chord, held, Keymap::Pc, text_input) {
		Some(Binding::Menu(command)) => return Some(dispatch(Event::Command(command))),
		Some(Binding::Text(command)) => {
			if let Some(command) = command {
				dispatch(Event::Command(command));
			}
			return Some(true);
		},
		None => {},
	}
	if text_input == TextInput::On
		&& !held.ctrl
		&& !held.alt
		&& !held.meta
		&& let Some(ch) = typed.filter(|ch| !ch.is_control())
	{
		dispatch(Event::Text(ch.to_string()));
		return Some(true);
	}
	None
}

pub const fn edit_role(role: crate::Role) -> Option<crate::EditCommand> {
	use crate::{EditCommand, Role};
	Some(match role {
		Role::Undo => EditCommand::Undo,
		Role::Redo => EditCommand::Redo,
		Role::Cut => EditCommand::Cut,
		Role::Copy => EditCommand::Copy,
		Role::Paste => EditCommand::Paste,
		Role::SelectAll => EditCommand::SelectAll,
		_ => return None,
	})
}
