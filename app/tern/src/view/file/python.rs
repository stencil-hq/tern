//! Local Python interpreter resolution and window-side state for file blocks'
//! interpreter selector and runnable commands.

use std::path::{Path, PathBuf};

use stencil_editor::file::PythonStatus;
use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::{ToastLevel, toast_level};
use stencil_notebook::python::Interpreter;
use stencil_window::system::FileFilter;

use super::*;
use crate::{
	python as py,
	session::{file::FileRef, hosts::on_this_machine},
	view::{
		Tern, pathask,
		pathask::{PathAsk, PathKind},
	},
};

/// Window-side Python state: local interpreter discovery workers and cached
/// listings, keyed by folder.
#[derive(Default)]
pub(in crate::view) struct ViewState {
	/// Local interpreter discovery workers, by folder.
	listings:     HashMap<PathBuf, flume::Receiver<Vec<Interpreter>>>,
	/// Finished interpreter listings, by folder.
	interpreters: HashMap<PathBuf, Result<Vec<Interpreter>, String>>,
}

/// Whether `block` is a local Python source file, including an extensionless
/// script whose shebang the document language resolver recognized.
pub(in crate::view) fn is_python_block(app: &Tern, block: u64) -> bool {
	let Some(block_ref) = app.session.pane(block).and_then(Pane::file) else {
		return false;
	};
	if block_ref.is_note() || !on_this_machine(block_ref.file.host) {
		return false;
	}
	if py::is_python_file(&block_ref.file.path) {
		return true;
	}
	app.files.doc_of_block(block).is_some_and(|doc| {
		doc.file == block_ref.file && super::lsp::doc_language(doc) == Some("python")
	})
}

/// The Python status for `block`, when its local file is Python.
pub(in crate::view) fn file_status(app: &Tern, block: u64) -> Option<PythonStatus> {
	let block_ref = app.session.pane(block).and_then(Pane::file)?;
	if !is_python_block(app, block) {
		return None;
	}
	let settings = &app.session.settings.python;
	if let Some(path) = settings.chosen_for(&block_ref.file.path) {
		return Some(PythonStatus {
			label:     py::label_for(path),
			path:      path.to_string_lossy().into_owned(),
			automatic: false,
		});
	}
	let automatic = py::automatic_for(&block_ref.file.path, py::login_env().as_deref());
	Some(match automatic {
		Some(path) => PythonStatus {
			label:     py::label_for(&path),
			path:      path.to_string_lossy().into_owned(),
			automatic: true,
		},
		None => PythonStatus {
			label:     tr!("blocks.notebook.automatic").into_owned(),
			path:      String::new(),
			automatic: true,
		},
	})
}

/// The interpreter listing cached for `block`'s folder, if it landed.
pub(in crate::view) fn listed(app: &Tern, block: u64) -> Option<Result<Vec<Interpreter>, String>> {
	let block = app.session.pane(block)?.file()?;
	app.files
		.python
		.interpreters
		.get(&block.file.dir())
		.cloned()
}

/// Rewrites a Python runnable's command to `block`'s workspace interpreter.
pub(in crate::view) fn command_for(app: &Tern, block: u64, command: &str) -> String {
	let Some(status) = file_status(app, block) else {
		return command.to_owned();
	};
	if status.path.is_empty() {
		return command.to_owned();
	}
	let in_env = if status.automatic {
		py::interpreter_in_env(Path::new(&status.path))
	} else {
		true
	};
	py::command_with_interpreter(command, Path::new(&status.path), status.automatic, in_env)
}

/// Starts fetching the interpreter listing for local Python file `block` when
/// needed.
pub(in crate::view) fn prepare(app: &mut Tern, block: u64) {
	if !is_python_block(app, block) {
		return;
	}
	let Some(file) = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.map(|block| block.file.clone())
	else {
		return;
	};
	request_interpreters(app, &file.dir());
}

/// Requests interpreters for local `dir`, once for each folder.
fn request_interpreters(app: &mut Tern, dir: &Path) {
	let key = dir.to_path_buf();
	if app
		.files
		.python
		.interpreters
		.get(&key)
		.is_some_and(Result::is_ok)
		|| app.files.python.listings.contains_key(&key)
	{
		return;
	}
	#[cfg(desktop)]
	{
		match py::interpreters_worker(key.clone(), app.files.waker.clone()) {
			Ok(rx) => {
				app.files.python.listings.insert(key, rx);
			},
			Err(error) => {
				let why = error.to_string();
				toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("blocks.notebook.couldn_t_list_the_interpreters"),
					&why,
				);
				app.files.python.interpreters.insert(
					key,
					Err(
						tr!("blocks.notebook.couldn_t_list_the_interpreters").into_owned() + ": " + &why,
					),
				);
			},
		}
	}
	#[cfg(not(desktop))]
	{
		let why = tr!("blocks.notebook.this_device_can_t_run_python").into_owned();
		toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.couldn_t_list_the_interpreters"),
			&why,
		);
		app.files.python.interpreters.insert(key, Err(why));
	}
}

