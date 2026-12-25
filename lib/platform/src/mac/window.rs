//! Application and window setup: `NSApplication` + delegate (with the Dock
//! menu and open requests), the standard menu bar, the `NSWindow`s +
//! delegates (kept in a main-thread registry until they close, which also
//! routes app-level events), and the traffic-light placement that
//! integrates the native window buttons into the app's topbar (or hides
//! them for the app's own). Bare and non-activating windows are instances
//! of [`KeyWindow`] and [`KeyPanel`], which can become key without a
//! title bar.

use std::{
	cell::{Cell, RefCell},
	mem::ManuallyDrop,
};

use objc2::{
	DefinedClass, MainThreadOnly, define_class, msg_send,
	rc::Retained,
	runtime::{Bool, ProtocolObject},
};
#[cfg(feature = "tray")]
use objc2_app_kit::NSMenu;
use objc2_app_kit::{
	NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
	NSApplicationTerminateReply, NSAutoresizingMaskOptions, NSBackingStoreType, NSButton, NSColor,
	NSFloatingWindowLevel, NSPanel, NSResponder, NSScreen, NSStatusWindowLevel, NSView,
	NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
	NSWindow, NSWindowButton, NSWindowCollectionBehavior, NSWindowDelegate, NSWindowOcclusionState,
	NSWindowStyleMask, NSWindowTabbingMode, NSWindowTitleVisibility,
};
use objc2_core_graphics::CGDisplayIsBuiltin;
use objc2_foundation::{
	MainThreadMarker, NSArray, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint,
	NSRect, NSSize, NSString, NSURL, NSUserDefaults, ns_string,
};

use super::{
	app_events,
	host::{Host, Window},
	menu, post_main, system,
	view::{StencilView, ViewConfig},
};
use crate::{App, Chrome, DRect, DVec2, Event, Level, Material, Vec2, WindowOptions};

/// An open window and its delegate (the window only weakly references its
/// delegate).
struct OpenWindow {
	/// The window.
	window:   Retained<NSWindow>,
	/// Its delegate.
	delegate: Retained<WindowDelegate>,
}

thread_local! {
	/// Every open window, main thread only; an entry leaves when its window
	/// closes. Never dropped: the process exits with its windows.
	static OPEN_WINDOWS: ManuallyDrop<RefCell<Vec<OpenWindow>>> =
		const { ManuallyDrop::new(RefCell::new(Vec::new())) };

	/// Process-wide termination state coordinating `applicationShouldTerminate:`
	/// with programmatic `Host::quit()` and `Host::cancel_quit()`.
	static TERMINATE: Cell<TerminateMachine> = const { Cell::new(TerminateMachine::new()) };
}

/// Phase of an AppKit termination sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TerminateState {
	/// No termination is under way.
	#[default]
	Idle,
	/// Inside `applicationShouldTerminate:`, routing [`Event::QuitRequested`].
	Asking,
	/// [`terminate`] ran synchronously while in `Asking`:
	/// `applicationShouldTerminate:` will return `TerminateNow`.
	ConfirmedInCallback,
	/// [`cancel_terminate`] ran synchronously while in `Asking`:
	/// `applicationShouldTerminate:` will return `TerminateCancel`.
	CanceledInCallback,
	/// AppKit is waiting for one `replyToApplicationShouldTerminate:` call.
	AwaitingReply,
	/// Termination was committed (`terminate:` or `reply(true)` already sent).
	Committed,
}

/// Pure reply mirror of `NSApplicationTerminateReply` for unit testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminateReply {
	Now,
	Cancel,
	Later,
}

impl TerminateReply {
	const fn into_ns(self) -> NSApplicationTerminateReply {
		match self {
			Self::Now => NSApplicationTerminateReply::TerminateNow,
			Self::Cancel => NSApplicationTerminateReply::TerminateCancel,
			Self::Later => NSApplicationTerminateReply::TerminateLater,
		}
	}
}

/// What [`terminate`] must tell AppKit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminateAction {
	/// Already confirmed or committed; do not re-enter AppKit.
	None,
	/// Complete an outstanding `TerminateLater` with `YES`.
	ReplyNow,
	/// Initiate a fresh `NSApplication.terminate:`.
	CallTerminate,
}

/// What [`cancel_terminate`] must tell AppKit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelAction {
	/// No `TerminateLater` reply is currently pending.
	None,
	/// Complete an outstanding `TerminateLater` with `NO`.
	ReplyCancel,
}

/// Decision on entering `applicationShouldTerminate:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BeginResult {
	/// Return immediately without mutating outer state.
	Reply(TerminateReply),
	/// Route [`Event::QuitRequested`] to attached candidates.
	Route,
}

/// Decision on leaving `applicationShouldTerminate:` after candidate routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinishAction {
	/// Return `reply` directly to AppKit.
	Reply(TerminateReply),
	/// Return `TerminateCancel` and retry once busy callbacks unwind.
	CancelAndRetry { schedule: bool },
}

/// Pure state machine governing `applicationShouldTerminate:`,
/// [`terminate`], [`cancel_terminate`], and coalesced busy-candidate retries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TerminateMachine {
	state:         TerminateState,
	pending_retry: bool,
	retry_posted:  bool,
}

impl TerminateMachine {
	const fn new() -> Self {
		Self { state: TerminateState::Idle, pending_retry: false, retry_posted: false }
	}

	const fn is_resolved_in_callback(self) -> bool {
		matches!(
			self.state,
			TerminateState::ConfirmedInCallback
				| TerminateState::CanceledInCallback
				| TerminateState::Committed
		)
	}

	const fn on_cancel_terminate(&mut self) -> CancelAction {
		match self.state {
			TerminateState::Asking => {
				self.state = TerminateState::CanceledInCallback;
				CancelAction::None
			},
			TerminateState::AwaitingReply => {
				self.state = TerminateState::Idle;
				self.pending_retry = false;
				self.retry_posted = false;
				CancelAction::ReplyCancel
			},
			TerminateState::Idle
			| TerminateState::CanceledInCallback
			| TerminateState::ConfirmedInCallback
			| TerminateState::Committed => CancelAction::None,
		}
	}

	const fn on_terminate(&mut self) -> TerminateAction {
		self.pending_retry = false;
		self.retry_posted = false;
		match self.state {
			TerminateState::Idle => {
				self.state = TerminateState::Committed;
				TerminateAction::CallTerminate
			},
			TerminateState::Asking | TerminateState::CanceledInCallback => {
				self.state = TerminateState::ConfirmedInCallback;
				TerminateAction::None
			},
			TerminateState::ConfirmedInCallback | TerminateState::Committed => TerminateAction::None,
			TerminateState::AwaitingReply => {
				self.state = TerminateState::Committed;
				TerminateAction::ReplyNow
			},
		}
	}

	const fn on_terminate_returned(&mut self) {
		if matches!(self.state, TerminateState::Committed) {
			self.state = TerminateState::Idle;
		}
	}

	const fn on_all_windows_closed(&mut self) -> bool {
		if matches!(self.state, TerminateState::AwaitingReply) {
			self.state = TerminateState::Committed;
			self.pending_retry = false;
			self.retry_posted = false;
			true
		} else {
			false
		}
	}

