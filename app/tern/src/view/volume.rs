//! iOS volume navigation. Only the app links the Swift control in
//! `tools/ios/extensions/bridge/VolumeNavigation.swift`.

use std::{ffi::c_void, ptr::NonNull};

use stencil_platform::Host;

unsafe extern "C" {
	fn tern_observe_volume(
		view: *const c_void,
		send: extern "C" fn(*const c_void, bool) -> bool,
	) -> NonNull<c_void>;
	fn tern_stop_volume(observer: *mut c_void);
}

/// Observes only while the same pane has focus. The client also drops this
/// on detach, including when the scene disconnects during a callback.
#[derive(Default)]
pub(super) struct Navigation {
	active: Option<Observer>,
}

struct Observer {
	pane:   u64,
	handle: NonNull<c_void>,
}

impl Drop for Observer {
	fn drop(&mut self) {
		// SAFETY: this is the only owner of the retained Swift object, and
		// the view drops its client on the main thread.
		unsafe { tern_stop_volume(self.handle.as_ptr()) };
	}
}

impl Navigation {
	/// Stop the old observer before activating a new one.
	pub(super) fn sync(&mut self, host: &Host, target: Option<u64>) {
		if self.active.as_ref().map(|active| active.pane) == target {
			return;
		}
		self.active = None;
		if let Some(pane) = target {
			let (view, send) = host.volume_input();
			// SAFETY: the host owns the UIView. The bridge calls `send` only on
			// the main thread with that view and stops when the observer drops.
			let handle = unsafe { tern_observe_volume(view.as_ptr(), send) };
			self.active = Some(Observer { pane, handle });
		}
	}
}
