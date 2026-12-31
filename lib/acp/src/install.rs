//! Installing the built-in agents' npm adapters under Tern's agents
//! directory.
//!
//! Each adapter gets `agents/<id>/`: its `node_modules` (pnpm's in one of
//! [`PNPM_ROOTS`]), and `installed.json` recording what is there.

use std::{
	collections::VecDeque,
	ffi::OsStr,
	fs::{self, File},
	io,
	path::{Path, PathBuf},
	process::{Command, ExitStatus, Stdio},
};

use serde::{Deserialize, Serialize};
use stencil_os::path::which;
use stencil_thread::Qos;
use tokio::io::AsyncRead;

use crate::{
	Dirs,
	catalog::{Agent, Launch},
	registry,
};

/// What `agents/<id>/installed.json` records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
	/// The installed version.
	pub version: String,
	/// What runs an npm adapter: `node` or `bun`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub runner:  Option<String>,
	/// An npm adapter's bin, relative to `agents/<id>`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub bin:     Option<String>,
}

/// A package manager that can install adapters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
	/// npm; `node` runs what it installs.
	Npm,
	/// pnpm; `node` runs what it installs.
	Pnpm,
	/// Bun, which also runs what it installs.
	Bun,
}

impl PackageManager {
	/// The order they are tried in when the user chose none.
	const AUTOMATIC: [Self; 3] = [Self::Npm, Self::Bun, Self::Pnpm];

	/// Its program.
	const fn program(self) -> &'static str {
		match self {
			Self::Npm => "npm",
			Self::Pnpm => "pnpm",
			Self::Bun => "bun",
		}
	}

	/// The program that runs the adapters it installs.
	const fn runner(self) -> &'static str {
		match self {
			Self::Npm | Self::Pnpm => "node",
			Self::Bun => "bun",
		}
	}

	/// Its program on `path`, when the runner is there too; else the name of
	/// the one missing.
	fn find(self, path: &OsStr) -> Result<PathBuf, &'static str> {
		let program = which(self.program(), path, None).ok_or(self.program())?;
		which(self.runner(), path, None).ok_or(self.runner())?;
		Ok(program)
	}
}

/// What an install is doing, for the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
	/// A step started ("Installing @scope/name@1.2.3").
	Step(String),
	/// A line the installer printed.
	Output(String),
}

/// Why an install failed.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
	/// No package manager was chosen and none is on `PATH` (npm and pnpm
	/// count only with node).
	#[error("{}", stencil_i18n::tr!("error.runner_needed", package = package.as_str()))]
	NoRunner {
		/// The npm package.
		package: String,
	},
	/// The chosen package manager, or the node that runs what it installs,
	/// isn't on `PATH`.
	#[error("{}", stencil_i18n::tr!("error.missing_program", program = *program))]
	Missing {
		/// The program not found.
		program: &'static str,
	},
	/// The package manager failed.
	#[error("{}", stencil_i18n::tr!("error.install_failed", status = status.to_string(), output = output.as_str()))]
	Failed {
		/// How it exited.
		status: ExitStatus,
		/// Its last output lines.
		output: String,
	},
	/// The agent has no adapter for Tern to install.
	#[error("{}", stencil_i18n::tr!("error.no_adapter", name = name.as_str()))]
	Unsupported {
		/// The agent's name.
		name: String,
	},
	/// A file operation failed.
	#[error("{0}")]
	Io(#[from] io::Error),
}

/// How many output lines an error keeps.
const TAIL: usize = 40;

/// Where pnpm installs, relative to `agents/<id>`: whichever the current
/// adapter isn't in. pnpm refuses a `node_modules` made by a pnpm with another
/// store version, and an update its policies reject (`minimumReleaseAge`) must
/// leave the current adapter working.
const PNPM_ROOTS: [&str; 2] = ["pnpm/a", "pnpm/b"];

