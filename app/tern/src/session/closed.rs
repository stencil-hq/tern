//! Recently closed tabs: a tab the user closes ([`Session::close_tab`])
//! is kept as the session daemon keeps a tab ([`ClosedTab`]: its splits,
//! name, color, limits, focus, `PiPs` and sheets, each block as
//! [`SavedPane`]), and
//! Reopen closed tab ([`Session::reopen_closed_tab`]) builds it again where
//! it was, newest first, as a browser reopens closed tabs. Its blocks come
//! back as they were saved (a browser block on its address, a file block
//! on its file, …); a shell or agent block's daemon brings back what it ran
//! as a restart would (the omp or `tern acp` chat resumed, an editor run
//! again: `Spawn::reopens`), else starts its program afresh in its folder.
//! A tab whose session closed comes back in the current session when that
//! is on the same host.

use std::{collections::HashMap, sync::Arc};

use stencil_icons::{AnyIcon, Entry, Icon};

use super::{Session, Tab, TabColor, attach::SavedPane, hosts};
use crate::{
	layout::{Node, Pip, Sheet},
	limits::Limits,
	program::Program,
};

/// How many closed tabs or panes are kept, the oldest going first.
pub const KEPT: usize = 16;

/// A tab closed by the user, to reopen.
#[derive(Clone, Debug)]
pub struct ClosedTab {
	/// The id it had.
	pub id:    u64,
	/// What it was called when it closed ([`Session::tab_title`]).
	pub title: String,
	/// Its focused block's folder when it closed.
	pub cwd:   std::path::PathBuf,
	/// The icons of its blocks in reading order, including their floating panes.
	pub icons: Arc<[AnyIcon]>,
	/// Its session.
	space:     u64,
	/// Its place among its session's tabs.
	nth:       usize,
	/// The name the user gave it.
	name:      Option<String>,
	/// Its color label.
	color:     Option<TabColor>,
	/// Its resource ceilings.
	limits:    Limits,
	/// Its split tree, over the closed blocks' ids.
	root:      Node,
	/// Its focused block.
	focus:     u64,
	/// The focused block filled it.
	zoomed:    bool,
	/// Its pictures in picture.
	pips:      Vec<Pip>,
	/// What lay on its Workplane's plane.
	sheets:    Vec<Sheet>,
	/// Its blocks, under their closed ids.
	panes:     Vec<SavedPane>,

	/// Its Files pane width, if resized.
	files_width: Option<u16>,
}

/// A closed pane's restorable state and the tab and session it came from.
pub(crate) struct ClosedPane {
	saved: SavedPane,
	tab:   Option<u64>,
	space: u64,
}

impl ClosedPane {
	/// The original pane ID; also identifies this close to its Undo timer.
	pub(crate) const fn id(&self) -> u64 {
		self.saved.id
	}

	/// The original tab, when the pane was not parked.
	pub(crate) const fn tab(&self) -> Option<u64> {
		self.tab
	}

	/// The draft note to delete when its Undo expires.
	pub(crate) fn note(&self) -> Option<(hosts::HostId, &str)> {
		let id = crate::files::wire::note_id(&self.saved.file.as_ref()?.path)?;
		Some((hosts::host_of(self.id()), id))
	}

	/// The draft canvas to delete when its Undo expires.
	pub(crate) fn canvas(&self) -> Option<(hosts::HostId, &str)> {
		self
			.saved
			.canvas
			.as_ref()
			.map(|block| (hosts::host_of(self.id()), block.canvas.as_str()))
	}
}