	const fn begin_should_terminate(&mut self) -> BeginResult {
		match self.state {
			TerminateState::Committed => BeginResult::Reply(TerminateReply::Now),
			TerminateState::Asking
			| TerminateState::ConfirmedInCallback
			| TerminateState::CanceledInCallback
			| TerminateState::AwaitingReply => BeginResult::Reply(TerminateReply::Cancel),
			TerminateState::Idle => {
				self.state = TerminateState::Asking;
				BeginResult::Route
			},
		}
	}

	/// Completes `applicationShouldTerminate:`.
	///
	/// Consuming [`Event::QuitRequested`] without a synchronous `quit()` or
	/// `cancel_quit()` holds the original termination request open via
	/// `NSTerminateLater` when `can_defer` is true (no outer platform
	/// callback/command drain or busy view client sits on the stack), so
	/// macOS logout/shutdown resumes if the user approves a prompt and
	/// cancels if the user declines.
	const fn finish_should_terminate(
		&mut self,
		consumed: bool,
		had_busy: bool,
		can_defer: bool,
	) -> FinishAction {
		match self.state {
			TerminateState::ConfirmedInCallback => {
				self.state = TerminateState::Committed;
				self.pending_retry = false;
				self.retry_posted = false;
				FinishAction::Reply(TerminateReply::Now)
			},
			TerminateState::CanceledInCallback => {
				self.state = TerminateState::Idle;
				self.pending_retry = false;
				self.retry_posted = false;
				FinishAction::Reply(TerminateReply::Cancel)
			},
			TerminateState::Asking if consumed && can_defer => {
				self.state = TerminateState::AwaitingReply;
				self.pending_retry = false;
				self.retry_posted = false;
				FinishAction::Reply(TerminateReply::Later)
			},
			TerminateState::Asking if consumed => {
				// Re-entrant callback/drain is on the stack: do not enter
				// AppKit's modal termination wait; completion uses `Host::quit()`
				// once the outer stack unwinds.
				self.state = TerminateState::Idle;
				self.pending_retry = false;
				self.retry_posted = false;
				FinishAction::Reply(TerminateReply::Cancel)
			},
			TerminateState::Asking if had_busy => {
				self.state = TerminateState::Idle;
				self.pending_retry = true;
				// If the blocking callback already unwound (`can_defer`),
				// post now; otherwise `on_callbacks_unwound` posts once it does.
				let schedule = can_defer && !self.retry_posted;
				if schedule {
					self.retry_posted = true;
				}
				FinishAction::CancelAndRetry { schedule }
			},
			TerminateState::Asking => {
				self.state = TerminateState::Committed;
				self.pending_retry = false;
				self.retry_posted = false;
				FinishAction::Reply(TerminateReply::Now)
			},
			TerminateState::Committed => FinishAction::Reply(TerminateReply::Now),
			TerminateState::Idle | TerminateState::AwaitingReply => {
				FinishAction::Reply(TerminateReply::Cancel)
			},
		}
	}

	const fn abort_should_terminate(&mut self) {
		if matches!(
			self.state,
			TerminateState::Asking
				| TerminateState::ConfirmedInCallback
				| TerminateState::CanceledInCallback
		) {
			self.state = TerminateState::Idle;
		}
	}

	const fn has_pending_retry(self) -> bool {
		matches!(self.state, TerminateState::Idle) && self.pending_retry && !self.retry_posted
	}

	const fn on_callbacks_unwound(&mut self) -> bool {
		if self.has_pending_retry() {
			self.retry_posted = true;
			true
		} else {
			false
		}
	}

	const fn begin_retry(&mut self) -> bool {
		self.retry_posted = false;
		if matches!(self.state, TerminateState::Idle) && self.pending_retry {
			self.pending_retry = false;
			true
		} else {
			false
		}
	}

	const fn rearm_retry(&mut self, can_schedule_now: bool) -> bool {
		if !matches!(self.state, TerminateState::Idle) {
			return false;
		}
		self.pending_retry = true;
		if can_schedule_now && !self.retry_posted {
			self.retry_posted = true;
			true
		} else {
			false
		}
	}
}

/// Candidate window metadata used to compute app-level quit routing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CandidateMeta {
	index:    usize,
	attached: bool,
	visible:  bool,
	is_key:   bool,
	is_main:  bool,
}

/// Orders attached candidate indices by routing priority:
/// key window -> main window -> other visible windows -> remaining windows,
/// deduplicated while preserving opening order within each tier.
fn order_candidates(entries: &[CandidateMeta]) -> Vec<usize> {
	let mut ordered = Vec::with_capacity(entries.len());
	let mut push = |index: usize| {
		if !ordered.contains(&index) {
			ordered.push(index);
		}
	};
	for entry in entries.iter().filter(|e| e.attached && e.is_key) {
		push(entry.index);
	}
	for entry in entries.iter().filter(|e| e.attached && e.is_main) {
		push(entry.index);
	}
	for entry in entries.iter().filter(|e| e.attached && e.visible) {
		push(entry.index);
	}
	for entry in entries.iter().filter(|e| e.attached) {
		push(entry.index);
	}
	ordered
}

/// Retained attached candidate views in [`order_candidates`] priority order,
/// snapshotted so `OPEN_WINDOWS` is never borrowed across app callbacks.
fn candidate_views(mtm: MainThreadMarker) -> Vec<Retained<StencilView>> {
	let app = NSApplication::sharedApplication(mtm);
	let key = app.keyWindow();
	let main = app.mainWindow();
	OPEN_WINDOWS.with(|open| {
		let open = open.borrow();
		let meta: Vec<CandidateMeta> = open
			.iter()
			.enumerate()
			.map(|(index, entry)| CandidateMeta {
				index,
				attached: entry.delegate.ivars().is_attached(),
				visible: entry.window.isVisible(),
				is_key: key.as_deref() == Some(&*entry.window),
				is_main: main.as_deref() == Some(&*entry.window),
			})
			.collect();
		order_candidates(&meta)
			.into_iter()
			.map(|index| open[index].delegate.ivars().clone())
			.collect()
	})
}

/// Resets an outer `should_terminate` pass if a callback unwinds.
struct ShouldTerminateGuard {
	armed: bool,
}

impl ShouldTerminateGuard {
	const fn new() -> Self {
		Self { armed: true }
	}

	const fn disarm(&mut self) {
		self.armed = false;
	}
}

impl Drop for ShouldTerminateGuard {
	fn drop(&mut self) {
		if self.armed {
			TERMINATE.with(|cell| {
				let mut machine = cell.get();
				machine.abort_should_terminate();
				cell.set(machine);
			});
		}
	}
}

/// Routes [`Event::QuitRequested`] across attached candidates in priority
/// order. Returns `(consumed, had_busy)`.
fn route_quit_request(mtm: MainThreadMarker) -> (bool, bool) {
	let mut had_busy = false;
	for view in candidate_views(mtm) {
		if !view.is_attached() {
			continue;
		}
		match view.try_dispatch(Event::QuitRequested) {
			Some(true) => return (true, had_busy),
			Some(false) => {
				if TERMINATE.with(|cell| cell.get().is_resolved_in_callback()) {
					return (false, had_busy);
				}
			},
			None => had_busy = true,
		}
	}
	(false, had_busy)
}