/// Installs `agent`'s npm adapter at its target version with `manager`, or
/// without one with the first of npm, Bun and pnpm found.
///
/// Returns at once when `installed.json` already records that version,
/// whatever installed it. `path` is the `PATH` package managers are looked up
/// on and run under. Holds `agents/<id>/.lock` for the whole install, so
/// concurrent installs of one agent wait for each other.
///
/// # Errors
///
/// [`InstallError::Unsupported`] for an agent without an adapter; otherwise
/// a missing or failed package manager, or a file operation.
pub fn ensure(
	agent: &Agent,
	dirs: &Dirs,
	manager: Option<PackageManager>,
	path: &OsStr,
	progress: &mut dyn FnMut(Progress),
) -> Result<Installed, InstallError> {
	let Launch::Npm { package, version, .. } = &agent.launch else {
		return Err(InstallError::Unsupported { name: agent.name.clone() });
	};
	let _span = tracing::info_span!("acp_install", id = %agent.id, %version).entered();
	let dir = dirs.agents.join(&agent.id);
	fs::create_dir_all(&dir)?;
	let lock = File::options()
		.create(true)
		.truncate(false)
		.write(true)
		.open(dir.join(".lock"))?;
	lock.lock()?;
	let previous = installed(&agent.id, dirs);
	if let Some(previous) = &previous
		&& previous.version == *version
	{
		return Ok(previous.clone());
	}
	let (manager, program) = choose(manager, package, path)?;
	let root = match manager {
		PackageManager::Npm | PackageManager::Bun => "",
		PackageManager::Pnpm => {
			let root = PNPM_ROOTS[usize::from(previous.is_some_and(|p| p.is_in(PNPM_ROOTS[0])))];
			clear(&dir.join(root))?;
			fs::create_dir_all(dir.join(root))?;
			root
		},
	};
	let bin = add(manager, &program, package, version, &dir.join(root), path, progress)?;
	let done = Installed {
		version: version.clone(),
		runner:  Some(manager.runner().to_owned()),
		bin:     Some(if root.is_empty() {
			bin
		} else {
			format!("{root}/{bin}")
		}),
	};
	let json = serde_json::to_vec_pretty(&done).map_err(io::Error::other)?;
	registry::write_atomic(&dir.join("installed.json"), &json)?;
	for old in ["node_modules"].into_iter().chain(PNPM_ROOTS) {
		if !done.is_in(old)
			&& let Err(error) = clear(&dir.join(old))
		{
			tracing::warn!(old, %error, "cannot delete the previous adapter");
		}
	}
	tracing::info!(?manager, "agent installed");
	Ok(done)
}

impl Installed {
	/// Whether its bin is under `root`, a directory relative to
	/// `agents/<id>`.
	fn is_in(&self, root: &str) -> bool {
		self
			.bin
			.as_deref()
			.is_some_and(|bin| Path::new(bin).starts_with(root))
	}
}

/// The package manager to install `package` with, and its program: `manager`,
/// never another in its place, or the first of
/// [`PackageManager::AUTOMATIC`] found.
fn choose(
	manager: Option<PackageManager>,
	package: &str,
	path: &OsStr,
) -> Result<(PackageManager, PathBuf), InstallError> {
	if let Some(manager) = manager {
		return manager
			.find(path)
			.map(|program| (manager, program))
			.map_err(|program| InstallError::Missing { program });
	}
	PackageManager::AUTOMATIC
		.into_iter()
		.find_map(|manager| Some((manager, manager.find(path).ok()?)))
		.ok_or_else(|| InstallError::NoRunner { package: package.to_owned() })
}

/// Deletes the directory `dir`, if it exists.
fn clear(dir: &Path) -> io::Result<()> {
	match fs::remove_dir_all(dir) {
		Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
		_ => Ok(()),
	}
}

/// Deletes everything Tern installed for `id`.
pub fn remove(id: &str, dirs: &Dirs) -> io::Result<()> {
	clear(&dirs.agents.join(id))
}