impl Session {
	/// Saves one pane before a user close, not a transient glimpse or a chooser.
	pub(crate) fn snapshot_pane_close(&self, id: u64) -> Option<ClosedPane> {
		let pane = self.pane(id)?;
		let tab = self.tab_of(id).map(|at| &self.tabs[at]);
		if pane.is_chooser()
			|| tab.is_some_and(|tab| {
				tab.terminal_glimpse == Some(id)
					|| (pane.file().is_none_or(|file| !file.is_note())
						&& pane.canvas().is_none()
						&& tab
							.glimpse
							.as_ref()
							.is_some_and(|glimpse| glimpse.pane == id))
			}) {
			return None;
		}
		Some(ClosedPane {
			saved: SavedPane::of(pane, id),
			tab:   tab.map(|tab| tab.id),
			space: self.pane_space(id)?,
		})
	}

	/// Whether the pane's original session, or a same-host fallback, is
	/// available.
	pub(crate) fn can_reopen_pane(&self, closed: &ClosedPane) -> bool {
		self.reopen_space(closed.space).is_some()
	}

	/// Reopens a pane beside a surviving pane in its original tab, or in a new
	/// tab.
	pub(crate) fn reopen_pane(&mut self, closed: &ClosedPane) -> bool {
		let Some(space) = self.reopen_space(closed.space) else {
			return false;
		};
		let host = hosts::host_of(space);
		let id = self.restore_closed_pane(host, &closed.saved);
		let source = closed.tab.and_then(|tab| self.tab_index(tab));
		let beside = source.and_then(|at| {
			let leaf = self.tabs[at].focused_leaf();
			(!self.indivisible(leaf) && !self.indivisible(id)).then_some((at, leaf))
		});
		if let Some((at, leaf)) = beside {
			let placement = self.placement(leaf);
			let split = self.id_on(host);
			let tab = &mut self.tabs[at];
			tab.root.place(placement, id, split);
			tab.focus = id;
			tab.zoomed = false;
			self.activate(at);
			self.touch();
		} else {
			self.place_tab(space, id);
		}
		if self.pane(id).is_some_and(|pane| pane.body.is_program()) {
			self.start(id);
		}
		true
	}

	/// Creates the pane as it was saved and lets its daemon resume its program.
	fn restore_closed_pane(&mut self, host: hosts::HostId, saved: &SavedPane) -> u64 {
		let id = self.id_on(host);
		let mut pane = saved.pane(host, id);
		if pane.body.is_program() {
			pane.reopens = (hosts::host_of(saved.id) == host).then(|| hosts::native(saved.id));
		}
		self.push_pane(pane);
		id
	}

	/// Keeps tab `index` for [`Self::reopen_closed_tab`] as it closes; the
	/// glimpse over it, a passing look, is not kept.
	pub(super) fn keep_closed(&mut self, index: usize) {
		let Some(tab) = self.tabs.get(index) else {
			return;
		};
		let blocks = tab.blocks();
		let mut panes = Vec::with_capacity(blocks.len());
		let mut icons = Vec::with_capacity(blocks.len());
		for &id in &blocks {
			let Some(pane) = self.pane(id) else {
				return;
			};
			let program = Program::of(pane);
			icons.push(if let Some(file) = pane.file().filter(|file| !file.is_note()) {
				Icon::for_entry(file.file.name(), Entry::File { exec: false }).any()
			} else {
				self
					.program_icon(pane, program)
					.unwrap_or_else(|| program.glyph())
					.any()
			});
			panes.push(SavedPane::of(pane, id));
		}
		let focus = if blocks.contains(&tab.focus) {
			tab.focus
		} else {
			tab.focused_leaf()
		};
		let nth = self
			.space_tabs(tab.space)
			.iter()
			.position(|&at| at == index)
			.unwrap_or_default();
		let closed = ClosedTab {
			id: tab.id,
			title: self.tab_title(tab),
			cwd: self
				.pane(focus)
				.map_or_else(std::path::PathBuf::new, |p| p.dir.path.clone()),
			icons: icons.into(),
			space: tab.space,
			nth,
			name: tab.name.clone(),
			color: tab.color,
			limits: tab.limits,
			root: tab.root.clone(),
			focus,
			zoomed: tab.zoomed,
			pips: tab.pips.clone(),
			sheets: tab.sheets.clone(),
			panes,
			files_width: tab.files_width,
		};
		if self.nav.closed.len() == KEPT {
			self.nav.closed.remove(0);
		}
		self.nav.closed.push(closed);
	}

