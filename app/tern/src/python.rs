//! Python interpreter selection and environment construction shared by file
//! blocks, language servers and terminal panes.
//!
//! Discovery itself lives in [`stencil_notebook::python`] so notebooks and
//! editors find the same virtual environments, interpreters and labels.
//! Workspace choices are stored in [`PythonSettings`](crate::settings::python::PythonSettings);
//! an absent choice means automatic (the nearest environment up from the
//! file, else the login `PATH`).

use std::path::{Path, PathBuf};

use crate::settings::python::PythonSettings;

/// Markers that name a Python workspace root; the same set the built-in
/// Python language servers use for their workspace.
pub const ROOT_MARKERS: &[&str] =
	&["pyproject.toml", "pyrightconfig.json", "setup.py", "requirements.txt", ".git"];

/// Whether `path` opens as a Python file.
pub fn is_python_file(path: &Path) -> bool {
	stencil_lsp::registry::language_id_for_path(path) == Some("python")
}

/// The canonical workspace root of a Python file.
pub fn workspace_root(path: &Path) -> PathBuf {
	let root = stencil_lsp::registry::find_workspace_root(path, ROOT_MARKERS);
	dunce::canonicalize(&root).unwrap_or(root)
}

/// The login environment interpreters and scripts see on this machine.
#[cfg(desktop)]
pub fn login_env() -> Option<Vec<(String, String)>> {
	stencil_login::env::pane("python3", &[]).map(std::borrow::Cow::into_owned)
}

/// No local filesystem to inspect without a desktop runtime.
#[cfg(not(desktop))]
pub fn login_env() -> Option<Vec<(String, String)>> {
	None
}

/// Interpreters found for `dir`, most specific first.
pub fn interpreters_for(dir: &Path) -> Vec<stencil_notebook::python::Interpreter> {
	#[cfg(desktop)]
	{
		crate::notebook::host::interpreters(dir)
	}
	#[cfg(not(desktop))]
	{
		let _ = dir;
		Vec::new()
	}
}

/// The nearest automatic interpreter for `path` (a file or directory): its
/// folder up to the root, then the login environment's active environment
/// and `PATH`.
pub fn automatic_for(path: &Path, env: Option<&[(String, String)]>) -> Option<PathBuf> {
	#[cfg(desktop)]
	{
		let dir = if path.is_dir() {
			path
		} else {
			path.parent().unwrap_or(path)
		};
		stencil_notebook::python::default_for(dir, env)
	}
	#[cfg(not(desktop))]
	{
		let _ = (path, env);
		None
	}
}

/// The interpreter a Python file or directory uses: the nearest ancestor
/// directory's chosen interpreter, else the automatic nearest one.
pub fn resolve_for(
	path: &Path,
	settings: &PythonSettings,
	env: Option<&[(String, String)]>,
) -> Option<PathBuf> {
	settings
		.chosen_for(path)
		.map(Path::to_path_buf)
		.or_else(|| automatic_for(path, env))
}

/// Applies the workspace environment for a shell starting in `dir` when its
/// interpreter belongs to a virtual or conda environment.
///
/// Discovery reads the login shell's environment ([`login_env`]), not the
/// pane's `base_env`, so an environment activated by login startup files is
/// found too.
pub fn apply_shell_environment(
	vars: &mut Vec<(String, String)>,
	base_env: Option<&[(String, String)]>,
	dir: &Path,
	settings: &PythonSettings,
) {
	let login = login_env();
	if let Some(interpreter) = resolve_for(dir, settings, login.as_deref()) {
		apply_terminal_environment(vars, base_env, &interpreter);
	}
}

/// A short name for an interpreter path: its environment's folder name when
/// it is in a venv/conda environment, else the executable's file name.
pub fn label_for(interpreter: &Path) -> String {
	#[cfg(desktop)]
	if let Some(root) = stencil_notebook::python::env_root(interpreter)
		&& let Some(name) = root.file_name().and_then(|n| n.to_str())
	{
		return name.to_owned();
	}
	interpreter
		.file_name()
		.and_then(|n| n.to_str())
		.map_or_else(|| interpreter.to_string_lossy().into_owned(), str::to_owned)
}