/// What `installed.json` records for `id`, when it can be read.
pub fn installed(id: &str, dirs: &Dirs) -> Option<Installed> {
	let path = dirs.agents.join(id).join("installed.json");
	let bytes = fs::read(&path).ok()?;
	serde_json::from_slice(&bytes)
		.inspect_err(
			|e| tracing::warn!(path = %path.display(), error = %e, "malformed installed.json"),
		)
		.ok()
}

/// Installs `package@version` into `dir` with `manager`, run as `program`: the
/// package's bin, relative to `dir`.
fn add(
	manager: PackageManager,
	program: &Path,
	package: &str,
	version: &str,
	dir: &Path,
	path: &OsStr,
	progress: &mut dyn FnMut(Progress),
) -> Result<String, InstallError> {
	let spec = format!("{package}@{version}");
	let mut command = Command::new(program);
	match manager {
		PackageManager::Npm => command.args(["install", "--prefix"]).arg(dir).args([
			"--save-exact",
			"--no-audit",
			"--no-fund",
			"--loglevel=error",
			&spec,
		]),
		PackageManager::Pnpm => {
			command
				.args(["add", "--dir"])
				.arg(dir)
				.args(["--ignore-workspace", "--save-exact", &spec])
		},
		PackageManager::Bun => command
			.args(["add", "--cwd"])
			.arg(dir)
			.args(["--exact", &spec]),
	};
	progress(Progress::Step(stencil_i18n::tr!("install.progress", package = spec.as_str())));
	command.env("PATH", path).current_dir(dir);
	let (status, output) = run(command, progress)?;
	if !status.success() {
		return Err(InstallError::Failed { status, output });
	}
	let bin = bin_of(&dir.join("node_modules").join(package), package).ok_or_else(|| {
		io::Error::new(
			io::ErrorKind::InvalidData,
			stencil_i18n::tr!("error.missing_bin", package = package),
		)
	})?;
	Ok(format!("node_modules/{package}/{bin}"))
}

/// The bin of the npm package installed at `package_dir`, relative to it:
/// `bin` when it is a string, its only value, else the value under the
/// package's unscoped name.
fn bin_of(package_dir: &Path, package: &str) -> Option<String> {
	let json: serde_json::Value =
		serde_json::from_slice(&fs::read(package_dir.join("package.json")).ok()?).ok()?;
	let bin = match json.get("bin")? {
		serde_json::Value::String(bin) => bin.as_str(),
		serde_json::Value::Object(bins) if bins.len() == 1 => bins.values().next()?.as_str()?,
		serde_json::Value::Object(bins) => bins
			.get(package.rsplit('/').next().unwrap_or(package))?
			.as_str()?,
		_ => return None,
	};
	Some(bin.trim_start_matches("./").to_owned())
}

/// Runs `command`, sending each line of its stdout and stderr to `progress`:
/// its exit status and last [`TAIL`] lines.
fn run(
	mut command: Command,
	progress: &mut dyn FnMut(Progress),
) -> io::Result<(ExitStatus, String)> {
	stencil_os::console::windowless(&mut command)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	let mut child = {
		let _guard = stencil_os::io(Qos::User).enter();
		tokio::process::Command::from(command).spawn()?
	};
	let (tx, rx) = flume::unbounded();
	if let Some(stdout) = child.stdout.take() {
		forward(stdout, tx.clone());
	}
	if let Some(stderr) = child.stderr.take() {
		forward(stderr, tx);
	} else {
		drop(tx);
	}
	let mut tail = VecDeque::with_capacity(TAIL);
	for line in rx {
		if tail.len() == TAIL {
			tail.pop_front();
		}
		tail.push_back(line.clone());
		progress(Progress::Output(line));
	}
	let (done, waited) = flume::bounded(1);
	stencil_os::io(Qos::User).spawn(async move {
		let _ = done.send_async(child.wait().await).await;
	});
	let status = waited.recv().map_err(io::Error::other)??;
	Ok((status, Vec::from(tail).join("\n")))
}

