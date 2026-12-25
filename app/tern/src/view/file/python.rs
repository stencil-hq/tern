//! Python interpreter choice on local file blocks: the toolbar chip, its
//! picker, workspace persistence and the LSP restart when the choice changes.

use std::path::PathBuf;

use stencil_editor::file::PythonStatus;
use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_kit::{ToastLevel, toast_level};
use stencil_notebook::python::Interpreter;
use stencil_window::system::FileFilter;

use super::*;
use crate::{
	python as py,
	session::{Session, file::FileBlock, hosts::on_this_machine},
	view::{
		Tern, pathask,
		pathask::{PathAsk, PathKind},
	},
};

/// Window-side state for interpreter pickers on file blocks.
#[derive(Default)]
pub(in crate::view) struct ViewState {
	/// Local interpreter discovery workers, by file block.
	listings: HashMap<u64, flume::Receiver<Vec<Interpreter>>>,
}

/// The Python chip for `block`, when its file is a local Python file.
pub(super) fn file_status(session: &Session, block: &FileBlock) -> Option<PythonStatus> {
	if block.is_note() || !py::is_python_file(&block.file.path) || !on_this_machine(block.file.host)
	{
		return None;
	}
	if let Some(path) = session.settings.python.chosen_for(&block.file.path) {
		return Some(PythonStatus {
			label:     py::label_for(path),
			path:      path.to_string_lossy().into_owned(),
			automatic: false,
		});
	}
	Some(match py::automatic_for(&block.file.path, py::login_env().as_deref()) {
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

/// Requests interpreters for `block`'s file on this machine; whether a
/// listing is under way.
pub(super) fn request_interpreters(app: &mut Tern, block: u64) -> bool {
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
	let dir = file.dir();
	#[cfg(desktop)]
	{
		let wake = app.files.waker.clone();
		let (tx, rx) = flume::bounded(1);
		let spawned = stencil_thread::Builder::new("file-interpreters", stencil_thread::Qos::User)
			.spawn(move || {
				let _ = tx.send(py::interpreters_for(&dir));
				wake.wake();
			});
		match spawned {
			Ok(_) => {
				app.files.python.listings.insert(block, rx);
				return true;
			},
			Err(error) => {
				toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("blocks.notebook.couldn_t_list_the_interpreters"),
					&error.to_string(),
				);
			},
		}
	}
	#[cfg(not(desktop))]
	{
		toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.couldn_t_list_the_interpreters"),
			&tr!("blocks.notebook.this_device_can_t_run_python"),
		);
	}
	false
}

/// Applies interpreter discovery workers that landed.
pub(super) fn poll(app: &mut Tern) -> bool {
	let mut landed = false;
	let ids: Vec<u64> = app.files.python.listings.keys().copied().collect();
	for id in ids {
		let result = app.files.python.listings.get(&id).map(|rx| rx.try_recv());
		match result {
			Some(Ok(found)) => {
				app.files.python.listings.remove(&id);
				interpreters_found(app, id, Ok(found));
				landed = true;
			},
			Some(Err(flume::TryRecvError::Disconnected)) => {
				app.files.python.listings.remove(&id);
				interpreters_found(
					app,
					id,
					Err(tr!("blocks.notebook.couldn_t_list_the_interpreters").into_owned()),
				);
				landed = true;
			},
			Some(Err(flume::TryRecvError::Empty)) | None => {},
		}
	}
	landed
}

/// Applies an interpreter listing that landed for `block`.
pub(in crate::view) fn interpreters_found(
	app: &mut Tern,
	block: u64,
	found: Result<Vec<Interpreter>, String>,
) {
	super::language::interpreters_landed(app, block, found);
}

/// Persists a chosen interpreter (or automatic when `None`) for the block's
/// workspace and restarts its language servers.
pub(super) fn choose_interpreter(app: &mut Tern, block: u64, interpreter: Option<PathBuf>) {
	let Some(file) = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
	else {
		return;
	};
	let host = file.host;
	if !on_this_machine(host) {
		return;
	}
	let root = py::workspace_root(&file.path);
	app.session
		.settings
		.python
		.set(&root, interpreter.as_deref());
	app.session.save_settings();
	#[cfg(native)]
	if !app.session.ephemeral()
		&& let Err(error) = app.session.settings.save_now()
	{
		tracing::warn!(error = %error, "cannot write the Python interpreter choice");
	}
	lsp::restart_python_workspace(app, host, &file.path);
	app.render();
}

/// `Choose…`: asks for an interpreter path on this machine.
pub(super) fn choose_path(app: &mut Tern, block: u64) {
	let Some(file) = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
	else {
		return;
	};
	let host = file.host;
	if !on_this_machine(host) {
		return;
	}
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
			host,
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
