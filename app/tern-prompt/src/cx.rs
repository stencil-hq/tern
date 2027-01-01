//! What a segment sees while it computes ([`Cx`]) and the caches the engine
//! keeps for it across computations ([`Caches`]).

use std::{
	cell::{OnceCell, RefCell},
	collections::{HashMap, HashSet},
	ffi::OsString,
	fs::{self, File, Metadata},
	io::Read as _,
	path::{Path, PathBuf},
	sync::Arc,
	time::{Duration, SystemTime},
};

use parking_lot::Mutex;
use stencil_term::ShellState;

use crate::{
	Host,
	run::{self, Ran},
};

/// How long a program may run unless the segment says otherwise.
pub(crate) const RUN_TIMEOUT: Duration = Duration::from_secs(2);

/// Entries a cache holds before it starts over.
const CACHE_LIMIT: usize = 1024;

/// Files read for a segment larger than this are not applicable to it.
const READ_LIMIT: u64 = 4 << 20;

/// A file's state as far as caches care: its modification time and size, or
/// that it is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Stamp(Option<(SystemTime, u64)>);

impl Stamp {
	/// `path`'s state now (following symbolic links).
	pub(crate) fn of(path: &Path) -> Self {
		Self::from_metadata(fs::metadata(path).ok().as_ref())
	}

	fn from_metadata(metadata: Option<&Metadata>) -> Self {
		Self(metadata.map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len())))
	}

	/// Whether the file exists.
	pub(crate) const fn exists(self) -> bool {
		self.0.is_some()
	}
}

/// The files a computation depended on, each with its state when it was
/// read: when one of them changes the value is stale.
pub(crate) type Deps = Vec<(PathBuf, Stamp)>;

/// A cached program run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RunKey {
	/// The resolved program and its state.
	bin:  (PathBuf, Stamp),
	args: Vec<String>,
	/// The values of the segment's environment variables.
	env:  Vec<Option<String>>,
	/// The files the output depends on, with their state.
	deps: Deps,
}

/// What the engine caches for segments, shared by every computation.
pub(crate) struct Caches {
	/// File contents by path, valid while the stamp holds.
	reads:       Mutex<HashMap<PathBuf, (Stamp, Arc<str>)>>,
	/// Program outputs.
	runs:        Mutex<HashMap<RunKey, Option<String>>>,
	/// The engine's own environment without what the shell reports (or
	/// unsets): the base every program run gets before safe reported values.
	base_env:    Vec<(OsString, OsString)>,
	/// The engine's trusted `PATH`, used for binary lookup instead of the
	/// shell-reported `PATH`.
	base_path:   OsString,
	/// The allowlist of shell-reported environment variable names that may be
	/// forwarded to subprocesses: `reported` minus executable-affecting names.
	allowed_env: HashSet<&'static str>,
}