	/// The closed tabs that can reopen now, the most recently closed first.
	pub fn closed_tabs(&self) -> impl Iterator<Item = &ClosedTab> {
		self
			.nav
			.closed
			.iter()
			.rev()
			.filter(|c| self.reopen_space(c.space).is_some())
	}

	/// The original session, else the current one on the same host.
	fn reopen_space(&self, space: u64) -> Option<u64> {
		if self.space_of(space).is_some() {
			Some(space)
		} else {
			(hosts::host_of(self.space) == hosts::host_of(space)).then_some(self.space)
		}
	}

	/// Reopens closed tab `id` (`None`: the most recently closed that can
	/// reopen) in its place among its session's tabs and shows it; its
	/// blocks come back as they were saved and its programs as they ran.
	/// False when there is none to reopen.
	pub fn reopen_closed_tab(&mut self, id: Option<u64>) -> bool {
		let at = self
			.nav
			.closed
			.iter()
			.rposition(|c| id.is_none_or(|id| c.id == id) && self.reopen_space(c.space).is_some());
		let Some(at) = at else {
			return false;
		};
		let closed = self.nav.closed.remove(at);
		let Some(space) = self.reopen_space(closed.space) else {
			return false;
		};
		let host = hosts::host_of(space);
		tracing::debug!(tab = closed.id, space, "closed tab reopened");
		let mut ids = HashMap::with_capacity(closed.panes.len());
		let mut programs = Vec::new();
		for saved in &closed.panes {
			let id = self.restore_closed_pane(host, saved);
			ids.insert(saved.id, id);
			if self.pane(id).is_some_and(|pane| pane.body.is_program()) {
				programs.push(id);
			}
		}
		let map = |old: u64| ids.get(&old).copied().unwrap_or(old);
		let mut root = closed.root;
		root.map_ids(map);
		let mut pips = closed.pips;
		for pip in &mut pips {
			pip.map_ids(map);
		}
		let mut sheets = closed.sheets;
		for sheet in &mut sheets {
			sheet.map_ids(map);
		}
		let tab = self.id_on(host);
		// Before the tab that has its place now, else after its session's
		// last tab.
		let tabs = self.space_tabs(space);
		let index = tabs
			.get(closed.nth)
			.copied()
			.or_else(|| tabs.last().map(|&at| at + 1))
			.unwrap_or(self.tabs.len());
		// The shown tab stays the one shown until the reopened one shows.
		if self.nav.active >= index {
			self.nav.active += 1;
		}
		self.tabs.insert(index, Tab {
			id: tab,
			space,
			name: closed.name,
			color: closed.color,
			limits: closed.limits,
			root,
			focus: map(closed.focus),
			zoomed: closed.zoomed,
			pips,
			sheets,
			glimpse: None,
			terminal_glimpse: None,
			files_width: closed.files_width,
			return_focus: None,
		});
		self
			.plugin
			.events
			.push(crate::plugins::Event::TabCreated { tab });
		for id in programs {
			self.start(id);
		}
		self.activate(index);
		self.touch();
		true
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{
		layout::{Axis, Dir},
		session::file::{FileRef, Open, Where},
		settings::Settings,
	};

	/// A session whose shells never start (no wake).
	fn session() -> Session {
		Session::new(Settings::default(), PathBuf::from("/tmp"), true)
	}

	#[test]
	fn a_closed_tab_reopens_in_its_place_with_its_splits_folders_and_focus() {
		let mut s = session();
		s.new_tab_in(PathBuf::from("/usr"));
		let first = s.focus_id().expect("a pane");
		s.split_in(Axis::Row, PathBuf::from("/var"));
		s.split_in(Axis::Column, PathBuf::from("/etc"));
		assert!(s.focus_dir(Dir::Left));
		assert_eq!(s.focus_id(), Some(first));
		s.name_tab(s.tab().expect("a tab").id, Some("work"));
		s.color_tab(s.tab().expect("a tab").id, Some(TabColor::Teal));
		s.set_files_width(384);
		s.new_tab_in(PathBuf::from("/tmp"));
		let before = s.tabs.len();
		let closed_at = before - 2;
		let shape = |s: &Session, at: usize| {
			let tab = &s.tabs[at];
			let cwds: Vec<PathBuf> = tab
				.root
				.leaves()
				.iter()
				.map(|&id| s.pane(id).expect("a pane").dir.path.clone())
				.collect();
			let focus = tab.root.leaves().iter().position(|&id| id == tab.focus);
			(cwds, focus, tab.name.clone(), tab.color, tab.files_width, s.tab_title(tab))
		};
		let was = shape(&s, closed_at);
		let panes = s.panes.len();
		s.close_tab(closed_at);
		assert_eq!(s.tabs.len(), before - 1);
		assert_eq!(s.panes.len(), panes - 3);
		assert_eq!(
			s.closed_tabs()
				.map(|c| c.title.as_str())
				.collect::<Vec<_>>(),
			["work"]
		);

		assert!(s.reopen_closed_tab(None));
		assert_eq!(s.tabs.len(), before);
		assert_eq!(s.panes.len(), panes);
		assert_eq!(s.nav.active, closed_at, "back in its place, and shown");
		assert_eq!(shape(&s, closed_at), was);
		assert_eq!(s.closed_tabs().count(), 0);
		assert!(!s.reopen_closed_tab(None), "nothing left to reopen");
	}

	#[test]
	fn a_closed_tab_describes_each_pane_in_reading_order_not_focus_order() {
		let mut s = session();
		let shell = s.focus_id().expect("shell");
		let file = FileRef::local("/tmp/sample.rs");
		let editor = s
			.open_file(&Open { file, line: None, col: None, how: Where::Beside })
			.expect("file")
			.id;
		let browser = s
			.new_browser_pip("https://example.com")
			.expect("floating browser");
		let at = s.tab_of(shell).expect("tab");
		assert_eq!(s.tabs[at].blocks(), [shell, editor, browser]);
		let browser_icon = Program::of(s.pane(browser).expect("browser")).glyph().any();
		s.close_tab(at);

		let closed = s.closed_tabs().next().expect("closed tab");
		assert_eq!(&*closed.icons, [
			tern_icons::Icon::Terminal.any(),
			Icon::MiRust.any(),
			browser_icon
		]);
	}

	#[test]
	fn closed_tabs_reopen_newest_first_and_a_closed_session_reopens_in_the_current() {
		let mut s = session();
		let home = s.space;
		s.new_tab_in(PathBuf::from("/usr"));
		s.new_tab_in(PathBuf::from("/var"));
		let last = s.tabs.len() - 1;
		s.close_tab(last);
		s.close_tab(last - 1);
		let titles: Vec<String> = s
			.closed_tabs()
			.map(|c| c.cwd.display().to_string())
			.collect();
		assert_eq!(titles, ["/usr", "/var"]);

		let other = s.new_space(None);
		s.switch_space(other);
		s.new_tab_in(PathBuf::from("/etc"));
		let in_other = s.space_tabs(other).last().copied().expect("a tab");
		s.close_tab(in_other);
		s.close_space(other);
		assert_eq!(s.space, home);
		assert!(s.reopen_closed_tab(None));
		assert_eq!(s.focused().map(|p| p.dir.path.clone()), Some(PathBuf::from("/etc")));
		assert_eq!(s.tab().map(|t| t.space), Some(home));
		assert!(s.reopen_closed_tab(None));
		assert_eq!(s.focused().map(|p| p.dir.path.clone()), Some(PathBuf::from("/usr")));
	}
}