/// Whether any attached window's app client is currently borrowed on the
/// stack.
fn any_view_busy() -> bool {
	OPEN_WINDOWS.with(|open| {
		open
			.borrow()
			.iter()
			.any(|entry| entry.delegate.ivars().is_busy())
	})
}

/// Whether it is safe to enter AppKit's modal `NSTerminateLater` wait (no
/// outer callback/drain or borrowed view client can block completion).
fn can_defer_terminate() -> bool {
	!crate::window_commands::is_nested() && !any_view_busy()
}

/// `AppDelegate::applicationShouldTerminate:` handler.
fn should_terminate(mtm: MainThreadMarker) -> NSApplicationTerminateReply {
	let begin = TERMINATE.with(|cell| {
		let mut machine = cell.get();
		let result = machine.begin_should_terminate();
		cell.set(machine);
		result
	});
	match begin {
		BeginResult::Reply(reply) => return reply.into_ns(),
		BeginResult::Route => {},
	}
	// If any outer callback/drain is active or any attached sibling's client
	// is currently borrowed, postpone application-wide routing until unwind so
	// no window commits Phase 2 against a busy sibling's stale cached state.
	let (consumed, had_busy) = if can_defer_terminate() {
		let mut guard = ShouldTerminateGuard::new();
		let res = route_quit_request(mtm);
		guard.disarm();
		res
	} else {
		(false, true)
	};
	let can_defer = can_defer_terminate();
	let finish = TERMINATE.with(|cell| {
		let mut machine = cell.get();
		let action = machine.finish_should_terminate(consumed, had_busy, can_defer);
		cell.set(machine);
		action
	});
	match finish {
		FinishAction::Reply(reply) => reply.into_ns(),
		FinishAction::CancelAndRetry { schedule } => {
			if schedule {
				post_main(resume_pending_quit);
			}
			NSApplicationTerminateReply::TerminateCancel
		},
	}
}

/// Called once the outermost callback and command drain finish unwinding:
/// wakes a pending busy-candidate quit retry without spinning.
pub fn on_callbacks_unwound() {
	if !TERMINATE.with(|cell| cell.get().has_pending_retry()) {
		return;
	}
	if any_view_busy() {
		return;
	}
	let schedule = TERMINATE.with(|cell| {
		let mut machine = cell.get();
		let schedule = machine.on_callbacks_unwound();
		cell.set(machine);
		schedule
	});
	if schedule {
		post_main(resume_pending_quit);
	}
}

/// Retries a quit request that encountered a busy (re-entrant) candidate once
/// the main thread unwinds, preserving full multi-candidate routing.
fn resume_pending_quit() {
	let Some(mtm) = MainThreadMarker::new() else {
		return;
	};
	let proceed = TERMINATE.with(|cell| {
		let mut machine = cell.get();
		let ok = machine.begin_retry();
		cell.set(machine);
		ok
	});
	if !proceed {
		return;
	}
	let (consumed, had_busy) = if can_defer_terminate() {
		route_quit_request(mtm)
	} else {
		(false, true)
	};
	if consumed || TERMINATE.with(|cell| cell.get().state != TerminateState::Idle) {
		return;
	}
	if had_busy {
		let can_now = can_defer_terminate();
		let schedule = TERMINATE.with(|cell| {
			let mut machine = cell.get();
			let schedule = machine.rearm_retry(can_now);
			cell.set(machine);
			schedule
		});
		if schedule {
			post_main(resume_pending_quit);
		}
	} else {
		terminate(mtm);
	}
}

/// Cancels an active `applicationShouldTerminate:` request, replying `NO` to
/// AppKit when waiting on `NSTerminateLater`.
pub(super) fn cancel_terminate(mtm: MainThreadMarker) {
	let action = TERMINATE.with(|cell| {
		let mut machine = cell.get();
		let action = machine.on_cancel_terminate();
		cell.set(machine);
		action
	});
	match action {
		CancelAction::None => {},
		CancelAction::ReplyCancel => {
			NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(false);
		},
	}
}

/// Every open window's view whose app is attached, in opening order: the
/// recipients of app-wide events.
pub fn open_views() -> Vec<Retained<StencilView>> {
	OPEN_WINDOWS.with(|open| {
		open
			.borrow()
			.iter()
			.map(|entry| entry.delegate.ivars().clone())
			.filter(|view| view.is_attached())
			.collect()
	})
}

/// The key window's view when the key window is one of the app's, else the
/// first open window's (skipping closing windows): the recipient of
/// app-level events.
pub fn front_view(mtm: MainThreadMarker) -> Option<Retained<StencilView>> {
	let key = NSApplication::sharedApplication(mtm).keyWindow();
	OPEN_WINDOWS.with(|open| {
		let open = open.borrow();
		let attached = || {
			open
				.iter()
				.filter(|entry| entry.delegate.ivars().is_attached())
		};
		attached()
			.find(|entry| key.as_deref() == Some(&*entry.window))
			.or_else(|| attached().next())
			.map(|entry| entry.delegate.ivars().clone())
	})
}

/// Gap between the zoom button and the first topbar control.
const TRAFFIC_LIGHTS_TRAILING_GAP: f64 = 12.0;

/// Native spacing between traffic-light buttons, if it cannot be measured.
const FALLBACK_BUTTON_STRIDE: f64 = 20.0;

/// Native button width, if it cannot be measured.
const FALLBACK_BUTTON_WIDTH: f64 = 14.0;

/// Native traffic-light geometry, measured once from AppKit's own layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrafficLightMetrics {
	/// Distance between the left edges of adjacent buttons.
	pub stride:      f64,
	/// Close button's left edge to the zoom button's right edge.
	pub group_width: f64,
}

impl TrafficLightMetrics {
	/// Measures the native spacing and group width from the buttons' current
	/// frames (AppKit's positions, before any re-placement).
	fn measure(buttons: &[Retained<NSButton>; 3]) -> Self {
		let close = buttons[0].frame();
		let zoom = buttons[2].frame();
		let stride = buttons[1].frame().origin.x - close.origin.x;
		let stride = if stride > 0.0 {
			stride
		} else {
			FALLBACK_BUTTON_STRIDE
		};
		let width = if zoom.size.width > 0.0 {
			zoom.size.width
		} else {
			FALLBACK_BUTTON_WIDTH
		};
		Self { stride, group_width: 2.0 * stride + width }
	}

	/// Leading width the topbar reserves when the close button's left edge
	/// sits at `x`.
	pub fn inset(self, x: f64) -> f64 {
		x + self.group_width + TRAFFIC_LIGHTS_TRAILING_GAP
	}
}

/// The window's traffic-light metrics, measuring them on first use.
pub fn traffic_light_metrics(
	window: &NSWindow,
	cache: &Cell<Option<TrafficLightMetrics>>,
) -> Option<TrafficLightMetrics> {
	if let Some(metrics) = cache.get() {
		return Some(metrics);
	}
	let metrics = TrafficLightMetrics::measure(&traffic_lights(window)?);
	cache.set(Some(metrics));
	Some(metrics)
}

