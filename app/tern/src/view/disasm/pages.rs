//! Paged loading of the navigator's tables.
//!
//! A table loads [`PAGE`] rows at a time, by offset, as its end scrolls near.
//! The Functions table is a tree when the backend has function folders: what
//! no folder holds, plus one list per open folder. A text filter searches
//! every function instead, so its results are one flat list.

use stencil_disasm::{
	DisasmOp, DisasmReply, FunctionFolder, FunctionInfo, PagedList, static_list_names,
};
use stencil_hash::HashSet;

use super::{BackendPhase, DisasmView, PendingKind, SidebarState, submit_op};
use crate::{session::disasm::SideTab, view::Tern};

/// Rows per page.
pub const PAGE: usize = 500;
/// Most rows one refresh asks for (the workers' own page limit).
const MAX_REFRESH: usize = 20_000;

/// A list being paged, as of one state of the filter and sort.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageKey {
	/// The table.
	pub tab:    SideTab,
	/// The open folder whose functions these are; `None` is the table itself.
	pub folder: Option<String>,
	/// [`SidebarState::filter_seq`] the page was asked for at.
	pub seq:    u64,
}

impl SidebarState {
	/// Every function loaded so far, those of open folders included.
	pub fn loaded_functions(&self) -> impl Iterator<Item = &FunctionInfo> {
		self
			.functions
			.iter()
			.chain(self.open_folders.values().flat_map(|list| &list.items))
	}

	/// The loaded function starting at `ea`.
	pub fn function(&self, ea: u64) -> Option<&FunctionInfo> {
		self.loaded_functions().find(|f| f.ea == ea)
	}

	/// Whether the Functions table shows folders: its loaded rows decide, not
	/// the filter, whose own rows may still be on their way.
	pub const fn shows_folders(&self) -> bool {
		self.functions_tree && !self.folders.is_empty()
	}

	/// Takes `functions` out of every list, for the page that has them now.
	fn disown(&mut self, functions: &[FunctionInfo]) {
		let taken: HashSet<u64> = functions.iter().map(|f| f.ea).collect();
		let folders = self
			.open_folders
			.values_mut()
			.map(|list| (&mut list.items, &mut list.total));
		for (items, total) in folders.chain([(&mut self.functions, &mut self.functions_total)]) {
			let before = items.len();
			items.retain(|f| !taken.contains(&f.ea));
			*total = total.saturating_sub((before - items.len()) as u64);
		}
	}

	/// Whether a page of `tab` (of `folder`'s functions) is on its way.
	pub fn is_loading(&self, tab: SideTab, folder: Option<&str>) -> bool {
		self
			.loading
			.iter()
			.any(|key| key.tab == tab && key.seq == self.filter_seq && key.folder.as_deref() == folder)
	}

	/// Whether a page of `tab` for an earlier filter or sort is on its way.
	fn is_superseded(&self, tab: SideTab) -> bool {
		self
			.loading
			.iter()
			.any(|key| key.tab == tab && key.seq != self.filter_seq)
	}

	/// Starts the lists over for a new filter or sort.
	pub const fn query_changed(&mut self) {
		self.selected_idx = 0;
		self.tree_row = None;
		self.filter_seq = self.filter_seq.wrapping_add(1);
		self.rev = self.rev.wrapping_add(1);
	}
}

/// Whether the filter and sort call for the Functions table as a tree.
fn wants_tree(view: &DisasmView) -> bool {
	view.meta.capabilities.function_folders && view.sidebar.filter.trim().is_empty()
}

/// Loads `tab` from its start, as far as `rows`.
fn load(app: &mut Tern, id: u64, tab: SideTab, rows: impl Fn(usize) -> usize) {
	let Some(view) = app.stage.registered::<DisasmView>(id) else {
		return;
	};
	let table = rows(loaded(view, tab));
	let folders: Vec<(String, usize)> = if tab == SideTab::Functions && wants_tree(view) {
		view
			.sidebar
			.open_folders
			.iter()
			.map(|(path, list)| (path.clone(), rows(list.items.len())))
			.collect()
	} else {
		Vec::new()
	};
	fetch(app, id, tab, None, 0, table);
	for (path, rows) in folders {
		fetch(app, id, tab, Some(path), 0, rows);
	}
}

/// Loads the first page of `tab`.
///
/// A search can take the worker seconds, so while it is on one for an earlier
/// filter the new one waits for it ([`answered`]), and only the last of a typed
/// word's filters is searched.
pub fn restart(app: &mut Tern, id: u64, tab: SideTab) {
	let superseded = app
		.stage
		.registered::<DisasmView>(id)
		.is_some_and(|v| v.sidebar.is_superseded(tab));
	if !superseded {
		load(app, id, tab, |_| PAGE);
	}
}