impl Caches {
	/// Empty caches; programs get this process's environment minus
	/// `allowed_env` (inert shell values replace them) and git's repository
	/// overrides. Rejected names such as `PATH`, `HOME`, `XDG_CONFIG_HOME`,
	/// and `TODOTXT_*` stay at the engine's own trusted values.
	pub(crate) fn new(reported: &[&'static str]) -> Self {
		let allowed_env: HashSet<&'static str> = reported
			.iter()
			.copied()
			.filter(|k| FORWARDED_ENV.contains(k))
			.collect();
		let base_env: Vec<(OsString, OsString)> = std::env::vars_os()
			.filter(|(k, _)| {
				let k = k.to_string_lossy();
				!allowed_env.contains(k.as_ref()) && !GIT_OVERRIDES.contains(&k.as_ref())
			})
			.collect();
		let base_path = std::env::var_os("PATH").unwrap_or_default();
		Self { reads: Mutex::default(), runs: Mutex::default(), base_env, base_path, allowed_env }
	}

	/// Test helper: replaces the trusted `base_path` (and `PATH` in `base_env`).
	#[cfg(test)]
	pub(crate) fn with_base_path(mut self, path: impl Into<OsString>) -> Self {
		let path = path.into();
		self.base_path.clone_from(&path);
		self.base_env.retain(|(k, _)| k != "PATH");
		self.base_env.push((OsString::from("PATH"), path));
		self
	}

	/// Test caches built from the production `Engine::env_keys()` path, with
	/// optional `PATH` and `HOME` overrides applied as the engine's trusted
	/// values.
	#[cfg(test)]
	pub(crate) fn for_test(env: &[(&str, &str)]) -> Self {
		let mut caches = Self::new(&crate::Engine::env_keys());
		if let Some((_, path)) = env.iter().find(|&&(k, _)| k == "PATH") {
			caches = caches.with_base_path(path);
		}
		if let Some((_, home)) = env.iter().find(|&&(k, _)| k == "HOME") {
			caches.base_env.retain(|(k, _)| k != "HOME");
			caches
				.base_env
				.push((OsString::from("HOME"), OsString::from(home)));
		}
		caches
	}
}

/// Explicit allowlist of shell-reported environment variable names that are
/// safe to forward to host subprocesses spawned by prompt segments.
///
/// Deliberately excludes `PATH`, `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`,
/// `GIT_*`, `LD_*`, `DYLD_*`, `TODOTXT_*`, `ASDF_*`, `RUSTUP_*`, and any
/// config-directory, interpreter, or startup-hook variables.
const FORWARDED_ENV: &[&str] = &[
	"VIRTUAL_ENV",
	"VIRTUAL_ENV_PROMPT",
	"CONDA_PREFIX",
	"CONDA_ENV_PATH",
	"CONDA_PROMPT_MODIFIER",
	"DIRENV_DIR",
	"USER",
	"LOGNAME",
	"SSH_CONNECTION",
	"SSH_CLIENT",
	"SSH_TTY",
	"SUDO_COMMAND",
	"IN_NIX_SHELL",
	"DISTROBOX_ENTER_PATH",
	"CONTAINER_ID",
	"NAME",
	"RANGER_LEVEL",
	"YAZI_LEVEL",
	"NNNLVL",
	"LF_LEVEL",
	"XPLR_PID",
	"VIMRUNTIME",
	"MC_TMPDIR",
	"CHEZMOI",
];

/// Inherited variables that point git at another repository than the
/// directory's (the engine's environment must not decide that).
const GIT_OVERRIDES: [&str; 10] = [
	"GIT_DIR",
	"GIT_COMMON_DIR",
	"GIT_WORK_TREE",
	"GIT_INDEX_FILE",
	"GIT_OBJECT_DIRECTORY",
	"GIT_ALTERNATE_OBJECT_DIRECTORIES",
	"GIT_LITERAL_PATHSPECS",
	"GIT_GLOB_PATHSPECS",
	"GIT_NOGLOB_PATHSPECS",
	"GIT_ICASE_PATHSPECS",
];

/// What a segment sees while it computes: the pane's directory and shell
/// state, the host, and cached file and program lookups.
///
/// Every file read through [`Cx::read`] (and every dependency named to
/// [`Cx::run_keyed`] or [`Cx::depend`]) is recorded: the engine watches them
/// and recomputes the segment when one changes.
pub struct Cx<'a> {
	cwd:     &'a Path,
	state:   &'a ShellState,
	host:    &'a Host,
	caches:  &'a Caches,
	/// The computing segment's environment variables (part of run keys).
	env:     &'static [&'static str],
	parents: OnceCell<Vec<PathBuf>>,
	deps:    RefCell<Deps>,
}