/// Sets up the application (a regular one, or an accessory without a Dock
/// icon for [`WindowOptions::accessory`]) and runs the AppKit event loop;
/// exits the process when it stops.
pub fn run(options: WindowOptions, app: Box<dyn App>) -> ! {
	let mtm =
		MainThreadMarker::new().expect("stencil_platform::run must be called on the main thread");
	stencil_thread::set(stencil_thread::Qos::Interactive);
	// Started from a terminal, not Launch Services, the app has no role and
	// macOS keeps its threads in the default class until it takes one.
	stencil_thread::uncap();
	let ns_app = NSApplication::sharedApplication(mtm);
	ns_app.setActivationPolicy(if options.accessory {
		NSApplicationActivationPolicy::Accessory
	} else {
		NSApplicationActivationPolicy::Regular
	});
	tracing::info!("app launched");
	crate::launch_mark("appkit");
	NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
	menu::install_standard(mtm);
	crate::launch_mark("menus");
	app_events::install(mtm);
	system::install(mtm);
	let delegate = AppDelegate::new(mtm, options, app);
	ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
	crate::launch_mark("platform");
	ns_app.run();
	drop(delegate);
	crate::finish_exit_work();
	std::process::exit(0)
}

/// Instance variables of [`AppDelegate`].
struct AppDelegateIvars {
	/// First window's options and app, consumed as launching finishes.
	pending: RefCell<Option<(WindowOptions, Box<dyn App>)>>,
}

define_class!(
	// SAFETY:
	// - NSObject has no subclassing requirements.
	// - `AppDelegate` does not implement `Drop`.
	#[unsafe(super(NSObject))]
	#[thread_kind = MainThreadOnly]
	#[ivars = AppDelegateIvars]
	struct AppDelegate;

	// SAFETY: `NSObjectProtocol` has no safety requirements.
	unsafe impl NSObjectProtocol for AppDelegate {}

	// SAFETY: the method signatures match `NSApplicationDelegate`.
	unsafe impl NSApplicationDelegate for AppDelegate {
		// The first window opens as launching starts to finish, not once it
		// did: what AppKit does between the two (the launch's Apple events,
		// state restoration, registering with the Dock) overlaps the first
		// frame instead of preceding it.
		#[unsafe(method(applicationWillFinishLaunching:))]
		fn will_finish_launching(&self, _notification: &NSNotification) {
			crate::launch_mark("launching");
			let Some((options, app)) = self.ivars().pending.take() else {
				return;
			};
			open_window(self.mtm(), &options, app);
		}

		// The launch's open requests (queued meanwhile) reach the window.
		#[unsafe(method(applicationDidFinishLaunching:))]
		fn did_finish_launching(&self, _notification: &NSNotification) {
			crate::launch_mark("launched");
			app_events::flush(self.mtm());
		}

		#[unsafe(method(application:openURLs:))]
		fn application_open_urls(&self, _sender: &NSApplication, urls: &NSArray<NSURL>) {
			app_events::open_urls(self.mtm(), urls);
		}

		// AppKit asks whenever a window closes and none is left on screen.
		// An accessory's own window may never be: any panel closing (the
		// About panel, an alert) would end it, taking its status item along.
		// It ends when its last window closes instead (`forget_window`).
		#[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
		fn should_terminate_after_last_window_closed(&self, sender: &NSApplication) -> bool {
			!is_accessory(sender)
		}

		// Native Quit (app menu `Role::Quit`, Dock Quit, logout/shutdown):
		// route through `Event::QuitRequested` unless already committed.
		#[unsafe(method(applicationShouldTerminate:))]
		fn application_should_terminate(
			&self,
			_sender: &NSApplication,
		) -> NSApplicationTerminateReply {
			should_terminate(self.mtm())
		}

		// `terminate:` exits the process once this returns: the last chance
		// for what the app queued to finish on its way out.
		#[unsafe(method(applicationWillTerminate:))]
		fn will_terminate(&self, _notification: &NSNotification) {
			crate::finish_exit_work();
		}

		#[cfg(feature = "tray")]
		#[unsafe(method_id(applicationDockMenu:))]
		fn application_dock_menu(&self, _sender: &NSApplication) -> Option<Retained<NSMenu>> {
			menu::dock_menu()
		}
	}
);

impl AppDelegate {
	/// Creates the delegate holding what `applicationWillFinishLaunching:`
	/// needs to open the window.
	fn new(mtm: MainThreadMarker, options: WindowOptions, app: Box<dyn App>) -> Retained<Self> {
		let this = Self::alloc(mtm)
			.set_ivars(AppDelegateIvars { pending: RefCell::new(Some((options, app))) });
		// SAFETY: `init` is NSObject's designated initializer.
		unsafe { msg_send![super(this), init] }
	}
}

define_class!(
	// SAFETY:
	// - NSObject has no subclassing requirements.
	// - `WindowDelegate` does not implement `Drop`.
	#[unsafe(super(NSObject))]
	#[thread_kind = MainThreadOnly]
	#[ivars = Retained<StencilView>]
	struct WindowDelegate;

	// SAFETY: `NSObjectProtocol` has no safety requirements.
	unsafe impl NSObjectProtocol for WindowDelegate {}

	// SAFETY: the method signatures match `NSWindowDelegate`.
	unsafe impl NSWindowDelegate for WindowDelegate {
		#[unsafe(method(windowDidResize:))]
		fn window_did_resize(&self, _notification: &NSNotification) {
			self.ivars().layout_traffic_lights();
		}

		#[unsafe(method(windowDidMove:))]
		fn window_did_move(&self, _notification: &NSNotification) {
			self.ivars().dispatch(Event::WindowMoved);
		}

		#[unsafe(method(windowDidChangeScreen:))]
		fn window_did_change_screen(&self, _notification: &NSNotification) {
			self.ivars().screen_changed();
		}

		#[unsafe(method(windowDidChangeOcclusionState:))]
		fn window_did_change_occlusion_state(&self, _notification: &NSNotification) {
			// Frames paint nothing while the window is out of sight
			// (`Host::visible`), so one coming into view needs a fresh frame.
			// macOS marks windows occluded while their display sleeps and
			// visible once the live display is ready, so the display link is
			// rebuilt here: a link made for the discarded display object never
			// fires again.
			let view = self.ivars();
			if view
				.window()
				.is_some_and(|window| window.occlusionState().contains(NSWindowOcclusionState::Visible))
			{
				view.rebuild_display_link();
				view.request_frame();
			}
		}

		#[unsafe(method(windowDidBecomeKey:))]
		fn window_did_become_key(&self, _notification: &NSNotification) {
			self.ivars().install_menu();
			self.ivars().layout_traffic_lights();
			self.ivars().accessibility().set_view_focused(true);
			self.ivars().dispatch(Event::WindowFocus(true));
		}

		#[unsafe(method(windowDidResignKey:))]
		fn window_did_resign_key(&self, _notification: &NSNotification) {
			self.ivars().unlock_pointer();
			self.ivars().layout_traffic_lights();
			self.ivars().accessibility().set_view_focused(false);
			self.ivars().dispatch(Event::WindowFocus(false));
		}

		#[unsafe(method(windowDidBecomeMain:))]
		fn window_did_become_main(&self, _notification: &NSNotification) {
			self.ivars().layout_traffic_lights();
		}

		#[unsafe(method(windowDidResignMain:))]
		fn window_did_resign_main(&self, _notification: &NSNotification) {
			self.ivars().layout_traffic_lights();
		}

		#[unsafe(method(windowWillEnterFullScreen:))]
		fn window_will_enter_full_screen(&self, _notification: &NSNotification) {
			self.ivars().set_fullscreen(true);
		}

		#[unsafe(method(windowDidEnterFullScreen:))]
		fn window_did_enter_full_screen(&self, _notification: &NSNotification) {
			self.ivars().layout_traffic_lights();
		}

		#[unsafe(method(windowWillExitFullScreen:))]
		fn window_will_exit_full_screen(&self, _notification: &NSNotification) {
			self.ivars().set_fullscreen(false);
		}

		#[unsafe(method(windowDidExitFullScreen:))]
		fn window_did_exit_full_screen(&self, _notification: &NSNotification) {
			self.ivars().layout_traffic_lights();
		}

		/// Every zoom (`zoom:`, `performZoom:`, the zoom button): the frame
		/// it leaves is where [`Host::restored_place`](crate::Host::restored_place)
		/// says the window restores to.
		#[unsafe(method(windowShouldZoom:toFrame:))]
		fn window_should_zoom(&self, _window: &NSWindow, _frame: NSRect) -> Bool {
			self.ivars().zooming();
			Bool::YES
		}

		/// The close button (or ⌘W's `performClose:`): the app may keep the
		/// window open by handling [`Event::CloseRequested`].
		#[unsafe(method(windowShouldClose:))]
		fn window_should_close(&self, _sender: &NSWindow) -> Bool {
			Bool::new(!self.ivars().dispatch(Event::CloseRequested))
		}

		#[unsafe(method(windowWillClose:))]
		fn window_will_close(&self, _notification: &NSNotification) {
			tracing::info!("window closed");
			self.ivars().detach();
			// Released once AppKit is done closing, never inside the
			// delegate's own callback.
			let delegate = std::ptr::from_ref(self).addr();
			post_main(move || forget_window(delegate));
		}
	}
);

