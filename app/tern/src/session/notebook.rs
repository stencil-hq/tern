//! Notebook blocks: panes holding a Jupyter notebook (`.ipynb`) the way
//! Jupyter Notebook and Jupyter Lab do — cells edited and run against a
//! Python kernel — among the terminals.
//!
//! The session keeps what a block is and how it is arranged
//! ([`NotebookBlock`]: the notebook file, the interpreter chosen for it and
//! the right sheet), which every window shows the same and the published
//! structure restores. The loaded cells, unsaved edits and the kernel are
//! each window's (`crate::view::notebook`). A new notebook is
//! [`NotebookBlock::untitled`]: its path is only where Save would suggest
//! writing it, and nothing exists on disk until it is saved.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use stencil_window::grammar::Grammar;

use super::{
	Body, Pane, Session,
	file::{FileRef, Where},
	hosts::{self, HostId},
};

/// What the right sheet shows (Jupyter Lab's right sidebar panels, one at a
/// time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Grammar)]
#[serde(rename_all = "snake_case")]
pub enum Sheet {
	/// Table of contents from the markdown headings.
	#[op("contents")]
	Contents,
	/// Cell and notebook properties: tags, raw format, metadata.
	#[op("properties")]
	Properties,
	/// The kernel's variables.
	#[op("variables")]
	Variables,
	/// Contextual help following the cursor.
	#[op("help")]
	Help,
}

impl Sheet {
	/// Every sheet, in the toggles' order.
	pub const ALL: [Self; 4] = [Self::Contents, Self::Properties, Self::Variables, Self::Help];

	/// Its label.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Contents => "Contents",
			Self::Properties => "Properties",
			Self::Variables => "Variables",
			Self::Help => "Help",
		}
	}

	/// Its name in world commands and `state`.
	pub const fn code(self) -> &'static str {
		match self {
			Self::Contents => "contents",
			Self::Properties => "properties",
			Self::Variables => "variables",
			Self::Help => "help",
		}
	}

	/// The sheet [`Sheet::code`] names.
	pub fn from_code(code: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|s| s.code() == code)
	}
}

/// The right sheet's default width (px).
pub const SHEET_WIDTH: u16 = 300;

/// The narrowest right sheet (px).
pub const MIN_SHEET_WIDTH: u16 = 220;

/// The widest right sheet (px; the view also keeps it within the block).
pub const MAX_SHEET_WIDTH: u16 = 720;

/// A notebook block: its file and how it is arranged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotebookBlock {
	/// The `.ipynb` file; for an [`untitled`](Self::untitled) block, the
	/// name and folder a save starts from.
	pub path:        PathBuf,
	/// A new notebook that was never saved: it lives in memory only and
	/// Save asks where to put it.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub untitled:    bool,
	/// The interpreter its kernel runs, when one was chosen for this
	/// notebook (otherwise the setting's, else the automatic choice).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub python:      Option<PathBuf>,
	/// Remote Jupyter Server target (URL without auth token), when connected
	/// to one instead of a local Python interpreter.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub jupyter:     Option<stencil_notebook::kernel::JupyterTarget>,
	/// The right sheet shown, if any.
	#[serde(default)]
	pub sheet:       Option<Sheet>,
	/// The right sheet's width (px).
	#[serde(default = "default_sheet_width")]
	pub sheet_width: u16,
}

/// [`NotebookBlock::sheet_width`]'s default.
const fn default_sheet_width() -> u16 {
	SHEET_WIDTH
}

impl NotebookBlock {
	/// A block holding the notebook at `path`.
	pub const fn new(path: PathBuf) -> Self {
		Self {
			path,
			untitled: false,
			python: None,
			jupyter: None,
			sheet: None,
			sheet_width: SHEET_WIDTH,
		}
	}

	/// What it calls itself: the notebook file's name.
	pub fn name(&self) -> &str {
		self
			.path
			.file_name()
			.and_then(|n| n.to_str())
			.unwrap_or("Notebook")
	}
}

