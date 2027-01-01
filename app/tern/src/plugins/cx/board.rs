//! High-level Markdown task boards for Carly and window plugins.

use std::{
	path::PathBuf,
	sync::Arc,
	time::{Duration, Instant},
};

use mlua::{AnyUserData, Lua, Table, UserData, UserDataMethods, Value};
use serde_json::{Value as Json, json};
use stencil_thread::{Qos, blocking};
use tern_plugins::api::json as luajson;

use super::{Shared, app_id, borrow, lua_id};
use crate::{
	plugins::pending,
	session::{file::Where, hosts},
	view::{
		Tern,
		board::{self, api},
	},
};

/// The scoped task-board namespace.
pub(super) struct BoardCx<'a> {
	/// The window the operation belongs to.
	pub(super) app: Shared<'a>,
}

impl UserData for BoardCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("open", |lua, cx, (path, opts): (String, Option<Table>)| {
			let mut app = borrow(&cx.app)?;
			let path = path_in(&app, &path)?;
			let how = match opts
				.as_ref()
				.map(|t| t.get::<Option<String>>("how"))
				.transpose()?
				.flatten()
				.as_deref()
			{
				None | Some("default") => Where::Default,
				Some("beside") => Where::Beside,
				Some("tab") => Where::Tab,
				Some("below") => Where::Below,
				Some("pip") => Where::Pip,
				Some("preview") => Where::Preview,
				Some(_) => {
					return Err(mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_cx_board.how_must_be_default_beside_below_tab")
							.into_owned(),
					));
				},
			};
			let recv = disk_job(move || canonical(path)).map_err(mlua::Error::external)?;
			hold(lua, &mut app, move |app, _| {
				Some(reply(&recv)?.and_then(|path| {
					board::open_resolved(app, hosts::LOCAL, path, how)
						.map(|id| json!(lua_id(id)))
						.ok_or_else(|| {
							stencil_i18n::tr!("cli.plugins_cx_board.this_machine_is_not_attached")
								.into_owned()
						})
				}))
			})
		});
		methods.add_method("boards", |lua, cx, ()| {
			let mut app = borrow(&cx.app)?;
			let mut opened = Vec::new();
			let mut dirs = std::collections::HashSet::new();
			for pane in &app.session.panes {
				if let Some(board) = pane.board() {
					opened.push(json!({"pane":lua_id(pane.id), "path":board.path, "open":true}));
				}
				if hosts::on_this_machine(hosts::host_of(pane.id)) {
					dirs.insert(pane.dir.path.clone());
				}
			}
			let recv = disk_job(move || {
				let mut seen: std::collections::HashSet<PathBuf> = opened
					.iter()
					.filter_map(|v| v["path"].as_str().map(PathBuf::from))
					.collect();
				for dir in dirs {
					let root = dir
						.ancestors()
						.find(|p| p.join(".git").exists())
						.unwrap_or(&dir);
					for dir in [&dir, root] {
						let Ok(entries) = std::fs::read_dir(dir) else {
							continue;
						};
						for entry in entries.flatten() {
							let path = entry.path();
							if !path
								.extension()
								.is_some_and(|e| e.eq_ignore_ascii_case("md"))
							{
								continue;
							}
							let path = canonical(path);
							if seen.contains(&path) {
								continue;
							}
							let name = path
								.file_name()
								.unwrap_or_default()
								.to_string_lossy()
								.to_lowercase();
							let task =
								matches!(name.as_str(), "todo.md" | "tasks.md") || name.contains("kanban");
							let is_board = task
								|| std::fs::read_to_string(&path).is_ok_and(|text| {
									text.contains("kanban-plugin:")
										|| stencil_board::Board::parse(&text).counts() != (0, 0)
								});
							if is_board && seen.insert(path.clone()) {
								opened.push(json!({"path":path, "open":false}));
							}
						}
					}
				}
				opened.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
				json!(opened)
			})
			.map_err(mlua::Error::external)?;
			hold(lua, &mut app, move |_, _| reply(&recv))
		});
		methods.add_method("read", |lua, cx, (board, opts): (Value, Option<Table>)| {
			call(lua, cx, board, "read", options(opts)?)
		});
		methods.add_method("add", |lua, cx, (board, opts): (Value, Table)| {
			call(lua, cx, board, "add", options(Some(opts))?)
		});
		methods.add_method("move", |lua, cx, (card, lane, opts): (String, String, Option<Table>)| {
			let mut args = options(opts)?;
			args["card"] = json!(card);
			args["lane"] = json!(lane);
			card_call(lua, cx, "move", args)
		});
		methods.add_method("check", |lua, cx, (card, done): (String, bool)| {
			card_call(lua, cx, "check", json!({"card":card,"done":done}))
		});
		methods.add_method("edit", |lua, cx, (card, opts): (String, Table)| {
			let mut args = options(Some(opts))?;
			args["card"] = json!(card);
			card_call(lua, cx, "edit", args)
		});
		methods.add_method("remove", |lua, cx, card: String| {
			card_call(lua, cx, "remove", json!({"card":card}))
		});
		methods.add_method("add_lane", |lua, cx, (board, opts): (Value, Table)| {
			call(lua, cx, board, "add_lane", options(Some(opts))?)
		});
		methods.add_method(
			"rename_lane",
			|lua, cx, (board, lane, title): (Value, String, String)| {
				call(lua, cx, board, "rename_lane", json!({"lane":lane,"title":title}))
			},
		);
		methods.add_method("remove_lane", |lua, cx, (board, lane): (Value, String)| {
			call(lua, cx, board, "remove_lane", json!({"lane":lane}))
		});
	}
}