impl WindowDelegate {
	/// Creates the delegate forwarding window notifications to `view`.
	fn new(mtm: MainThreadMarker, view: Retained<StencilView>) -> Retained<Self> {
		let this = Self::alloc(mtm).set_ivars(view);
		// SAFETY: `init` is NSObject's designated initializer.
		unsafe { msg_send![super(this), init] }
	}
}

define_class!(
	// SAFETY:
	// - NSWindow may be subclassed; it is main-thread-only, declared below.
	// - `KeyWindow` does not implement `Drop`.
	#[unsafe(super(NSWindow, NSResponder, NSObject))]
	#[thread_kind = MainThreadOnly]
	struct KeyWindow;

	// SAFETY: the signatures match NSWindow's properties.
	impl KeyWindow {
		// Borderless windows refuse key status by default, which would keep
		// the keyboard (and text input) from a bare window.
		#[unsafe(method(canBecomeKeyWindow))]
		fn can_become_key_window(&self) -> bool {
			true
		}

		#[unsafe(method(canBecomeMainWindow))]
		fn can_become_main_window(&self) -> bool {
			true
		}
	}
);

define_class!(
	// SAFETY:
	// - NSPanel may be subclassed; it is main-thread-only, declared below.
	// - `KeyPanel` does not implement `Drop`.
	#[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
	#[thread_kind = MainThreadOnly]
	struct KeyPanel;

	// SAFETY: the signatures match NSWindow's properties.
	impl KeyPanel {
		// Key when clicked even borderless, so a text field in the panel
		// takes typing while another app stays active.
		#[unsafe(method(canBecomeKeyWindow))]
		fn can_become_key_window(&self) -> bool {
			true
		}

		// Never main: the active app's main window stays its own.
		#[unsafe(method(canBecomeMainWindow))]
		fn can_become_main_window(&self) -> bool {
			false
		}
	}
);

/// A new window of `content` size and `style`: a [`KeyPanel`] for
/// `non_activating` windows, a [`KeyWindow`] for borderless ones (both can
/// become key), else a plain `NSWindow`.
fn create_window(
	mtm: MainThreadMarker,
	content: NSRect,
	style: NSWindowStyleMask,
	non_activating: bool,
) -> Retained<NSWindow> {
	let backing = NSBackingStoreType::Buffered;
	if non_activating {
		// SAFETY: `initWithContentRect:styleMask:backing:defer:` is NSWindow's
		// designated initializer, inherited by NSPanel; `KeyPanel` has no
		// ivars.
		let panel: Retained<KeyPanel> = unsafe {
			msg_send![
				super(KeyPanel::alloc(mtm).set_ivars(())),
				initWithContentRect: content,
				styleMask: style,
				backing: backing,
				defer: false,
			]
		};
		panel.setHidesOnDeactivate(false);
		return panel.into_super().into_super();
	}
	if style.contains(NSWindowStyleMask::Titled) {
		// SAFETY: created on the main thread; the caller disables
		// `releasedWhenClosed` before anything else.
		return unsafe {
			NSWindow::initWithContentRect_styleMask_backing_defer(
				NSWindow::alloc(mtm),
				content,
				style,
				backing,
				false,
			)
		};
	}
	// SAFETY: as for the panel above; `KeyWindow` has no ivars.
	let window: Retained<KeyWindow> = unsafe {
		msg_send![
			super(KeyWindow::alloc(mtm).set_ivars(())),
			initWithContentRect: content,
			styleMask: style,
			backing: backing,
			defer: false,
		]
	};
	window.into_super()
}

/// Whether `app` runs as an accessory ([`WindowOptions::accessory`]).
fn is_accessory(app: &NSApplication) -> bool {
	app.activationPolicy() == NSApplicationActivationPolicy::Accessory
}

/// Drops the registry entry of the closed window whose delegate is at
/// `delegate`, detaching the delegate first. An accessory terminates once
/// its last window is gone: AppKit does not end it
/// (`applicationShouldTerminateAfterLastWindowClosed:`), and with no window
/// it has no status item and nothing to quit it from.
fn forget_window(delegate: usize) {
	let closed = OPEN_WINDOWS.with(|open| {
		let mut open = open.borrow_mut();
		let index = open
			.iter()
			.position(|entry| std::ptr::from_ref(&*entry.delegate).addr() == delegate)?;
		Some((open.remove(index), open.is_empty()))
	});
	if let Some((closed, last)) = closed {
		closed.window.setDelegate(None);
		let mtm = closed.window.mtm();
		if last {
			let app = NSApplication::sharedApplication(mtm);
			let reply = TERMINATE.with(|cell| {
				let mut machine = cell.get();
				let reply = machine.on_all_windows_closed();
				cell.set(machine);
				reply
			});
			if reply {
				app.replyToApplicationShouldTerminate(true);
			} else if is_accessory(&app) {
				terminate(mtm);
			}
		}
	}
}

