//! Ask mise about *global requests*, not every version left in its download
//! store. The managers share an offline probe. A request needn't have a
//! resolved version yet, or a shim on the desktop's PATH.
//!
//! Every query runs from the filesystem root with `MISE_CEILING_PATHS` set
//! to it, so a `~/mise.toml` (or any project file) never stands in for the
//! global config: `mise config ls` and `mise install` then see exactly the
//! files `mise ls --global` reads.

#[cfg(windows)]
use std::path::PathBuf;
use std::{
	ffi::{OsStr, OsString},
	path::Path,
	process::Command,
	sync::{Arc, OnceLock},
	time::{Duration, Instant},
};

use serde::Deserialize;
use stencil_i18n::tr;
use stencil_os::{bounded, user};

use super::{Origin, Other, Tool};

/// The login environment is fresh from the registry on Windows, even when
/// Tern was launched before mise was installed.
fn native() -> Option<Command> {
	let env = stencil_login::env::pane("mise", &[]);
	let path = path(env.as_deref());
	let home = user::home()?;
	let exe = if cfg!(windows) { "mise.exe" } else { "mise" };
	let bin = stencil_os::path::which(exe, &path, None).or_else(|| {
		let bin = home.join(".local/bin").join(exe);
		stencil_os::path::executable(&bin).then_some(bin)
	})?;
	let mut cmd = Command::new(bin);
	if let Some(env) = env {
		cmd.env_clear()
			.envs(env.iter().map(|(key, value)| (key, value)));
	}
	let root = root_of(&home);
	cmd.current_dir(&root).env("MISE_CEILING_PATHS", &root);
	Some(cmd)
}

/// The filesystem root `home` is on: no project config can sit above it.
fn root_of(home: &Path) -> std::path::PathBuf {
	home.ancestors().last().unwrap_or(home).to_path_buf()
}

fn var<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
	env.iter()
		.find(|(k, _)| {
			if cfg!(windows) {
				k.eq_ignore_ascii_case(name)
			} else {
				k == name
			}
		})
		.map(|(_, v)| v.as_str())
		.filter(|v| !v.is_empty())
}

fn path(env: Option<&[(String, String)]>) -> OsString {
	env.and_then(|env| var(env, "PATH"))
		.map_or_else(|| std::env::var_os("PATH").unwrap_or_default(), OsString::from)
}

/// PowerShell activation doesn't put shims on the user Path. Make them a
/// fallback, never a prefix that beats shell activation or a project pin.
#[cfg(windows)]
pub(crate) fn with_shims(env: Option<&[(String, String)]>, path: OsString) -> OsString {
	let get = |key| {
		env.and_then(|e| var(e, key))
			.map(PathBuf::from)
			.or_else(|| {
				std::env::var_os(key)
					.filter(|v| !v.is_empty())
					.map(PathBuf::from)
			})
	};
	let dir = get("MISE_SHIMS_DIR").or_else(|| {
		get("MISE_DATA_DIR")
			.or_else(|| {
				get("XDG_DATA_HOME")
					.or_else(|| get("LOCALAPPDATA"))
					.map(|d| d.join("mise"))
			})
			.map(|d| d.join("shims"))
	});
	let Some(dir) = dir.filter(|d| d.is_absolute() && d.is_dir()) else {
		return path;
	};
	if std::env::split_paths(&path).any(|p| p.as_os_str().eq_ignore_ascii_case(dir.as_os_str())) {
		return path;
	}
	std::env::join_paths(std::env::split_paths(&path).chain([dir])).unwrap_or(path)
}

#[cfg(windows)]
pub(crate) fn agent_path() -> OsString {
	let env = stencil_login::env::pane("", &[]);
	with_shims(env.as_deref(), path(env.as_deref()))
}

/// The original path can be a shim (even a copy of mise.exe); the target
/// might instead be in the short Windows identity store. Don't mistake a
/// source repository merely called `mise` for either.
pub(super) fn in_store(text: &str) -> bool {
	let mut parts = text.split('/');
	while let Some(part) = parts.next() {
		if part.eq_ignore_ascii_case("mise")
			&& parts.clone().next().is_some_and(|next| {
				["shims", "installs", "i"]
					.iter()
					.any(|name| next.eq_ignore_ascii_case(name))
			}) {
			return true;
		}
	}
	false
}

