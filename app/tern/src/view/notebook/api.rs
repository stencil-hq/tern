//! The shared window API for notebook cells and asynchronous kernel work.

use mlua::{AnyUserData, Lua};
use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_notebook::{CellKind, Output};

use super::{
	NotebookView, Phase, kernel,
	model::{Cell, Model, Run},
};
use crate::{plugins::pending, view::Tern};

/// A loaded notebook, or the reason it cannot be used yet.
fn view(app: &Tern, id: u64) -> Result<&NotebookView, String> {
	let view = app
		.stage
		.registered::<NotebookView>(id)
		.ok_or_else(|| tr!("blocks.notebook.no_notebook_in_that_block").into_owned())?;
	match &view.phase {
		Phase::Ready => Ok(view),
		Phase::Loading => Err(tr!("blocks.notebook.notebook_is_still_loading").into_owned()),
		Phase::Failed(message) => Err(message.clone()),
	}
}

/// A loaded notebook's model.
fn model(app: &Tern, id: u64) -> Result<&Model, String> {
	view(app, id)?
		.model
		.as_ref()
		.ok_or_else(|| tr!("blocks.notebook.notebook_is_still_loading").into_owned())
}

/// A loaded notebook's mutable model.
fn model_mut(app: &mut Tern, id: u64) -> Result<&mut Model, String> {
	view(app, id)?;
	app.stage
		.registered_mut::<NotebookView>(id)
		.and_then(|v| v.model.as_mut())
		.ok_or_else(|| tr!("blocks.notebook.notebook_is_still_loading").into_owned())
}

/// The complete output value, including rich MIME bundles and tracebacks.
fn output(output: &Output) -> Value {
	match output {
		Output::Stream { name, text } => {
			json!({ "type": "stream", "name": name.name(), "text": text })
		},
		Output::DisplayData { data, metadata, display_id } => json!({
			"type": "display_data", "data": data.0, "metadata": metadata,
			"display_id": display_id,
		}),
		Output::ExecuteResult { count, data, metadata } => json!({
			"type": "execute_result", "count": count, "data": data.0, "metadata": metadata,
		}),
		Output::Error { ename, evalue, traceback } => json!({
			"type": "error", "ename": ename, "evalue": evalue, "traceback": traceback,
		}),
	}
}

/// A cell snapshot with a stable window-local key and full outputs.
fn cell(cell: &Cell) -> Value {
	json!({
		"id": cell.key, "nbformat_id": cell.id, "kind": cell.kind.name(),
		"source": cell.source(), "count": cell.count,
		"state": match cell.run {
			Run::Idle => "idle", Run::Queued => "queued", Run::Running(_) => "running",
		},
		"outputs": cell.outputs.items().iter().map(|item| output(&item.output)).collect::<Vec<_>>(),
	})
}

/// Every cell in document order, with stable ids, source and complete outputs.
pub fn cells(app: &Tern, id: u64) -> Result<Value, String> {
	Ok(Value::Array(model(app, id)?.cells.iter().map(cell).collect()))
}

/// Inserts a cell after `after`, or appends it when `after` is absent.
/// `after = 0` inserts before the first cell. The edit is undoable.
pub fn add(
	app: &mut Tern,
	id: u64,
	kind: CellKind,
	source: &str,
	after: Option<u32>,
) -> Result<u32, String> {
	let model = model_mut(app, id)?;
	let at = match after {
		None => model.cells.len(),
		Some(0) => 0,
		Some(key) => {
			model
				.index(key)
				.ok_or_else(|| tr!("blocks.notebook.no_cell_with_that_id").into_owned())?
				+ 1
		},
	};
	let saved = model.blank(kind, source);
	let key = saved.key;
	model.insert(at, vec![saved]);
	app.render();
	Ok(key)
}

/// Replaces a cell's source as an undoable operation, retaining its outputs.
pub fn edit(app: &mut Tern, id: u64, key: u32, source: &str) -> Result<(), String> {
	let model = model_mut(app, id)?;
	let index = model
		.index(key)
		.ok_or_else(|| tr!("blocks.notebook.no_cell_with_that_id").into_owned())?;
	if model.cells[index].run != Run::Idle {
		return Err(tr!("blocks.notebook.cannot_replace_a_queued_or_running_cell").into_owned());
	}
	model.rewrite(index..index + 1, |_, cell| source.clone_into(&mut cell.source));
	app.render();
	Ok(())
}

