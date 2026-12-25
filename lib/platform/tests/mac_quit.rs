//! Real macOS AppKit integration tests for `applicationShouldTerminate:` and
//! `NSTerminateLater` (`NSModalPanelRunLoopMode`), verifying both:
//! 1. Async `Proxy::wake` inside AppKit's modal termination mode followed by
//!    `Host::cancel_quit()` (`replyToApplicationShouldTerminate(false)`).
//! 2. Async `Proxy::wake` inside AppKit's modal termination mode followed by
//!    `Host::close()` + `Host::quit()` while a sibling window remains open
//!    (process-scoped `replyToApplicationShouldTerminate(true)`).
//!
//! Uses `harness = false` so the child invocations run `stencil_platform::run`
//! directly on the OS main thread.

fn main() {
	// nextest discovers custom harnesses twice, once with `--ignored`.
	if std::env::args().any(|arg| arg == "--list") {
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
	use objc2::MainThreadMarker;
	use objc2_app_kit::NSApplication;
	use stencil_platform::{App, Event, FrameTime, Host, Size, Window, WindowOptions};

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
		mode:        String,
		marker:      PathBuf,
		woke:        Arc<AtomicBool>,
		quit_seen:   bool,
		sibling_win: Option<Window>,
	}

	impl App for QuitApp {
		fn attached(&mut self, host: &mut Host) {
			if self.mode == "approve_close" {
				self.sibling_win = Some(host.open_window(hidden_opts(), SiblingApp));
				let exit_marker = self.marker.clone();
				stencil_platform::before_exit(move || {
					let _ = std::fs::write(&exit_marker, "terminated");
				});
			}
			let mode = self.mode.clone();
			let marker = self.marker.clone();
			let woke = Arc::clone(&self.woke);
			// Scheduled on the default main queue so it runs at top-level
			// (`DEPTH == 0`, outside `with_client`) before entering
			// `NSTerminateLater`.
			DispatchQueue::main().exec_async(move || {
				let Some(mtm) = MainThreadMarker::new() else {
					std::process::exit(91);
				};
				NSApplication::sharedApplication(mtm).terminate(None);
				// Only reached when termination was canceled (`reply(false)`).
				if mode == "cancel" && woke.load(Ordering::Acquire) {
					let _ = std::fs::write(&marker, "canceled");
					std::process::exit(0);
				}
				std::process::exit(92);
			});
		}

		fn resized(&mut self, _host: &mut Host, _size: Size, _scale: f64) {}

		fn frame(&mut self, _host: &mut Host, _time: FrameTime) {}

		fn event(&mut self, host: &mut Host, event: Event) -> bool {
			if !matches!(event, Event::QuitRequested) {
				return false;
			}
			self.quit_seen = true;
			let proxy = host.window().proxy();
			stencil_thread::Builder::new("test-appkit-quit-wake", stencil_thread::Qos::User)
				.spawn(move || {
					// Wait briefly so `applicationShouldTerminate:` has
					// returned `NSTerminateLater` and AppKit is spinning in
					// `NSModalPanelRunLoopMode` before `Proxy::wake` fires.
					std::thread::sleep(Duration::from_millis(20));
					proxy.wake();
				})
				.expect("wake thread");
			true
		}

		fn wake(&mut self, host: &mut Host) {
			if !self.quit_seen {
				return;
			}
			self.woke.store(true, Ordering::Release);
			if self.mode == "cancel" {
				host.cancel_quit();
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
			woke: Arc::new(AtomicBool::new(false)),
			quit_seen: false,
			sibling_win: None,
		};
		stencil_platform::run(hidden_opts(), app);
	}
}