/// Converts a Lua options table, retaining an empty object when absent.
fn options(opts: Option<Table>) -> mlua::Result<Json> {
	let Some(table) = opts else {
		return Ok(json!({}));
	};
	let mut value = luajson::to_json(&Value::Table(table.clone()))?;
	for field in ["tags", "subtasks"] {
		if let Value::Table(items) = table.get::<Value>(field)?
			&& items.pairs::<Value, Value>().next().is_none()
		{
			value[field] = json!([]);
		}
	}
	Ok(value)
}

/// Resolves paths relative to the focused local pane, never a remote cwd.
fn path_in(app: &Tern, text: &str) -> mlua::Result<PathBuf> {
	let path = PathBuf::from(text);
	let path = if path.is_absolute() {
		path
	} else {
		let pane = app.session.focused().ok_or_else(|| {
			mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_board.no_focused_pane_for_relative_board_path")
					.into_owned(),
			)
		})?;
		if !hosts::on_this_machine(hosts::host_of(pane.id)) {
			return Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_board.use_an_absolute_local_board_path_from")
					.into_owned(),
			));
		}
		pane.dir.path.join(path)
	};
	Ok(path)
}

fn canonical(path: PathBuf) -> PathBuf {
	std::fs::canonicalize(&path).unwrap_or(path)
}

/// Uses the card reference's owning board without asking for UI focus: the
/// mounted board whose model generation it names (on any host), else its
/// path on this machine.
fn card_call(
	lua: &Lua,
	cx: &BoardCx<'_>,
	op: &'static str,
	args: Json,
) -> mlua::Result<AnyUserData> {
	let (path, epoch, _) = api::decode(&args["card"]).map_err(mlua::Error::runtime)?;
	let mounted = {
		let app = borrow(&cx.app)?;
		api::by_epoch(&app, epoch)
	};
	let spec = match mounted {
		Some(id) => Value::Integer(lua_id(id)),
		None => Value::String(lua.create_string(path.to_string_lossy().as_bytes())?),
	};
	call(lua, cx, spec, op, args)
}

/// The board pane `id` names.
fn board_pane(app: &Tern, id: u64) -> mlua::Result<u64> {
	app.session
		.pane(id)
		.filter(|p| p.board().is_some())
		.map(|p| p.id)
		.ok_or_else(|| {
			mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_board.no_such_board_pane").into_owned(),
			)
		})
}

/// Runs mounted edits at once and holds the call until their save settles;
/// closed-file work stays off the window thread.
fn call(
	lua: &Lua,
	cx: &BoardCx<'_>,
	spec: Value,
	op: &'static str,
	args: Json,
) -> mlua::Result<AnyUserData> {
	let mut app = borrow(&cx.app)?;
	// A pane id addresses its board on any host; a path, this machine's.
	let id = match spec {
		Value::Integer(id) => app_id(id),
		Value::Number(id) if id.fract() == 0.0 => app_id(id as i64),
		Value::String(text) => {
			let path = path_in(&app, &text.to_str()?)?;
			return path_call(lua, &mut app, path, op, args, canonical);
		},
		_ => {
			return Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_board.board_must_be_a_path_or_board").into_owned(),
			));
		},
	};
	let id = board_pane(&app, id)?;
	operate(lua, &mut app, Target::mounted(id), op, args)
}

fn path_call(
	lua: &Lua,
	app: &mut Tern,
	path: PathBuf,
	op: &'static str,
	args: Json,
	resolve: impl FnOnce(PathBuf) -> PathBuf + Send + 'static,
) -> mlua::Result<AnyUserData> {
	let recv = disk_job(move || resolve(path)).map_err(mlua::Error::external)?;
	operate(lua, app, Target::Resolving(recv), op, args)
}

type Reply = Result<Json, String>;

enum Target {
	Resolving(flume::Receiver<PathBuf>),
	Mounted { id: u64, saving: Option<Json> },
	Closed(flume::Receiver<Reply>),
}

