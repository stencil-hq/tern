//! Accessibility: the window's UI Automation provider, AccessKit's Windows
//! adapter. It stays inactive until a UI Automation or MSAA client
//! (Narrator, NVDA, JAWS, Inspect, …) sends `WM_GETOBJECT`; the adapter
//! then answers with a placeholder root while the app is asked, through a
//! posted [`WM_ACCESSIBILITY`], for its full tree. The app's node bounds are
//! in view points and the adapter works in physical client pixels, so the
//! root node carries a scale transform by the window's DPI scale. Action
//! requests arrive on UI Automation's threads and are forwarded to the
//! window's thread the same way.
//!
//! Raising an event blocks until UI Automation has handed it to its clients,
//! for as long as one of them is busy or hung, so no window's thread does:
//! the events of all windows go, in order, through one [`Outbox`].

use std::{
	cell::{Cell, OnceCell, RefCell},
	sync::{
		Arc, LazyLock,
		atomic::{AtomicBool, Ordering},
	},
};

use accesskit::{
	ActionHandler, ActionRequest, ActivationHandler, Affine, Node, NodeId, TreeId, TreeUpdate,
};
use accesskit_windows::{Adapter, QueuedEvents};
use flume::{Receiver, Sender};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows_sys::Win32::{
	Foundation::{HWND, LPARAM, LRESULT, WPARAM},
	UI::WindowsAndMessaging::PostMessageW,
};

use super::{outbox::Outbox, window::WM_ACCESSIBILITY};

/// The thread raising every window's events, started with the first ones;
/// `None` when it could not start. One for all windows: focus leaving one
/// must be told before it enters the next.
static EVENTS: LazyLock<Option<Outbox<Events>>> = LazyLock::new(|| {
	Outbox::start("stencil-a11y-events", || {
		// SAFETY: initializes COM for this thread, which runs until the
		// process exits and so never leaves the apartment.
		let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
		if com.is_err() {
			tracing::warn!(code = com.0, "cannot initialize COM for the accessibility events");
		}
		|events: Events| {
			if events.open.load(Ordering::Acquire) {
				events.queued.raise();
			}
		}
	})
	.inspect_err(|error| tracing::warn!(%error, "cannot start the accessibility event thread"))
	.ok()
});

/// What one update of a window's tree has to tell clients.
struct Events {
	/// The window's [`Accessibility::open`]: raising the events of a window
	/// that is gone fails.
	open:   Arc<AtomicBool>,
	queued: QueuedEvents,
}

/// The window's accessibility state, shared by the window procedure and the
/// [`Host`](super::Host).
pub struct Accessibility {
	/// The adapter, while the window is attached.
	adapter:       RefCell<Option<Adapter>>,
	/// Cleared as the window closes, for its events still queued.
	open:          Arc<AtomicBool>,
	/// Action requests [`Forward`] queued from UI Automation's threads.
	actions:       OnceCell<Receiver<ActionRequest>>,
	/// A client activated the adapter (never reset: UI Automation does not
	/// report clients leaving).
	active:        Cell<bool>,
	/// The activation is still to be delivered to the app.
	announce:      Cell<bool>,
	/// The adapter shows its placeholder until the app's first full tree.
	awaiting_tree: Cell<bool>,
	/// The app's root node as last sent (unscaled), to scale it again when
	/// the DPI changes.
	root:          RefCell<Option<(NodeId, Node)>>,
	/// The focus of the app's last update of the root tree.
	focus:         Cell<NodeId>,
	/// The scale transform on the adapter's root node.
	scale:         Cell<f64>,
}

impl Accessibility {
	/// Inactive state, before the window exists.
	pub fn new() -> Self {
		Self {
			adapter:       RefCell::new(None),
			open:          Arc::new(AtomicBool::new(true)),
			actions:       OnceCell::new(),
			active:        Cell::new(false),
			announce:      Cell::new(false),
			awaiting_tree: Cell::new(false),
			root:          RefCell::new(None),
			focus:         Cell::new(NodeId(0)),
			scale:         Cell::new(1.0),
		}
	}

	/// Creates the adapter for `hwnd` (whose keyboard focus is `focused`).
	/// Must run outside `WM_GETOBJECT`: the adapter initializes UI
	/// Automation first.
	pub fn attach(&self, hwnd: HWND, focused: bool) {
		let (sender, receiver) = flume::unbounded();
		let _ = self.actions.set(receiver);
		let forward = Forward { hwnd: hwnd as isize, sender };
		let adapter = Adapter::new(accesskit_windows::HWND(hwnd), focused, forward);
		self.adapter.replace(Some(adapter));
	}

	/// The window is closing: drops the adapter, after which clients find its
	/// elements gone, and the events still queued.
	pub fn detach(&self) {
		self.open.store(false, Ordering::Release);
		self.active.set(false);
		self.adapter.replace(None);
	}

	/// Whether a client activated the adapter.
	pub const fn active(&self) -> bool {
		self.active.get()
	}

