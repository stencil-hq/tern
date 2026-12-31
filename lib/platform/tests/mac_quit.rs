//! Real macOS AppKit integration tests for `applicationShouldTerminate:` under
//! a session-ending logout Apple Event (`NSTerminateLater` /
//! `NSModalPanelRunLoopMode`), verifying in both cancel and approve-close
//! paths:
//! 1. `Host::request_frame_after` fires `App::frame` inside
//!    `NSModalPanelRunLoopMode`.
//! 2. `Host::message_box` presents a real `NSAlert` sheet via `post_main` and
//!    `Host::answer_dialog` delivers `Event::Dialog` inside
//!    `NSModalPanelRunLoopMode`.
//! 3. Async `Proxy::wake` runs inside `NSModalPanelRunLoopMode` and either
//!    `Host::cancel_quit()` (`replyToApplicationShouldTerminate(false)`)
//!    returns AppKit cleanly to normal run-loop execution, or `Host::close()` +
//!    `Host::quit()` while a sibling window remains open completes termination
//!    (`replyToApplicationShouldTerminate(true)`).
//!
//! Uses `harness = false` so the child invocations run `stencil_platform::run`
//! directly on the OS main thread.

fn main() {
	// nextest discovers custom harnesses twice, once with `--ignored`.
	if std::env::args().any(|arg| arg == "--list") {
		#[cfg(target_os = "macos")]
		if !std::env::args().any(|arg| arg == "--ignored") {
			println!("terminate_later_cancel_and_approve: test");
		}
		return;
	}
	#[cfg(target_os = "macos")]
	macos::run();
}

