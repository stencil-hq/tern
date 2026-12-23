//! Notebook cells and kernel execution shared by plugins and Carly.

use mlua::{Table, UserData, UserDataMethods};
use tern_plugins::api::json;

use super::{Shared, app_id, borrow, lua_id};
use crate::{
	session::file::{FileRef, Where},
	view::notebook,
};

/// A scoped window's notebook operations, exposed as `cx.notebook`.
pub(super) struct NotebookCx<'a> {
	/// The window the call belongs to.
	pub(super) app: Shared<'a>,
}

impl UserData for NotebookCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("open", |_, cx, path: String| {
			let mut app = borrow(&cx.app)?;
			// A path on the focused host, as the window's other opens take it.
			let file = FileRef { host: app.session.current_host(), path: path.into() };
			let id = notebook::open_file(&mut app, file, Where::Beside).ok_or_else(|| {
				mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_notebook.could_not_open_notebook").into_owned(),
				)
			})?;
			Ok(lua_id(id))
		});
		methods.add_method("cells", |lua, cx, nb: i64| {
			let app = borrow(&cx.app)?;
			let cells = notebook::api::cells(&app, app_id(nb)).map_err(mlua::Error::runtime)?;
			json::from_json(lua, &cells)
		});
		methods.add_method("run", |lua, cx, (nb, opts): (i64, Table)| {
			let cell: Option<u32> = opts.get("cell")?;
			let all = opts.get::<Option<bool>>("all")?.unwrap_or(false);
			if cell.is_some() == all {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_notebook.notebook_run_needs_exactly_one_of_cell")
						.into_owned(),
				));
			}
			let mut app = borrow(&cx.app)?;
			notebook::api::run(lua, &mut app, app_id(nb), cell)
		});
		methods.add_method("add", |_, cx, (nb, opts): (i64, Table)| {
			let kind: String = opts.get("kind")?;
			let kind = match kind.as_str() {
				"code" => stencil_notebook::CellKind::Code,
				"markdown" => stencil_notebook::CellKind::Markdown,
				"raw" => stencil_notebook::CellKind::Raw,
				_ => {
					return Err(mlua::Error::runtime(
						stencil_i18n::tr!("cli.plugins_cx_notebook.cell_kinds_code_markdown_raw")
							.into_owned(),
					));
				},
			};
			let source: String = opts.get("source")?;
			let after: Option<u32> = opts.get("after")?;
			let mut app = borrow(&cx.app)?;
			notebook::api::add(&mut app, app_id(nb), kind, &source, after)
				.map_err(mlua::Error::runtime)
		});
		methods.add_method("edit", |_, cx, (nb, cell, source): (i64, u32, String)| {
			let mut app = borrow(&cx.app)?;
			notebook::api::edit(&mut app, app_id(nb), cell, &source).map_err(mlua::Error::runtime)
		});
		methods.add_method("kernel_status", |lua, cx, nb: i64| {
			let app = borrow(&cx.app)?;
			let state = notebook::api::status(&app, app_id(nb)).map_err(mlua::Error::runtime)?;
			json::from_json(lua, &state)
		});
		methods.add_method("kernel_restart", |lua, cx, nb: i64| {
			let mut app = borrow(&cx.app)?;
			notebook::api::restart(lua, &mut app, app_id(nb))
		});
		methods.add_method(
			"connect_jupyter",
			|lua, cx, (nb, url, opts): (i64, String, Option<Table>)| {
				let (token, kernel_name, kernel_id) = match opts {
					Some(opts) => (
						opts.get::<Option<String>>("token")?,
						opts.get::<Option<String>>("kernel_name")?,
						opts.get::<Option<String>>("kernel_id")?,
					),
					None => (None, None, None),
				};
				let mut app = borrow(&cx.app)?;
				notebook::api::connect_jupyter(
					lua,
					&mut app,
					app_id(nb),
					&url,
					token,
					kernel_name,
					kernel_id,
				)
			},
		);
	}
}
