//! SQLite blocks: panes holding a SQLite database (its structure, data,
//! SQL and pragmas) among the terminals.
//!
//! The session keeps what a block is and how it is arranged
//! ([`SqliteBlock`]: the database, the area shown, the right sheet and the
//! log drawer, and DB4S's project state — browse settings per table, SQL
//! tabs, plot settings — as a [`Project`]), which every window shows the
//! same and the published structure restores. The connection, the schema
//! and every edit in flight are each window's (`crate::view::sqlite`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use stencil_db::sqlite::project::Project;
use stencil_window::grammar::Grammar;

use super::{Body, Pane, Session, file::Where, hosts};

/// What a block without a file calls itself (its header, tab and palette
/// rows).
pub const MEMORY_TITLE: &str = "In-memory database";

/// The database a block holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
	/// A database file.
	File {
		/// Its path.
		path:      PathBuf,
		/// Opened read-only (asked for; a file Tern can't write opens
		/// read-only either way).
		#[serde(default)]
		read_only: bool,
	},
	/// A database in memory (`:memory:`), gone when the block closes.
	Memory,
}

impl Target {
	/// The database file, if any.
	pub fn path(&self) -> Option<&Path> {
		match self {
			Self::File { path, .. } => Some(path),
			Self::Memory => None,
		}
	}

	/// Whether it was asked to open read-only.
	pub const fn read_only(&self) -> bool {
		matches!(self, Self::File { read_only: true, .. })
	}
}

/// How a block's view starts its database when it mounts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Start {
	/// Restored from a saved session: it reopens when the settings say so
	/// (`reopen_on_restore`), else it waits for Open.
	#[default]
	Restored,
	/// Opened just now: open the file.
	Open,
	/// New database: create the file, then open it.
	Create,
}

/// The block's main areas (DB4S's tabs); world commands spell them by
/// [`Area::code`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Grammar)]
#[serde(rename_all = "snake_case")]
pub enum Area {
	/// Database Structure: tables, indices, views and triggers.
	#[default]
	#[op("structure")]
	Structure,
	/// Diagram: tables and their declared relationships.
	#[op("diagram")]
	Diagram,
	/// Browse Data: one table's rows.
	#[op("browse")]
	Browse,
	/// Execute SQL: editor tabs and results.
	#[op("execute")]
	Execute,
	/// Edit Pragmas.
	#[op("pragmas")]
	Pragmas,
}

impl Area {
	/// Every area, in the switch's order.
	pub const ALL: [Self; 5] =
		[Self::Structure, Self::Diagram, Self::Browse, Self::Execute, Self::Pragmas];
	/// The main tabs understood by DB Browser for SQLite project files.
	pub const DB4S: [Self; 4] = [Self::Structure, Self::Browse, Self::Execute, Self::Pragmas];

	/// Its label in the switch.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Structure => "Structure",
			Self::Diagram => "Diagram",
			Self::Browse => "Browse",
			Self::Execute => "Execute",
			Self::Pragmas => "Pragmas",
		}
	}

	/// Its name in world commands (as its grammar spells it), `state` and the
	/// switch.
	pub const fn code(self) -> &'static str {
		match self {
			Self::Structure => "structure",
			Self::Diagram => "diagram",
			Self::Browse => "browse",
			Self::Execute => "execute",
			Self::Pragmas => "pragmas",
		}
	}

	/// The area [`Area::code`] names.
	pub fn from_code(code: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|a| a.code() == code)
	}

	/// Its DB4S main tab's object name, as project files store it
	/// (`main_tabs`, `current_tab`).
	pub const fn db4s(self) -> &'static str {
		match self {
			Self::Structure | Self::Diagram => "structure",
			Self::Browse => "browser",
			Self::Execute => "query",
			Self::Pragmas => "pragmas",
		}
	}

	/// The area DB4S main tab `name` is ([`Area::db4s`]).
	pub fn from_db4s(name: &str) -> Option<Self> {
		Self::DB4S.into_iter().find(|a| a.db4s() == name)
	}
}