impl Pane {
	/// A notebook block in `cwd` (the notebook's folder).
	pub(super) fn notebook_block(id: u64, cwd: PathBuf, block: NotebookBlock) -> Self {
		Self { body: Body::Notebook(Box::new(block)), ..Self::new(id, cwd, None) }
	}

	/// A notebook block's file and arrangement.
	pub fn notebook(&self) -> Option<&NotebookBlock> {
		match &self.body {
			Body::Notebook(block) => Some(block),
			_ => None,
		}
	}

	/// A notebook block's file and arrangement, mutably.
	pub fn notebook_mut(&mut self) -> Option<&mut NotebookBlock> {
		match &mut self.body {
			Body::Notebook(block) => Some(block),
			_ => None,
		}
	}
}

impl Session {
	/// Opens a notebook block holding `file` where `how` says, on its host
	/// (switching the window there); it takes focus. A notebook already open
	/// in a block of that host is focused instead ([`Where::Default`]).
	/// Returns the block's id, `None` when the host is not attached.
	pub fn new_notebook(&mut self, file: FileRef, how: Where) -> Option<u64> {
		if how == Where::Default
			&& let Some(id) = self.notebook_block(&file, false)
		{
			if self.current_host() != file.host {
				self.switch_host(file.host);
			}
			self.focus(id);
			return Some(id);
		}
		self.open_notebook(file.host, NotebookBlock::new(file.path), how)
	}

	/// Opens a new, unsaved notebook beside the focused pane on `file`'s
	/// host that Save suggests writing to `file`'s path; returns the block's
	/// id, `None` when the host is not attached.
	pub fn new_untitled_notebook(&mut self, file: FileRef) -> Option<u64> {
		let block = NotebookBlock { untitled: true, ..NotebookBlock::new(file.path) };
		self.open_notebook(file.host, block, Where::Beside)
	}

	/// The paths the notebook blocks on host `host` hold (untitled ones
	/// too: names a new notebook avoids).
	pub fn notebook_paths(&self, host: HostId) -> Vec<PathBuf> {
		self
			.panes
			.iter()
			.filter(|p| hosts::host_of(p.id) == host)
			.filter_map(Pane::notebook)
			.map(|b| b.path.clone())
			.collect()
	}

	/// Puts `block` on host `host` where `how` says and focuses it.
	fn open_notebook(&mut self, host: HostId, block: NotebookBlock, how: Where) -> Option<u64> {
		self.host(host)?;
		if self.current_host() != host {
			self.switch_host(host);
		}
		let cwd = block
			.path
			.parent()
			.filter(|p| !p.is_empty())
			.map_or_else(|| self.start_dir(), Path::to_path_buf);
		let focus = self.focus_id();
		let id = self.id_on(host);
		self.push_pane(Pane::notebook_block(id, cwd, block));
		self.put(focus, id, how);
		Some(id)
	}

	/// The notebook block in a tab holding `file` (`untitled` blocks count
	/// when asked: they hold no file).
	fn notebook_block(&self, file: &FileRef, untitled: bool) -> Option<u64> {
		self
			.tabs
			.iter()
			.flat_map(super::Tab::blocks)
			.filter(|&id| hosts::host_of(id) == file.host)
			.find(|&id| {
				self
					.pane(id)
					.and_then(Pane::notebook)
					.is_some_and(|b| b.path == file.path && (untitled || !b.untitled))
			})
	}

	/// Changes notebook block `id` with `f`, then marks the session changed
	/// when it did.
	fn edit_notebook(&mut self, id: u64, f: impl FnOnce(&mut NotebookBlock)) {
		let Some(block) = self.pane_mut(id).and_then(Pane::notebook_mut) else {
			return;
		};
		let before = block.clone();
		f(block);
		if *block != before {
			self.touch();
		}
	}