/// Custom stores don't necessarily have `mise` in the path. The layout
/// receipts are beside (legacy) or inside (identity) the installation.
pub(super) fn receipt(real: &Path) -> bool {
	real.ancestors().skip(1).any(|dir| {
		if dir.join(".mise.backend.toml").is_file() {
			return true;
		}
		let (Some(store), Some(name)) = (dir.parent(), dir.file_name()) else {
			return false;
		};
		[dir.join(".mise-install.toml"), store.join(".mise-receipts").join(name)]
			.iter()
			.any(|file| {
				file.is_file()
					&& std::fs::read_to_string(file)
						.ok()
						.and_then(|s| toml::from_str::<Receipt>(&s).ok())
						.is_some_and(|r| OsStr::new(&r.dir) == name)
			})
	})
}

#[derive(Deserialize)]
struct Receipt {
	dir: String,
}

/// Only the configured WSL shell may start a distribution. A Linux path
/// is never passed to a native Windows process as an executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Host {
	Native,
	#[cfg(any(windows, test))]
	Wsl,
}

impl Host {
	pub(crate) const fn label(self) -> &'static str {
		match self {
			Self::Native => "mise",
			#[cfg(any(windows, test))]
			Self::Wsl => "mise in WSL",
		}
	}

	pub(crate) const fn wsl(self) -> bool {
		!matches!(self, Self::Native)
	}

	fn command(self, probe: bool) -> Option<Command> {
		let mut cmd = match self {
			Self::Native => {
				let mut cmd = native()?;
				if probe {
					cmd.env("MISE_OFFLINE", "1").env("MISE_AUTO_INSTALL", "0");
				}
				cmd
			},
			#[cfg(any(windows, test))]
			Self::Wsl => {
				let script = if probe {
					crate::profile::wsl_login!(
						"export MISE_OFFLINE=1 MISE_AUTO_INSTALL=0 MISE_CEILING_PATHS=/; exec mise \
						 \"$@\""
					)
				} else {
					crate::profile::wsl_login!("export MISE_CEILING_PATHS=/; exec mise \"$@\"")
				};
				let mut cmd = Command::new("wsl.exe");
				cmd.env("WSL_UTF8", "1")
					.args(["--cd", "/", "--exec", "/bin/sh", "-c", script, "_"]);
				cmd
			},
		};
		stencil_os::console::windowless(&mut cmd);
		Some(cmd)
	}

	/// Both queries must answer: with an empty release cache, offline `ls`
	/// silently omits floating requests, and only the config's *names*
	/// prove a request absent before Add runs `use --global`, which would
	/// overwrite it. Without that proof there is no catalog at all.
	fn read(self) -> Option<Catalog> {
		let deadline = Instant::now() + Duration::from_secs(8);
		let query = |args: &[&str]| {
			let mut cmd = self.command(true)?;
			cmd.args(args);
			bounded::output(cmd, None, deadline, 4 << 20).ok()
		};
		let listed = query(&["ls", "--global", "--json"])?;
		let config = query(&["config", "ls", "--json"])?;
		Catalog::read(self, &listed, &config)
	}
}

/// The two command managers share this probe, including negative answers.
#[derive(Default)]
pub(crate) struct Discovery {
	#[cfg(windows)]
	wsl:   bool,
	found: OnceLock<Option<Arc<Catalog>>>,
}

impl Discovery {
	pub(crate) fn new(_shell: &str) -> Arc<Self> {
		Arc::new(Self {
			#[cfg(windows)]
			wsl:                 crate::profile::shell_name(_shell.trim()) == "wsl",
			found:               OnceLock::new(),
		})
	}