/// The app has committed to quitting and may already have torn down its
/// session. A modal alert in *any* window can make `terminate:` bring the
/// alert forward and cancel termination. Lift that veto only here, without
/// answering the alert or changing how AppKit handles a Dock quit request.
pub(super) fn terminate(mtm: MainThreadMarker) {
	let action = TERMINATE.with(|cell| {
		let mut machine = cell.get();
		let action = machine.on_terminate();
		cell.set(machine);
		action
	});
	match action {
		TerminateAction::None => {},
		TerminateAction::ReplyNow => {
			NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true);
		},
		TerminateAction::CallTerminate => {
			let app = NSApplication::sharedApplication(mtm);
			let modal_vetoed: Vec<Retained<NSWindow>> = app
				.windows()
				.iter()
				.filter(|window| window.preventsApplicationTerminationWhenModal())
				.collect();
			for window in &modal_vetoed {
				window.setPreventsApplicationTerminationWhenModal(false);
			}
			app.terminate(None);
			// `terminate:` normally exits the process and never returns; if
			// AppKit refused termination anyway, restore modal flags and state.
			for window in &modal_vetoed {
				window.setPreventsApplicationTerminationWhenModal(true);
			}
			TERMINATE.with(|cell| {
				let mut machine = cell.get();
				machine.on_terminate_returned();
				cell.set(machine);
			});
			tracing::warn!("NSApplication.terminate: returned without terminating");
		},
	}
}

/// Creates and configures a window, registers it, attaches the app and
/// shows the window (unless `options.visible` is off).
pub fn open_window(mtm: MainThreadMarker, options: &WindowOptions, app: Box<dyn App>) -> Window {
	let size = options.size.as_dsize();
	let content = NSRect::new(NSPoint::ZERO, NSSize::new(size.w, size.h));
	let bare = options.chrome == Chrome::Bare;
	let system = options.chrome == Chrome::System;
	let mut style = if bare {
		NSWindowStyleMask::Borderless
	} else {
		let mut style = NSWindowStyleMask::Titled
			| NSWindowStyleMask::Closable
			| NSWindowStyleMask::Miniaturizable;
		if !system {
			style |= NSWindowStyleMask::FullSizeContentView;
		}
		if options.resizable {
			style |= NSWindowStyleMask::Resizable;
		}
		style
	};
	if options.non_activating {
		style |= NSWindowStyleMask::NonactivatingPanel;
	}
	let window = create_window(mtm, content, style, options.non_activating);
	// SAFETY: ownership stays with `Retained`, so AppKit must not release the
	// window on close.
	unsafe { window.setReleasedWhenClosed(false) };
	// Apps restore their own sessions; avoid AppKit encoding state on every
	// frame change and snapshotting the window's restoration state.
	window.setRestorable(false);
	window.disableSnapshotRestoration();
	window.setTitle(&NSString::from_str(&options.title));
	if !system {
		window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
		window.setTitlebarAppearsTransparent(true);
	}
	// A bare window shows only the app's pixels: no vibrancy behind them.
	let material = options.material.filter(|_| !bare);
	if options.translucent() {
		window.setOpaque(false);
		window.setBackgroundColor(Some(&NSColor::clearColor()));
	} else {
		window.setBackgroundColor(Some(&ns_color(options.background)));
	}
	if bare {
		// The shadow would outline the app's opaque pixels, recomputed by the
		// window server whenever they change.
		window.setHasShadow(false);
	} else if options.chrome.is_frameless() {
		show_traffic_lights(&window, false);
	}
	match options.level {
		Level::Normal => {},
		Level::Floating => window.setLevel(NSFloatingWindowLevel),
		Level::Status => window.setLevel(NSStatusWindowLevel),
	}
	if options.all_spaces {
		window.setCollectionBehavior(
			NSWindowCollectionBehavior::CanJoinAllSpaces
				| NSWindowCollectionBehavior::Stationary
				| NSWindowCollectionBehavior::FullScreenAuxiliary,
		);
	}
	if options.click_through {
		window.setIgnoresMouseEvents(true);
	}
	let min_size = options.min_size.as_dsize();
	window.setContentMinSize(NSSize::new(min_size.w, min_size.h));
	window.setTabbingMode(NSWindowTabbingMode::Disallowed);
	window.setAcceptsMouseMovedEvents(true);

	let view = StencilView::new(mtm, content, ViewConfig {
		titlebar_height:  Cell::new(options.titlebar_height),
		traffic_lights_x: options.traffic_lights_x,
		background:       options.background,
		chrome:           options.chrome,
		translucent:      options.translucent(),
		text_accessories: options.text_accessories,
	});
	let effect = material.map(|material| {
		let (container, effect) = vibrancy(mtm, content, material, &view);
		window.setContentView(Some(&container));
		effect
	});
	if effect.is_none() {
		window.setContentView(Some(&view));
	}
	window.makeFirstResponder(Some(&view));
	let layer = view
		.metal_layer()
		.expect("layer-backed StencilView must be backed by its CAMetalLayer");
	layer.setContentsScale(window.backingScaleFactor());

	let delegate = WindowDelegate::new(mtm, view.clone());
	window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

	if options.chrome.is_switchable() {
		view.layout_traffic_lights();
		view.observe_titlebar_frames(&titlebar_views(&window));
	}
	match options.position.map(Vec2::as_dvec2) {
		Some(DVec2 { x, y }) => {
			window.setFrameTopLeftPoint(NSPoint::new(x, primary_screen_height(mtm) - y));
		},
		None => window.center(),
	}

	OPEN_WINDOWS.with(|open| {
		open
			.borrow_mut()
			.push(OpenWindow { window: window.clone(), delegate });
	});
	let handle = Window::new(window.clone(), view.clone());
	tracing::info!(
		width = size.w,
		height = size.h,
		scale = window.backingScaleFactor(),
		"window created"
	);
	crate::launch_mark("window");
	view.attach(app, Host::new(window, view.clone(), layer, effect), options.visible);
	if options.visible {
		handle.show(true);
	}
	handle
}

/// A container of `frame`, to become the window's content view, holding a
/// `material` vibrancy view behind `view` (both resized with it); returns
/// the container and the vibrancy view. Siblings rather than nested, so a
/// mask on the vibrancy view's layer ([`Host::set_material_clip`]) leaves
/// the `CAMetalLayer` alone.
fn vibrancy(
	mtm: MainThreadMarker,
	frame: NSRect,
	material: Material,
	view: &StencilView,
) -> (Retained<NSView>, Retained<NSVisualEffectView>) {
	let container = NSView::initWithFrame(NSView::alloc(mtm), frame);
	container.setWantsLayer(true);
	let effect = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
	effect.setWantsLayer(true);
	effect.setMaterial(match material {
		Material::Sidebar => NSVisualEffectMaterial::Sidebar,
		Material::Hud => NSVisualEffectMaterial::HUDWindow,
	});
	effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
	effect.setState(NSVisualEffectState::Active);
	let fill =
		NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable;
	effect.setAutoresizingMask(fill);
	view.setAutoresizingMask(fill);
	container.addSubview(&effect);
	container.addSubview(view);
	(container, effect)
}

/// `color` (straight-alpha sRGB) as an `NSColor`.
pub(super) fn ns_color(color: stencil_color::Rgba) -> Retained<NSColor> {
	let [r, g, b, a] = color.0.map(f64::from);
	NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, a)
}

