//! Turning a catalog [`Agent`] into the command that starts it speaking ACP.

use std::{
	ffi::OsStr,
	path::{Path, PathBuf},
	process::Command,
};

use crate::{
	Dirs,
	catalog::{Agent, Launch},
	install,
};

/// A program to run, with its arguments and extra environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
	/// The program.
	pub program: PathBuf,
	/// Its arguments.
	pub args:    Vec<String>,
	/// Environment added on top of the process's.
	pub env:     Vec<(String, String)>,
}

impl Spec {
	/// The command for this spec, run in `cwd`.
	pub fn command(&self, cwd: &Path) -> Command {
		let mut command = Command::new(&self.program);
		command
			.env_remove("OSC7577_TOKEN")
			.args(&self.args)
			.envs(self.env.iter().map(|(key, value)| (key, value)))
			.current_dir(cwd);
		command
	}
}

/// Why an agent can't be launched.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
	/// Its adapter isn't installed.
	#[error("{}", stencil_i18n::tr!("error.not_installed"))]
	NotInstalled,
	/// Its adapter's runner (node or bun) isn't on `PATH`.
	#[error("{}", stencil_i18n::tr!("error.missing_runner"))]
	NoRunner,
	/// Its program isn't on `PATH`.
	#[error("{}", stencil_i18n::tr!("error.missing_program", program = _0.as_str()))]
	NotFound(String),
}

/// How to start `agent` under `path` (the `PATH` it runs under), with what
/// `dirs` holds installed for it now.
pub fn spec(agent: &Agent, dirs: &Dirs, path: &OsStr) -> Result<Spec, LaunchError> {
	match &agent.launch {
		Launch::Native { args } => {
			let program = agent.cli_path.clone().ok_or_else(|| {
				LaunchError::NotFound(agent.cli.clone().unwrap_or_else(|| agent.id.clone()))
			})?;
			Ok(Spec { program, args: args.clone(), env: Vec::new() })
		},
		Launch::Npm { cli_env, .. } => {
			let (installed, script) =
				install::installed_with_bin(&agent.id, dirs).ok_or(LaunchError::NotInstalled)?;
			let runner = installed.runner.as_deref().unwrap_or("node");
			let program = stencil_os::path::which(runner, path, None).ok_or(LaunchError::NoRunner)?;
			// `.cmd`/`.bat` shim, as npm installs CLIs, without a shell; the
			// adapter then falls back to its bundled executable.
			let env = agent
				.cli_path
				.iter()
				.filter(|cli| !is_batch_shim(cli))
				.map(|cli| ((*cli_env).to_owned(), cli.to_string_lossy().into_owned()))
				.collect();
			Ok(Spec { program, args: vec![script.to_string_lossy().into_owned()], env })
		},
		Launch::Command { program, args, env } => {
			let program =
				resolve(program, path).ok_or_else(|| LaunchError::NotFound(program.clone()))?;
			Ok(Spec { program, args: args.clone(), env: env.clone() })
		},
	}
}

/// A Windows batch file (`claude.cmd`), which Node cannot spawn directly.
fn is_batch_shim(path: &std::path::Path) -> bool {
	path
		.extension()
		.is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// `program` as a path: itself when absolute and existing, else found on
/// `path`.
pub(crate) fn resolve(program: &str, path: &OsStr) -> Option<PathBuf> {
	let direct = Path::new(program);
	if direct.is_absolute() {
		return direct.exists().then(|| direct.to_path_buf());
	}
	stencil_os::path::which(program, path, None)
}