/// The kernel's current state, interpreter, input request and failure details.
pub fn status(app: &Tern, id: u64) -> Result<Value, String> {
	Ok(view(app, id)?.kernel.state())
}

/// Runs one cell or all cells, completing with their full output snapshots.
/// Kernel startup and execution happen on workers; the window only polls
/// events.
pub fn run(lua: &Lua, app: &mut Tern, id: u64, key: Option<u32>) -> mlua::Result<AnyUserData> {
	let model = model(app, id).map_err(mlua::Error::runtime)?;
	let keys: Vec<u32> = match key {
		Some(key) if model.get(key).is_some() => vec![key],
		Some(_) => {
			return Err(mlua::Error::runtime(
				tr!("blocks.notebook.no_cell_with_that_id").into_owned(),
			));
		},
		None => model.cells.iter().map(|cell| cell.key).collect(),
	};
	let generations: Vec<u64> = keys
		.iter()
		.filter_map(|key| model.get(*key))
		.map(|cell| cell.generation)
		.collect();
	if keys
		.iter()
		.any(|key| model.get(*key).is_some_and(|cell| cell.run != Run::Idle))
	{
		return Err(mlua::Error::runtime(
			tr!("blocks.notebook.cell_is_already_queued_or_running").into_owned(),
		));
	}
	kernel::run(app, id, &keys);
	app.render();
	let epoch = view(app, id).map_err(mlua::Error::runtime)?.kernel.epoch;
	pending::hold(lua, app, "notebook run", None, move |app, _| {
		let view = match view(app, id) {
			Ok(view) => view,
			Err(message) => return Some(Err(message)),
		};
		if let Some(message) = &view.kernel.dead {
			return Some(Err(message.clone()));
		}
		if view.kernel.epoch != epoch {
			return Some(Err(
				tr!("blocks.notebook.kernel_stopped_or_restarted_during_execution").into_owned(),
			));
		}
		let Some(model) = &view.model else {
			return None;
		};
		for (&key, &generation) in keys.iter().zip(&generations) {
			let Some(cell) = model.get(key) else {
				return Some(Err(tr!("blocks.notebook.cell_removed_during_execution").into_owned()));
			};
			if cell.generation != generation {
				return Some(Err(tr!("blocks.notebook.cell_replaced_during_execution").into_owned()));
			}
			if cell.run != Run::Idle {
				return None;
			}
		}
		let cells = keys
			.iter()
			.filter_map(|key| model.get(*key))
			.map(cell)
			.collect();
		Some(Ok(Value::Array(cells)))
	})
}

/// Awaits `epoch` becoming `Idle`, failing on death, replacement, or close.
fn await_kernel(
	lua: &Lua,
	app: &mut Tern,
	id: u64,
	kind: &'static str,
	epoch: u64,
	dead_fallback: std::borrow::Cow<'static, str>,
) -> mlua::Result<AnyUserData> {
	pending::hold(lua, app, kind, None, move |app, _| {
		let view = match view(app, id) {
			Ok(view) => view,
			Err(message) => return Some(Err(message)),
		};
		if let Some(message) = &view.kernel.dead {
			return Some(Err(message.clone()));
		}
		if view.kernel.epoch != epoch {
			return Some(Err(tr!("blocks.notebook.kernel_stopped_or_restarted_again").into_owned()));
		}
		match view.kernel.chip_state() {
			kernel::Chip::Idle => Some(Ok(view.kernel.state())),
			kernel::Chip::Dead => Some(Err(dead_fallback.clone().into_owned())),
			_ => None,
		}
	})
}

/// Restarts without a confirmation sheet, completing once the new kernel is
/// idle.
pub fn restart(lua: &Lua, app: &mut Tern, id: u64) -> mlua::Result<AnyUserData> {
	view(app, id).map_err(mlua::Error::runtime)?;
	kernel::restart(app, id, kernel::After::Nothing);
	let epoch = view(app, id).map_err(mlua::Error::runtime)?.kernel.epoch;
	await_kernel(
		lua,
		app,
		id,
		"notebook restart",
		epoch,
		tr!("blocks.notebook.kernel_died_during_restart"),
	)
}