/// What a block opened from the command line does once its database
/// opened (DB4S's command line: `-s`, `-t`, `--import-csv`, a project),
/// carried to the window that mounts it and done there once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Startup {
	/// Apply the block's project file when opening (a `.sqbpro` opened from
	/// the command line).
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub project:    bool,
	/// SQL files run in order, as they come (DB4S `-s`, `executeMultiSQL`
	/// without a savepoint).
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub sql:        Vec<PathBuf>,
	/// The table Browse Data shows (DB4S `-t`), in `main`.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub table:      Option<String>,
	/// CSV files Import CSV opens with (DB4S `--import-csv`; into
	/// [`Startup::table`] when one is named).
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub import_csv: Vec<PathBuf>,
}

/// What the right sheet shows (DB4S's docks, one at a time); world commands
/// spell them by [`Sheet::code`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Grammar)]
#[serde(rename_all = "snake_case")]
pub enum Sheet {
	/// Edit Cell: the selected cell's value.
	#[op("cell")]
	Cell,
	/// Plot: a chart of the browsed or queried rows.
	#[op("plot")]
	Plot,
	/// Schema: the structure beside another area.
	#[op("schema")]
	Schema,
}

impl Sheet {
	/// Every sheet, in the toggles' order.
	pub const ALL: [Self; 3] = [Self::Cell, Self::Plot, Self::Schema];

	/// Its label.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Cell => "Edit Cell",
			Self::Plot => "Plot",
			Self::Schema => "Schema",
		}
	}

	/// Its name in world commands (as its grammar spells it) and `state`.
	pub const fn code(self) -> &'static str {
		match self {
			Self::Cell => "cell",
			Self::Plot => "plot",
			Self::Schema => "schema",
		}
	}

	/// The sheet [`Sheet::code`] names.
	pub fn from_code(code: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|s| s.code() == code)
	}
}

/// The right sheet's default width (px).
pub const SHEET_WIDTH: u16 = 340;

/// The narrowest right sheet (px).
pub const MIN_SHEET_WIDTH: u16 = 240;

/// The widest right sheet (px; the view also keeps it within the block).
pub const MAX_SHEET_WIDTH: u16 = 900;

/// A SQLite block: its database and how it is arranged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SqliteBlock {
	/// The database.
	pub target:       Target,
	/// The `.sqbpro` project it was opened from or last saved to.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub project_file: Option<PathBuf>,
	/// The area shown.
	#[serde(default)]
	pub area:         Area,
	/// The right sheet shown, if any.
	#[serde(default)]
	pub sheet:        Option<Sheet>,
	/// The right sheet's width (px).
	#[serde(default = "default_sheet_width")]
	pub sheet_width:  u16,
	/// The SQL Log drawer shows.
	#[serde(default)]
	pub log_open:     bool,
	/// DB4S's project state: browse settings per table, browse and SQL
	/// tabs, plot settings, attached databases.
	#[serde(default)]
	pub project:      Project,
	/// What to do once the database opened, when it was opened from the
	/// command line; a block carrying it opens at once, even restored.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub startup:      Option<Startup>,
	/// How the view starts the database (not saved: a restored block is
	/// [`Start::Restored`]).
	#[serde(skip)]
	pub start:        Start,
}

/// [`SqliteBlock::sheet_width`]'s default.
const fn default_sheet_width() -> u16 {
	SHEET_WIDTH
}

impl SqliteBlock {
	/// A block holding `target`, started as `start`.
	pub fn new(target: Target, start: Start) -> Self {
		Self {
			target,
			project_file: None,
			area: Area::Structure,
			sheet: None,
			sheet_width: SHEET_WIDTH,
			log_open: false,
			project: Project::default(),
			startup: None,
			start,
		}
	}

	/// What it calls itself: the database file's name, or
	/// [`MEMORY_TITLE`].
	pub fn name(&self) -> &str {
		self
			.target
			.path()
			.and_then(Path::file_name)
			.and_then(|n| n.to_str())
			.unwrap_or(MEMORY_TITLE)
	}
}