/// What kind of Python environment an interpreter belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvironmentKind {
	/// A `pyvenv.cfg` virtual environment.
	Venv,
	/// A conda environment directory.
	Conda,
	/// A system or standalone interpreter.
	System,
}

/// An interpreter plus the environment root and process variables it needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonEnvironment {
	/// The interpreter executable.
	pub interpreter: PathBuf,
	/// The venv/conda root, when the interpreter belongs to one.
	pub root:        Option<PathBuf>,
	/// Which kind of environment this is.
	pub kind:        EnvironmentKind,
}

impl PythonEnvironment {
	/// The environment an interpreter path belongs to.
	pub fn for_interpreter(interpreter: &Path) -> Self {
		#[cfg(desktop)]
		let root = stencil_notebook::python::env_root(interpreter);
		#[cfg(not(desktop))]
		let root: Option<PathBuf> = None;
		let kind = match &root {
			Some(root) if root.join("pyvenv.cfg").is_file() => EnvironmentKind::Venv,
			Some(_) => EnvironmentKind::Conda,
			None => EnvironmentKind::System,
		};
		Self { interpreter: interpreter.to_path_buf(), root, kind }
	}

	/// The interpreter's `bin`/`Scripts` directory (its parent).
	pub fn bin_dir(&self) -> Option<PathBuf> {
		let parent = self.interpreter.parent()?;
		if parent.as_os_str().is_empty() {
			return None;
		}
		if parent.is_absolute() {
			Some(parent.to_path_buf())
		} else {
			std::env::current_dir().ok().map(|cwd| cwd.join(parent))
		}
	}

	/// Variables that make tools and shells see this environment.
	pub fn vars(&self) -> Vec<(String, String)> {
		let mut vars = Vec::new();
		if let Some(root) = &self.root {
			let root = root.to_string_lossy().into_owned();
			match self.kind {
				EnvironmentKind::Venv => vars.push((String::from("VIRTUAL_ENV"), root)),
				EnvironmentKind::Conda => {
					if let Some(name) = self
						.root
						.as_ref()
						.and_then(|r| r.file_name())
						.and_then(|n| n.to_str())
					{
						vars.push((String::from("CONDA_DEFAULT_ENV"), name.to_owned()));
					}
					vars.push((String::from("CONDA_PREFIX"), root));
				},
				EnvironmentKind::System => {},
			}
		}
		vars
	}
}

/// Adds `interpreter`'s environment variables and puts its `bin` folder first
/// on `PATH` (and first again after shell startup files through the terminal's
/// `PATH_PREPEND` mechanism), when the interpreter belongs to a virtual or
/// conda environment. A system interpreter leaves `PATH` alone.
pub fn apply_terminal_environment(
	vars: &mut Vec<(String, String)>,
	base_env: Option<&[(String, String)]>,
	interpreter: &Path,
) {
	let env = PythonEnvironment::for_interpreter(interpreter);
	vars.extend(env.vars());
	if env.root.is_none() {
		return;
	}
	if let Some(bin) = env.bin_dir() {
		#[cfg(desktop)]
		crate::managed::path_first(vars, base_env, &[bin]);
		#[cfg(not(desktop))]
		{
			let _ = (vars, base_env, bin);
		}
	}
}

/// The environment passed to a language server started for `interpreter`.
pub fn lsp_environment(interpreter: Option<&Path>) -> stencil_lsp::WorkspaceEnvironment {
	let Some(interpreter) = interpreter else {
		return stencil_lsp::WorkspaceEnvironment::default();
	};
	let env = PythonEnvironment::for_interpreter(interpreter);
	stencil_lsp::WorkspaceEnvironment {
		path_prepend: if env.root.is_some() {
			env.bin_dir().into_iter().collect()
		} else {
			Vec::new()
		},
		vars:         env.vars(),
	}
}