/// Height of the primary screen (the one holding the menu bar at launch,
/// whose bottom-left corner is the origin of AppKit's screen coordinates).
fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
	NSScreen::screens(mtm)
		.firstObject()
		.map_or_default(|screen| screen.frame().size.height)
}

/// Whether `screen` is the Mac's built-in display (its `NSScreenNumber`,
/// the `CGDirectDisplayID`, names one).
pub fn is_builtin(screen: &NSScreen) -> bool {
	screen
		.deviceDescription()
		.objectForKey(ns_string!("NSScreenNumber"))
		.and_then(|number| number.downcast::<NSNumber>().ok())
		.is_some_and(|number| CGDisplayIsBuiltin(number.unsignedIntValue()))
}

/// An AppKit screen rect (bottom-left origin, y up) in top-left screen
/// points (y down from the primary screen's top).
pub fn rect_from_screen(mtm: MainThreadMarker, rect: NSRect) -> DRect {
	DRect {
		x: rect.origin.x,
		y: primary_screen_height(mtm) - rect.origin.y - rect.size.height,
		w: rect.size.width,
		h: rect.size.height,
	}
}

/// A top-left screen rect as an AppKit screen rect (bottom-left origin).
pub fn rect_to_screen(mtm: MainThreadMarker, rect: DRect) -> NSRect {
	NSRect::new(
		NSPoint::new(rect.x, primary_screen_height(mtm) - rect.y - rect.h),
		NSSize::new(rect.w, rect.h),
	)
}

/// Close, minimize and zoom buttons.
fn traffic_lights(window: &NSWindow) -> Option<[Retained<NSButton>; 3]> {
	Some([
		window.standardWindowButton(NSWindowButton::CloseButton)?,
		window.standardWindowButton(NSWindowButton::MiniaturizeButton)?,
		window.standardWindowButton(NSWindowButton::ZoomButton)?,
	])
}

/// Shows or hides the close, minimize and zoom buttons.
pub fn show_traffic_lights(window: &NSWindow, shown: bool) {
	for button in traffic_lights(window).into_iter().flatten() {
		if button.isHidden() == shown {
			button.setHidden(!shown);
		}
	}
}

/// The buttons, their `NSTitlebarView` and its `NSTitlebarContainerView`:
/// the views whose frames AppKit resets.
fn titlebar_views(window: &NSWindow) -> Vec<Retained<NSView>> {
	let Some(buttons) = traffic_lights(window) else {
		return Vec::new();
	};
	// SAFETY: reading the view hierarchy on the main thread.
	let titlebar = unsafe { buttons[0].superview() };
	// SAFETY: as above.
	let container = titlebar
		.as_ref()
		.and_then(|titlebar| unsafe { titlebar.superview() });
	let mut views: Vec<Retained<NSView>> = buttons
		.into_iter()
		.map(|button| button.into_super().into_super())
		.collect();
	views.extend(titlebar);
	views.extend(container);
	views
}

/// Places the traffic lights: the titlebar container becomes `height`
/// (rounded to whole points) tall at the top of the window, the buttons are
/// vertically centered in it and the close button's left edge sits at `x`,
/// keeping the native spacing (measured once into `metrics`). Skipped in
/// full screen, where AppKit owns the buttons.
pub fn layout_traffic_lights(
	window: &NSWindow,
	height: f64,
	x: f64,
	metrics: &Cell<Option<TrafficLightMetrics>>,
) {
	if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
		return;
	}
	let Some(buttons) = traffic_lights(window) else {
		return;
	};
	// SAFETY: reading the view hierarchy on the main thread.
	let Some(titlebar) = (unsafe { buttons[0].superview() }) else {
		return;
	};
	// SAFETY: as above.
	let Some(container) = (unsafe { titlebar.superview() }) else {
		return;
	};
	let stride = metrics
		.get()
		.unwrap_or_else(|| {
			// First layout: the buttons still sit at AppKit's positions.
			let measured = TrafficLightMetrics::measure(&buttons);
			metrics.set(Some(measured));
			measured
		})
		.stride;
	// A fractional height (a topbar scaled by the app's zoom) would put the
	// container, and the buttons in it, between pixels: AppKit resamples
	// them, blurry. Whole points sit on the pixel grid at every scale.
	let height = height.round();
	let window_height = window.frame().size.height;
	let mut frame = container.frame();
	if frame.size.height != height || frame.origin.y != window_height - height {
		frame.size.height = height;
		frame.origin.y = window_height - height;
		container.setFrame(frame);
	}
	for (index, button) in buttons.iter().enumerate() {
		let size = button.frame().size;
		let origin = NSPoint::new(x + index as f64 * stride, ((height - size.height) / 2.0).round());
		if button.frame().origin != origin {
			button.setFrameOrigin(origin);
		}
	}
}