/// Takes the worker's answer for `key` (`None`: it failed), then asks for what
/// the filter and sort became meanwhile.
pub fn answered(app: &mut Tern, id: u64, key: &PageKey, reply: Option<DisasmReply>) {
	let Some(view) = app.stage.registered_mut::<DisasmView>(id) else {
		return;
	};
	view.sidebar.loading.retain(|k| k != key);
	if key.seq != view.sidebar.filter_seq {
		restart(app, id, key.tab);
	} else if let Some(reply) = reply {
		apply(view, key, reply);
	}
}

/// Loads again the rows `tab` already shows, after the database changed.
pub fn refresh(app: &mut Tern, id: u64, tab: SideTab) {
	load(app, id, tab, |loaded| loaded.clamp(PAGE, MAX_REFRESH));
}

/// Loads the folders of the Functions table, where the backend has them.
pub fn refresh_folders(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<DisasmView>(id) else {
		return;
	};
	if view.phase == BackendPhase::Ready && view.meta.capabilities.function_folders {
		let named_only = view.sidebar.named_only;
		submit_op(
			app,
			id,
			DisasmOp::ListFunctionFolders { named_only },
			PendingKind::FunctionFolders,
		);
	}
}

/// Loads the page after the last one loaded, unless it is on its way.
pub fn more(app: &mut Tern, id: u64, tab: SideTab, folder: Option<String>) {
	let Some(view) = app.stage.registered::<DisasmView>(id) else {
		return;
	};
	if view.sidebar.is_loading(tab, folder.as_deref()) {
		return;
	}
	if view.sidebar.loaded_seq[tab as usize] != view.sidebar.filter_seq {
		// The rows showing are an earlier filter's: nothing extends them.
		if !view.sidebar.is_loading(tab, None) {
			restart(app, id, tab);
		}
		return;
	}
	let offset = match &folder {
		None => loaded(view, tab),
		Some(path) => match view.sidebar.open_folders.get(path) {
			Some(list) => list.items.len(),
			None => return,
		},
	};
	fetch(app, id, tab, folder, offset, PAGE);
}

/// Loads `tab`, now showing, when it holds an earlier filter's or sort's rows.
pub fn shown(app: &mut Tern, id: u64, tab: SideTab) {
	let stale = app
		.stage
		.registered::<DisasmView>(id)
		.is_some_and(|v| v.sidebar.loaded_seq[tab as usize] != v.sidebar.filter_seq);
	if stale {
		restart(app, id, tab);
	}
}

/// Opens or closes a function folder.
pub fn toggle_folder(app: &mut Tern, id: u64, path: &str) {
	let Some(view) = app.stage.registered_mut::<DisasmView>(id) else {
		return;
	};
	let tree = wants_tree(view);
	let side = &mut view.sidebar;
	side.rev = side.rev.wrapping_add(1);
	if side.open_folders.remove(path).is_none() {
		side
			.open_folders
			.insert(path.to_owned(), PagedList::default());
		if tree {
			fetch(app, id, SideTab::Functions, Some(path.to_owned()), 0, PAGE);
		}
	}
	app.render();
}

const fn loaded(view: &DisasmView, tab: SideTab) -> usize {
	let side = &view.sidebar;
	match tab {
		SideTab::Functions => side.functions.len(),
		SideTab::Names => view.names.items.len(),
		SideTab::Strings => side.strings.len(),
		SideTab::Types => side.types.len(),
		SideTab::Imports => side.imports.len(),
		SideTab::Exports => side.exports.len(),
		SideTab::Problems => view.problems.items.len(),
		SideTab::Segments | SideTab::Bookmarks | SideTab::Libs => 0,
	}
}