	/// Chooses the interpreter notebook block `id`'s kernel runs (`None`:
	/// the setting's, else the automatic choice).
	pub fn set_notebook_python(&mut self, id: u64, python: Option<PathBuf>) {
		self.edit_notebook(id, |b| {
			b.python = python;
			b.jupyter = None;
		});
	}

	/// Sets notebook block `id`'s remote Jupyter Server target; setting one
	/// clears any local interpreter choice.
	pub fn set_notebook_jupyter(
		&mut self,
		id: u64,
		jupyter: Option<stencil_notebook::kernel::JupyterTarget>,
	) {
		self.edit_notebook(id, |b| {
			if jupyter.is_some() {
				b.python = None;
			}
			b.jupyter = jupyter;
		});
	}

	/// Shows `sheet` (or none) beside notebook block `id`'s cells.
	pub fn set_notebook_sheet(&mut self, id: u64, sheet: Option<Sheet>) {
		self.edit_notebook(id, |b| b.sheet = sheet);
	}

	/// Sets notebook block `id`'s right sheet width (px, clamped).
	pub fn set_notebook_sheet_width(&mut self, id: u64, width: u16) {
		self.edit_notebook(id, |b| b.sheet_width = width.clamp(MIN_SHEET_WIDTH, MAX_SHEET_WIDTH));
	}