impl Pane {
	/// A SQLite block in `cwd` (the database's folder, else the directory
	/// of the pane it opened beside).
	pub(super) fn sqlite_block(id: u64, cwd: PathBuf, block: SqliteBlock) -> Self {
		Self { body: Body::Sqlite(Box::new(block)), ..Self::new(id, cwd, None) }
	}

	/// A SQLite block's database and arrangement.
	pub fn sqlite(&self) -> Option<&SqliteBlock> {
		match &self.body {
			Body::Sqlite(block) => Some(block),
			_ => None,
		}
	}

	/// A SQLite block's database and arrangement, mutably.
	pub fn sqlite_mut(&mut self) -> Option<&mut SqliteBlock> {
		match &mut self.body {
			Body::Sqlite(block) => Some(block),
			_ => None,
		}
	}
}

impl Session {
	/// Opens a SQLite block holding `target` (a path on the current host)
	/// where `how` says, in the current host; it takes focus. A file
	/// already open the same way (read-only or not) in a block of that host
	/// is focused instead ([`Where::Default`]). Returns the block's id.
	pub fn new_sqlite(&mut self, target: Target, start: Start, how: Where) -> u64 {
		if how == Where::Default
			&& start == Start::Open
			&& let Some(id) = self.sqlite_showing(&target)
		{
			self.focus(id);
			return id;
		}
		let cwd = target
			.path()
			.and_then(Path::parent)
			.filter(|p| !p.is_empty())
			.map_or_else(|| self.start_dir(), Path::to_path_buf);
		let focus = self.focus_id();
		let id = self.id();
		self.push_pane(Pane::sqlite_block(id, cwd, SqliteBlock::new(target, start)));
		self.put(focus, id, how);
		id
	}

	/// Table (a CSV file's Table / Text switch): a new SQLite block on file
	/// block `id`'s file takes the file block's place, which closes
	/// ([`Session::swap_pane`]). Returns the SQLite block; `None` when `id`
	/// is no file block.
	pub fn swap_to_table(&mut self, id: u64) -> Option<u64> {
		let file = self.pane(id)?.file()?.file.clone();
		let cwd = file.dir();
		let new = self.id_on(file.host);
		let target = Target::File { path: file.path, read_only: false };
		self.push_pane(Pane::sqlite_block(new, cwd, SqliteBlock::new(target, Start::Open)));
		self.swap_pane(id, new);
		Some(new)
	}

	/// The current host's SQLite block in a tab holding `target`'s file
	/// opened the same way (read-only or writable), if any.
	fn sqlite_showing(&self, target: &Target) -> Option<u64> {
		target.path()?;
		let host = self.current_host();
		self
			.tabs
			.iter()
			.flat_map(super::Tab::blocks)
			.filter(|&id| hosts::host_of(id) == host)
			.find(|&id| {
				self
					.pane(id)
					.and_then(Pane::sqlite)
					.is_some_and(|b| b.target == *target)
			})
	}

	/// Changes SQLite block `id` with `f`, then marks the session changed
	/// when it did.
	fn edit_sqlite(&mut self, id: u64, f: impl FnOnce(&mut SqliteBlock)) {
		let Some(block) = self.pane_mut(id).and_then(Pane::sqlite_mut) else {
			return;
		};
		let before = block.clone();
		f(block);
		if *block != before {
			self.touch();
		}
	}

	/// Shows `area` in SQLite block `id`.
	pub fn set_sqlite_area(&mut self, id: u64, area: Area) {
		self.edit_sqlite(id, |b| b.area = area);
	}

	/// Shows `sheet` (or none) beside SQLite block `id`'s area.
	pub fn set_sqlite_sheet(&mut self, id: u64, sheet: Option<Sheet>) {
		self.edit_sqlite(id, |b| b.sheet = sheet);
	}