fn fetch(
	app: &mut Tern,
	id: u64,
	tab: SideTab,
	folder: Option<String>,
	offset: usize,
	limit: usize,
) {
	let Some(view) = app.stage.registered_mut::<DisasmView>(id) else {
		return;
	};
	let filter = view.sidebar.filter.trim();
	let filter = (!filter.is_empty()).then(|| filter.to_owned());
	let sort = view.sidebar.sort;
	let (offset, limit) = (offset as u64, u32::try_from(limit).unwrap_or(u32::MAX));
	let key = PageKey { tab, folder, seq: view.sidebar.filter_seq };
	if view.phase != BackendPhase::Ready {
		if tab == SideTab::Names
			&& let Some(snap) = &view.static_snap
		{
			let page = static_list_names(snap, offset, limit, filter.as_deref(), sort);
			apply(view, &key, DisasmReply::Names(page));
			app.render();
		}
		return;
	}
	let op = match tab {
		SideTab::Functions => {
			let folder = key
				.folder
				.clone()
				.or_else(|| wants_tree(view).then(|| String::from("/")));
			let named_only = view.sidebar.named_only;
			DisasmOp::ListFunctions { offset, limit, filter, sort, named_only, folder }
		},
		SideTab::Names => DisasmOp::ListNames { offset, limit, filter, sort },
		SideTab::Strings => DisasmOp::ListStrings { offset, limit, filter, sort },
		SideTab::Types => DisasmOp::ListTypes { offset, limit, filter },
		SideTab::Imports => DisasmOp::ListImports { offset, limit, filter },
		SideTab::Exports => DisasmOp::ListExports { offset, limit, filter },
		SideTab::Problems => DisasmOp::ListProblems { offset, limit },
		SideTab::Segments | SideTab::Bookmarks | SideTab::Libs => return,
	};
	if !view.sidebar.loading.contains(&key) {
		view.sidebar.loading.push(key.clone());
	}
	submit_op(app, id, op, PendingKind::Page(key));
}

/// Puts a page in its list.
fn apply(view: &mut DisasmView, key: &PageKey, reply: DisasmReply) {
	let tree = wants_tree(view);
	let side = &mut view.sidebar;
	match (reply, &key.folder) {
		(DisasmReply::Functions(page), None) => {
			if page.offset == 0 {
				side.functions_tree = tree;
				if side.loaded_seq[key.tab as usize] != key.seq {
					// The folders' functions, in this query's order, come next.
					for list in side.open_folders.values_mut() {
						*list = PagedList::default();
					}
				}
				side.disown(&page.items);
			}
			merge(&mut side.functions, &mut side.functions_total, page);
		},
		(DisasmReply::Functions(page), Some(path)) => {
			if page.offset == 0 {
				side.disown(&page.items);
			}
			if let Some(list) = side.open_folders.get_mut(path) {
				merge(&mut list.items, &mut list.total, page);
			}
		},
		(DisasmReply::Names(page), _) => merge(&mut view.names.items, &mut view.names.total, page),
		(DisasmReply::Strings(page), _) => merge(&mut side.strings, &mut side.strings_total, page),
		(DisasmReply::Types(page), _) => merge(&mut side.types, &mut side.types_total, page),
		(DisasmReply::Imports(page), _) => merge(&mut side.imports, &mut side.imports_total, page),
		(DisasmReply::Exports(page), _) => merge(&mut side.exports, &mut side.exports_total, page),
		(DisasmReply::Problems(page), _) => {
			merge(&mut view.problems.items, &mut view.problems.total, page);
		},
		_ => return,
	}
	side.loaded_seq[key.tab as usize] = key.seq;
	side.rev = side.rev.wrapping_add(1);
}

/// Takes the folders the database has now, closing those that are gone.
pub fn apply_folders(view: &mut DisasmView, folders: Vec<FunctionFolder>) {
	let side = &mut view.sidebar;
	side
		.open_folders
		.retain(|path, _| folders.iter().any(|f| f.path == *path));
	side.folders = folders;
	side.rev = side.rev.wrapping_add(1);
}

/// A first page replaces the list, the one after its last row extends it, and
/// any other answers a list that has since been replaced.
fn merge<T>(items: &mut Vec<T>, total: &mut u64, page: PagedList<T>) {
	if page.offset == 0 {
		*items = page.items;
	} else if page.offset == items.len() as u64 {
		items.extend(page.items);
	} else {
		return;
	}
	*total = page.total;
}

#[cfg(test)]
mod tests {
	use super::*;

	fn page(offset: u64, items: &[u32]) -> PagedList<u32> {
		PagedList { total: 5, offset, items: items.to_vec() }
	}

	#[test]
	fn pages_extend_a_list_only_where_it_ends() {
		let (mut items, mut total) = (Vec::new(), 0);
		merge(&mut items, &mut total, page(0, &[1, 2]));
		merge(&mut items, &mut total, page(2, &[3, 4]));
		assert_eq!((items.as_slice(), total), (&[1, 2, 3, 4][..], 5));
		// Asked for twice, or for a list since reloaded shorter or longer.
		merge(&mut items, &mut total, page(2, &[3, 4]));
		merge(&mut items, &mut total, page(9, &[9]));
		assert_eq!(items, [1, 2, 3, 4]);
		merge(&mut items, &mut total, page(0, &[7]));
		assert_eq!(items, [7]);
	}
}