#[cfg(test)]
mod tests {
	#[cfg(desktop)]
	use std::fs;

	use super::*;

	#[cfg(desktop)]
	fn fake_env(dir: &Path) -> PathBuf {
		fs::create_dir_all(dir).expect("dirs");
		fs::write(dir.join("pyvenv.cfg"), "home = /usr/bin\n").expect("venv");
		let bin = dir.join(if cfg!(windows) { "Scripts" } else { "bin" });
		fs::create_dir_all(&bin).expect("bin");
		let python = bin.join(if cfg!(windows) {
			"python.exe"
		} else {
			"python"
		});
		fs::write(&python, "").expect("python");
		python
	}

	#[test]
	fn explicit_workspace_choice_wins_over_nearest_environment() {
		let tmp = tempfile::tempdir().expect("temp");
		let root = tmp.path().join("app");
		let pkg = root.join("pkg");
		std::fs::create_dir_all(&pkg).expect("dirs");
		std::fs::write(root.join("pyproject.toml"), "[project]\n").expect("marker");
		let file = pkg.join("main.py");
		let mut settings = PythonSettings::default();
		let workspace = workspace_root(&file);
		let chosen = PathBuf::from("/other/.venv/bin/python");
		settings.set(&workspace, Some(&chosen));
		assert_eq!(resolve_for(&file, &settings, Some(&[])), Some(chosen));
	}

	#[cfg(desktop)]
	#[test]
	fn a_directory_resolves_the_same_interpreter_as_a_file_in_it() {
		let tmp = tempfile::tempdir().expect("temp");
		let root = tmp.path().join("project");
		let pkg = root.join("pkg");
		fs::create_dir_all(&pkg).expect("dirs");
		fs::write(root.join("pyproject.toml"), "[project]\n").expect("marker");
		let near = fake_env(&pkg.join(".venv"));
		let mut settings = PythonSettings::default();
		assert_eq!(resolve_for(&pkg, &settings, Some(&[])), Some(near.clone()));
		assert_eq!(resolve_for(&pkg.join("main.py"), &settings, Some(&[])), Some(near));

		let chosen = PathBuf::from("/chosen/.venv/bin/python");
		settings.set(&workspace_root(&pkg.join("main.py")), Some(&chosen));
		assert_eq!(resolve_for(&pkg, &settings, Some(&[])), Some(chosen.clone()));
		assert_eq!(resolve_for(&pkg.join("main.py"), &settings, Some(&[])), Some(chosen));
	}

	#[cfg(all(desktop, unix))]
	#[test]
	fn a_system_python_on_path_adds_no_shell_environment() {
		use std::os::unix::fs::PermissionsExt;

		let tmp = tempfile::tempdir().expect("temp");
		let bin = tmp.path().join("bin");
		fs::create_dir_all(&bin).expect("bin");
		let python = bin.join("python3");
		fs::write(&python, "").expect("python");
		fs::set_permissions(&python, fs::Permissions::from_mode(0o755)).expect("mode");
		let env = [(String::from("PATH"), bin.to_string_lossy().into_owned())];
		let settings = PythonSettings::default();
		let interpreter = resolve_for(tmp.path(), &settings, Some(&env)).expect("system python");
		assert_eq!(interpreter, python);
		let mut vars = Vec::new();
		apply_terminal_environment(&mut vars, Some(&env), &interpreter);
		assert!(vars.is_empty(), "a system interpreter adds no environment: {vars:?}");
	}

	#[cfg(desktop)]
	#[test]
	fn parallel_venvs_use_the_nearest_one_and_no_explicit_choice() {
		let tmp = tempfile::tempdir().expect("temp");
		let root = tmp.path().join("project");
		let near = fake_env(&root.join("pkg/.venv"));
		let far = fake_env(&root.join(".venv"));
		let settings = PythonSettings::default();
		let file = root.join("pkg/main.py");
		assert_eq!(resolve_for(&file, &settings, Some(&[])), Some(near));
		assert_eq!(resolve_for(&root.join("other.py"), &settings, Some(&[])), Some(far));
	}