/// Sends `reader`'s lines over `tx` from an I/O task until it ends.
fn forward(reader: impl AsyncRead + Unpin + Send + 'static, tx: flume::Sender<String>) {
	stencil_os::io(Qos::User).spawn(async move {
		let _ = stencil_os::process::read_lines(reader, |line| {
			let text = String::from_utf8_lossy(line);
			let text = text.trim_end_matches(['\r', '\n']);
			if !text.is_empty() {
				tx.send(text.to_owned()).map_err(io::Error::other)?;
			}
			Ok(())
		})
		.await;
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A temp package dir whose `package.json` has `bin`.
	fn package(bin: &str) -> tempfile::TempDir {
		let dir = tempfile::tempdir().unwrap();
		let json = format!(r#"{{"name":"@scope/agent-acp","version":"1.0.0","bin":{bin}}}"#);
		fs::write(dir.path().join("package.json"), json).unwrap();
		dir
	}

	#[test]
	fn bin_is_a_string_the_only_entry_or_the_unscoped_name() {
		let name = "@scope/agent-acp";
		let string = package(r#""./dist/index.js""#);
		assert_eq!(bin_of(string.path(), name).as_deref(), Some("dist/index.js"));
		let single = package(r#"{"whatever":"bin/run.js"}"#);
		assert_eq!(bin_of(single.path(), name).as_deref(), Some("bin/run.js"));
		let multi = package(r#"{"helper":"bin/helper.js","agent-acp":"bin/agent.js"}"#);
		assert_eq!(bin_of(multi.path(), name).as_deref(), Some("bin/agent.js"));
		let neither = package(r#"{"a":"a.js","b":"b.js"}"#);
		assert_eq!(bin_of(neither.path(), name), None);
	}

	/// Agents installed by scripted package managers, the only programs on
	/// the `PATH` in `bin`.
	#[cfg(unix)]
	struct Scripted {
		root: tempfile::TempDir,
	}

	#[cfg(unix)]
	impl Scripted {
		/// Has `programs`; each package manager installs a package whose bin
		/// says which one it was, and fails on version `bad`.
		fn new(programs: &[&str]) -> Self {
			use std::os::unix::fs::PermissionsExt as _;

			let root = tempfile::tempdir().unwrap();
			let bin = root.path().join("bin");
			fs::create_dir(&bin).unwrap();
			for program in programs {
				let script = format!(
					"#!/bin/sh\nfor spec; do :; done\n[ \"${{spec##*@}}\" = bad ] && exit \
					 1\npkg=\"$3/node_modules/${{spec%@*}}\"\n/bin/mkdir -p \"$pkg\"\necho \
					 '{{\"bin\":\"run.js\"}}' > \"$pkg/package.json\"\necho \"{program} \
					 ${{spec##*@}}\" > \"$pkg/run.js\"\n"
				);
				let file = bin.join(program);
				fs::write(&file, script).unwrap();
				fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
			}
			Self { root }
		}

		fn dirs(&self) -> Dirs {
			Dirs { agents: self.root.path().join("agents"), cache: self.root.path().join("cache") }
		}

		/// Installs `version` with `manager`.
		fn ensure(
			&self,
			version: &str,
			manager: Option<PackageManager>,
		) -> Result<Installed, InstallError> {
			let agent = Agent {
				id:        "scripted".to_owned(),
				name:      "Scripted".to_owned(),
				icon:      crate::catalog::AgentIcon::None,
				source:    crate::catalog::Source::BuiltIn,
				cli:       None,
				cli_path:  None,
				launch:    Launch::Npm {
					package: "@scope/agent-acp".to_owned(),
					version: version.to_owned(),
					cli_env: "AGENT",
				},
				version:   Some(version.to_owned()),
				installed: None,
				available: true,
				typed:     false,
			};
			let path = self.root.path().join("bin");
			ensure(&agent, &self.dirs(), manager, path.as_os_str(), &mut |_| {})
		}

		/// What the installed adapter's bin holds.
		fn adapter(&self) -> String {
			let dirs = self.dirs();
			let bin = installed("scripted", &dirs).unwrap().bin.unwrap();
			let text = fs::read_to_string(dirs.agents.join("scripted").join(bin)).unwrap();
			text.trim_end().to_owned()
		}

		/// How many copies of the adapter are on disk.
		fn copies(&self) -> usize {
			let dir = self.dirs().agents.join("scripted");
			["node_modules"]
				.into_iter()
				.chain(PNPM_ROOTS)
				.filter(|root| dir.join(root).exists())
				.count()
		}
	}

	#[test]
	#[cfg(unix)]
	fn automatic_takes_npm_then_bun_then_pnpm() {
		for (programs, expected, runner) in [
			(&["npm", "node", "bun", "pnpm"][..], "npm 1", "node"),
			(&["npm", "bun", "pnpm"], "bun 1", "bun"),
			(&["node", "bun", "pnpm"], "bun 1", "bun"),
			(&["node", "pnpm"], "pnpm 1", "node"),
		] {
			let agents = Scripted::new(programs);
			let done = agents.ensure("1", None).unwrap();
			assert_eq!(agents.adapter(), expected, "{programs:?}");
			assert_eq!(done.runner.as_deref(), Some(runner), "{programs:?}");
		}
		let none = Scripted::new(&["npm", "pnpm"]).ensure("1", None);
		assert!(matches!(none, Err(InstallError::NoRunner { .. })), "{none:?}");
	}

	#[test]
	#[cfg(unix)]
	fn a_chosen_package_manager_is_never_replaced() {
		use PackageManager::{Bun, Npm, Pnpm};

		let all = Scripted::new(&["npm", "node", "bun", "pnpm"]);
		for (version, manager, expected) in
			[("1", Pnpm, "pnpm 1"), ("2", Bun, "bun 2"), ("3", Npm, "npm 3")]
		{
			all.ensure(version, Some(manager)).unwrap();
			assert_eq!(all.adapter(), expected);
		}
		for (programs, manager, missing) in [
			(&["npm", "node", "bun"][..], Pnpm, "pnpm"),
			(&["npm", "bun", "pnpm"], Pnpm, "node"),
			(&["npm", "node", "pnpm"], Bun, "bun"),
			(&["node", "bun", "pnpm"], Npm, "npm"),
		] {
			match Scripted::new(programs).ensure("1", Some(manager)) {
				Err(InstallError::Missing { program }) => assert_eq!(program, missing),
				other => panic!("{manager:?}: {other:?}"),
			}
		}
	}

	#[test]
	#[cfg(unix)]
	fn pnpm_keeps_the_adapter_until_the_new_one_is_installed() {
		let agents = Scripted::new(&["npm", "node", "pnpm"]);
		let pnpm = Some(PackageManager::Pnpm);
		agents.ensure("1", None).unwrap();
		for (version, before) in [("2", "npm 1"), ("3", "pnpm 2"), ("4", "pnpm 3")] {
			let failed = agents.ensure("bad", pnpm);
			assert!(matches!(failed, Err(InstallError::Failed { .. })), "{failed:?}");
			assert_eq!(agents.adapter(), before);
			agents.ensure(version, pnpm).unwrap();
			assert_eq!(agents.adapter(), format!("pnpm {version}"));
			assert_eq!(agents.copies(), 1, "after {version}");
		}
		agents.ensure("5", None).unwrap();
		assert_eq!(agents.adapter(), "npm 5");
		assert_eq!(agents.copies(), 1);
	}
}
