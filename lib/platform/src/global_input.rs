//! The global input monitor (`Host::set_input_monitor`): that the user typed
//! or scrolled anywhere on the system, without what they typed.
//!
//! macOS listens through a listen-only Quartz event tap on the login session
//! (Input Monitoring permission, [`Permission::InputMonitoring`]). Linux's
//! X11 host selects the master devices' raw `XInput` 2 key and button
//! presses on the root window; Wayland shows no client the input of others,
//! so nothing arrives there. Windows hooks the desktop's keyboard and mouse
//! input (`WH_KEYBOARD_LL`, `WH_MOUSE_LL`; no permission, but not the input
//! of elevated windows). Hosts without a monitor never deliver
//! [`Event::GlobalInput`].
//!
//! [`Permission::InputMonitoring`]: crate::Permission::InputMonitoring
//! [`Event::GlobalInput`]: crate::Event::GlobalInput

/// Input the user gave to any app
/// ([`Event::GlobalInput`](crate::Event::GlobalInput)).
///
/// Never carries a key's identity or text: only that a key went down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GlobalInput {
	/// A key went down (auto-repeats included).
	KeyDown,
	/// A wheel or trackpad scroll, in points with the DOM sign convention
	/// of [`Event::Scroll`](crate::Event::Scroll) (positive `dy` scrolls
	/// toward the end); non-precise wheel lines count 40 points, like
	/// Chrome (on Windows a notch scrolls the system's lines at Chrome's
	/// 100/3 points each, as the window's own wheel events do).
	Scroll {
		/// Horizontal delta.
		dx: f64,
		/// Vertical delta.
		dy: f64,
	},
}

#[cfg(not(desktop))]
impl crate::Host {
	/// No-op: this host has no global input monitor, so
	/// [`Event::GlobalInput`](crate::Event::GlobalInput) never arrives here.
	pub const fn set_input_monitor(&mut self, _on: bool) {}
}
