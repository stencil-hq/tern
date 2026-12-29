//! Installing built-in agents' npm adapters under the agents state
//! directory.
//!
//! Each adapter gets `agents/<id>/`: one isolated install slot (`r-<pid>-<n>/`)
//! holding its `node_modules`, and `installed.json` recording what is active.

use std::{
	collections::VecDeque,
	ffi::OsStr,
	fs::{self, File},
	io,
	path::{Component, Path, PathBuf},
	process::{Command, ExitStatus, Stdio},
	sync::atomic::{AtomicU64, Ordering},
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
	/// Neither npm (with node) nor bun is on `PATH`.
	#[error("{}", stencil_i18n::tr!("error.runner_needed", package = package.as_str()))]
	NoRunner {
		/// The npm package.
		package: String,
	},
	/// npm or bun failed.
	#[error("{}", stencil_i18n::tr!("error.install_failed", status = status.to_string(), output = output.as_str()))]
	Npm {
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

/// npm's launcher (on Windows the `.cmd` shim, not the extensionless shell
/// script beside it).
const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };

/// Installs `agent`'s npm adapter at its target version.
///
/// Returns at once when `installed.json` already records that version and its
/// entry point exists on disk. `path` is the `PATH` npm and bun are looked up
/// on and run under. Holds `agents/<id>/.lock` for the whole install, so
/// concurrent installs of one agent wait for each other, and stages each run
/// in its own subdirectory so a late rollback from an aborted process cannot
/// remove another run's `node_modules`.
///
/// # Errors
///
/// [`InstallError::Unsupported`] for an agent without an adapter; otherwise
/// a missing runner, a failed npm or bun, or a file operation.
pub fn ensure(
	agent: &Agent,
	dirs: &Dirs,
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
	if let Some(previous) = installed(&agent.id, dirs)
		&& previous.version == *version
	{
		return Ok(previous);
	}
	let (slot_name, slot) = fresh_slot(&dir)?;
	let done = match npm(package, version, &slot, &slot_name, path, progress) {
		Ok(done) => done,
		Err(err) => {
			let _ = fs::remove_dir_all(&slot);
			return Err(err);
		},
	};
	let json = serde_json::to_vec_pretty(&done).map_err(io::Error::other)?;
	if let Err(err) = registry::write_atomic(&dir.join("installed.json"), &json) {
		let _ = fs::remove_dir_all(&slot);
		return Err(err.into());
	}
	tracing::info!("agent installed");
	Ok(done)
}

/// Deletes everything installed for `id`.
pub fn remove(id: &str, dirs: &Dirs) -> io::Result<()> {
	match fs::remove_dir_all(dirs.agents.join(id)) {
		Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
		_ => Ok(()),
	}
}

/// What `installed.json` records for `id`, when it can be read and its
/// recorded entry point resolves to a regular file inside `agents/<id>`.
pub fn installed(id: &str, dirs: &Dirs) -> Option<Installed> {
	let dir = dirs.agents.join(id);
	let path = dir.join("installed.json");
	let bytes = fs::read(&path).ok()?;
	let record: Installed = serde_json::from_slice(&bytes)
		.inspect_err(
			|e| tracing::warn!(path = %path.display(), error = %e, "malformed installed.json"),
		)
		.ok()?;
	let bin = record.bin.as_deref()?;
	if resolved_contained_file(&dir, Path::new(bin)).is_none() {
		tracing::warn!(path = %dir.join(bin).display(), "installed adapter binary is missing or outside the agent directory");
		return None;
	}
	Some(record)
}

/// Resolves `rel` under `root`, returning the canonical path only when `rel`
/// is a non-empty relative path with no parent (`..`) components and its final
/// target (following symlinks) is a regular file inside `root`.
fn resolved_contained_file(root: &Path, rel: &Path) -> Option<PathBuf> {
	if rel.as_os_str().is_empty()
		|| !rel
			.components()
			.all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
	{
		return None;
	}
	let root = fs::canonicalize(root).ok()?;
	let resolved = fs::canonicalize(root.join(rel)).ok()?;
	(resolved.starts_with(&root) && resolved.is_file()).then_some(resolved)
}

/// Creates a fresh empty per-install slot `r-<pid>-<seq>` under `dir` seeded
/// with an empty `package.json` so neither npm nor bun walks up to a parent
/// directory.
fn fresh_slot(dir: &Path) -> io::Result<(String, PathBuf)> {
	static NEXT: AtomicU64 = AtomicU64::new(0);
	let pid = std::process::id();
	loop {
		let seq = NEXT.fetch_add(1, Ordering::Relaxed);
		let name = format!("r-{pid}-{seq}");
		let path = dir.join(&name);
		match fs::create_dir(&path) {
			Ok(()) => {
				if let Err(err) = fs::write(path.join("package.json"), "{}\n") {
					let _ = fs::remove_dir_all(&path);
					return Err(err);
				}
				return Ok((name, path));
			},
			Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {},
			Err(err) => return Err(err),
		}
	}
}

/// Installs `package@version` into isolated `slot` (`slot_name` under
/// `agents/<id>`) with npm (when node is there too), else bun.
fn npm(
	package: &str,
	version: &str,
	slot: &Path,
	slot_name: &str,
	path: &OsStr,
	progress: &mut dyn FnMut(Progress),
) -> Result<Installed, InstallError> {
	let spec = format!("{package}@{version}");
	let npm = which(NPM, path, None).filter(|_| which("node", path, None).is_some());
	let (mut command, runner) = if let Some(npm) = npm {
		let mut command = Command::new(npm);
		command.args(["install", "--prefix"]).arg(slot).args([
			"--save-exact",
			"--no-audit",
			"--no-fund",
			"--loglevel=error",
			&spec,
		]);
		(command, "node")
	} else if let Some(bun) = which("bun", path, None) {
		let mut command = Command::new(bun);
		command
			.args(["add", "--cwd"])
			.arg(slot)
			.args(["--exact", &spec]);
		(command, "bun")
	} else {
		return Err(InstallError::NoRunner { package: package.to_owned() });
	};
	progress(Progress::Step(stencil_i18n::tr!("install.progress", package = spec.as_str())));
	command.env("PATH", path).current_dir(slot);
	let (status, output) = run(command, progress)?;
	if !status.success() {
		return Err(InstallError::Npm { status, output });
	}
	let package_dir = slot.join("node_modules").join(package);
	let bin = bin_of(&package_dir, package)
		.filter(|bin| {
			let rel = PathBuf::from("node_modules").join(package).join(bin);
			resolved_contained_file(slot, &rel).is_some()
		})
		.ok_or_else(|| {
			io::Error::new(
				io::ErrorKind::InvalidData,
				stencil_i18n::tr!("error.missing_bin", package = package),
			)
		})?;
	Ok(Installed {
		version: version.to_owned(),
		runner:  Some(runner.to_owned()),
		bin:     Some(format!("{slot_name}/node_modules/{package}/{bin}")),
	})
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
		tokio::process::Command::from(command)
			.kill_on_drop(true)
			.spawn()?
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

	fn npm_agent(version: &str) -> Agent {
		Agent {
			id:        "codex".to_owned(),
			name:      "Codex".to_owned(),
			cli:       Some("codex".to_owned()),
			cli_path:  None,
			launch:    Launch::Npm {
				package: "@scope/agent-acp".to_owned(),
				version: version.to_owned(),
				cli_env: "AGENT_PATH",
			},
			source:    crate::catalog::Source::BuiltIn,
			version:   Some(version.to_owned()),
			icon:      crate::catalog::AgentIcon::None,
			installed: None,
			available: true,
			typed:     true,
		}
	}

	#[test]
	fn installed_requires_the_recorded_binary_to_exist_inside_the_agent_dir() {
		let root = tempfile::tempdir().unwrap();
		let dirs = Dirs { agents: root.path().join("agents"), cache: root.path().join("cache") };
		let agent_dir = dirs.agents.join("codex");
		fs::create_dir_all(&agent_dir).unwrap();

		let record = Installed {
			version: "2.13.0".to_owned(),
			runner:  Some("node".to_owned()),
			bin:     Some("node_modules/@scope/agent-acp/dist/index.js".to_owned()),
		};
		fs::write(agent_dir.join("installed.json"), serde_json::to_vec(&record).unwrap()).unwrap();

		// Missing node_modules/bin must not count as installed.
		assert_eq!(installed("codex", &dirs), None);

		// Creating the recorded entry point makes it valid.
		let script = agent_dir.join("node_modules/@scope/agent-acp/dist/index.js");
		fs::create_dir_all(script.parent().unwrap()).unwrap();
		fs::write(&script, "// entry\n").unwrap();
		assert_eq!(installed("codex", &dirs), Some(record));

		// Removing the tree again invalidates the cached installed.json.
		fs::remove_dir_all(agent_dir.join("node_modules")).unwrap();
		assert_eq!(installed("codex", &dirs), None);

		// Escaping paths, symlinks targeting outside the agent dir, and missing
		// bin fields are rejected too.
		let outside = dirs.agents.join("escape.js");
		fs::write(&outside, "// outside\n").unwrap();
		let escaping = Installed {
			version: "2.13.0".to_owned(),
			runner:  Some("node".to_owned()),
			bin:     Some("../escape.js".to_owned()),
		};
		fs::write(agent_dir.join("installed.json"), serde_json::to_vec(&escaping).unwrap()).unwrap();
		assert_eq!(installed("codex", &dirs), None);

		#[cfg(unix)]
		{
			let link = agent_dir.join("node_modules/@scope/agent-acp/dist/index.js");
			fs::create_dir_all(link.parent().unwrap()).unwrap();
			std::os::unix::fs::symlink(&outside, &link).unwrap();
			let symlinked = Installed {
				version: "2.13.0".to_owned(),
				runner:  Some("node".to_owned()),
				bin:     Some("node_modules/@scope/agent-acp/dist/index.js".to_owned()),
			};
			fs::write(agent_dir.join("installed.json"), serde_json::to_vec(&symlinked).unwrap())
				.unwrap();
			assert_eq!(installed("codex", &dirs), None);
		}

		let without_bin = Installed { version: "2.13.0".to_owned(), runner: None, bin: None };
		fs::write(agent_dir.join("installed.json"), serde_json::to_vec(&without_bin).unwrap())
			.unwrap();
		assert_eq!(installed("codex", &dirs), None);
	}

	#[cfg(unix)]
	#[test]
	fn ensure_uses_isolated_slots_keeps_published_slots_and_rejects_escaping_symlinks() {
		use std::os::unix::fs::PermissionsExt as _;

		let root = tempfile::tempdir().unwrap();
		let dirs = Dirs { agents: root.path().join("agents"), cache: root.path().join("cache") };
		let bin_dir = root.path().join("bin");
		fs::create_dir_all(&bin_dir).unwrap();
		let outside = root.path().join("outside.js");
		fs::write(&outside, "// outside\n").unwrap();

		// Fake `node` and `npm` scripts on PATH:
		// - `9.9.9` exits non-zero (failed upgrade)
		// - `8.8.8` installs a symlink pointing outside the slot
		let write_exec = |name: &str, body: &str| {
			let path = bin_dir.join(name);
			fs::write(&path, body).unwrap();
			fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
		};
		write_exec("node", "#!/bin/sh\nexit 0\n");
		write_exec(
			"npm",
			&format!(
				concat!(
					"#!/bin/sh\n",
					"set -eu\n",
					"prefix=\"\"\n",
					"spec=\"\"\n",
					"while [ $# -gt 0 ]; do\n",
					"  case \"$1\" in\n",
					"    --prefix) prefix=\"$2\"; shift 2 ;;\n",
					"    *) spec=\"$1\"; shift ;;\n",
					"  esac\n",
					"done\n",
					"case \"$spec\" in\n",
					"  *@9.9.9) echo \"registry failure\" >&2; exit 1 ;;\n",
					"esac\n",
					"pkg=\"$prefix/node_modules/@scope/agent-acp\"\n",
					"mkdir -p \"$pkg/dist\"\n",
					"printf '{{\"name\":\"@scope/agent-acp\",\"bin\":\"./dist/index.js\"}}' > \
					 \"$pkg/package.json\"\n",
					"case \"$spec\" in\n",
					"  *@8.8.8) ln -s '{}' \"$pkg/dist/index.js\" ;;\n",
					"  *) printf '// ok\\n' > \"$pkg/dist/index.js\" ;;\n",
					"esac\n",
				),
				outside.display()
			),
		);

		let agent_dir = dirs.agents.join("codex");
		let path =
			std::env::join_paths([bin_dir.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
				.unwrap();

		let first = ensure(&npm_agent("1.0.0"), &dirs, &path, &mut |_| {}).unwrap();
		let first_bin = first.bin.as_deref().unwrap();
		let first_slot = first_bin.split('/').next().unwrap();
		assert!(first_slot.starts_with("r-"), "expected isolated slot, got {first_bin}");
		assert!(agent_dir.join(first_bin).is_file());
		assert!(agent_dir.join(first_slot).join("package.json").is_file());

		// Upgrading publishes a new slot while keeping the previously published
		// slot intact so concurrent launches holding its path still succeed.
		let upgraded = ensure(&npm_agent("2.0.0"), &dirs, &path, &mut |_| {}).unwrap();
		let upgraded_bin = upgraded.bin.as_deref().unwrap();
		let upgraded_slot = upgraded_bin.split('/').next().unwrap();
		assert_ne!(upgraded_slot, first_slot);
		assert!(agent_dir.join(upgraded_bin).is_file());
		assert!(agent_dir.join(first_bin).is_file());

		// Deleting the active slot's node_modules invalidates installed() and
		// causes the next ensure() to reinstall into a new slot.
		fs::remove_dir_all(agent_dir.join(upgraded_slot).join("node_modules")).unwrap();
		assert_eq!(installed("codex", &dirs), None);
		let repaired = ensure(&npm_agent("2.0.0"), &dirs, &path, &mut |_| {}).unwrap();
		let repaired_bin = repaired.bin.as_deref().unwrap();
		let repaired_slot = repaired_bin.split('/').next().unwrap();
		assert_ne!(repaired_slot, upgraded_slot);
		assert!(agent_dir.join(repaired_bin).is_file());

		// An adapter whose bin symlinks outside its slot is rejected and its
		// unpublished slot is cleaned up without disturbing the active install.
		let err = ensure(&npm_agent("8.8.8"), &dirs, &path, &mut |_| {}).unwrap_err();
		assert!(matches!(err, InstallError::Io(_)));
		assert!(agent_dir.join(repaired_bin).is_file());
		assert_eq!(installed("codex", &dirs), Some(repaired.clone()));

		// A failed upgrade cleans up its own slot and leaves the working one
		// intact.
		let err = ensure(&npm_agent("9.9.9"), &dirs, &path, &mut |_| {}).unwrap_err();
		assert!(matches!(err, InstallError::Npm { .. }));
		assert!(agent_dir.join(repaired_bin).is_file());
		assert_eq!(installed("codex", &dirs), Some(repaired));
	}

	#[cfg(unix)]
	#[test]
	fn delayed_rollback_from_an_interrupted_install_does_not_clobber_a_retry() {
		use std::{os::unix::fs::PermissionsExt as _, time::Duration};

		let root = tempfile::tempdir().unwrap();
		let dirs = Dirs { agents: root.path().join("agents"), cache: root.path().join("cache") };
		let bin_dir = root.path().join("bin");
		fs::create_dir_all(&bin_dir).unwrap();
		let marker = root.path().join("attempt1.seen");
		let release = root.path().join("release");
		let rolled_back = root.path().join("rolled_back");

		let write_exec = |name: &str, body: &str| {
			let path = bin_dir.join(name);
			fs::write(&path, body).unwrap();
			fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
		};
		write_exec("node", "#!/bin/sh\nexit 0\n");
		// Attempt 1 populates its `--prefix/node_modules`, spawns a detached
		// rollback that waits for `release` before deleting
		// `--prefix/node_modules`, and exits non-zero (simulating an aborted
		// install whose orphaned npm rolls back after a retry publishes). Attempt
		// 2 installs normally.
		write_exec(
			"npm",
			&format!(
				concat!(
					"#!/bin/sh\n",
					"set -eu\n",
					"prefix=\"\"\n",
					"while [ $# -gt 0 ]; do\n",
					"  case \"$1\" in\n",
					"    --prefix) prefix=\"$2\"; shift 2 ;;\n",
					"    *) shift ;;\n",
					"  esac\n",
					"done\n",
					"pkg=\"$prefix/node_modules/@scope/agent-acp\"\n",
					"mkdir -p \"$pkg/dist\"\n",
					"printf '{{\"name\":\"@scope/agent-acp\",\"bin\":\"./dist/index.js\"}}' > \
					 \"$pkg/package.json\"\n",
					"printf '// ok\\n' > \"$pkg/dist/index.js\"\n",
					"if [ ! -f '{marker}' ]; then\n",
					"  printf '%s\\n' \"$prefix\" > '{marker}'\n",
					"  ( while [ ! -f '{release}' ]; do sleep 0.02; done; rm -rf \
					 \"$prefix/node_modules\"; : > '{rolled_back}' ) </dev/null >/dev/null 2>&1 &\n",
					"  exit 1\n",
					"fi\n",
				),
				marker = marker.display(),
				release = release.display(),
				rolled_back = rolled_back.display(),
			),
		);

		let path =
			std::env::join_paths([bin_dir.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
				.unwrap();
		let agent = npm_agent("2.13.0");

		// Attempt 1 fails and leaves its delayed rollback armed against its
		// prefix.
		assert!(ensure(&agent, &dirs, &path, &mut |_| {}).is_err());
		assert!(marker.is_file());

		// Attempt 2 succeeds and publishes installed.json.
		let retry = ensure(&agent, &dirs, &path, &mut |_| {}).unwrap();
		let retry_spec = crate::launch::spec(&agent, &dirs, &path).unwrap();
		let retry_script = PathBuf::from(&retry_spec.args[0]);
		assert!(retry_script.is_file());

		// Release attempt 1's rollback AFTER attempt 2 has published, wait for
		// rollback completion, and verify attempt 2's entry point is untouched.
		fs::write(&release, "go\n").unwrap();
		let deadline = std::time::Instant::now() + Duration::from_secs(10);
		while !rolled_back.is_file() {
			assert!(std::time::Instant::now() < deadline, "timed out waiting for rollback");
			std::thread::sleep(Duration::from_millis(20));
		}

		assert!(retry_script.is_file(), "retry script vanished after delayed rollback");
		assert_eq!(installed("codex", &dirs), Some(retry));
		assert_eq!(crate::launch::spec(&agent, &dirs, &path).unwrap(), retry_spec);
	}
}