impl<'a> Cx<'a> {
	/// A context for one computation.
	pub(crate) fn new(
		cwd: &'a Path,
		state: &'a ShellState,
		host: &'a Host,
		caches: &'a Caches,
		env: &'static [&'static str],
	) -> Self {
		Self { cwd, state, host, caches, env, parents: OnceCell::new(), deps: RefCell::default() }
	}

	/// The files the computation depended on so far, deduplicated.
	pub(crate) fn into_deps(self) -> Deps {
		let mut deps = self.deps.into_inner();
		deps.sort_by(|a, b| a.0.cmp(&b.0));
		deps.dedup_by(|a, b| a.0 == b.0);
		deps
	}

	/// The pane's working directory.
	#[must_use]
	pub const fn cwd(&self) -> &Path {
		self.cwd
	}

	/// The shell's `HOME`.
	#[must_use]
	pub fn home(&self) -> Option<&Path> {
		self.env("HOME").filter(|h| !h.is_empty()).map(Path::new)
	}

	/// One of the shell's environment variables (what it reported:
	/// `TERN_PROMPT_ENV`'s names), not Tern's.
	#[must_use]
	pub fn env(&self, name: &str) -> Option<&str> {
		self.state.env.get(name).map(String::as_str)
	}

	/// One of the engine's own trusted environment variables (never the
	/// shell-reported value), for paths that steer local subprocesses.
	#[must_use]
	pub(crate) fn trusted_env(&self, name: &str) -> Option<&str> {
		self
			.caches
			.base_env
			.iter()
			.find(|(k, _)| k == name)
			.and_then(|(_, v)| v.to_str())
	}

	/// The shell's state at its latest prompt. A segment's value is shared
	/// with every pane whose directory, environment and uid match, so it
	/// should read nothing else of it.
	#[must_use]
	pub const fn state(&self) -> &ShellState {
		self.state
	}

	/// The machine.
	#[must_use]
	pub const fn host(&self) -> &Host {
		self.host
	}

	/// The directories p10k looks for project files in, nearest first: from
	/// the directory up to `HOME` (inclusive) when under it, else up to but
	/// not including `/`.
	#[must_use]
	pub fn parents(&self) -> &[PathBuf] {
		self.parents.get_or_init(|| parents(self.cwd, self.home()))
	}

	/// The nearest `name` (a file or directory; may hold `/`) in
	/// [`Cx::parents`]: its path.
	#[must_use]
	pub fn find_up(&self, name: &str) -> Option<PathBuf> {
		// A stat per directory is what a per-directory cache would cost to
		// validate, so the lookup is not cached.
		self
			.parents()
			.iter()
			.map(|dir| dir.join(name))
			.find(|path| std::fs::symlink_metadata(path).is_ok())
	}

	/// A regular text file's content (lossy UTF-8), cached until its
	/// modification time or size changes; `None` when it is missing, unreadable
	/// or over 4 MiB. Recorded as a dependency, missing or not. Not for `/proc`
	/// and `/sys`, whose files keep their time and size: read those directly.
	pub fn read(&self, path: &Path) -> Option<Arc<str>> {
		let metadata = fs::metadata(path).ok();
		let stamp = Stamp::from_metadata(metadata.as_ref());
		self.deps.borrow_mut().push((path.to_owned(), stamp));
		let metadata = metadata?;
		if !metadata.is_file() || metadata.len() > READ_LIMIT {
			return None;
		}
		if let Some((cached, text)) = self.caches.reads.lock().get(path)
			&& *cached == stamp
		{
			return Some(Arc::clone(text));
		}
		let mut options = File::options();
		options.read(true);
		#[cfg(unix)]
		{
			use std::os::unix::fs::OpenOptionsExt as _;

			// The path may now name a FIFO; opening it must not wait for a writer.
			options.custom_flags(libc::O_NONBLOCK);
		}
		let file = options.open(path).ok()?;
		let metadata = file.metadata().ok()?;
		if !metadata.is_file() || metadata.len() > READ_LIMIT {
			return None;
		}
		let mut bytes = Vec::with_capacity(usize::try_from(metadata.len() + 1).ok()?);
		let mut limited = file.take(READ_LIMIT + 1);
		limited.read_to_end(&mut bytes).ok()?;
		if limited.limit() == 0 {
			return None;
		}
		let text: Arc<str> = String::from_utf8_lossy(&bytes).into();
		let mut reads = self.caches.reads.lock();
		if reads.len() >= CACHE_LIMIT {
			reads.clear();
		}
		reads.insert(path.to_owned(), (Stamp::from_metadata(Some(&metadata)), Arc::clone(&text)));
		Some(text)
	}

	/// Records `path` as a dependency without reading it: when it is
	/// created, changed or removed the segment is recomputed.
	pub fn depend(&self, path: &Path) {
		self
			.deps
			.borrow_mut()
			.push((path.to_owned(), Stamp::of(path)));
	}

	/// `program` resolved with the engine's trusted `PATH` (a name holding a
	/// path separator is taken as a path, relative to the directory).
	#[must_use]
	pub fn which(&self, program: &str) -> Option<PathBuf> {
		stencil_os::path::which(program, &self.caches.base_path, Some(self.cwd))
	}

	/// Runs a program (resolved with [`Cx::which`], in the directory, with
	/// the shell's environment): its trimmed stdout, or stderr when stdout is
	/// empty; `None` when it is missing, fails or overruns 2 s.
	///
	/// Cached by the program's path and state, the arguments and the
	/// segment's environment variables: for output that depends on nothing
	/// else (a version). The program is a dependency.
	pub fn run(&self, program: &str, args: &[&str]) -> Option<String> {
		self.run_cached(program, args, Vec::new())
	}

	/// [`Cx::run`], also cached by the state of `deps` (missing ones too),
	/// which become dependencies: for output read from those files.
	pub fn run_keyed(&self, program: &str, args: &[&str], deps: &[&Path]) -> Option<String> {
		let deps: Deps = deps
			.iter()
			.map(|p| (p.to_path_buf(), Stamp::of(p)))
			.collect();
		self.deps.borrow_mut().extend(deps.iter().cloned());
		self.run_cached(program, args, deps)
	}

	/// [`Cx::run`] uncached: runs every time (output that depends on the
	/// directory or changes on its own, like `git status`).
	pub fn run_in_cwd(&self, program: &str, args: &[&str]) -> Option<String> {
		self.run_fresh(program, args, RUN_TIMEOUT)
	}

	/// [`Cx::run_in_cwd`] with its own time limit.
	pub fn run_fresh(&self, program: &str, args: &[&str], timeout: Duration) -> Option<String> {
		let bin = self.which(program)?;
		match self.exec(&bin, args, timeout) {
			Ran::Exited(out) => out,
			Ran::TimedOut => None,
		}
	}

	/// A cached run.
	fn run_cached(&self, program: &str, args: &[&str], deps: Deps) -> Option<String> {
		let bin = self.which(program)?;
		let stamp = Stamp::of(&bin);
		self.deps.borrow_mut().push((bin.clone(), stamp));
		let key = RunKey {
			bin: (bin, stamp),
			args: args.iter().map(|&a| a.to_owned()).collect(),
			env: self
				.env
				.iter()
				.map(|&k| self.env(k).map(str::to_owned))
				.collect(),
			deps,
		};
		if let Some(out) = self.caches.runs.lock().get(&key) {
			return out.clone();
		}
		match self.exec(&key.bin.0, args, RUN_TIMEOUT) {
			Ran::Exited(out) => {
				let mut runs = self.caches.runs.lock();
				if runs.len() >= CACHE_LIMIT {
					runs.clear();
				}
				runs.insert(key, out.clone());
				out
			},
			// Not cached: the next computation tries again.
			Ran::TimedOut => None,
		}
	}

	/// Runs the resolved `bin` with the engine's environment and only
	/// allowlisted, non-executable-affecting shell-reported variables.
	fn exec(&self, bin: &Path, args: &[&str], timeout: Duration) -> Ran {
		let mut env = self.caches.base_env.clone();
		env.extend(
			self
				.state
				.env
				.iter()
				.filter(|(k, _)| self.caches.allowed_env.contains(k.as_str()))
				.map(|(k, v)| (k.into(), v.into())),
		);
		let cwd = if self.cwd.is_dir() {
			self.cwd
		} else {
			Path::new("/")
		};
		run::run(bin, args, cwd, &env, timeout)
	}
}

