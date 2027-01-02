//! Headless world commands for Files (Explorer) blocks (`view::world`):
//! open a Files block, switch view modes (`grid`, `list`, `columns`,
//! `gallery`), select an entry, toggle Quick Look, and wait for
//! listings/thumbnails/previews to settle.

use std::path::PathBuf;

use stencil_harness::{CommandError, Settle};
use stencil_window::grammar::Grammar;

use crate::{
	session::{explorer::ViewMode, file::Where},
	view::Tern,
};

/// Settle time after an explorer command (ms).
const SETTLED_MS: f64 = 350.0;

/// World commands for Files (Explorer) blocks.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Opens a Files block in the focused pane's directory.
	#[op("explorer open")]
	Open,
	/// Opens a Files block at `path`.
	#[op("explorer open {path}")]
	OpenAt(String),
	/// Switches the focused Files block's view mode (`grid`, `list`, `columns`,
	/// `gallery`).
	#[op("explorer mode {mode}")]
	Mode(String),
	/// Selects the first entry whose name matches `name`.
	#[op("explorer select {name}")]
	Select(String),
	/// Toggles the Space full-pane Quick Look overlay.
	#[op("explorer quicklook")]
	QuickLook,
	/// Toggles the right Preview / Inspector pane.
	#[op("explorer preview")]
	Preview,
	/// Sets the inline filter query.
	#[op("explorer filter {query...}")]
	Filter(String),
	/// Waits until the focused Files block's listing, thumbnails and preview
	/// have settled.
	#[op("explorer wait")]
	Wait,
}

/// Runs one Explorer world command.
pub fn run(app: &mut Tern, cmd: Script) -> Result<Settle<Tern>, CommandError> {
	let settle_until = || Settle::Until { done: wait_settled, then: SETTLED_MS };
	match cmd {
		Script::Open => {
			app.session.open_explorer(None, Where::Tab);
			app.render();
			Ok(settle_until())
		},
		Script::OpenAt(path) => {
			let dir = PathBuf::from(path);
			let host = app.session.current_host();
			app.session.new_explorer(host, dir, Where::Tab);
			app.render();
			Ok(settle_until())
		},
		Script::Mode(mode) => {
			let Some(id) = focused_explorer(app) else {
				return Err(CommandError::Failed(String::from("no focused Files block")));
			};
			let parsed = match mode.to_ascii_lowercase().as_str() {
				"list" => ViewMode::List,
				"grid" => ViewMode::Grid,
				"columns" => ViewMode::Columns,
				"gallery" => ViewMode::Gallery,
				_ => return Err(CommandError::Failed(format!("unknown mode `{mode}`"))),
			};
			app.session.update_explorer(id, |b| b.mode = parsed);
			app.render();
			Ok(settle_until())
		},
		Script::Select(name) => {
			let Some(id) = focused_explorer(app) else {
				return Err(CommandError::Failed(String::from("no focused Files block")));
			};
			let found = app
				.stage
				.registered_mut::<crate::view::explorer::ExplorerView>(id)
				.and_then(|v| {
					let idx = v.visible.iter().position(|e| e.name == name)?;
					let path = v.visible[idx].path.clone();
					v.selected.clear();
					v.selected.insert(path);
					v.cursor = Some(idx);
					v.anchor = Some(idx);
					Some(idx)
				});
			if found.is_none() {
				return Err(CommandError::Failed(format!("entry `{name}` not found")));
			}
			app.render();
			Ok(settle_until())
		},
		Script::QuickLook => {
			let Some(id) = focused_explorer(app) else {
				return Err(CommandError::Failed(String::from("no focused Files block")));
			};
			super::toggle_quicklook(app, id);
			Ok(Settle::After(SETTLED_MS))
		},
		Script::Preview => {
			let Some(id) = focused_explorer(app) else {
				return Err(CommandError::Failed(String::from("no focused Files block")));
			};
			app.session
				.update_explorer(id, |b| b.preview_open = !b.preview_open);
			app.render();
			Ok(Settle::After(SETTLED_MS))
		},
		Script::Filter(query) => {
			let Some(id) = focused_explorer(app) else {
				return Err(CommandError::Failed(String::from("no focused Files block")));
			};
			super::set_filter(app, id, query);
			Ok(Settle::After(SETTLED_MS))
		},
		Script::Wait => Ok(settle_until()),
	}
}

fn focused_explorer(app: &Tern) -> Option<u64> {
	let id = app.session.focus_id()?;
	app.session.pane(id)?.is_explorer().then_some(id)
}

fn wait_settled(app: &Tern) -> bool {
	let Some(id) = focused_explorer(app) else {
		return true;
	};
	let Some(view) = app
		.stage
		.registered::<crate::view::explorer::ExplorerView>(id)
	else {
		return false;
	};
	let dir_ready = view.backend.opened || view.backend.error.is_some();
	let rel =
		stencil_files::proto::rel_of(&view.backend.root, &view.backend.current).unwrap_or_default();
	let listed = view.backend.tree.resolve(&rel).is_some_and(|ix| {
		!matches!(
			view.backend.tree.load(ix),
			stencil_files::model::Load::Unloaded | stencil_files::model::Load::Loading
		)
	});
	let preview_ready = view.preview.target.is_none() || view.preview.succeeded.is_some();
	dir_ready
		&& (listed || view.backend.error.is_some())
		&& preview_ready
		&& !app.explorer.thumbs.pending(&view.backend)
}
