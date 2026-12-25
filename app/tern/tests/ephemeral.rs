//! End-to-end isolation and contract tests for `tern --ephemeral`.
//!
//! Each test runs in its own nextest process so `TERN_CONFIG_DIR`,
//! `TERN_DAEMON_SOCKET`, `HOME`, `stencil_secrets`, and
//! `tern::mark_ephemeral_launch()` never cross-contaminate.

#[cfg(unix)]
use std::{
	os::unix::net::UnixListener,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	thread,
	time::{Duration, Instant},
};

#[cfg(unix)]
use stencil_term::SurfaceClock;
#[cfg(unix)]
use stencil_thread::Wake;
#[cfg(unix)]
use stencil_webview::WebProfile;
#[cfg(unix)]
use stencil_window::Mode;
#[cfg(unix)]
use tern::{
	daemon::{SOCKET_ENV, state_dir},
	session::{SessionMode, file::Where},
	view::{commands::Command, world},
};
use tern::{
	session::Session,
	settings::{CONFIG_DIR_ENV, Settings},
};

/// Canary Unix listener that flips `hit` if any client connects before
/// `finish()` joins the listener thread and drains any queued connection.
#[cfg(unix)]
struct CanaryListener {
	hit:    Arc<AtomicBool>,
	stop:   Arc<AtomicBool>,
	handle: Option<thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl CanaryListener {
	fn bind(socket: &std::path::Path) -> Self {
		let listener = UnixListener::bind(socket).expect("bind canary daemon socket");
		listener
			.set_nonblocking(true)
			.expect("nonblocking canary listener");
		let hit = Arc::new(AtomicBool::new(false));
		let stop = Arc::new(AtomicBool::new(false));
		let hit_bg = Arc::clone(&hit);
		let stop_bg = Arc::clone(&stop);
		let handle = stencil_thread::Builder::new("canary-daemon", stencil_thread::Qos::Background)
			.spawn(move || {
				while !stop_bg.load(Ordering::Relaxed) {
					match listener.accept() {
						Ok((_stream, _)) => {
							hit_bg.store(true, Ordering::SeqCst);
							return;
						},
						Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
							thread::sleep(Duration::from_millis(5));
						},
						Err(_) => return,
					}
				}
				// Final nonblocking drain after stop is signalled.
				if listener.accept().is_ok() {
					hit_bg.store(true, Ordering::SeqCst);
				}
			})
			.expect("spawn canary listener");
		Self { hit, stop, handle: Some(handle) }
	}

	fn was_hit(&self) -> bool {
		self.hit.load(Ordering::SeqCst)
	}

	fn finish(mut self) -> bool {
		self.stop.store(true, Ordering::SeqCst);
		if let Some(handle) = self.handle.take() {
			let _ = handle.join();
		}
		self.hit.load(Ordering::SeqCst)
	}
}

#[cfg(unix)]
impl Drop for CanaryListener {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::SeqCst);
		if let Some(handle) = self.handle.take() {
			let _ = handle.join();
		}
	}
}