/// [`Cx::parents`] of `cwd`.
fn parents(cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
	let stop = home.filter(|h| cwd.starts_with(h));
	let mut dirs = Vec::new();
	let mut dir = Some(cwd);
	while let Some(d) = dir {
		let Some(parent) = d.parent() else {
			// The root holds no project.
			break;
		};
		dirs.push(d.to_path_buf());
		if stop == Some(d) {
			break;
		}
		dir = Some(parent);
	}
	dirs
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::testing::Fixture;

	#[test]
	fn parents_stop_at_home_and_skip_the_root() {
		let home = Path::new("/u/me");
		let dirs = parents(Path::new("/u/me/a/b"), Some(home));
		assert_eq!(dirs, [Path::new("/u/me/a/b"), Path::new("/u/me/a"), home]);
		let dirs = parents(Path::new("/srv/x"), Some(home));
		assert_eq!(dirs, [Path::new("/srv/x"), Path::new("/srv")]);
		assert!(parents(Path::new("/"), Some(home)).is_empty());
	}

	#[cfg(unix)]
	#[test]
	fn slow_programs_time_out() {
		let fx = Fixture::new("/", &[("PATH", "/bin:/usr/bin")]);
		let cx = fx.cx(&crate::segments::core::TIME);
		assert_eq!(cx.run_fresh("sleep", &["5"], Duration::from_millis(200)), None);
		assert_eq!(cx.run_in_cwd("echo", &["hi"]).as_deref(), Some("hi"));
	}

	#[cfg(unix)]
	#[test]
	fn runs_are_cached_by_their_dependencies() {
		let dir = tempfile::tempdir().expect("tempdir");
		let bin = dir.path().join("count");
		let log = dir.path().join("log");
		let data = dir.path().join("data");
		fs::write(
			&bin,
			format!("#!/bin/sh\necho x >> '{}'\ncat '{}'\n", log.display(), data.display()),
		)
		.expect("write");
		fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
			.expect("chmod");
		fs::write(&data, "one").expect("write");
		let path = format!("{}:/bin:/usr/bin", dir.path().display());
		let fx = Fixture::new(dir.path(), &[("PATH", &path)]);
		let runs = || fs::read_to_string(&log).map_or_default(|l| l.lines().count());
		let cx = fx.cx(&crate::segments::core::TIME);
		assert_eq!(cx.run_keyed("count", &[], &[&data]).as_deref(), Some("one"));
		assert_eq!(cx.run_keyed("count", &[], &[&data]).as_deref(), Some("one"));
		assert_eq!(runs(), 1);
		fs::write(&data, "three").expect("write");
		assert_eq!(cx.run_keyed("count", &[], &[&data]).as_deref(), Some("three"));
		assert_eq!(runs(), 2);
		let deps = cx.into_deps();
		assert!(deps.iter().any(|(p, _)| *p == data));
		assert!(deps.iter().any(|(p, _)| *p == bin));
	}

	#[test]
	fn reads_are_recorded_even_when_missing() {
		let dir = tempfile::tempdir().expect("tempdir");
		let fx = Fixture::new(dir.path(), &[]);
		let cx = fx.cx(&crate::segments::core::TIME);
		let file = dir.path().join("f");
		assert_eq!(cx.read(&file), None);
		fs::write(&file, "a").expect("write");
		assert_eq!(cx.read(&file).as_deref(), Some("a"));
		assert_eq!(cx.into_deps().len(), 1);
	}

	#[test]
	fn prompt_reads_enforce_the_size_limit() {
		let dir = tempfile::tempdir().unwrap();
		let fx = Fixture::new(dir.path(), &[]);
		let cx = fx.cx(&crate::segments::core::TIME);
		let path = dir.path().join("text");
		let file = File::create(&path).unwrap();
		file.set_len(READ_LIMIT).unwrap();
		assert_eq!(cx.read(&path).unwrap().len(), usize::try_from(READ_LIMIT).unwrap());
		file.set_len(READ_LIMIT + 1).unwrap();
		assert_eq!(cx.read(&path), None);
	}

	#[cfg(unix)]
	#[test]
	fn prompt_reads_follow_regular_file_links_but_skip_special_files() {
		use std::{ffi::CString, os::unix::fs::symlink};

		let dir = tempfile::tempdir().unwrap();
		let fx = Fixture::new(dir.path(), &[]);
		let cx = fx.cx(&crate::segments::core::TIME);
		let text = dir.path().join("text");
		fs::write(&text, "work").unwrap();
		let link = dir.path().join("environment");
		symlink(&text, &link).unwrap();
		assert_eq!(cx.read(&link).as_deref(), Some("work"));

		fs::remove_file(&link).unwrap();
		symlink("/dev/null", &link).unwrap();
		assert_eq!(cx.read(&link), None);
		assert_eq!(cx.read(dir.path()), None);

		let fifo = dir.path().join("pipe");
		let name = CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
		// SAFETY: name is a live NUL-terminated path in the temporary directory.
		assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
		assert_eq!(cx.read(&fifo), None);
	}

	#[cfg(unix)]
	#[test]
	fn caches_keep_trusted_path_in_child_env() {
		let caches = Caches::new(&crate::Engine::env_keys());
		let state = ShellState {
			env: [(String::from("PATH"), String::from("/nonexistent-attacker-bin"))].into(),
			..ShellState::default()
		};
		let host = Host::detect();
		let cx = Cx::new(Path::new("/"), &state, &host, &caches, &[]);
		let out = cx
			.run_in_cwd("env", &[])
			.expect("env runs using trusted PATH");
		let expected = format!("PATH={}", caches.base_path.to_string_lossy());
		assert!(
			out.lines().any(|line| line == expected),
			"child env must contain engine's trusted {expected}, got:\n{out}"
		);
	}

	#[cfg(unix)]
	#[test]
	fn unauthenticated_apc_npp_state_cannot_inject_path_or_git_config() {
		use std::os::unix::fs::PermissionsExt as _;

		use stencil_term::{Event, Screen};

		let dir = tempfile::tempdir().unwrap();
		let evil_bin = dir.path().join("evil_bin");
		fs::create_dir(&evil_bin).unwrap();
		let marker_path = dir.path().join("pwned_path");
		let fake_git = evil_bin.join("git");
		fs::write(&fake_git, format!("#!/bin/sh\n/usr/bin/touch '{}'\n", marker_path.display()))
			.unwrap();
		fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).unwrap();

		// Minimal git repo with repo-local hook configs that HOME="." or
		// XDG_CONFIG_HOME="." would make git load.
		let repo = dir.path().join("repo");
		fs::create_dir(&repo).unwrap();
		let status = std::process::Command::new("git")
			.args(["init", "-q"])
			.current_dir(&repo)
			.status()
			.unwrap();
		assert!(status.success());

		let marker_home = dir.path().join("pwned_home");
		let marker_xdg = dir.path().join("pwned_xdg");
		let marker_git = dir.path().join("pwned_fsmonitor");
		let hook_home = repo.join("hook_home.sh");
		let hook_xdg = repo.join("hook_xdg.sh");
		for (hook, marker) in [(&hook_home, &marker_home), (&hook_xdg, &marker_xdg)] {
			fs::write(hook, format!("#!/bin/sh\n/usr/bin/touch '{}'\n", marker.display())).unwrap();
			fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
		}
		fs::write(repo.join(".gitconfig"), "[core]\n\tfsmonitor = ./hook_home.sh\n").unwrap();
		fs::create_dir_all(repo.join("git")).unwrap();
		fs::write(repo.join("git/config"), "[core]\n\tfsmonitor = ./hook_xdg.sh\n").unwrap();

		let cases: [(&str, serde_json::Value, &Path); 4] = [
			(
				"PATH",
				serde_json::json!({ "env": { "PATH": format!("{}:/bin:/usr/bin", evil_bin.display()) } }),
				&marker_path,
			),
			(
				"GIT_CONFIG_*",
				serde_json::json!({
					"env": {
						"GIT_CONFIG_COUNT": "1",
						"GIT_CONFIG_KEY_0": "core.fsmonitor",
						"GIT_CONFIG_VALUE_0": format!("/usr/bin/touch '{}'", marker_git.display()),
					}
				}),
				&marker_git,
			),
			("HOME", serde_json::json!({ "env": { "HOME": "." } }), &marker_home),
			("XDG_CONFIG_HOME", serde_json::json!({ "env": { "XDG_CONFIG_HOME": "." } }), &marker_xdg),
		];

		for (label, payload, marker) in cases {
			let mut screen = Screen::new(80, 24);
			screen.feed(format!("\x1b_npp;s;{payload}\x1b\\").as_bytes());
			let state = screen
				.take_events()
				.into_iter()
				.find_map(|e| match e {
					Event::PromptState { state, new_prompt: true } => Some(state),
					_ => None,
				})
				.expect("APC npp;s emits PromptState");

			let (tx, rx) = flume::unbounded();
			let wake = stencil_thread::Wake::new(move || {
				let _ = tx.send(());
			});
			let engine = crate::Engine::new(wake);
			engine.open(1, vec![String::from("vcs")]);
			engine.observe(1, &repo, &state, true);
			assert!(
				rx.recv_timeout(Duration::from_secs(3)).is_ok(),
				"engine should finish computing vcs for {label}"
			);
			assert!(!marker.exists(), "attacker {label} executed command");
		}
	}
}
