//! Python interpreter selection and runnable command rewriting for local file
//! blocks.
//!
//! Discovery lives in [`stencil_notebook::python`] so editors and notebooks
//! find the same virtual environments, interpreters and labels. Workspace
//! choices are stored in [`PythonSettings`](crate::settings::python::PythonSettings);
//! an absent choice means automatic (the nearest environment up from the
//! file, else the login `PATH`).

use std::path::{Path, PathBuf};

#[cfg(test)]
use crate::settings::python::PythonSettings;

/// Whether `path` opens as a Python file.
pub fn is_python_file(path: &Path) -> bool {
	stencil_lsp::registry::language_id_for_path(path) == Some("python")
}

/// The canonical workspace root of a Python file.
pub fn workspace_root(path: &Path) -> PathBuf {
	let root =
		stencil_lsp::registry::find_workspace_root(path, stencil_lsp::registry::PYTHON_ROOT_MARKERS);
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

/// Runs `interpreters_for(dir)` on a worker and wakes `wake` when it ends.
#[cfg(desktop)]
pub fn interpreters_worker(
	dir: PathBuf,
	wake: stencil_thread::Wake,
) -> std::io::Result<flume::Receiver<Vec<stencil_notebook::python::Interpreter>>> {
	let (tx, rx) = flume::bounded(1);
	stencil_thread::Builder::new("python-interpreters", stencil_thread::Qos::User).spawn(
		move || {
			let _ = tx.send(interpreters_for(&dir));
			wake.wake();
		},
	)?;
	Ok(rx)
}

/// Interpreters found for `dir`, most specific first.
pub fn interpreters_for(dir: &Path) -> Vec<stencil_notebook::python::Interpreter> {
	#[cfg(desktop)]
	{
		stencil_notebook::python::discover(dir, login_env().as_deref())
	}
	#[cfg(not(desktop))]
	{
		let _ = dir;
		Vec::new()
	}
}

/// The nearest automatic interpreter for a local `path` (a file or
/// directory): its folder up to the root, then the login environment's active
/// environment and `PATH`.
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

/// Whether `interpreter` belongs to a virtual or conda environment on this
/// machine.
pub fn interpreter_in_env(interpreter: &Path) -> bool {
	#[cfg(desktop)]
	{
		env_root(interpreter).is_some()
	}
	#[cfg(not(desktop))]
	{
		let _ = interpreter;
		false
	}
}

#[cfg(desktop)]
fn env_root(interpreter: &Path) -> Option<PathBuf> {
	let parent = interpreter.parent()?;
	if is_env(parent) {
		return Some(parent.to_path_buf());
	}
	let grandparent = parent.parent()?;
	is_env(grandparent).then(|| grandparent.to_path_buf())
}

#[cfg(desktop)]
fn is_env(dir: &Path) -> bool {
	dir.join("pyvenv.cfg").is_file() || dir.join("conda-meta").is_dir()
}

/// Rewrites a Python runnable's command to use `interpreter`. Automatic
/// system interpreters leave the command as written.
pub fn command_with_interpreter(
	command: &str,
	interpreter: &Path,
	automatic: bool,
	in_env: bool,
) -> String {
	if automatic && !in_env {
		return command.to_owned();
	}
	let python = crate::browse::quote(&interpreter.to_string_lossy());
	if let Some(rest) = command
		.strip_prefix("python3 ")
		.or_else(|| command.strip_prefix("python "))
	{
		return format!("{python} {rest}");
	}
	if command == "pytest" {
		return format!("{python} -m pytest");
	}
	if let Some(rest) = command.strip_prefix("pytest ") {
		return format!("{python} -m pytest {rest}");
	}
	command.to_owned()
}

/// A short name for an interpreter path: its environment's folder name when
/// it is in a venv/conda environment, else the executable's file name.
pub fn label_for(interpreter: &Path) -> String {
	#[cfg(desktop)]
	if let Some(root) = env_root(interpreter)
		&& let Some(name) = root.file_name().and_then(|n| n.to_str())
	{
		return name.to_owned();
	}
	let path = interpreter.to_string_lossy();
	let parts: Vec<&str> = path
		.split(['/', '\\'])
		.filter(|part| !part.is_empty())
		.collect();
	for (i, part) in parts.iter().enumerate() {
		if matches!(*part, ".venv" | "venv" | "env" | ".env")
			&& parts
				.get(i + 1)
				.is_some_and(|next| matches!(*next, "bin" | "Scripts"))
		{
			return (*part).to_owned();
		}
		if *part == "envs"
			&& let Some(name) = parts.get(i + 1)
			&& parts
				.get(i + 2)
				.is_some_and(|next| matches!(*next, "bin" | "Scripts"))
		{
			return (*name).to_owned();
		}
	}
	match parts.last() {
		Some(name) => (*name).to_owned(),
		None => path.into_owned(),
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
	fn explicit_workspace_choice_uses_the_workspace_root() {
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
		assert_eq!(settings.chosen_for(&file), Some(chosen.as_path()));
	}

	#[cfg(desktop)]
	#[test]
	fn automatic_interpreter_resolves_for_a_directory_and_a_file_in_it() {
		let tmp = tempfile::tempdir().expect("temp");
		let root = tmp.path().join("project");
		let pkg = root.join("pkg");
		fs::create_dir_all(&pkg).expect("dirs");
		fs::write(root.join("pyproject.toml"), "[project]\n").expect("marker");
		let near = fake_env(&pkg.join(".venv"));
		assert_eq!(automatic_for(&pkg, Some(&[])), Some(near.clone()));
		assert_eq!(automatic_for(&pkg.join("main.py"), Some(&[])), Some(near));

		let mut settings = PythonSettings::default();
		let chosen = PathBuf::from("/chosen/.venv/bin/python");
		settings.set(&workspace_root(&pkg.join("main.py")), Some(&chosen));
		assert_eq!(settings.chosen_for(&pkg), Some(chosen.as_path()));
		assert_eq!(settings.chosen_for(&pkg.join("main.py")), Some(chosen.as_path()));
	}

	#[cfg(desktop)]
	#[test]
	fn parallel_venvs_use_the_nearest_one_and_no_explicit_choice() {
		let tmp = tempfile::tempdir().expect("temp");
		let root = tmp.path().join("project");
		let near = fake_env(&root.join("pkg/.venv"));
		let far = fake_env(&root.join(".venv"));
		let file = root.join("pkg/main.py");
		assert_eq!(automatic_for(&file, Some(&[])), Some(near));
		assert_eq!(automatic_for(&root.join("other.py"), Some(&[])), Some(far));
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
	fn python_runnables_use_the_workspace_interpreter() {
		let tmp = tempfile::tempdir().expect("temp");
		let python = fake_env(&tmp.path().join("my env/.venv"));
		let posix = crate::browse::quote(&python.to_string_lossy());
		assert_eq!(
			command_with_interpreter("python3 data.py", &python, true, true),
			format!("{posix} data.py")
		);
		assert_eq!(
			command_with_interpreter("python data.py", &python, false, false),
			format!("{posix} data.py")
		);
		assert_eq!(
			command_with_interpreter("pytest test_calc.py -k 'test_add'", &python, true, true),
			format!("{posix} -m pytest test_calc.py -k 'test_add'")
		);
		assert_eq!(
			command_with_interpreter("pytest", &python, true, true),
			format!("{posix} -m pytest")
		);
		assert_eq!(command_with_interpreter("cargo test", &python, true, true), "cargo test");
		let system = PathBuf::from("/usr/bin/python3");
		assert_eq!(
			command_with_interpreter("python3 data.py", &system, true, false),
			"python3 data.py"
		);
		assert_eq!(
			command_with_interpreter("pytest test_calc.py", &system, true, false),
			"pytest test_calc.py"
		);
		assert_eq!(
			command_with_interpreter("python3 data.py", &system, false, false),
			"/usr/bin/python3 data.py"
		);
		assert_eq!(
			command_with_interpreter("pytest test_calc.py", &system, false, false),
			"/usr/bin/python3 -m pytest test_calc.py"
		);
	}

	#[test]
	fn labels_work_without_local_filesystem_access() {
		assert_eq!(label_for(Path::new("/srv/app/.venv/bin/python")), ".venv");
		assert_eq!(label_for(Path::new("C:\\repo\\.venv\\Scripts\\python.exe")), ".venv");
		assert_eq!(label_for(Path::new("/opt/conda/envs/analytics/bin/python")), "analytics");
		assert_eq!(label_for(Path::new("/usr/bin/python3")), "python3");
	}
}
