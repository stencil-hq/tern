//! End-to-end isolation and contract tests for `tern --ephemeral`.
//!
//! Every test that mutates process-wide environment variables or installs the
//! process-wide ephemeral launch state runs inside a dedicated child process
//! spawned with `Command::env(...)`, so both `cargo nextest` and multi-threaded
//! `cargo test --test-threads=N` run without cross-test contamination.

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

use tern::{
	daemon::SOCKET_ENV,
	session::Session,
	settings::{CONFIG_DIR_ENV, Settings},
};
#[cfg(unix)]
use tern::{
	daemon::state_dir,
	session::{SessionMode, file::Where},
	view::{commands::Command, world},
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
				if listener.accept().is_ok() {
					hit_bg.store(true, Ordering::SeqCst);
				}
			})
			.expect("spawn canary listener");
		Self { hit, stop, handle: Some(handle) }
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

#[test]
fn bare_ephemeral_fails_closed_and_only_dev_help_documents_it() {
	let bin = env!("CARGO_BIN_EXE_tern");
	let cfg = tempfile::tempdir().expect("temp config dir");
	let home = tempfile::tempdir().expect("temp home dir");
	let work = tempfile::tempdir().expect("temp work dir");
	let sock_dir = tempfile::tempdir().expect("temp sock dir");
	let socket = sock_dir.path().join("daemon.sock");

	for args in [vec!["--ephemeral".to_owned()], vec![
		"--ephemeral".to_owned(),
		work.path().display().to_string(),
	]] {
		let out = std::process::Command::new(bin)
			.args(&args)
			.env("HOME", home.path())
			.env(CONFIG_DIR_ENV, cfg.path())
			.env(SOCKET_ENV, &socket)
			.output()
			.expect("run tern --ephemeral");
		assert_eq!(
			out.status.code(),
			Some(2),
			"bare `tern {args:?}` must exit 2; stderr: {}",
			String::from_utf8_lossy(&out.stderr)
		);
		let stderr = String::from_utf8_lossy(&out.stderr);
		assert!(
			stderr.contains("--control")
				&& stderr.contains("--out")
				&& stderr.contains("--exit-after-first-frame"),
			"usage error must name the required automation flags; got: {stderr}"
		);
	}
	assert!(
		std::fs::read_dir(cfg.path())
			.expect("read cfg")
			.next()
			.is_none(),
		"rejected bare --ephemeral must not write anything in config dir"
	);
	assert!(
		std::fs::read_dir(sock_dir.path())
			.expect("read sock dir")
			.next()
			.is_none(),
		"rejected bare --ephemeral must not touch daemon socket dir"
	);

	let user_help = std::process::Command::new(bin)
		.arg("help")
		.output()
		.expect("run tern help");
	assert!(user_help.status.success(), "tern help should succeed");
	let user_stdout = String::from_utf8_lossy(&user_help.stdout);
	assert!(
		!user_stdout.contains("--ephemeral"),
		"user-facing `tern help` must not list automation-only --ephemeral"
	);

	let dev_help = std::process::Command::new(bin)
		.args(["help", "dev"])
		.output()
		.expect("run tern help dev");
	assert!(dev_help.status.success(), "tern help dev should succeed");
	let dev_stdout = String::from_utf8_lossy(&dev_help.stdout);
	assert!(
		dev_stdout.contains("--ephemeral") && dev_stdout.contains("--control"),
		"`tern help dev` must document --ephemeral; got:\n{dev_stdout}"
	);
}