	/// Points notebook block `id` at the file it was just saved to (Save
	/// As, Rename); it is no longer untitled.
	pub fn set_notebook_path(&mut self, id: u64, path: PathBuf) {
		self.edit_notebook(id, |b| {
			b.path = path;
			b.untitled = false;
		});
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::{NotebookBlock, Sheet};
	use crate::session::{
		Pane, Session,
		file::{FileRef, Where},
	};

	#[test]
	fn blocks_round_trip_and_minimal_ones_take_defaults() {
		let mut block = NotebookBlock::new(PathBuf::from("/work/analysis.ipynb"));
		block.python = Some(PathBuf::from("/work/.venv/bin/python"));
		block.sheet = Some(Sheet::Variables);
		assert_eq!(block.name(), "analysis.ipynb");
		let back: NotebookBlock =
			serde_json::from_str(&serde_json::to_string(&block).expect("save")).expect("load");
		assert_eq!(back, block);
		let old: NotebookBlock = serde_json::from_str(r#"{"path":"/a.ipynb"}"#).expect("minimal");
		assert_eq!(old, NotebookBlock::new(PathBuf::from("/a.ipynb")));
	}

	#[test]
	fn opening_a_notebook_again_focuses_its_block_unless_asked_for_another() {
		let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
		let path = PathBuf::from("/work/a.ipynb");
		let first = s
			.new_notebook(FileRef::local(path.clone()), Where::Default)
			.expect("opens");
		assert_eq!(s.pane(first).map(|p| p.dir.path.clone()), Some(PathBuf::from("/work")));
		let shell = s.new_notebook(FileRef::local("/work/b.ipynb"), Where::Default);
		let shell = shell.expect("opens");
		assert_ne!(shell, first);
		assert_eq!(s.new_notebook(FileRef::local(path.clone()), Where::Default), Some(first));
		assert_eq!(s.focus_id(), Some(first));
		let second = s
			.new_notebook(FileRef::local(path), Where::Beside)
			.expect("opens");
		assert_ne!(second, first, "an explicit placement opens another block");
		assert!(s.pane(second).and_then(Pane::notebook).is_some());
	}

	#[test]
	fn setters_change_only_what_differs_and_clamp_widths() {
		let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
		let id = s
			.new_notebook(FileRef::local("/work/a.ipynb"), Where::Default)
			.expect("opens");
		s.set_notebook_sheet_width(id, 5);
		s.set_notebook_sheet(id, Some(Sheet::Help));
		let block = s.pane(id).and_then(Pane::notebook).expect("block");
		assert_eq!((block.sheet_width, block.sheet), (super::MIN_SHEET_WIDTH, Some(Sheet::Help)));
		for sheet in Sheet::ALL {
			assert_eq!(Sheet::from_code(sheet.code()), Some(sheet));
		}
	}

	#[test]
	fn jupyter_target_round_trips_and_excludes_local_python() {
		let (parsed, token) = stencil_notebook::kernel::JupyterTarget::parse(
			"https://example.com:8443/user/alice/lab?token=secret",
		)
		.expect("parse");
		assert_eq!(token.as_deref(), Some("secret"));
		let target = parsed
			.with_kernel(Some(String::from("python3")), None)
			.expect("kernel");

		let mut block = NotebookBlock::new(PathBuf::from("/work/remote.ipynb"));
		block.jupyter = Some(target.clone());
		let encoded = serde_json::to_string(&block).expect("save");
		assert!(!encoded.contains("secret"));
		let back: NotebookBlock = serde_json::from_str(&encoded).expect("load");
		assert_eq!(back, block);

		let legacy: NotebookBlock = serde_json::from_str(r#"{"path":"/a.ipynb"}"#).expect("legacy");
		assert_eq!(legacy.jupyter, None);

		let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
		let id = s
			.new_notebook(FileRef::local("/work/remote.ipynb"), Where::Default)
			.expect("opens");
		s.set_notebook_python(id, Some(PathBuf::from("/work/.venv/bin/python")));
		s.set_notebook_jupyter(id, Some(target.clone()));
		let block = s.pane(id).and_then(Pane::notebook).expect("block");
		assert_eq!(block.jupyter.as_ref(), Some(&target));
		assert_eq!(block.python, None);

		s.set_notebook_python(id, None);
		let block = s.pane(id).and_then(Pane::notebook).expect("block");
		assert_eq!(block.jupyter, None);
		assert_eq!(block.python, None);
	}

	#[test]
	fn session_structure_deserialization_sanitizes_tokens_and_rejects_credentials() {
		let (parsed, _) =
			stencil_notebook::kernel::JupyterTarget::parse("https://example.com:8443/user/alice")
				.expect("parse");
		let target = parsed
			.with_kernel(Some(String::from("python3")), None)
			.expect("kernel");

		let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
		let id = s
			.new_notebook(FileRef::local("/work/remote.ipynb"), Where::Default)
			.expect("opens");
		s.set_notebook_jupyter(id, Some(target.clone()));

		let clean_json =
			serde_json::to_string(&s.structure(crate::session::hosts::LOCAL)).expect("serialize");
		let round_tripped: crate::session::attach::Structure =
			serde_json::from_str(&clean_json).expect("clean structure parses");
		let round_tripped_target = round_tripped
			.panes
			.iter()
			.find_map(|p| p.notebook.as_ref()?.jupyter.as_ref())
			.expect("jupyter target preserved");
		assert_eq!(round_tripped_target, &target);

		let bad_creds_json = clean_json.replace(
			"https://example.com:8443/user/alice",
			"https://user:pass@example.com:8443/user/alice",
		);
		assert!(
			serde_json::from_str::<crate::session::attach::Structure>(&bad_creds_json).is_err(),
			"embedded URL credentials must be rejected on deserialization"
		);

		let leaked_token_json = clean_json.replace(
			"https://example.com:8443/user/alice",
			"https://example.com:8443/user/alice/lab?token=leaked",
		);
		let sanitized: crate::session::attach::Structure =
			serde_json::from_str(&leaked_token_json).expect("token URL sanitizes");
		let sanitized_target = sanitized
			.panes
			.iter()
			.find_map(|p| p.notebook.as_ref()?.jupyter.as_ref())
			.expect("jupyter target present");
		assert_eq!(sanitized_target.url(), "https://example.com:8443/user/alice");
		assert_eq!(sanitized_target.kernel_name(), Some("python3"));
		assert!(
			!serde_json::to_string(&sanitized)
				.expect("re-serialize")
				.contains("leaked")
		);
	}
}