/// The titlebar double-click action from System Settings
/// (`AppleActionOnDoubleClick`: Maximize/Fill → zoom, Minimize, None;
/// legacy `AppleMiniaturizeOnDoubleClick`).
pub fn titlebar_double_click(window: &NSWindow) {
	let defaults = NSUserDefaults::standardUserDefaults();
	let action = defaults
		.stringForKey(ns_string!("AppleActionOnDoubleClick"))
		.map(|action| action.to_string());
	match action.as_deref() {
		Some("Minimize") => window.miniaturize(None),
		Some("None") => {},
		Some(_) => window.zoom(None),
		None if defaults.boolForKey(ns_string!("AppleMiniaturizeOnDoubleClick")) => {
			window.miniaturize(None);
		},
		None => window.zoom(None),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn synchronous_confirm_returns_now_and_ignores_duplicate_terminate() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		// First Host::quit() inside applicationShouldTerminate: confirms
		// without recursively invoking NSApp.terminate:.
		assert_eq!(m.on_terminate(), TerminateAction::None);
		assert_eq!(m.state, TerminateState::ConfirmedInCallback);
		// A second Host::quit() before the delegate returns must not recurse.
		assert_eq!(m.on_terminate(), TerminateAction::None);
		assert_eq!(m.state, TerminateState::ConfirmedInCallback);
		// A nested applicationShouldTerminate: must not reset outer state.
		assert_eq!(m.begin_should_terminate(), BeginResult::Reply(TerminateReply::Cancel));
		assert_eq!(m.state, TerminateState::ConfirmedInCallback);
		// Confirmed wins even if the candidate returned unconsumed.
		assert_eq!(
			m.finish_should_terminate(false, false, true),
			FinishAction::Reply(TerminateReply::Now)
		);
		assert_eq!(m.state, TerminateState::Committed);
		// Committed Host::quit() is idempotent.
		assert_eq!(m.on_terminate(), TerminateAction::None);
		assert_eq!(m.begin_should_terminate(), BeginResult::Reply(TerminateReply::Now));
	}

	#[test]
	fn consumed_quit_holds_terminate_later_and_completes_once() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(
			m.finish_should_terminate(true, false, true),
			FinishAction::Reply(TerminateReply::Later)
		);
		assert_eq!(m.state, TerminateState::AwaitingReply);
		// Re-entrant terminate request while awaiting reply is ignored.
		assert_eq!(m.begin_should_terminate(), BeginResult::Reply(TerminateReply::Cancel));
		assert_eq!(m.state, TerminateState::AwaitingReply);
		// Final Host::quit() replies YES once, never initiating a second
		// terminate:.
		assert_eq!(m.on_terminate(), TerminateAction::ReplyNow);
		assert_eq!(m.state, TerminateState::Committed);
		assert_eq!(m.on_terminate(), TerminateAction::None);
		// Late cancel after commit is ignored.
		assert_eq!(m.on_cancel_terminate(), CancelAction::None);
	}

	#[test]
	fn consumed_quit_cancel_replies_no_and_allows_subsequent_quits() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(
			m.finish_should_terminate(true, false, true),
			FinishAction::Reply(TerminateReply::Later)
		);
		assert_eq!(m.state, TerminateState::AwaitingReply);
		assert_eq!(m.on_cancel_terminate(), CancelAction::ReplyCancel);
		assert_eq!(m.state, TerminateState::Idle);
		// Duplicate cancel in Idle is a no-op.
		assert_eq!(m.on_cancel_terminate(), CancelAction::None);
		// User retries later and commits programmatically via Host::quit().
		assert_eq!(m.on_terminate(), TerminateAction::CallTerminate);
		assert_eq!(m.state, TerminateState::Committed);
		assert_eq!(m.begin_should_terminate(), BeginResult::Reply(TerminateReply::Now));
	}

	#[test]
	fn synchronous_cancel_inside_callback_returns_cancel_immediately() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(m.on_cancel_terminate(), CancelAction::None);
		assert_eq!(m.state, TerminateState::CanceledInCallback);
		assert_eq!(
			m.finish_should_terminate(true, false, true),
			FinishAction::Reply(TerminateReply::Cancel)
		);
		assert_eq!(m.state, TerminateState::Idle);
	}

	#[test]
	fn consumed_quit_under_nested_callback_or_busy_sibling_cancels_instead_of_deadlocking() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		// Another window's client is borrowed or window_commands is nested:
		// refusing TerminateLater avoids a modal-loop circular wait.
		assert_eq!(
			m.finish_should_terminate(true, true, false),
			FinishAction::Reply(TerminateReply::Cancel)
		);
		assert_eq!(m.state, TerminateState::Idle);
		// Once the outer callback unwinds and cleanup finishes, Host::quit()
		// commits cleanly via CallTerminate.
		assert_eq!(m.on_terminate(), TerminateAction::CallTerminate);
		assert_eq!(m.state, TerminateState::Committed);
	}

	#[test]
	fn all_windows_closing_while_awaiting_reply_completes_termination() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(
			m.finish_should_terminate(true, false, true),
			FinishAction::Reply(TerminateReply::Later)
		);
		assert!(m.on_all_windows_closed());
		assert_eq!(m.state, TerminateState::Committed);
		assert!(!m.on_all_windows_closed());
	}

	#[test]
	fn unconsumed_with_no_busy_candidates_terminates_now() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(
			m.finish_should_terminate(false, false, true),
			FinishAction::Reply(TerminateReply::Now)
		);
		assert_eq!(m.state, TerminateState::Committed);
	}

	#[test]
	fn busy_candidate_coalesces_two_native_requests_and_wakes_on_unwind() {
		let mut m = TerminateMachine::new();
		// First native request sees a busy candidate while callback stack is
		// nested: cancels without spinning; waits for on_callbacks_unwound().
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(m.finish_should_terminate(false, true, false), FinishAction::CancelAndRetry {
			schedule: false,
		});
		// Second full native request before unwind still coalesces.
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(m.finish_should_terminate(false, true, false), FinishAction::CancelAndRetry {
			schedule: false,
		});
		// Callback unwinds: schedules exactly one retry.
		assert!(m.on_callbacks_unwound());
		assert!(!m.on_callbacks_unwound());
		assert!(m.begin_retry());
		assert!(!m.begin_retry());
		// A programmatic terminate clears any pending retry.
		assert!(!m.rearm_retry(false));
		assert_eq!(m.on_terminate(), TerminateAction::CallTerminate);
		assert!(!m.on_callbacks_unwound());
		assert!(!m.begin_retry());
	}

	#[test]
	fn busy_sibling_postpones_routing_until_unwind_without_committing() {
		let mut m = TerminateMachine::new();
		assert!(!m.has_pending_retry());
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		// Busy sibling/nested callback skips routing (`consumed = false, had_busy
		// = true, can_defer = false`).
		assert_eq!(m.finish_should_terminate(false, true, false), FinishAction::CancelAndRetry {
			schedule: false,
		});
		assert_eq!(m.state, TerminateState::Idle);
		assert!(m.has_pending_retry());
		// Outermost unwind schedules exactly one retry.
		assert!(m.on_callbacks_unwound());
		assert!(!m.has_pending_retry());
		assert!(!m.on_callbacks_unwound());
		assert!(m.begin_retry());
		// After unwind, consumed quit holds TerminateLater cleanly.
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(
			m.finish_should_terminate(true, false, true),
			FinishAction::Reply(TerminateReply::Later)
		);
	}

	#[test]
	fn unexpected_terminate_return_resets_committed_to_idle() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.on_terminate(), TerminateAction::CallTerminate);
		assert_eq!(m.state, TerminateState::Committed);
		m.on_terminate_returned();
		assert_eq!(m.state, TerminateState::Idle);
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
	}

	#[test]
	fn unwind_abort_resets_asking_without_touching_committed_or_awaiting() {
		let mut m = TerminateMachine::new();
		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		m.abort_should_terminate();
		assert_eq!(m.state, TerminateState::Idle);

		assert_eq!(m.begin_should_terminate(), BeginResult::Route);
		assert_eq!(
			m.finish_should_terminate(true, false, true),
			FinishAction::Reply(TerminateReply::Later)
		);
		m.abort_should_terminate();
		assert_eq!(m.state, TerminateState::AwaitingReply);
	}

	#[test]
	fn candidate_ordering_prioritizes_key_then_main_then_visible_then_hidden() {
		let meta = |index, attached, visible, is_key, is_main| CandidateMeta {
			index,
			attached,
			visible,
			is_key,
			is_main,
		};
		// Key and main refer to the same view: deduplicated.
		assert_eq!(
			order_candidates(&[meta(0, true, true, false, false), meta(1, true, true, true, true)]),
			vec![1, 0]
		);
		// Key is an auxiliary panel (e.g. devtools), main is the document window.
		assert_eq!(
			order_candidates(&[
				meta(0, true, false, false, false),
				meta(1, true, true, false, true),
				meta(2, true, true, true, false),
			]),
			vec![2, 1, 0]
		);
		// Native About panel is key (not in OPEN_WINDOWS) and main is nil:
		// visible windows precede hidden ones, detached windows skipped.
		assert_eq!(
			order_candidates(&[
				meta(0, false, true, false, false),
				meta(1, true, false, false, false),
				meta(2, true, true, false, false),
			]),
			vec![2, 1]
		);
		// All windows hidden/minimized: opening order preserved.
		assert_eq!(
			order_candidates(&[
				meta(0, true, false, false, false),
				meta(1, true, false, false, false)
			]),
			vec![0, 1]
		);
	}
}