#[cfg(unix)]
#[test]
fn ephemeral_window_isolates_daemon_hosts_settings_secrets_webview_hotkeys_and_clocks() {
	const CHILD_ENV: &str = "TERN_EPHEMERAL_FULL_ISOLATION_CHILD";
	const WORK_ENV: &str = "TERN_EPHEMERAL_FULL_ISOLATION_WORK";
	if std::env::var_os(CHILD_ENV).is_some() {
		use std::os::unix::fs::PermissionsExt as _;

		use stencil_term::SurfaceClock;
		use stencil_thread::Wake;
		use stencil_webview::WebProfile;
		use stencil_window::Mode;

		let cfg = std::path::PathBuf::from(
			std::env::var_os(CONFIG_DIR_ENV).expect("child has TERN_CONFIG_DIR"),
		);
		let work = std::path::PathBuf::from(std::env::var_os(WORK_ENV).expect("child has work dir"));
		let socket = std::path::PathBuf::from(
			std::env::var_os(SOCKET_ENV).expect("child has TERN_DAEMON_SOCKET"),
		);
		let settings_path = cfg.join("settings.json");
		let canary_settings = std::fs::read_to_string(&settings_path).expect("read canary settings");

		// Pre-seed a headless in-memory secret store with a sentinel before boot;
		// ephemeral boot must install a fresh empty in-memory store.
		stencil_secrets::boot(Mode::Headless);
		let pre_boot_secrets = stencil_secrets::secrets();
		pre_boot_secrets
			.set("pre-boot-sentinel", b"old-secret")
			.expect("pre-boot in-memory secret");

		tern::mark_ephemeral_launch().expect("initialize ephemeral scratch root");
		assert!(tern::ephemeral_launch());
		let scratch = tern::ephemeral_scratch_dir()
			.expect("mark_ephemeral_launch creates process scratch root")
			.to_path_buf();
		assert_eq!(
			stencil_platform::webview_data_dir(),
			Some(scratch.join("webview").as_path()),
			"ephemeral launch must redirect WebView2 user-data dir into scratch"
		);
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

		let canary = CanaryListener::bind(&socket);
		let args = vec![
			String::from("--ephemeral"),
			String::from("--dir"),
			work.to_string_lossy().into_owned(),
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

		// 4. Process-scoped 0700 scratch root isolates manual and notebook
		//    caches.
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
		assert_eq!(app.session.scratch_root(), Some(scratch.as_path()));

		// 5. Fresh in-memory secrets store.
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

		// 6. Filetree keeps state in memory (no files.json) and is not headless.
		assert!(app.session.files.ephemeral);
		assert!(!app.session.files.headless);

		// 7. Browser profiles are forced to WebProfile::Private.
		let pane = app.session.focus_id().expect("initial pane");
		assert_eq!(app.session.new_page_profile(&work, 0), WebProfile::Private);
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
		let popup =
			app.session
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
		assert!(!tern::view::windows::can_open(&app));

		// 9. Global hotkeys configured in memory never acquire `hotkeys.lock`.
		app.session.settings.global_hotkey = String::from("alt+space");
		app.session.settings.quick_hotkey = String::from("alt+k");
		app.session.save_settings();

		// 10. Drive lifecycle past wake/settle and mutate settings in-memory.
		app.session.set_wake(Wake::Noop);
		app.poll();
		app.render();
		assert!(app.session.local_settled());
		assert!(app.session.files_in_process());
		assert!(!app.session.attached());

		app.session.toggle_copy_on_select();
		app.session.reload_settings();
		app.poll();

		// 11. `update::relaunch` (used on GPU recovery) quits cleanly without
		//     scheduling a persistent relaunch.
		assert!(!app.quit);
		tern::view::update::relaunch(&mut app);
		assert!(app.quit, "update::relaunch must still quit an ephemeral window");

		// 12. Deterministically join listener and verify zero daemon connection /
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
				!cfg.join(forbidden).exists(),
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

		// 13. Explicit exit cleanup removes both process scratch and private home
		// even while `app` is still alive.
		let private_home = tern::session::home_dir();
		assert!(scratch.exists());
		assert!(private_home.exists());
		tern::cleanup_ephemeral_resources();
		assert!(!scratch.exists(), "before_exit cleanup must remove ephemeral scratch root");
		assert!(!private_home.exists(), "before_exit cleanup must remove private Unix home");
		return;
	}

	let cfg = tempfile::tempdir().expect("temp config dir");
	let home = tempfile::tempdir().expect("temp home dir");
	let work = tempfile::tempdir().expect("temp work dir");
	let sock_dir = tempfile::tempdir().expect("temp socket dir");
	let socket = sock_dir.path().join("daemon.sock");

	std::fs::create_dir(work.path().join(".git")).expect("create .git dir");
	std::fs::write(
		cfg.path().join("settings.json"),
		r#"{"font_size":22,"reconnect_hosts":true,"confirm_close":"never","renderer":"cpu","opengl":true}"#,
	)
	.expect("write canary settings.json");
	std::fs::write(cfg.path().join("hosts"), "me@canary.invalid\n").expect("write canary hosts");

	let exe = std::env::current_exe().expect("current test binary");
	let status = std::process::Command::new(exe)
		.args([
			"--exact",
			"ephemeral::ephemeral_window_isolates_daemon_hosts_settings_secrets_webview_hotkeys_and_clocks",
		])
		.env(CHILD_ENV, "1")
		.env(WORK_ENV, work.path())
		.env("HOME", home.path())
		.env(CONFIG_DIR_ENV, cfg.path())
		.env(SOCKET_ENV, &socket)
		.status()
		.expect("spawn isolated child test");
	assert!(status.success(), "child isolation test failed with {status}");
}

#[cfg(unix)]
#[test]
fn ephemeral_pane_isolates_tern_acp_child_process() {
	const CHILD_ENV: &str = "TERN_EPHEMERAL_ACP_ISOLATION_CHILD";
	const OUT_ENV: &str = "TERN_EPHEMERAL_ACP_ISOLATION_OUT";
	if std::env::var_os(CHILD_ENV).is_some() {
		use stencil_thread::Wake;
		use stencil_window::Mode;

		let out_dir =
			std::path::PathBuf::from(std::env::var_os(OUT_ENV).expect("child has output dir"));
		let cfg = std::path::PathBuf::from(
			std::env::var_os(CONFIG_DIR_ENV).expect("child has TERN_CONFIG_DIR"),
		);
		let daemon_sock = std::path::PathBuf::from(
			std::env::var_os(SOCKET_ENV).expect("child has TERN_DAEMON_SOCKET"),
		);
		let pane_sock = std::path::PathBuf::from(
			std::env::var_os(tern::daemon::identity::PANE_SOCKET_ENV)
				.expect("child has canary TERN_PANE_SOCKET"),
		);

		tern::mark_ephemeral_launch().expect("initialize ephemeral scratch root");
		let scratch = tern::ephemeral_scratch_dir()
			.expect("ephemeral scratch root")
			.to_path_buf();

		let daemon_canary = CanaryListener::bind(&daemon_sock);
		let pane_canary = CanaryListener::bind(&pane_sock);

		let env_file = out_dir.join("pane-env.txt");
		let done_file = out_dir.join("acp-done.txt");
		// A fork consumes its handoff even when malformed, then stops before
		// launching the agent. Only the disposable cache should be consulted.
		let forks = scratch.join("config/acp-cache/forks");
		std::fs::create_dir_all(&forks).unwrap();
		let handoff = forks.join("canary.json");
		std::fs::write(&handoff, b"invalid").unwrap();
		let tern_bin = env!("CARGO_BIN_EXE_tern");
		let script = format!(
			"printf 'CONFIG=%s\\nSOCKET=%s\\nPANE_SOCKET=%s\\nPANE=%s\\n' \"$TERN_CONFIG_DIR\" \
			 \"$TERN_DAEMON_SOCKET\" \"$TERN_PANE_SOCKET\" \"$TERN_PANE\" > '{}'; '{tern_bin}' acp \
			 --fork claude:canary --handoff canary >/dev/null 2>&1; '{tern_bin}' acp \
			 nonexistent-canary-agent >/dev/null 2>&1; printf '%s\\n' \"$?\" > '{}'",
			env_file.display(),
			done_file.display(),
		);
		let args = vec![
			String::from("--ephemeral"),
			String::from("--dir"),
			out_dir.to_string_lossy().into_owned(),
			format!("--exec={script}"),
		];
		let mut app = world::boot(&args, Mode::Window).expect("ephemeral window boots");
		app.session.settings.shell = String::from("/bin/sh");
		app.session.set_wake(Wake::Noop);
		app.poll();

		let deadline = Instant::now() + Duration::from_secs(15);
		while !done_file.exists() && Instant::now() < deadline {
			app.poll();
			thread::sleep(Duration::from_millis(20));
		}
		assert!(
			done_file.exists(),
			"ephemeral pane command did not finish before timeout (env_exists={}, pane_err={:?})",
			env_file.exists(),
			app.session.focused().and_then(|p| p.error.as_deref()),
		);

		let recorded = std::fs::read_to_string(&env_file).expect("read pane env");
		let expected_config = format!("CONFIG={}", scratch.join("config").display());
		let expected_socket = format!("SOCKET={}", scratch.join("daemon.sock").display());
		assert!(
			recorded.lines().any(|line| line == expected_config),
			"ephemeral pane must redirect TERN_CONFIG_DIR to scratch/config; got:\n{recorded}"
		);
		assert!(
			recorded.lines().any(|line| line == expected_socket),
			"ephemeral pane must redirect TERN_DAEMON_SOCKET to scratch/daemon.sock; got:\n{recorded}"
		);
		assert!(
			recorded.lines().any(|line| line == "PANE_SOCKET="),
			"ephemeral pane must clear inherited TERN_PANE_SOCKET; got:\n{recorded}"
		);
		assert!(
			recorded.lines().any(|line| line == "PANE="),
			"ephemeral pane must clear inherited TERN_PANE; got:\n{recorded}"
		);

		let code = std::fs::read_to_string(&done_file).expect("read acp exit code");
		assert_eq!(code.trim(), "2", "unknown agent should exit 2 cleanly");
		assert!(!handoff.exists(), "child tern acp did not use the disposable cache");

		assert!(!daemon_canary.finish(), "child tern acp must not dial live daemon.sock");
		assert!(!pane_canary.finish(), "child tern acp must not dial inherited TERN_PANE_SOCKET");
		for dir in ["acp", "acp-cache", "agents"] {
			assert!(
				!cfg.join(dir).exists(),
				"child tern acp must not create {dir} in live TERN_CONFIG_DIR"
			);
		}

		tern::cleanup_ephemeral_resources();
		return;
	}

	let cfg = tempfile::tempdir().expect("temp config dir");
	let home = tempfile::tempdir().expect("temp home dir");
	let out_dir = tempfile::tempdir().expect("temp out dir");
	let sock_dir = tempfile::tempdir().expect("temp sock dir");
	let daemon_sock = sock_dir.path().join("daemon.sock");
	let pane_sock = sock_dir.path().join("canary-pane.sock");

	let exe = std::env::current_exe().expect("current test binary");
	let status = std::process::Command::new(exe)
		.args(["--exact", "ephemeral::ephemeral_pane_isolates_tern_acp_child_process"])
		.env(CHILD_ENV, "1")
		.env(OUT_ENV, out_dir.path())
		.env("HOME", home.path())
		.env(CONFIG_DIR_ENV, cfg.path())
		.env(SOCKET_ENV, &daemon_sock)
		.env(tern::daemon::identity::PANE_SOCKET_ENV, &pane_sock)
		.env(tern::daemon::identity::PANE_ENV, "999")
		.status()
		.expect("spawn isolated acp child test");
	assert!(status.success(), "child acp isolation test failed with {status}");
}

#[cfg(unix)]
#[test]
fn direct_process_exit_cleans_up_ephemeral_resources() {
	const RECORD_ENV: &str = "TERN_EPHEMERAL_EXIT_RECORD";
	if let Ok(record_path) = std::env::var(RECORD_ENV) {
		tern::mark_ephemeral_launch().expect("initialize ephemeral scratch root");
		let scratch = tern::ephemeral_scratch_dir()
			.expect("process scratch root")
			.to_path_buf();
		let session = Session::new_ephemeral(Settings::default(), scratch.clone());
		let private_home = tern::session::home_dir();
		let listener = tern::daemon::open::Listener::start(stencil_thread::Wake::Noop)
			.expect("start window open listener");
		let open_dir = listener
			.socket()
			.parent()
			.expect("open socket parent dir")
			.to_path_buf();
		assert!(scratch.exists());
		assert!(private_home.exists());
		assert!(open_dir.exists());

		let mut paths = String::new();
		for path in [&scratch, &private_home, &open_dir] {
			paths.push_str(&path.to_string_lossy());
			paths.push('\n');
		}
		std::fs::write(&record_path, paths).expect("write tracked ephemeral paths");

		// Leak handles so Rust Drop never runs, mirroring `std::process::exit` on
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
		assert_eq!(
			stencil_platform::webview_data_dir(),
			Some(scratch.join("webview").as_path()),
			"adopted ephemeral launch must redirect WebView2 user-data dir into scratch"
		);
		let session = Session::new_ephemeral(Settings::default(), scratch.clone());
		assert_eq!(session.scratch_root(), Some(scratch.as_path()));
		std::fs::create_dir_all(scratch.join("prompts")).expect("create prompts subdir");
		std::fs::write(scratch.join("prompts").join("ctl"), "1").expect("write prompt ctl");
		std::fs::write(&record_path, scratch.to_string_lossy().as_ref()).expect("write scratch path");

		drop(session);
		assert!(
			scratch.join("prompts").join("ctl").exists(),
			"dropping session must leave supervisor-owned scratch for supervisor teardown"
		);

		let code: i32 = std::env::var(CODE_ENV)
			.ok()
			.and_then(|s| s.parse().ok())
			.unwrap_or(0);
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