#[cfg(unix)]
#[test]
fn ephemeral_window_isolates_daemon_hosts_settings_secrets_and_keeps_realtime_clocks() {
	use std::os::unix::fs::PermissionsExt as _;

	let cfg = tempfile::tempdir().expect("temp config dir");
	let home = tempfile::tempdir().expect("temp home dir");
	let work = tempfile::tempdir().expect("temp work dir");
	let sock_dir = tempfile::tempdir().expect("temp socket dir");
	let socket = sock_dir.path().join("daemon.sock");

	// Initialize a fake `.git` directory in `work` so cloud_env would otherwise
	// consider it a valid local git checkout.
	std::fs::create_dir(work.path().join(".git")).expect("create .git dir");

	let canary_settings = r#"{"font_size":22,"reconnect_hosts":true,"confirm_close":"never"}"#;
	let settings_path = cfg.path().join("settings.json");
	std::fs::write(&settings_path, canary_settings).expect("write canary settings.json");
	std::fs::write(cfg.path().join("hosts"), "me@canary.invalid\n").expect("write canary hosts");

	// Configure environment BEFORE spawning any background threads.
	// SAFETY: single-threaded at this point in an isolated nextest process.
	unsafe {
		std::env::set_var("HOME", home.path());
		std::env::set_var(CONFIG_DIR_ENV, cfg.path());
		std::env::set_var(SOCKET_ENV, &socket);
	}

	// Pre-seed a headless in-memory secret store with a sentinel before boot;
	// ephemeral boot must install a fresh empty in-memory store (without
	// touching the window store or reading back the pre-boot sentinel).
	stencil_secrets::boot(Mode::Headless);
	let pre_boot_secrets = stencil_secrets::secrets();
	pre_boot_secrets
		.set("pre-boot-sentinel", b"old-secret")
		.expect("pre-boot in-memory secret");

	tern::mark_ephemeral_launch().expect("initialize ephemeral scratch root");
	let canary = CanaryListener::bind(&socket);

	let args = vec![
		String::from("--ephemeral"),
		String::from("--dir"),
		work.path().to_string_lossy().into_owned(),
	];
	let mut app = world::boot(&args, Mode::Window).expect("ephemeral window boots");

	// 1. Mode separation: ephemeral desktop window, NOT headless.
	assert_eq!(app.session.mode(), SessionMode::EphemeralWindow);
	assert!(app.session.ephemeral());
	assert!(app.session.is_ephemeral());
	assert!(app.session.disposable_window());
	assert!(!app.session.headless());

	// 2. Default settings (ignores user settings.json), LSP off initially.
	assert_eq!(app.session.settings.font_size, Settings::default().font_size);
	assert_ne!(app.session.settings.font_size, 22);
	assert!(!app.session.settings.lsp.enabled);

	// 3. Real-time clocks (NOT SurfaceClock::Fixed(0), NOT Clock::manual()).
	assert!(
		matches!(app.session.surface_clock(), SurfaceClock::Realtime { .. }),
		"ephemeral real window must keep a real-time surface clock"
	);
	assert!(
		!app.session.plugin_time().is_manual(),
		"ephemeral real window must use a real-time plugin clock, not Clock::manual()"
	);

	// 4. Process-scoped 0700 scratch root isolates manual and notebook caches.
	let scratch = tern::ephemeral_scratch_dir()
		.expect("mark_ephemeral_launch creates process scratch root")
		.to_path_buf();
	let mode = std::fs::metadata(&scratch)
		.expect("scratch metadata")
		.permissions()
		.mode();
	assert_eq!(mode & 0o077, 0, "ephemeral scratch dir must be 0700 (got {mode:o})");
	assert_eq!(tern::session::scratch_dir(), scratch);
	assert_eq!(tern::notebook::host::runtime_dir(), scratch.join("notebook"));
	let manual_root = tern::manual::root().expect("ephemeral manual writes into scratch root");
	assert!(
		manual_root.starts_with(scratch.join("manual")),
		"manual root {manual_root:?} must stay inside scratch {scratch:?}"
	);
	let session_scratch = app
		.session
		.scratch_root()
		.expect("session uses process scratch root")
		.to_path_buf();
	assert_eq!(
		session_scratch, scratch,
		"CLI --ephemeral session must reuse the single authoritative process scratch root"
	);

	// 5. Fresh in-memory secrets store: old handle still has sentinel, boot
	// replaced the thread's session store with a fresh empty in-memory store.
	let store = stencil_secrets::secrets();
	assert_eq!(
		store
			.get("pre-boot-sentinel")
			.expect("fresh in-memory store read"),
		None,
		"ephemeral boot must install a fresh in-memory secret store"
	);
	assert_eq!(
		pre_boot_secrets
			.get("pre-boot-sentinel")
			.expect("pre-boot handle still holds sentinel"),
		Some(b"old-secret".to_vec())
	);
	store
		.set("ephemeral-test-account", b"top-secret")
		.expect("in-memory secret write succeeds");
	assert_eq!(
		store
			.get("ephemeral-test-account")
			.expect("in-memory secret read"),
		Some(b"top-secret".to_vec())
	);

	// 6. Filetree keeps state in memory (no files.json) but uses real system
	//    trash.
	assert!(app.session.files.ephemeral);
	assert!(!app.session.files.sandbox_trash);

	// 7. Browser profiles are forced to WebProfile::Private.
	let pane = app.session.focus_id().expect("initial pane");
	assert_eq!(app.session.new_page_profile(work.path(), 0), WebProfile::Private);
	assert_eq!(app.session.agent_page_profile(pane), WebProfile::Private);
	let browser = app
		.session
		.new_browser("https://example.com", Where::Beside);
	assert_eq!(
		app.session
			.pane(browser)
			.and_then(|p| p.page())
			.map(|p| &p.profile),
		Some(&WebProfile::Private)
	);
	assert!(
		!app
			.session
			.set_page_profile(browser, WebProfile::Named(String::from("Work"))),
		"ephemeral windows must refuse switching to persistent browser profiles"
	);
	let popup = app
		.session
		.new_browser_beside(browser, "https://example.org", WebProfile::Default);
	assert_eq!(
		app.session
			.pane(popup)
			.and_then(|p| p.page())
			.map(|p| &p.profile),
		Some(&WebProfile::Private)
	);

	// 8. Remote hosts, cloud (including SelfHosted cloud_env), and persistent
	//    commands are disabled.
	app.session.settings.cloud.provider = tern::settings::cloud::Provider::SelfHosted;
	assert!(app.session.add_host("me@canary.invalid").is_err());
	assert!(
		app.session
			.attach_host_window("me@canary.invalid", String::new())
			.is_err()
	);
	assert!(!Command::ConnectMobile.available(&app));
	assert!(!Command::RestartTern.available(&app));
	assert!(!Command::OpenConfig.available(&app));
	assert!(!Command::OpenLogs.available(&app));
	assert!(!Command::OpenAppData.available(&app));
	assert!(!Command::OpenSyntaxesFolder.available(&app));
	assert!(!Command::ForgetHost.available(&app));
	assert!(!Command::SendToCloud.available(&app));
	assert!(!Command::CloudEnvironment.available(&app));
	assert!(!Command::SetUpCloudEnvironment.available(&app));

	// 9. `remote loopback` world command is refused in disposable desktop
	//    windows.
	let loopback_cmd: tern::view::world::World = stencil_harness::scenario::parse_line(
		&stencil_harness::commands::Commands::world::<tern::view::world::World>(),
		"remote loopback me@loop.test",
	)
	.expect("parse remote loopback")
	.and_then(|cmd| match cmd {
		stencil_harness::scenario::Command::World(w) => Some(w),
		_ => None,
	})
	.expect("world command");
	assert!(
		stencil_harness::scenario::World::run(&loopback_cmd, &mut app).is_err(),
		"remote loopback must be rejected in disposable desktop windows"
	);

	// 10. Drive lifecycle past wake/settle and mutate settings in-memory.
	app.session.set_wake(Wake::Noop);
	app.poll();
	app.render();
	assert!(app.session.local_settled());
	assert!(app.session.files_in_process());
	assert!(app.session.local_programs_in_process());
	assert!(!app.session.attached());

	app.session.toggle_copy_on_select();
	app.session.reload_settings();
	app.poll();

	// 11. Deterministically join listener and verify zero daemon connection /
	//     disk mutations.
	assert!(!canary.finish(), "ephemeral window must never dial or attach to daemon.sock");
	assert_eq!(app.session.hosts().len(), 1, "only local host must be present");
	assert_eq!(
		std::fs::read_to_string(&settings_path).expect("read canary settings.json"),
		canary_settings,
		"ephemeral window must never overwrite user settings.json"
	);
	for forbidden in [
		"files.json",
		"state.json",
		"window-launch.json",
		"window-launch.lock",
		"hotkeys.lock",
		"daemon.state",
	] {
		assert!(
			!cfg.path().join(forbidden).exists(),
			"ephemeral window must not create {forbidden} in config dir"
		);
		if let Some(state) = state_dir() {
			assert!(
				!state.join(forbidden).exists(),
				"ephemeral window must not create {forbidden} in state dir"
			);
		}
	}
	assert!(
		!socket.with_added_extension("state").exists(),
		"ephemeral window must not create daemon state file"
	);

	// 12. Explicit exit cleanup removes both process scratch and private home
	// even while `app` is still alive (as on macOS `applicationWillTerminate:`
	// / `ctl quit`).
	let private_home = tern::session::home_dir();
	assert!(scratch.exists());
	assert!(private_home.exists());
	tern::cleanup_ephemeral_resources();
	assert!(!scratch.exists(), "before_exit cleanup must remove ephemeral scratch root");
	assert!(!private_home.exists(), "before_exit cleanup must remove private Unix home");
}