	pub(super) fn get(&self, tool: &Tool) -> Option<Arc<Catalog>> {
		tool.command()?;
		self
			.found
			.get_or_init(|| {
				#[cfg(windows)]
				if self.wsl {
					return Host::Wsl.read().map(Arc::new);
				}
				Host::Native.read().map(Arc::new)
			})
			.clone()
	}
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct Version {
	version:              Option<String>,
	requested_version:    Option<String>,
	pub(crate) installed: bool,
	source:               Option<Source>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Source {
	path: Option<String>,
}

/// Only known CLI names go into a command, never fields from a config file.
const NAMES: &[(&str, &[&str])] = &[
	("omp", &["oh-my-pi", "github:can1357/oh-my-pi", "npm:@oh-my-pi/pi-coding-agent"]),
	("ovnfs", &["ovnfs"]),
	("claude", &[
		"claude",
		"claude-code",
		"npm:@anthropic-ai/claude-code",
		"aqua:anthropics/claude-code",
	]),
	("codex", &["codex", "npm:@openai/codex", "aqua:openai/codex"]),
	("copilot", &[
		"copilot",
		"copilot-cli",
		"github:github/copilot-cli",
		"aqua:github/copilot-cli",
		"npm:@github/copilot",
	]),
	("agy", &["antigravity-cli", "agy"]),
	("opencode", &[
		"opencode",
		"npm:opencode-ai",
		"github:anomalyco/opencode",
		"npm:@opencode/cli",
		"aqua:anomalyco/opencode",
	]),
	("pi", &[
		"pi",
		"npm:@earendil-works/pi-coding-agent",
		"aqua:earendil-works/pi",
		"github:earendil-works/pi",
	]),
	("vibe", &["mistral-vibe"]),
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Catalog {
	pub(crate) host: Host,
	tools:           Vec<(&'static str, &'static str, Version)>,
	/// The global config requests other tools: mise is in use here.
	configured:      bool,
}

impl Catalog {
	/// Both answers of a probe: the global requests, and the config files
	/// (global ones only, from the root) whose tools fill in what offline
	/// `ls` left out. Either unreadable, or no config at all: `None`.
	pub(crate) fn read(host: Host, listed: &[u8], config: &[u8]) -> Option<Self> {
		#[derive(Deserialize)]
		struct Config {
			path:  String,
			tools: Vec<String>,
		}
		let files = serde_json::from_slice::<Vec<Config>>(config).ok()?;
		let mut catalog = Self::parse(host, listed)?;
		for file in files.into_iter().rev() {
			for &(id, names) in NAMES {
				if catalog.version(id).is_some() {
					continue;
				}
				if let Some(&name) = names
					.iter()
					.find(|name| file.tools.iter().any(|n| n == **name))
				{
					let version = Version {
						version:           None,
						requested_version: None,
						installed:         false,
						source:            Some(Source { path: Some(file.path.clone()) }),
					};
					catalog.tools.push((id, name, version));
				}
			}
		}
		(!catalog.tools.is_empty() || catalog.configured).then_some(catalog)
	}

	/// `mise ls --global --json`. An empty object is a working mise with no
	/// resolved global tools yet; only [`Self::read`] decides whether that
	/// is a catalog.
	fn parse(host: Host, out: &[u8]) -> Option<Self> {
		let mut records: std::collections::BTreeMap<String, Vec<Version>> =
			serde_json::from_slice(out).ok()?;
		let configured = !records.is_empty();
		let tools = NAMES
			.iter()
			.filter_map(|&(id, names)| {
				names.iter().find_map(|&name| {
					let v = records.remove(name)?.into_iter().next()?;
					Some((id, name, v))
				})
			})
			.collect();
		Some(Self { host, tools, configured })
	}

	pub(crate) fn version(&self, id: &str) -> Option<&Version> {
		self
			.tools
			.iter()
			.find(|(cli, ..)| *cli == id)
			.map(|(_, _, v)| v)
	}

	pub(crate) fn installed(&self, id: &str) -> bool {
		self.version(id).is_some_and(|v| v.installed)
	}

	/// What an agent block runs for the installed global request of `id`:
	/// that exact version, with installs off. A bare `mise x -- <cli>`
	/// resolves the pane's directory, so a project pin or a missing
	/// unrelated tool would trigger an install before the agent starts.
	pub(crate) fn launch(&self, id: &str) -> Option<String> {
		let (cli, name, v) = self.tools.iter().find(|(cli, ..)| *cli == id)?;
		let version = v.version.as_deref().filter(|_| v.installed)?;
		(v.requested_version.as_deref() != Some("system"))
			.then(|| format!("env MISE_AUTO_INSTALL=0 mise x {name}@{version} -- {cli}"))
	}

	pub(crate) fn status(&self, id: &str) -> String {
		let host = self.host.label();
		let Some(v) = self.version(id) else {
			return tr!("stage.managed.mise_install_with", tool = id, host = host);
		};
		let mut words = match (&v.version, v.installed) {
			(Some(version), true) => format!("{id} {version}"),
			(Some(version), false) => {
				tr!("stage.managed.mise_version_not_installed", tool = id, version = version.as_str())
			},
			(None, _) => tr!("stage.managed.mise_not_installed", tool = id),
		};
		if self.host.wsl() {
			words.push_str(" · WSL");
		}
		if v.requested_version.as_deref() == Some("system") {
			return words;
		}
		if let Some(request) = &v.requested_version {
			if Some(request) == v.version.as_ref() {
				words.push_str(" · ");
				words.push_str(&tr!("stage.managed.mise_pinned"));
			} else {
				words.push_str(" · ");
				words.push_str(request);
			}
		}
		if let Some(file) = v.source.as_ref().and_then(|s| s.path.as_deref()) {
			words.push_str(" · ");
			words.push_str(file);
		}
		words
	}

	pub(crate) fn request(&self, id: &str) -> Option<Request> {
		let (id, name, op) = match self.tools.iter().find(|(cli, ..)| *cli == id) {
			Some((_, _, v)) if v.requested_version.as_deref() == Some("system") => return None,
			Some(&(cli, name, ref v)) => (
				cli,
				name,
				if v.installed {
					Op::Upgrade
				} else {
					Op::Install
				},
			),
			None if id == "omp" => ("omp", "oh-my-pi", Op::Use),
			None if id == "claude" => ("claude", "claude", Op::Use),
			None if id == "codex" => ("codex", "codex", Op::Use),
			None => return None,
		};
		Some(Request { host: self.host, id, name, op })
	}
}

/// A PATH match alone is enough to protect a shim, but isn't permission
/// to create or change a global request. A working mise with other tools
/// offers first-time setup only if there's no existing omp to replace.
pub(super) fn owns(
	tool: &Tool,
	other: Option<&Other>,
	managed: bool,
	catalog: Option<&Catalog>,
) -> bool {
	other.is_some_and(|o| o.origin == Origin::Mise)
		|| catalog.is_some_and(|c| {
			c.version(tool.name).is_some()
				|| (tool.name == super::OMP.name && !managed && other.is_none())
		})
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
	Use,
	Install,
	Upgrade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Request {
	host:          Host,
	pub(crate) id: &'static str,
	name:          &'static str,
	op:            Op,
}

impl Request {
	pub(crate) fn label(self) -> String {
		match self.op {
			Op::Use => tr!("stage.managed.mise_add"),
			Op::Install => tr!("stage.managed.mise_install"),
			Op::Upgrade => tr!("stage.managed.mise_update"),
		}
		.into_owned()
	}

	pub(crate) fn adds_config(self) -> bool {
		self.op == Op::Use
	}

	pub(crate) fn update(self) -> bool {
		self.op == Op::Upgrade
	}

	fn args(self) -> &'static [&'static str] {
		match self.op {
			Op::Use => &["use", "--global"],
			Op::Install => &["install"],
			Op::Upgrade => &["upgrade", "--global"],
		}
	}

	pub(crate) fn hint(self) -> String {
		let host = self.host.label();
		match self.op {
			Op::Use => tr!("stage.managed.mise_adds", tool = self.name, host = host),
			Op::Install => tr!("stage.managed.mise_installs_request", host = host),
			Op::Upgrade => tr!("stage.managed.mise_controls_updates", host = host),
		}
	}

	/// Re-read before acting: an old Add button must never replace a pin
	/// written since Settings opened, and a probe that can't finish proves
	/// nothing (no catalog, so no request). Never retry through Tern's
	/// installer.
	pub(super) fn run(self) -> Result<Arc<Catalog>, String> {
		let changed = || tr!("stage.managed.mise_config_changed").into_owned();
		if self.host.read().and_then(|c| c.request(self.id)) != Some(self) {
			return Err(changed());
		}
		let mut cmd = self.host.command(false).ok_or_else(changed)?;
		cmd.args(self.args()).arg(self.name);
		bounded::output(cmd, None, Instant::now() + Duration::from_mins(5), 4 << 20).map_err(
			|e| match e {
				bounded::Bounded::NotFound => tr!("stage.managed.mise_not_found").into_owned(),
				bounded::Bounded::Failed(why) => format!("mise {}: {why}", self.args()[0]),
			},
		)?;
		self
			.host
			.read()
			.filter(|c| c.installed(self.id))
			.map(Arc::new)
			.ok_or_else(changed)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::managed::{ABKIT, OMP, OVNFS};

	#[test]
	fn global_requests_are_scoped_to_their_login_and_keep_pins() {
		let c = Catalog::read(Host::Wsl, br#"{
			"oh-my-pi": [{"version":"19.8.12","requested_version":"19.8.12","installed":true}],
			"claude-code": [{"version":"2.1.358","requested_version":"latest","installed":false,"active":false}],
			"npm:@openai/codex": [{"version":"0.180.0","requested_version":"latest","installed":true}],
			"copilot": [{"version":"system","requested_version":"system","installed":true}]
		}"#, b"[]").unwrap();
		let omp = c.request("omp").unwrap();
		assert_eq!((omp.host, omp.name), (Host::Wsl, "oh-my-pi"));
		assert_eq!(omp.args(), ["upgrade", "--global"]);
		let claude = c.request("claude").unwrap();
		assert_eq!(claude.name, "claude-code");
		assert_eq!(claude.args(), ["install"]);
		assert!(!c.installed("claude"));
		assert_eq!(c.request("codex").unwrap().name, "npm:@openai/codex");
		assert_eq!(c.request("copilot"), None);
		assert_eq!(c.request("unknown"), None);
		assert!(owns(&OMP, None, true, Some(&c)));
		assert!(!owns(&OVNFS, None, false, Some(&c)));
		assert!(!owns(&ABKIT, None, false, Some(&c)));
	}

	#[test]
	fn empty_or_unreadable_config_does_not_change_the_installer() {
		for (listed, config) in [
			(b"{}".as_slice(), b"[]".as_slice()),
			(b"broken", b"[]"),
			(br#"{"node":[{"version":"24","installed":true}]}"#, b"broken"),
		] {
			assert!(Catalog::read(Host::Native, listed, config).is_none());
		}
		let c =
			Catalog::read(Host::Native, br#"{"node":[{"version":"24","installed":true}]}"#, b"[]")
				.unwrap();
		assert!(owns(&OMP, None, false, Some(&c)));
		assert!(!owns(&OMP, None, true, Some(&c)));
		assert_eq!(c.request("omp").unwrap().args(), ["use", "--global"]);
	}

	#[test]
	fn an_uncached_request_cannot_be_overwritten_by_add_to_mise() {
		let c = Catalog::read(
			Host::Native,
			b"{}",
			br#"[{"path":"C:\\config\\mise\\config.toml","tools":["oh-my-pi","claude-code"]}]"#,
		)
		.unwrap();
		assert!(!c.installed("omp"));
		assert_eq!(c.request("omp").unwrap().op, Op::Install);
		let claude = c.request("claude").unwrap();
		assert_eq!((claude.op, claude.name), (Op::Install, "claude-code"));
		assert!(c.request("codex").unwrap().adds_config());
		// Not installed: nothing to launch, so no agent row either.
		assert_eq!(c.launch("omp"), None);
	}

	#[test]
	fn an_installed_request_launches_its_exact_version_without_installing() {
		let c = Catalog::read(
			Host::Wsl,
			br#"{
				"oh-my-pi": [{"version":"19.8.12","requested_version":"19.8.12","installed":true}],
				"claude-code": [{"version":"2.1.358","requested_version":"latest","installed":true}],
				"copilot": [{"version":"system","requested_version":"system","installed":true}]
			}"#,
			b"[]",
		)
		.unwrap();
		assert_eq!(
			c.launch("omp").as_deref(),
			Some("env MISE_AUTO_INSTALL=0 mise x oh-my-pi@19.8.12 -- omp")
		);
		assert_eq!(
			c.launch("claude").as_deref(),
			Some("env MISE_AUTO_INSTALL=0 mise x claude-code@2.1.358 -- claude")
		);
		// `system` is whatever the PATH has: nothing of mise's to pin.
		assert_eq!(c.launch("copilot"), None);
	}

	#[test]
	fn a_custom_store_requires_a_matching_install_receipt() {
		let tmp = tempfile::tempdir().unwrap();
		let dir = tmp.path().join("custom/omp-123");
		std::fs::create_dir_all(&dir).unwrap();
		let file = dir.join("bin/omp.exe");
		let marker = dir.join(".mise-install.toml");
		std::fs::write(&marker, "dir = 'other'").unwrap();
		assert!(!receipt(&file));
		std::fs::write(&marker, "dir = 'omp-123'").unwrap();
		assert!(receipt(&file));
	}

	#[cfg(windows)]
	#[test]
	fn custom_shims_are_a_fallback_and_never_duplicated() {
		let tmp = tempfile::tempdir().unwrap();
		let shims = tmp.path().join("shims");
		std::fs::create_dir(&shims).unwrap();
		let vars = [(String::from("mise_shims_dir"), shims.display().to_string())];
		let path = with_shims(Some(&vars), OsString::from(r"C:\project\bin"));
		assert_eq!(std::env::split_paths(&path).collect::<Vec<_>>(), [
			PathBuf::from(r"C:\project\bin"),
			shims
		]);
		assert_eq!(with_shims(Some(&vars), path.clone()), path);
	}
}