	/// Sets SQLite block `id`'s right sheet width (px, clamped).
	pub fn set_sqlite_sheet_width(&mut self, id: u64, width: u16) {
		self.edit_sqlite(id, |b| b.sheet_width = width.clamp(MIN_SHEET_WIDTH, MAX_SHEET_WIDTH));
	}

	/// Shows or hides SQLite block `id`'s SQL Log drawer.
	pub fn set_sqlite_log(&mut self, id: u64, open: bool) {
		self.edit_sqlite(id, |b| b.log_open = open);
	}

	/// Points SQLite block `id` at another database (a new file created,
	/// a reopen read-only, a project's database).
	pub fn set_sqlite_target(&mut self, id: u64, target: Target) {
		self.edit_sqlite(id, |b| b.target = target);
	}

	/// Records the `.sqbpro` file SQLite block `id` was opened from or
	/// saved to.
	pub fn set_sqlite_project_file(&mut self, id: u64, file: Option<PathBuf>) {
		self.edit_sqlite(id, |b| b.project_file = file);
	}

	/// Changes SQLite block `id`'s project state with `f` (areas keep their
	/// per-table settings, tabs and plot choices there).
	pub fn update_sqlite_project(&mut self, id: u64, f: impl FnOnce(&mut Project)) {
		self.edit_sqlite(id, |b| f(&mut b.project));
	}

	/// Gives SQLite block `id` a command-line startup to run once its
	/// database opened (`tern db`).
	pub fn set_sqlite_startup(&mut self, id: u64, startup: Startup) {
		self.edit_sqlite(id, |b| b.startup = Some(startup));
	}

	/// Takes SQLite block `id`'s command-line startup, so it runs once.
	pub fn take_sqlite_startup(&mut self, id: u64) -> Option<Startup> {
		let mut taken = None;
		self.edit_sqlite(id, |b| taken = b.startup.take());
		taken
	}

	/// Marks SQLite block `id`'s start handled, so later mounts (another
	/// window) reopen like a restored block.
	pub fn sqlite_started(&mut self, id: u64) {
		if let Some(block) = self.pane_mut(id).and_then(Pane::sqlite_mut) {
			block.start = Start::Restored;
		}
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::{Area, MEMORY_TITLE, SqliteBlock, Start, Startup, Target};

	#[test]
	fn blocks_are_named_by_their_file_and_round_trip_without_their_start() {
		let block = SqliteBlock::new(
			Target::File { path: PathBuf::from("/data/chinook.db"), read_only: true },
			Start::Create,
		);
		assert_eq!(block.name(), "chinook.db");
		assert_eq!(SqliteBlock::new(Target::Memory, Start::Open).name(), MEMORY_TITLE);
		let mut back: SqliteBlock =
			serde_json::from_str(&serde_json::to_string(&block).expect("save")).expect("load");
		assert_eq!(back.start, Start::Restored, "a restored block never creates its file again");
		back.start = Start::Create;
		assert_eq!(back, block);
		let old: SqliteBlock = serde_json::from_str(r#"{"target":"memory"}"#).expect("minimal");
		assert_eq!((old.area, old.sheet_width), (Area::Structure, super::SHEET_WIDTH));
		assert_eq!(old.startup, None);
	}

	#[test]
	fn command_line_startups_reach_the_window_and_db4s_tab_names_map_back() {
		let mut block = SqliteBlock::new(Target::Memory, Start::Open);
		block.startup = Some(Startup {
			sql: vec![PathBuf::from("/a.sql"), PathBuf::from("/b.sql")],
			table: Some(String::from("t")),
			..Startup::default()
		});
		let back: SqliteBlock =
			serde_json::from_str(&serde_json::to_string(&block).expect("save")).expect("load");
		assert_eq!(back.startup, block.startup, "the daemon's request survives the structure");
		for area in Area::DB4S {
			assert_eq!(Area::from_db4s(area.db4s()), Some(area));
		}
		assert_eq!(Area::from_db4s("query"), Some(Area::Execute));
	}
}