#[cfg(target_os = "macos")]
mod macos {
	use std::{
		path::PathBuf,
		sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		},
		time::Duration,
	};

	use dispatch2::DispatchQueue;
	use objc2::{ClassType as _, msg_send, rc::Retained, runtime::AnyObject};
	use objc2_app_kit::NSModalPanelRunLoopMode;
	use objc2_foundation::{NSAppleEventDescriptor, NSRunLoop};
	use stencil_platform::{
		App, DialogId, DialogResponse, DialogResult, Event, FrameTime, Host, MessageBox, MessageKind,
		Size, Vec2, Window, WindowOptions,
	};

	/// Asserts that the current main run-loop callback is executing inside
	/// AppKit's `NSModalPanelRunLoopMode` (during held logout).
	fn assert_modal_mode(context: &str) {
		let current = NSRunLoop::currentRunLoop().currentMode();
		// SAFETY: `NSModalPanelRunLoopMode` is an immutable AppKit constant.
		let modal = unsafe { NSModalPanelRunLoopMode };
		assert_eq!(
			current.as_deref(),
			Some(modal),
			"{context} must execute inside NSModalPanelRunLoopMode during held logout"
		);
	}

	/// Sends a self-addressed `kAEQuitApplication` Apple Event tagged with
	/// `kAEQuitReason = kAELogOut` so AppKit handles it through its normal
	/// quit Apple Event handler, sees `session_ends() == true`, and enters
	/// `NSTerminateLater` (`NSModalPanelRunLoopMode`).
	fn send_logout_quit_event() {
		const EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
		const EVENT_ID: u32 = u32::from_be_bytes(*b"quit");
		const REASON_KEY: u32 = u32::from_be_bytes(*b"why?");
		const LOGOUT: u32 = u32::from_be_bytes(*b"logo");
		/// `NSAppleEventSendNoReply`.
		const NO_REPLY: usize = 1;

		// SAFETY: Objective-C constructors and
		// `sendEventWithOptions:timeout:error:` on `NSAppleEventDescriptor` with
		// valid FourCharCode values and null error out-ptr.
		unsafe {
			let target: Retained<NSAppleEventDescriptor> =
				msg_send![NSAppleEventDescriptor::class(), currentProcessDescriptor];
			let event: Retained<NSAppleEventDescriptor> = msg_send![
				NSAppleEventDescriptor::class(),
				appleEventWithEventClass: EVENT_CLASS,
				eventID: EVENT_ID,
				targetDescriptor: &*target,
				returnID: -1i16,
				transactionID: 0i32,
			];
			let reason: Retained<NSAppleEventDescriptor> =
				msg_send![NSAppleEventDescriptor::class(), descriptorWithTypeCode: LOGOUT];
			let _: () = msg_send![&*event, setParamDescriptor: &*reason, forKeyword: REASON_KEY];
			let _: () = msg_send![&*event, setAttributeDescriptor: &*reason, forKeyword: REASON_KEY];
			let _reply: Option<Retained<NSAppleEventDescriptor>> = msg_send![
				&*event,
				sendEventWithOptions: NO_REPLY,
				timeout: 0.5f64,
				error: std::ptr::null_mut::<*mut AnyObject>(),
			];
		}
	}

	pub fn run() {
		let args: Vec<String> = std::env::args().collect();
		if args.get(1).map(String::as_str) == Some("--child") {
			let mode = args.get(2).expect("child mode").clone();
			let marker = PathBuf::from(args.get(3).expect("marker path"));
			run_child(mode, marker);
			return;
		}
		assert_eq!(spawn_case("cancel"), "canceled");
		assert_eq!(spawn_case("approve_close"), "terminated");
	}

	fn spawn_case(mode: &str) -> String {
		let dir = tempfile::tempdir().expect("tempdir");
		let marker = dir.path().join("outcome.txt");
		let exe = std::env::current_exe().expect("test binary path");
		let out = std::process::Command::new(exe)
			.args(["--child", mode])
			.arg(&marker)
			.output()
			.expect("spawn mac_quit child");
		assert!(
			out.status.success(),
			"mac_quit child ({mode}) failed: status={:?}\nstdout={}\nstderr={}",
			out.status,
			String::from_utf8_lossy(&out.stdout),
			String::from_utf8_lossy(&out.stderr),
		);
		std::fs::read_to_string(&marker).expect("outcome marker written")
	}

	fn hidden_opts() -> WindowOptions {
		WindowOptions { visible: false, accessory: true, ..Default::default() }
	}

	/// A tiny visible, non-activating accessory window placed off-screen so
	/// `Host::message_box` attaches a real `NSAlert` sheet without showing a
	/// Dock icon or stealing focus.
	fn sheet_opts() -> WindowOptions {
		WindowOptions {
			visible: true,
			accessory: true,
			non_activating: true,
			size: Size::new(200.0, 120.0),
			position: Some(Vec2::new(-10_000.0, -10_000.0)),
			..Default::default()
		}
	}

	struct SiblingApp;

	impl App for SiblingApp {
		fn attached(&mut self, _host: &mut Host) {}

		fn resized(&mut self, _host: &mut Host, _size: Size, _scale: f64) {}

		fn frame(&mut self, _host: &mut Host, _time: FrameTime) {}

		fn event(&mut self, _host: &mut Host, _event: Event) -> bool {
			false
		}
	}

	struct QuitApp {
		mode:            String,
		marker:          PathBuf,
		woke_modal:      Arc<AtomicBool>,
		quit_seen:       bool,
		dialog:          Option<DialogId>,
		dialog_answered: bool,
		framed_modal:    bool,
		dialog_modal:    bool,
		sibling_win:     Option<Window>,
	}

	impl App for QuitApp {
		fn attached(&mut self, host: &mut Host) {
			if self.mode == "approve_close" {
				self.sibling_win = Some(host.open_window(hidden_opts(), SiblingApp));
				let exit_marker = self.marker.clone();
				let exit_woke = Arc::clone(&self.woke_modal);
				stencil_platform::before_exit(move || {
					if exit_woke.load(Ordering::Acquire) {
						let _ = std::fs::write(&exit_marker, "terminated");
					}
				});
			}
			// Scheduled on the default main queue so it runs after AppKit
			// finishes launching and installing its quit Apple Event handler.
			DispatchQueue::main().exec_async(send_logout_quit_event);
		}

		fn resized(&mut self, _host: &mut Host, _size: Size, _scale: f64) {}

		fn frame(&mut self, host: &mut Host, _time: FrameTime) {
			if !self.quit_seen || self.dialog_answered {
				return;
			}
			assert_modal_mode("App::frame from request_frame_after");
			self.framed_modal = true;
			let id = self.dialog.expect("quit dialog requested");
			if host.dialog_showing(id) {
				let index = usize::from(self.mode == "cancel");
				host
					.answer_dialog(id, DialogResponse::Button { index, checked: None })
					.expect("answer showing quit sheet");
				self.dialog_answered = true;
			} else {
				// Wait for the sheet queued on `post_main` to finish showing.
				host.request_frame_after(0.01);
			}
		}

		fn event(&mut self, host: &mut Host, event: Event) -> bool {
			match event {
				Event::QuitRequested => {
					self.quit_seen = true;
					let id = host.message_box(&MessageBox {
						kind:     MessageKind::Warning,
						title:    None,
						message:  String::from("Save before logout?"),
						detail:   None,
						buttons:  vec![String::from("Quit"), String::from("Cancel")],
						default:  0,
						cancel:   Some(1),
						checkbox: None,
					});
					self.dialog = Some(id);
					// Verify timed frames (`request_frame_after`) and sheet
					// presentation both run inside `NSModalPanelRunLoopMode`.
					host.request_frame_after(0.02);
					true
				},
				Event::Dialog { id, result } => {
					assert!(self.quit_seen, "dialog answered during held logout");
					assert!(self.framed_modal, "timed frame must run before dialog answer");
					assert_modal_mode("Event::Dialog");
					assert_eq!(Some(id), self.dialog);
					let expected_button = usize::from(self.mode == "cancel");
					assert!(
						matches!(
							result,
							DialogResult::Message { button, checked: false } if button == expected_button
						),
						"unexpected dialog result: {result:?}"
					);
					self.dialog_modal = true;
					let proxy = host.window().proxy();
					stencil_thread::Builder::new("test-appkit-quit-wake", stencil_thread::Qos::User)
						.spawn(move || {
							std::thread::sleep(Duration::from_millis(20));
							proxy.wake();
						})
						.expect("wake thread");
					true
				},
				_ => false,
			}
		}

		fn wake(&mut self, host: &mut Host) {
			if !self.dialog_modal {
				return;
			}
			assert_modal_mode("Proxy::wake");
			self.woke_modal.store(true, Ordering::Release);
			if self.mode == "cancel" {
				host.cancel_quit();
				let marker = self.marker.clone();
				let woke_modal = Arc::clone(&self.woke_modal);
				// `DispatchQueue::main()` drains only after AppKit exits
				// `NSModalPanelRunLoopMode` upon `reply(false)`.
				DispatchQueue::main().exec_async(move || {
					if woke_modal.load(Ordering::Acquire) {
						let _ = std::fs::write(&marker, "canceled");
						std::process::exit(0);
					}
					std::process::exit(92);
				});
			} else {
				// Detach the originating view while the sibling stays open,
				// then complete the process-scoped quit.
				host.close();
				host.quit();
			}
		}
	}

	fn run_child(mode: String, marker: PathBuf) {
		stencil_thread::Builder::new("test-appkit-quit-watchdog", stencil_thread::Qos::User)
			.spawn(|| {
				std::thread::sleep(Duration::from_secs(10));
				std::process::exit(99);
			})
			.expect("watchdog thread");

		let app = QuitApp {
			mode,
			marker,
			woke_modal: Arc::new(AtomicBool::new(false)),
			quit_seen: false,
			dialog: None,
			dialog_answered: false,
			framed_modal: false,
			dialog_modal: false,
			sibling_win: None,
		};
		stencil_platform::run(sheet_opts(), app);
	}
}