#[test]
fn separate_ephemeral_sessions_get_distinct_private_scratch_roots() {
	let work = tempfile::tempdir().expect("work dir");
	let first = Session::new_ephemeral(Settings::default(), work.path().to_path_buf());
	let second = Session::new_ephemeral(Settings::default(), work.path().to_path_buf());
	let a = first.scratch_root().expect("first scratch").to_path_buf();
	let b = second.scratch_root().expect("second scratch").to_path_buf();
	assert_ne!(a, b, "concurrent disposable windows must not share a scratch root");
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		for dir in [&a, &b] {
			let mode = std::fs::metadata(dir)
				.expect("scratch metadata")
				.permissions()
				.mode();
			assert_eq!(mode & 0o077, 0, "scratch root {dir:?} must be 0700");
		}
	}
	drop(second);
	assert!(a.exists(), "dropping session B must not remove session A's scratch root");
}

#[test]
fn ephemeral_launch_flag_disables_blob_cache_and_saved_gpu_prefs() {
	let cfg = tempfile::tempdir().expect("temp config dir");
	std::fs::write(cfg.path().join("settings.json"), r#"{"renderer":"cpu","opengl":true}"#)
		.expect("write gpu canary settings");
	// SAFETY: single-threaded in an isolated nextest process.
	unsafe {
		std::env::set_var(CONFIG_DIR_ENV, cfg.path());
	}

	tern::mark_ephemeral_launch().expect("initialize ephemeral scratch root");
	assert!(tern::ephemeral_launch());
	let scratch = tern::ephemeral_scratch_dir()
		.expect("ephemeral launch creates process scratch root")
		.to_path_buf();
	assert!(scratch.exists());
	assert_eq!(tern::profile::blob_cache(), None);
	assert_eq!(
		tern::profile::blob_dir_var(),
		(String::from(tern::profile::BLOB_DIR_ENV), String::new())
	);

	let gpu = tern::gpu::options();
	assert_eq!(gpu.prefer, None, "ephemeral launch must ignore saved opengl preference");
	assert!(
		!matches!(gpu.choice, stencil_window::GpuChoice::Cpu),
		"ephemeral launch must ignore saved renderer=cpu preference"
	);

	tern::cleanup_ephemeral_resources();
	assert!(!scratch.exists(), "cleanup must remove process scratch root");
}

#[cfg(unix)]
#[test]
fn ordinary_window_boot_without_ephemeral_still_reads_settings_and_dials_daemon() {
	let cfg = tempfile::tempdir().expect("temp config dir");
	let home = tempfile::tempdir().expect("temp home dir");
	let work = tempfile::tempdir().expect("temp work dir");
	let sock_dir = tempfile::tempdir().expect("temp socket dir");
	let socket = sock_dir.path().join("daemon.sock");

	std::fs::write(cfg.path().join("settings.json"), r#"{"font_size":19}"#)
		.expect("write settings.json");

	// Configure environment BEFORE spawning any background threads.
	// SAFETY: single-threaded at this point in an isolated nextest process.
	unsafe {
		std::env::set_var("HOME", home.path());
		std::env::set_var(CONFIG_DIR_ENV, cfg.path());
		std::env::set_var(SOCKET_ENV, &socket);
	}

	let canary = CanaryListener::bind(&socket);

	// Equivalent to bare `tern --control SOCK --dir WORK` (harness strips
	// `--control` before calling `world::boot`, after `main.rs` sets the app
	// identity).
	use stencil_window::App as _;
	stencil_platform::set_app_identity(tern::view::Tern::identity());
	let args = vec![String::from("--dir"), work.path().to_string_lossy().into_owned()];
	let app = world::boot(&args, Mode::Window).expect("ordinary window boots");
	assert_eq!(app.session.mode(), SessionMode::Window);
	assert!(!app.session.ephemeral());
	assert!(!app.session.headless());
	assert_eq!(app.session.settings.font_size, 19);

	let deadline = Instant::now() + Duration::from_secs(3);
	while !canary.was_hit() && Instant::now() < deadline {
		thread::sleep(Duration::from_millis(10));
	}
	assert!(
		canary.finish(),
		"ordinary window (including bare --control) must continue dialing daemon.sock"
	);
}

#[cfg(unix)]
#[test]
fn direct_process_exit_cleans_up_ephemeral_resources() {
	const RECORD_ENV: &str = "TERN_EPHEMERAL_DIRECT_EXIT_RECORD";
	if let Ok(record_path) = std::env::var(RECORD_ENV) {
		tern::mark_ephemeral_launch().expect("initialize ephemeral launch");
		let scratch = tern::ephemeral_scratch_dir()
			.expect("process scratch root")
			.to_path_buf();
		let session = Session::new_ephemeral(Settings::default(), scratch.clone());
		let listener =
			tern::daemon::open::Listener::start(stencil_thread::Wake::Noop).expect("open listener");

		let mut tracked = vec![scratch, tern::session::home_dir()];
		if let Some(dir) = listener.socket().parent() {
			tracked.push(dir.to_path_buf());
		}
		for path in &tracked {
			assert!(path.exists(), "expected disposable path {path:?} to exist before exit");
		}
		let body = tracked
			.iter()
			.map(|p| p.to_string_lossy().into_owned())
			.collect::<Vec<_>>()
			.join("\n");
		std::fs::write(&record_path, body).expect("write tracked paths");

		// Leak handles so Drop never runs, matching `std::process::exit(0)` in
		// `--exit-after-first-frame` or GPU startup failure.
		std::mem::forget(session);
		std::mem::forget(listener);
		std::process::exit(0);
	}

	let dir = tempfile::tempdir().expect("parent temp dir");
	let record = dir.path().join("tracked.txt");
	let exe = std::env::current_exe().expect("current test binary");
	let status = std::process::Command::new(exe)
		.args(["--exact", "ephemeral::direct_process_exit_cleans_up_ephemeral_resources"])
		.env(RECORD_ENV, &record)
		.status()
		.expect("spawn child test");
	assert!(status.success(), "child process failed with {status}");

	let contents = std::fs::read_to_string(&record).expect("read tracked paths");
	let paths: Vec<std::path::PathBuf> = contents
		.lines()
		.filter(|line| !line.is_empty())
		.map(std::path::PathBuf::from)
		.collect();
	assert_eq!(
		paths.len(),
		3,
		"Unix child must record process scratch, private home, and window open listener dir"
	);
	for path in paths {
		assert!(
			!path.exists(),
			"atexit cleanup must remove disposable path {path:?} on direct std::process::exit(0)"
		);
	}
}

#[test]
fn ephemeral_supervisor_cleans_up_scratch_on_direct_process_exit() {
	const RECORD_ENV: &str = "TERN_EPHEMERAL_SUPERVISOR_RECORD";
	const CODE_ENV: &str = "TERN_EPHEMERAL_SUPERVISOR_CODE";
	if let Ok(record_path) = std::env::var(RECORD_ENV) {
		let root = std::env::var_os(tern::EPHEMERAL_ROOT_ENV)
			.map(std::path::PathBuf::from)
			.expect("supervisor sets EPHEMERAL_ROOT_ENV");
		assert!(!root.exists(), "supervisor must hand down a not-yet-existing child path");
		tern::adopt_ephemeral_launch(root.clone()).expect("adopt ephemeral launch");
		let scratch = tern::ephemeral_scratch_dir()
			.expect("adopted scratch root")
			.to_path_buf();
		assert_eq!(scratch, root);
		let session = Session::new_ephemeral(Settings::default(), scratch.clone());
		assert_eq!(session.scratch_root(), Some(scratch.as_path()));
		// Populate nested prompt/manual files to verify recursive teardown.
		std::fs::create_dir_all(scratch.join("prompts")).expect("create prompts subdir");
		std::fs::write(scratch.join("prompts").join("ctl"), "1").expect("write prompt ctl");
		std::fs::write(&record_path, scratch.to_string_lossy().as_ref()).expect("write scratch path");

		// Drop `session` so Unix private-home cleanup runs cleanly here (the
		// separate Unix `atexit` test covers intentionally leaked sessions),
		// leaving the supervisor-owned scratch tree intact until direct exit.
		drop(session);
		assert!(
			scratch.join("prompts").join("ctl").exists(),
			"dropping session must leave supervisor-owned scratch for supervisor teardown"
		);

		let code: i32 = std::env::var(CODE_ENV)
			.ok()
			.and_then(|s| s.parse().ok())
			.unwrap_or(0);
		// Exit directly without returning through main (calls `ExitProcess` on
		// Windows, bypassing CRT `atexit` and Rust `Drop`).
		std::process::exit(code);
	}

	let dir = tempfile::tempdir().expect("parent temp dir");
	let exe = std::env::current_exe().expect("current test binary");
	for expected_code in [0_i32, 1_i32] {
		let record = dir.path().join(format!("scratch-{expected_code}.txt"));
		let mut cmd = std::process::Command::new(&exe);
		cmd.args([
			"--exact",
			"ephemeral::ephemeral_supervisor_cleans_up_scratch_on_direct_process_exit",
		])
		.env(RECORD_ENV, &record)
		.env(CODE_ENV, expected_code.to_string());
		let status = tern::run_ephemeral_supervisor(cmd).expect("run ephemeral supervisor");
		assert_eq!(
			status.code(),
			Some(expected_code),
			"supervisor must preserve child exit code {expected_code}"
		);
		let scratch = std::path::PathBuf::from(
			std::fs::read_to_string(&record)
				.expect("read recorded scratch path")
				.trim(),
		);
		assert!(!scratch.as_os_str().is_empty());
		assert!(
			!scratch.exists(),
			"supervisor must remove scratch root {scratch:?} after direct exit({expected_code})"
		);
		if let Some(parent) = scratch.parent() {
			assert!(
				!parent.exists(),
				"supervisor must remove its owned parent dir {parent:?} after direct \
				 exit({expected_code})"
			);
		}
	}
}

#[test]
fn adopt_ephemeral_launch_refuses_existing_directory_without_deleting_it() {
	let existing = tempfile::tempdir().expect("existing dir");
	let sentinel = existing.path().join("sentinel.txt");
	std::fs::write(&sentinel, "do-not-delete").expect("write sentinel");

	let err = tern::adopt_ephemeral_launch(existing.path().to_path_buf())
		.expect_err("must refuse pre-existing directory");
	assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
	assert!(!tern::ephemeral_launch(), "failed adoption must not mark process ephemeral");
	assert_eq!(tern::ephemeral_scratch_dir(), None);

	tern::cleanup_ephemeral_resources();
	assert_eq!(
		std::fs::read_to_string(&sentinel).expect("sentinel must remain intact"),
		"do-not-delete"
	);
}