impl Target {
	fn mounted(id: u64) -> Self {
		Self::Mounted { id, saving: None }
	}
}

/// Finds the mounted model after path lookup, or dispatches the closed-file
/// edit.
fn operate(
	lua: &Lua,
	app: &mut Tern,
	mut target: Target,
	op: &'static str,
	mut args: Json,
) -> mlua::Result<AnyUserData> {
	hold(lua, app, move |app, _| {
		loop {
			target = match &mut target {
				Target::Resolving(recv) => match reply(recv)? {
					Err(error) => return Some(Err(error)),
					Ok(path) => {
						if let Some(id) = api::pane(app, &path) {
							Target::mounted(id)
						} else {
							let files = Arc::clone(&app.boards.files);
							let args = std::mem::take(&mut args);
							match disk_job(move || api::closed(&mut files.lock(), &path, op, &args)) {
								Ok(recv) => Target::Closed(recv),
								Err(error) => return Some(Err(error.to_string())),
							}
						}
					},
				},
				Target::Mounted { id, saving } => return live(app, *id, saving, op, &args),
				Target::Closed(recv) => return reply(recv).map(Result::flatten),
			};
		}
	})
}

/// Edits using the mounted model and settles only after its save does.
fn live(
	app: &mut Tern,
	id: u64,
	saving: &mut Option<Json>,
	op: &str,
	args: &Json,
) -> Option<Reply> {
	if app.session.pane(id).is_none() {
		return Some(Err(stencil_i18n::tr!("cli.plugins_cx_board.board_pane_closed").into_owned()));
	}
	if let Some(value) = saving {
		return api::saved(app, id).map(|saved| saved.map(|()| std::mem::take(value)));
	}
	// A newly opened block gets its model at the next render.
	if app.boards.models.get(id).is_none() {
		app.render();
	}
	app.boards.models.get(id)?;
	match api::live(app, id, op, args) {
		Err(e) if e.starts_with("board has not loaded") => None,
		Err(e) => Some(Err(e)),
		Ok((value, false)) => Some(Ok(value)),
		Ok((value, true)) => match api::saved(app, id) {
			Some(saved) => Some(saved.map(|()| value)),
			None => {
				*saving = Some(value);
				None
			},
		},
	}
}

fn disk_job<T: Send + 'static>(
	job: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<flume::Receiver<T>> {
	let (send, recv) = flume::bounded(1);
	blocking::run(Qos::User, move || {
		let _ = send.send(job());
	})?;
	Ok(recv)
}

fn reply<T>(recv: &flume::Receiver<T>) -> Option<Result<T, String>> {
	match recv.try_recv() {
		Ok(value) => Some(Ok(value)),
		Err(flume::TryRecvError::Empty) => None,
		Err(error) => Some(Err(error.to_string())),
	}
}

/// Settles a board operation into the VM that requested it.
fn hold(
	lua: &Lua,
	app: &mut Tern,
	check: impl FnMut(&mut Tern, Instant) -> Option<Reply> + 'static,
) -> mlua::Result<AnyUserData> {
	pending::hold(lua, app, "board", Some(Instant::now() + Duration::from_secs(30)), check)
}

#[cfg(test)]
mod tests {
	use mlua::Value;
	use tern_plugins::vm::Awaitable;

	use super::*;
	use crate::{plugins::test_vm, session::Session, settings::Settings};

	#[test]
	fn board_read_does_not_wait_for_path_lookup() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("tasks.md");
		std::fs::write(&path, "## Todo\n- [ ] Ship the release\n").unwrap();
		let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_owned(), true));
		let vm = test_vm("boards");
		let (release, gate) = flume::bounded::<()>(0);
		let (started, lookup) = flume::bounded(1);
		let wait = path_call(vm.lua(), &mut app, path, "read", json!({}), move |path| {
			started.send(()).unwrap();
			gate
				.recv_timeout(Duration::from_secs(2))
				.expect("the window could not continue while resolving the board path");
			canonical(path)
		})
		.unwrap();
		lookup.recv_timeout(Duration::from_secs(2)).unwrap();
		let id = wait.borrow::<Awaitable>().unwrap().id;
		pending::poll(&mut app);
		assert!(vm.outcome(id).is_none());
		release.send_timeout((), Duration::from_secs(2)).unwrap();

		let deadline = Instant::now() + Duration::from_secs(5);
		let value = loop {
			pending::poll(&mut app);
			if let Some(result) = vm.outcome(id) {
				break result.unwrap();
			}
			assert!(Instant::now() < deadline, "the board read did not settle");
			std::thread::sleep(Duration::from_millis(1));
		};
		let Value::Table(value) = value else {
			panic!("expected a board snapshot")
		};
		let value = luajson::to_json(&Value::Table(value)).unwrap();
		assert_eq!(value["lanes"][0]["cards"][0]["text"], "Ship the release");
	}
}