/// Checks whether a staged `connect_jupyter` attempt has settled.
#[cfg(desktop)]
fn connect_jupyter_status(view: &NotebookView, attempt: u64) -> Option<Result<Value, String>> {
	if let Some((err_attempt, msg)) = &view.kernel.connect_error
		&& *err_attempt == attempt
	{
		return Some(Err(msg.clone()));
	}
	if view.kernel.connected_attempt == Some(attempt) {
		if let Some(message) = &view.kernel.dead {
			return Some(Err(message.clone()));
		}
		if view.kernel.chip_state() == kernel::Chip::Idle {
			return Some(Ok(view.kernel.state()));
		}
	}
	if view.kernel.connect_seq != attempt {
		return Some(Err(tr!("blocks.notebook.kernel_stopped_or_restarted_again").into_owned()));
	}
	None
}

/// Connects notebook block `id` to a remote Jupyter Server and awaits the
/// kernel becoming idle.
pub fn connect_jupyter(
	lua: &Lua,
	app: &mut Tern,
	id: u64,
	url: &str,
	token: Option<String>,
	kernel_name: Option<String>,
	kernel_id: Option<String>,
) -> mlua::Result<AnyUserData> {
	#[cfg(desktop)]
	{
		view(app, id).map_err(mlua::Error::runtime)?;
		let (parsed, url_token) =
			stencil_notebook::kernel::JupyterTarget::parse(url).map_err(mlua::Error::runtime)?;
		let target = parsed
			.with_kernel(kernel_name, kernel_id)
			.map_err(mlua::Error::runtime)?;
		let resolved_token = token.filter(|s| !s.is_empty()).or(url_token);
		let attempt = kernel::set_jupyter(app, id, target, resolved_token);
		pending::hold(lua, app, "notebook connect_jupyter", None, move |app, _| {
			let view = match view(app, id) {
				Ok(view) => view,
				Err(message) => return Some(Err(message)),
			};
			connect_jupyter_status(view, attempt)
		})
	}
	#[cfg(not(desktop))]
	{
		let _ = (lua, app, id, url, token, kernel_name, kernel_id);
		Err(mlua::Error::runtime(tr!("blocks.notebook.remote_jupyter_requires_desktop").into_owned()))
	}
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeMap;

	use stencil_notebook::{MimeBundle, Notebook, Stream};

	use super::*;

	#[test]
	fn rich_outputs_preserve_mime_values_metadata_and_tracebacks() {
		let data = MimeBundle(BTreeMap::from([
			(String::from("application/json"), json!({ "value": null, "rows": [1, 2] })),
			(String::from("image/png"), json!("aW1hZ2U=")),
			(String::from("text/plain"), json!("x".repeat(20_000))),
		]));
		let display = output(&Output::DisplayData {
			data:       data.clone(),
			metadata:   serde_json::Map::from_iter([(String::from("width"), json!(480))]),
			display_id: Some(String::from("plot")),
		});
		assert_eq!(display["data"]["application/json"], json!({ "value": null, "rows": [1, 2] }));
		assert_eq!(display["data"]["image/png"], "aW1hZ2U=");
		assert_eq!(display["data"]["text/plain"].as_str().unwrap().len(), 20_000);
		assert_eq!(display["metadata"]["width"], 480);
		assert_eq!(display["display_id"], "plot");
		let result =
			output(&Output::ExecuteResult { count: None, data, metadata: serde_json::Map::new() });
		assert!(result["count"].is_null());
		let error = output(&Output::Error {
			ename:     String::from("ValueError"),
			evalue:    String::from("bad value"),
			traceback: vec![String::from("\u{1b}[31mframe\u{1b}[0m")],
		});
		assert_eq!(error["type"], "error");
		assert_eq!(error["ename"], "ValueError");
		assert_eq!(error["traceback"], json!(["\u{1b}[31mframe\u{1b}[0m"]));
	}

	#[test]
	fn snapshots_keep_stable_keys_order_states_and_complete_streams() {
		let waker = stencil_thread::Wake::Noop;
		let mut model = Model::new(Notebook::new(), &waker);
		let key = model.cells[0].key;
		model.cells[0]
			.outputs
			.push(Output::Stream { name: Stream::Stderr, text: String::from("warning\n") });
		model.cells[0].run = Run::Queued;
		let added = model.blank(CellKind::Raw, "raw text");
		model.insert(0, vec![added]);
		let snapshot = cell(model.get(key).unwrap());
		assert_eq!(snapshot["id"], key);
		assert_eq!(snapshot["state"], "queued");
		assert_eq!(snapshot["outputs"][0]["name"], "stderr");
		assert_eq!(snapshot["outputs"][0]["text"], "warning\n");
		assert!(snapshot["count"].is_null());
		assert_eq!(cell(&model.cells[0])["outputs"], json!([]));
	}

	#[test]
	fn shutdown_invalidates_old_kernel_waits_even_without_a_process() {
		let mut runner = kernel::Runner::default();
		let before = runner.epoch;
		runner.shutdown();
		assert_ne!(runner.epoch, before);
		assert!(!runner.started());
	}

	#[test]
	fn jupyter_runner_chip_and_state_show_host_and_hide_tokens() {
		let (parsed, token) = stencil_notebook::kernel::JupyterTarget::parse(
			"https://gpu.example.com:8888/user/alice/lab?token=topsecret",
		)
		.expect("parse");
		assert_eq!(token.as_deref(), Some("topsecret"));
		let target = parsed
			.with_kernel(Some(String::from("python3")), None)
			.expect("kernel");
		let mut runner = kernel::Runner::default();
		runner.jupyter = Some(target);
		runner.info = Some(stencil_notebook::kernel::Info {
			version:        String::from("3.12.0"),
			implementation: String::from("CPython"),
			origin:         stencil_notebook::kernel::KernelOrigin::Server {
				url: String::from("https://gpu.example.com:8888/user/alice"),
			},
			env_name:       None,
			language_info:  serde_json::Map::new(),
		});

		let (_, label, title) = runner.chip();
		assert_eq!(label, "Python 3.12.0");
		assert!(!label.contains("topsecret"));
		assert!(!title.contains("topsecret"));

		let state = runner.state();
		assert_eq!(state["jupyter"], "https://gpu.example.com:8888/user/alice");
		assert!(state["pid"].is_null(), "remote kernel pid must be null, not 0");
		assert!(!state.to_string().contains("topsecret"));

		runner.info = None;
		let (_, pre_label, pre_title) = runner.chip();
		assert_eq!(pre_label, "gpu.example.com:8888 · python3");
		assert!(pre_title.contains("gpu.example.com:8888"));
	}

	#[test]
	fn variables_stamp_invalidates_on_epoch_change_without_pid() {
		let mut app = Tern::new(crate::session::Session::new(
			crate::settings::Settings::default(),
			std::path::PathBuf::from("/tmp"),
			true,
		));
		let id = app
			.session
			.new_notebook(
				crate::session::file::FileRef::local("/work/remote.ipynb"),
				crate::session::file::Where::Default,
			)
			.expect("notebook opens");
		app.render();

		let info = stencil_notebook::kernel::Info {
			version:        String::from("3.12.0"),
			implementation: String::from("CPython"),
			origin:         stencil_notebook::kernel::KernelOrigin::Server {
				url: String::from("https://jupyter.example.com"),
			},
			env_name:       None,
			language_info:  serde_json::Map::new(),
		};
		let view = app
			.stage
			.registered_mut::<NotebookView>(id)
			.expect("notebook view");
		view.model = Some(Model::new(Notebook::new(), &stencil_thread::Wake::Noop));
		view.kernel.info = Some(info.clone());
		let before = super::super::variables::stamp(view).expect("stamp before shutdown");

		view.kernel.shutdown();
		view.kernel.info = Some(info);
		let after = super::super::variables::stamp(view).expect("stamp after shutdown");
		assert_ne!(before, after, "epoch change must invalidate stamp even when pid is None");
	}

	#[test]
	#[cfg(desktop)]
	fn connect_jupyter_status_waits_for_idle_even_after_connected_attempt_is_set() {
		let mut app = Tern::new(crate::session::Session::new(
			crate::settings::Settings::default(),
			std::path::PathBuf::from("/tmp"),
			true,
		));
		let id = app
			.session
			.new_notebook(
				crate::session::file::FileRef::local("/work/remote.ipynb"),
				crate::session::file::Where::Default,
			)
			.expect("notebook opens");
		app.render();

		let view = app
			.stage
			.registered_mut::<NotebookView>(id)
			.expect("notebook view");
		view.kernel.connect_seq = 1;
		assert!(connect_jupyter_status(view, 1).is_none());

		// Even if connected_attempt matches, non-Idle chip state keeps awaiting.
		view.kernel.connected_attempt = Some(1);
		assert_ne!(view.kernel.chip_state(), kernel::Chip::Idle);
		assert!(connect_jupyter_status(view, 1).is_none());
	}
}