	/// `WM_GETOBJECT`: the provider for the requested object, or `None` for
	/// default processing (object ids other than the client area, or no
	/// adapter yet). The first request activates the adapter and posts
	/// [`WM_ACCESSIBILITY`] to `hwnd` so the app learns of it outside any
	/// callback in progress.
	pub fn get_object(&self, hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
		let was_active = self.active.get();
		let provider = self
			.adapter
			.try_borrow_mut()
			.ok()?
			.as_mut()?
			.handle_wm_getobject(
				accesskit_windows::WPARAM(wparam),
				accesskit_windows::LPARAM(lparam),
				&mut Activation(self),
			)?;
		if !was_active && self.active.get() {
			// SAFETY: posting to this thread's own window.
			unsafe { PostMessageW(hwnd, WM_ACCESSIBILITY, 0, 0) };
		}
		// Outside the adapter borrow: returning the provider may send a nested
		// `WM_GETOBJECT`.
		let result: accesskit_windows::LRESULT = provider.into();
		Some(result.0)
	}

	/// Takes the pending activation: `true` once after the adapter activates.
	pub const fn take_activation(&self) -> bool {
		self.announce.replace(false)
	}

	/// The next action request forwarded from UI Automation, if any.
	pub fn next_action(&self) -> Option<ActionRequest> {
		self.actions.get()?.try_recv().ok()
	}

	/// Applies the app's `update` (bounds in view points) at `scale` device
	/// pixels per point and queues the resulting UI Automation events. Ignored
	/// while inactive, and after activation until an update carries the full
	/// tree (the adapter's placeholder can only be replaced by one).
	pub fn update(&self, mut update: TreeUpdate, scale: f64) {
		if !self.active.get()
			|| (self.awaiting_tree.get() && (update.tree.is_none() || update.tree_id != TreeId::ROOT))
		{
			return;
		}
		self.scale_root(&mut update, scale);
		self.awaiting_tree.set(false);
		let events = self
			.adapter
			.borrow_mut()
			.as_mut()
			.and_then(|adapter| adapter.update_if_active(|| update));
		self.raise(events);
	}

	/// Queues `queued` for the thread that raises events.
	fn raise(&self, queued: Option<QueuedEvents>) {
		if let Some(queued) = queued
			&& let Some(events) = &*EVENTS
		{
			events.send(Events { open: Arc::clone(&self.open), queued });
		}
	}

	/// The window's DPI scale changed to `scale`: scales the root node again
	/// (the app's own updates only carry it when it changes).
	pub fn rescale(&self, scale: f64) {
		if !self.active.get() || self.awaiting_tree.get() || self.scale.get() == scale {
			return;
		}
		let Some(root) = self.root.borrow().clone() else {
			return;
		};
		let update = TreeUpdate {
			nodes:   vec![root],
			tree:    None,
			tree_id: TreeId::ROOT,
			focus:   self.focus.get(),
		};
		self.update(update, scale);
	}

	/// The window gained or lost keyboard focus (or entered or left a menu or
	/// size/move loop, where the system owns the focus): tells the adapter,
	/// which moves UI Automation's focus into or out of the tree.
	pub fn window_focus(&self, focused: bool) {
		let events = self
			.adapter
			.borrow_mut()
			.as_mut()
			.and_then(|adapter| adapter.update_window_focus_state(focused));
		self.raise(events);
	}

	/// Converts `update`'s root node (root tree only) from view points to
	/// physical client pixels with a scale transform, remembering the app's
	/// own version of it and the focus for [`rescale`](Self::rescale).
	fn scale_root(&self, update: &mut TreeUpdate, scale: f64) {
		if update.tree_id != TreeId::ROOT {
			return;
		}
		self.focus.set(update.focus);
		let mut root = self.root.borrow_mut();
		let Some(id) = update
			.tree
			.as_ref()
			.map(|tree| tree.root)
			.or_else(|| root.as_ref().map(|(id, _)| *id))
		else {
			return;
		};
		let Some((_, node)) = update.nodes.iter_mut().find(|(node, _)| *node == id) else {
			return;
		};
		*root = Some((id, node.clone()));
		let transform = node.transform().copied().unwrap_or(Affine::IDENTITY);
		node.set_transform(Affine::scale(scale) * transform);
		self.scale.set(scale);
	}
}

/// The adapter's activation: the app sends its tree on the next frame, so
/// the adapter shows a placeholder until then.
struct Activation<'a>(&'a Accessibility);

impl ActivationHandler for Activation<'_> {
	fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
		self.0.active.set(true);
		self.0.announce.set(true);
		self.0.awaiting_tree.set(true);
		None
	}
}

/// Forwards action requests from UI Automation's threads to the window's
/// thread: queues each and posts [`WM_ACCESSIBILITY`].
struct Forward {
	/// The window handle (window handles are process-global).
	hwnd:   isize,
	/// The window's end of the queue.
	sender: Sender<ActionRequest>,
}

impl ActionHandler for Forward {
	fn do_action(&mut self, request: ActionRequest) {
		if self.sender.send(request).is_ok() {
			// SAFETY: posting to a window handle is thread-safe; after the
			// window is gone the call fails harmlessly.
			unsafe { PostMessageW(self.hwnd as HWND, WM_ACCESSIBILITY, 0, 0) };
		}
	}
}