/// Applies interpreter discovery workers that finished.
pub(super) fn poll(app: &mut Tern) -> bool {
	let mut landed = false;
	let keys: Vec<_> = app.files.python.listings.keys().cloned().collect();
	for key in keys {
		let result = app
			.files
			.python
			.listings
			.get(&key)
			.map(flume::Receiver::try_recv);
		match result {
			Some(Ok(found)) => {
				app.files.python.listings.remove(&key);
				app.files.python.interpreters.insert(key, Ok(found));
				landed = true;
			},
			Some(Err(flume::TryRecvError::Disconnected)) => {
				app.files.python.listings.remove(&key);
				app.files.python.interpreters.insert(
					key,
					Err(tr!("blocks.notebook.couldn_t_list_the_interpreters").into_owned()),
				);
				landed = true;
			},
			Some(Err(flume::TryRecvError::Empty)) | None => {},
		}
	}
	if landed {
		super::python_menu::refresh(app);
	}
	landed
}

/// Forgets a cached interpreter listing so reopening the selector retries.
pub(in crate::view) fn forget_interpreters(app: &mut Tern, block: u64) {
	let Some(file) = app.session.pane(block).and_then(Pane::file) else {
		return;
	};
	app.files.python.interpreters.remove(&file.file.dir());
}

/// Persists a chosen interpreter (or automatic when `None`) for the local
/// block's workspace.
pub(in crate::view) fn choose_interpreter(
	app: &mut Tern,
	block: u64,
	interpreter: Option<PathBuf>,
) -> bool {
	let Some(file) = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
	else {
		return false;
	};
	if !on_this_machine(file.host) {
		return false;
	}
	apply_local_choice(app, &file, interpreter.as_deref());
	app.render();
	true
}

fn apply_local_choice(app: &mut Tern, file: &FileRef, interpreter: Option<&Path>) {
	let root = py::workspace_root(&file.path);
	app.session.settings.python.set(&root, interpreter);
	app.session.save_settings();
	#[cfg(native)]
	if !app.session.ephemeral()
		&& let Err(error) = app.session.settings.save_now()
	{
		tracing::warn!(error = %error, "cannot write the Python interpreter choice");
	}
}

/// `Choose…`: asks for an interpreter path.
pub(in crate::view) fn choose_path(app: &mut Tern, block: u64) {
	let Some(file) = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
	else {
		return;
	};
	let (kind, filters) = if cfg!(windows) {
		(PathKind::Open { exts: vec![String::from("exe")] }, vec![FileFilter {
			name:       tr!("blocks.notebook.programs_exe").into_owned(),
			extensions: vec![String::from("exe")],
		}])
	} else {
		(PathKind::File, Vec::new())
	};
	pathask::ask(
		app,
		PathAsk {
			host: file.host,
			dir: None,
			title: tr!("blocks.notebook.choose_a_python_interpreter").into_owned(),
			kind,
			button: Some(tr!("blocks.notebook.use").into_owned()),
			filters,
		},
		move |app, file| {
			if let Some(file) = file {
				choose_interpreter(app, block, Some(file.path));
			}
		},
	);
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{session::Session, settings::Settings};

	#[test]
	fn runnables_use_the_workspace_interpreter() {
		let dir = tempfile::tempdir().expect("tempdir");
		let project = dir.path().join("project");
		std::fs::create_dir_all(&project).expect("project");
		#[cfg(desktop)]
		let python = {
			let venv = project.join(".venv");
			std::fs::create_dir_all(venv.join(if cfg!(windows) { "Scripts" } else { "bin" }))
				.expect("venv bin");
			std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").expect("cfg");
			let python = venv
				.join(if cfg!(windows) { "Scripts" } else { "bin" })
				.join(if cfg!(windows) {
					"python.exe"
				} else {
					"python"
				});
			std::fs::write(&python, "").expect("python");
			python.canonicalize().expect("python path")
		};
		let file = project.join("main.py");
		std::fs::write(&file, "print(1)\n").expect("python file");
		let file = file.canonicalize().expect("canonical");
		let mut session = Session::new(Settings::default(), project, true);
		let id = session
			.open_file(&Open::new(FileRef::local(file), Where::Tab))
			.expect("file block")
			.id;
		let app = Tern::new(session);
		let command = command_for(&app, id, "pytest main.py -k 'test_one'");
		#[cfg(desktop)]
		{
			let python = python.to_string_lossy();
			assert_eq!(command_for(&app, id, "python3 main.py"), format!("{python} main.py"));
			assert_eq!(command, format!("{python} -m pytest main.py -k 'test_one'"));
		}
		#[cfg(not(desktop))]
		let _ = command;
	}

	#[test]
	fn local_choice_is_saved_for_the_workspace_root() {
		let dir = tempfile::tempdir().expect("tempdir");
		let project = dir.path().join("project");
		std::fs::create_dir_all(&project).expect("project");
		std::fs::write(project.join("pyproject.toml"), "[project]\n").expect("marker");
		let file = project.join("main.py");
		std::fs::write(&file, "print(1)\n").expect("file");
		let file = file.canonicalize().expect("canonical");
		let mut app = Tern::new(Session::new(Settings::default(), project.clone(), true));
		let id = app
			.session
			.open_file(&Open::new(FileRef::local(file), Where::Tab))
			.expect("file block")
			.id;
		let chosen = PathBuf::from("/chosen/.venv/bin/python");
		assert!(choose_interpreter(&mut app, id, Some(chosen.clone())));
		assert_eq!(app.session.settings.python.chosen_for(&project), Some(chosen.as_path()));
	}
}