	#[test]
	fn environment_vars_name_the_environment_root() {
		let env = PythonEnvironment {
			interpreter: PathBuf::from("/w/.venv/bin/python"),
			root:        Some(PathBuf::from("/w/.venv")),
			kind:        EnvironmentKind::Venv,
		};
		assert_eq!(env.vars(), vec![(String::from("VIRTUAL_ENV"), String::from("/w/.venv"))]);
	}

	#[cfg(desktop)]
	#[test]
	fn nested_workspaces_inherit_upward_and_can_override_automatic() {
		let tmp = tempfile::tempdir().expect("temp");
		let repo = tmp.path().join("repo");
		let sub = repo.join("sub");
		fs::create_dir_all(&sub).expect("dirs");
		fs::write(repo.join("pyproject.toml"), "[project]\n").expect("marker");
		fs::write(sub.join("pyproject.toml"), "[project]\n").expect("marker");
		let file = sub.join("main.py");
		let mut settings = PythonSettings::default();
		let parent = PathBuf::from("/chosen/python");
		settings.set(&workspace_root(&repo.join("other.py")), Some(&parent));
		assert_eq!(settings.chosen_for(&file), Some(parent.as_path()));
		assert_eq!(resolve_for(&file, &settings, Some(&[])), Some(parent.clone()));

		settings.set(&workspace_root(&file), None);
		assert_eq!(settings.chosen_for(&file), None);
		assert_eq!(settings.chosen_for(&repo.join("other.py")), Some(parent.as_path()));

		let child = PathBuf::from("/chosen/child-python");
		settings.set(&workspace_root(&file), Some(&child));
		assert_eq!(settings.chosen_for(&file), Some(child.as_path()));
		assert_eq!(settings.chosen_for(&repo.join("other.py")), Some(parent.as_path()));
		settings.set(&workspace_root(&file), None);
		assert_eq!(settings.chosen_for(&file), None);
	}

	#[cfg(desktop)]
	#[test]
	fn a_system_interpreter_leaves_path_alone() {
		let tmp = tempfile::tempdir().expect("temp");
		let bin = tmp.path().join("python/bin");
		std::fs::create_dir_all(&bin).expect("dirs");
		let python = bin.join(if cfg!(windows) {
			"python.exe"
		} else {
			"python"
		});
		let mut vars = Vec::new();
		let base = vec![(String::from("PATH"), String::from("/usr/bin:/bin"))];
		apply_terminal_environment(&mut vars, Some(&base), &python);
		assert!(vars.is_empty(), "a system interpreter adds no environment: {vars:?}");
		let env = lsp_environment(Some(&python));
		assert!(env.path_prepend.is_empty());
		assert!(env.vars.is_empty());
	}

	#[cfg(desktop)]
	#[test]
	fn a_venv_interpreter_puts_its_bin_first_and_keeps_the_path_after_startup_files() {
		let tmp = tempfile::tempdir().expect("temp");
		let python = fake_env(&tmp.path().join(".venv"));
		let bin = python.parent().expect("bin");
		let mut vars = Vec::new();
		let base = vec![(String::from("PATH"), String::from("/usr/bin:/bin"))];
		apply_terminal_environment(&mut vars, Some(&base), &python);
		let root = tmp.path().join(".venv").to_string_lossy().into_owned();
		assert!(vars.iter().any(|(k, v)| k == "VIRTUAL_ENV" && v == &root));
		let path = vars.iter().rev().find(|(k, _)| k == "PATH").expect("PATH");
		let first = std::env::split_paths(&path.1).next().expect("entry");
		assert_eq!(first, bin);
		let prepend = vars
			.iter()
			.rev()
			.find(|(k, _)| k == stencil_term::PATH_PREPEND_ENV)
			.expect("PATH_PREPEND");
		assert!(std::env::split_paths(&prepend.1).any(|entry| entry == bin));
	}
}
