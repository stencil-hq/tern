//! Glimpses: a block shown over its tab for a look ([`Where::Glimpse`]).
//!
//! A tab shows at most one, and the window one at a time, in no split and
//! over no leaf. It remembers the leaf focused when it opened (its owner),
//! where focus goes back when it leaves. Opening another glimpse ends it,
//! and so does showing another tab; ending closes the block unless it
//! holds work ([`Session::disposable`]: unsaved text, a program, a
//! database), which stays beside its owner instead (in a tab of its own
//! when the owner has its tab to itself, [`Session::indivisible`]). Kept
//! ([`Session::keep_glimpse`]), it goes where a block opened that way
//! would; dropped on a pane ([`Session::land_glimpse`]), where a moved pane
//! would land. A diff (`tern diff`, [`Session::is_diff`]) ends only when it
//! is closed, as a command may wait on it: it stays with its tab while
//! another shows, and another glimpse in its place moves it beside its
//! owner. Restarts forget a glimpse, except one holding work, which
//! comes back as a `PiP` over its owner (`session::attach`).
//!
//! The view (`view::glimpse`) draws it centered over the stage, dims the
//! blocks under it, and closes it on a press outside it.

use super::{Session, Tab, file::Where, hosts, pip};
use crate::layout::{Axis, Corner, Pip, Place};

/// A tab's glimpse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glimpse {
	/// The block shown.
	pub pane:  u64,
	/// The leaf focused when it opened: focus goes back to it.
	pub owner: u64,
}

impl Session {
	/// The active tab's glimpse.
	pub fn glimpse(&self) -> Option<Glimpse> {
		self.tab()?.glimpse
	}

	/// Whether pane `id` is a tab's glimpse.
	pub fn is_glimpse(&self, id: u64) -> bool {
		self
			.tabs
			.iter()
			.any(|t| t.glimpse.is_some_and(|g| g.pane == id))
	}

	/// The leaf under pane `id`: a `PiP`'s or the glimpse's owner, the
	/// Workplane a sheet or tile lies on, else `id`.
	pub(super) fn leaf_under(&self, id: u64) -> u64 {
		self
			.tabs
			.iter()
			.find_map(|t| t.glimpse.filter(|g| g.pane == id))
			.map_or_else(|| self.tab_of(id).map_or(id, |at| self.tabs[at].leaf_of(id)), |g| g.owner)
	}

	/// Shows new block `id` (added, placed nowhere yet) as the active tab's
	/// glimpse over its focused leaf, dismissing the glimpse shown before
	/// ([`Self::dismiss_glimpse`]); focus stays. `None`, nothing changed,
	/// without a tab or for a block of another host.
	pub(super) fn open_glimpse(&mut self, id: u64) -> Option<u64> {
		if hosts::host_of(self.tab()?.id) != hosts::host_of(id) {
			return None;
		}
		for at in 0..self.tabs.len() {
			if at == self.nav.active || !self.holds_diff(at) {
				self.dismiss_glimpse(at);
			}
		}
		let tab = self.tab_mut()?;
		let owner = tab.focused_leaf();
		tab.glimpse = Some(Glimpse { pane: id, owner });
		tracing::debug!(id, owner, "glimpse opened");
		self.touch();
		Some(id)
	}

	/// Whether tab `at`'s glimpse is a diff.
	fn holds_diff(&self, at: usize) -> bool {
		self.tabs[at].glimpse.is_some_and(|g| self.is_diff(g.pane))
	}

	/// Keeps the active tab's glimpse where `how` says, as a block opened
	/// that way goes ([`Self::put`]; `Default` beside its owner), and
	/// focuses it. Its id; `None` without a glimpse, or for `how`
	/// [`Where::Glimpse`].
	pub fn keep_glimpse(&mut self, how: Where) -> Option<u64> {
		if how == Where::Glimpse {
			return None;
		}
		let g = self.glimpse()?;
		self.take_glimpse(self.nav.active, g.pane)?;
		self.put(Some(g.owner), g.pane, how);
		tracing::debug!(id = g.pane, ?how, "glimpse kept");
		Some(g.pane)
	}

	/// Lands the glimpse dropped on pane `target` at `place`, as a block
	/// opened there would: an edge splits `target` on that side, the center
	/// opens it over `target` until it closes ([`Where::Over`]), a corner
	/// floats it over `target` there. False, nothing changed, for a target
	/// that is no leaf of a tab on the glimpse's host.
	pub(super) fn land_glimpse(&mut self, target: u64, place: Place) -> bool {
		let Some(g) = self.tabs.iter().find_map(|t| t.glimpse) else {
			return false;
		};
		let (Some(from), Some(to)) = (self.tab_of(g.pane), self.tab_of(target)) else {
			return false;
		};
		if !self.tabs[to].root.contains(target) || hosts::host_of(target) != hosts::host_of(g.pane) {
			return false;
		}
		self.take_glimpse(from, g.pane);
		match place {
			Place::Edge(dir) => self.split_file(target, g.pane, dir),
			Place::Swap => self.open_over(target, g.pane),
			Place::Float(corner) => {
				let Some(at) = self.panes.iter().position(|p| p.id == g.pane) else {
					return false;
				};
				let pane = self.panes.remove(at);
				self.new_pip(pane, target, Some(corner));
			},
		}
		tracing::debug!(id = g.pane, target, ?place, "glimpse landed");
		true
	}

	/// Takes pane `pane` out of tab `at` when it is that tab's glimpse,
	/// giving focus back to its owner.
	pub(super) fn take_glimpse(&mut self, at: usize, pane: u64) -> Option<Glimpse> {
		let tab = self.tabs.get_mut(at)?;
		let g = tab.glimpse.take_if(|g| g.pane == pane)?;
		if tab.focus == pane {
			tab.focus = g.owner;
		}
		Some(g)
	}

	/// Ends tab `at`'s glimpse; one holding work ([`Self::disposable`]) is
	/// kept beside its owner instead, or, its owner having its tab to itself
	/// ([`Self::indivisible`]), in a tab of its own after every tab.
	fn dismiss_glimpse(&mut self, at: usize) {
		let Some(g) = self.tabs.get(at).and_then(|t| t.glimpse) else {
			return;
		};
		self.take_glimpse(at, g.pane);
		if self.disposable(g.pane) && !self.is_diff(g.pane) {
			tracing::debug!(id = g.pane, "glimpse ended");
			self.end(&[g.pane]);
			return;
		}
		let id = self.id_on(hosts::host_of(g.pane));
		let root = &self.tabs[at].root;
		let owner = Some(g.owner)
			.filter(|&o| root.contains(o))
			.or_else(|| root.leaves().first().copied())
			.unwrap_or(g.owner);
		if self.indivisible(owner) {
			tracing::debug!(id = g.pane, owner, "glimpse holding work kept in a tab of its own");
			self.push_tab(Tab::alone(id, self.tabs[at].space, g.pane));
			return;
		}
		self.tabs[at].root.split(owner, g.pane, id, Axis::Row);
		tracing::debug!(id = g.pane, owner, "glimpse holding work kept beside its owner");
	}

	/// Whether ending block `id` loses nothing: a clean file block (not a
	/// note), a browser page, a git block, the task manager, a screen or a
	/// profile. A glimpse of anything else holds work it never ends on its
	/// own.
	pub(super) fn disposable(&self, id: u64) -> bool {
		self.pane(id).is_some_and(|p| match p.file() {
			Some(block) => block.disposable(),
			None => {
				p.page().is_some()
					|| p.git().is_some()
					|| p.procs().is_some()
					|| p.screen().is_some()
					|| p.profile().is_some()
			},
		})
	}

	/// Holds glimpses to their rules after a change ([`Self::touch`]): one on
	/// a tab not shown is dismissed, one whose block closed is forgotten,
	/// one whose owner left the tree takes the tab's focused leaf (or its
	/// first). A glimpse whose tab went without it ends, or, holding work,
	/// lands beside the focused pane.
	pub(super) fn settle_glimpse(&mut self) {
		let shown = self.tab().map(|t| t.id);
		for at in 0..self.tabs.len() {
			let Some(g) = self.tabs[at].glimpse else {
				continue;
			};
			if self.pane(g.pane).is_none() {
				self.take_glimpse(at, g.pane);
			} else if Some(self.tabs[at].id) != shown {
				if !self.holds_diff(at) {
					self.dismiss_glimpse(at);
				}
			} else if !self.tabs[at].root.contains(g.owner) {
				let tab = &mut self.tabs[at];
				let owner = Some(tab.focused_leaf())
					.filter(|&l| tab.root.contains(l))
					.or_else(|| tab.root.leaves().first().copied());
				if let (Some(owner), Some(glimpse)) = (owner, tab.glimpse.as_mut()) {
					glimpse.owner = owner;
				}
			}
		}
		let held = self.tabs.iter().find_map(|t| t.glimpse.map(|g| g.pane));
		let gone = std::mem::replace(&mut self.nav.glimpsed, held).filter(|&p| {
			Some(p) != held && self.pane(p).is_some() && self.tab_of(p).is_none() && !self.parked(p)
		});
		if let Some(gone) = gone {
			if self.disposable(gone) {
				tracing::debug!(id = gone, "glimpse ended with its tab");
				self.end(&[gone]);
			} else {
				tracing::debug!(id = gone, "glimpse holding work outlived its tab");
				let focus = self.focus_id();
				self.open_beside(focus, gone);
			}
		}
	}

	/// The `PiP` a restart brings tab `tab`'s glimpse back as: one holding
	/// work floats over its owner; a disposable one is forgotten.
	pub(super) fn saved_glimpse(&self, tab: &Tab) -> Option<Pip> {
		let g = tab.glimpse.filter(|g| !self.disposable(g.pane))?;
		let pane = self.pane(g.pane)?;
		Some(Pip {
			pane:       g.pane,
			owner:      g.owner,
			corner:     Corner::BottomRight,
			size:       pip::default_size(pane),
			focus_size: None,
			stashed:    None,
			raised:     g.pane,
			home:       None,
			natural:    None,
		})
	}

	/// Whether a restart forgets block `id`: a disposable glimpse.
	pub(super) fn forgets(&self, id: u64) -> bool {
		self.is_glimpse(id) && self.disposable(id)
	}

	/// Tab `tab`'s focused block as a restart sees it: the owner while a
	/// glimpse it forgets has focus.
	pub(super) fn saved_focus(&self, tab: &Tab) -> u64 {
		match tab.glimpse {
			Some(g) if g.pane == tab.focus && self.forgets(g.pane) => g.owner,
			_ => tab.focus,
		}
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{
		layout::{Dir, Node},
		session::{
			Pane,
			file::{FileRef, Open},
		},
		settings::Settings,
	};

	/// A session whose tab is `a | b`, focus on `b`.
	fn two() -> (Session, u64, u64) {
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let a = s.focus_id().expect("a pane");
		s.split(Axis::Row);
		let b = s.focus_id().expect("a second pane");
		(s, a, b)
	}

	/// Glimpses file `name`; the block showing it.
	fn glimpse(s: &mut Session, name: &str) -> u64 {
		let file = FileRef { host: hosts::LOCAL, path: PathBuf::from("/tmp").join(name) };
		s.open_file(&Open::new(file, Where::Glimpse))
			.expect("opens")
			.id
	}

	/// Gives file block `id` unsaved text.
	fn edit(s: &mut Session, id: u64) {
		s.pane_mut(id)
			.and_then(Pane::file_mut)
			.expect("a file block")
			.dirty = true;
	}

	#[test]
	fn a_glimpse_floats_over_the_tab_leaving_layout_and_focus_alone() {
		let (mut s, a, b) = two();
		let g = glimpse(&mut s, "one.rs");
		let tab = s.tab().expect("tab");
		assert_eq!(tab.root.leaves(), [a, b]);
		assert_eq!(tab.focus, b);
		assert_eq!(s.glimpse(), Some(Glimpse { pane: g, owner: b }));
		assert!(tab.visible().contains(&g));
		// The next look shows its file in the same clean block.
		assert_eq!(glimpse(&mut s, "two.rs"), g);
		assert!(
			s.pane(g)
				.and_then(Pane::file)
				.is_some_and(|f| f.file.path.ends_with("two.rs"))
		);
	}

	#[test]
	fn a_diff_ends_only_when_closed() {
		use crate::session::file::FileDiff;

		let (mut s, a, b) = two();
		let file = FileRef { host: hosts::LOCAL, path: PathBuf::from("/tmp/new.rs") };
		let diff = FileDiff {
			side:        stencil_code::Side::New,
			other:       Some(PathBuf::from("/tmp/old.rs")),
			copy:        false,
			other_copy:  false,
			label:       None,
			dirty:       false,
			other_dirty: false,
			focused:     None,
		};
		let d = s.open_diff(file, diff).expect("opens");
		assert_eq!(s.glimpse(), Some(Glimpse { pane: d, owner: b }));
		assert_eq!(s.focus_id(), Some(d), "ready to edit");

		// Another tab, with a glimpse of its own, leaves it where it is.
		let tab = s.nav.active;
		s.new_tab();
		let other = glimpse(&mut s, "one.rs");
		assert_eq!(s.tabs[tab].glimpse.map(|g| g.pane), Some(d));
		assert_ne!(other, d);
		s.focus(d);
		assert_eq!(s.glimpse().map(|g| g.pane), Some(d), "back over its tab");

		// A click in the Files pane opens under it, as do the file compared
		// and a definition followed from it.
		let opened = glimpse(&mut s, "two.rs");
		assert_eq!(s.glimpse().map(|g| g.pane), Some(d));
		assert!(s.tab().expect("tab").root.contains(opened));
		for (name, how) in [("new.rs", Where::Default), ("def.rs", Where::Replace(d))] {
			let file = FileRef { host: hosts::LOCAL, path: PathBuf::from("/tmp").join(name) };
			let opened = s.open_file(&Open::new(file, how)).expect("opens").id;
			assert_ne!(opened, d, "{name}");
			assert!(s.is_diff(d));
			assert_eq!(s.glimpse().map(|g| g.pane), Some(d));
		}

		s.close_pane(d);
		assert!(s.pane(d).is_none());
		assert!(s.tab().expect("tab").root.leaves().starts_with(&[a, b]));
	}

	#[test]
	fn a_glimpse_holding_work_is_kept_beside_its_owner_never_ended() {
		let (mut s, a, b) = two();
		let g = glimpse(&mut s, "one.rs");
		edit(&mut s, g);
		let h = glimpse(&mut s, "two.rs");
		assert_ne!(h, g, "unsaved text is never retargeted");
		assert_eq!(s.tab().expect("tab").root.leaves(), [a, b, g]);
		assert_eq!(s.glimpse().map(|x| x.pane), Some(h));
		// Showing another tab ends the clean one.
		s.new_tab();
		assert!(s.pane(h).is_none());
		assert!(s.tabs.iter().all(|t| t.glimpse.is_none()));
	}

	#[test]
	fn focus_returns_to_the_owner_when_a_focused_glimpse_closes() {
		let (mut s, _, b) = two();
		let g = glimpse(&mut s, "one.rs");
		s.focus(g);
		let tab = s.tab().expect("tab");
		assert_eq!(tab.focus, g);
		assert_eq!(tab.focused_leaf(), b);
		s.close_pane(g);
		assert!(s.pane(g).is_none());
		assert_eq!(s.focus_id(), Some(b));
	}

	#[test]
	fn kept_and_dropped_glimpses_land_as_new_blocks_there_would() {
		let (mut s, a, b) = two();
		let g = glimpse(&mut s, "one.rs");
		assert_eq!(s.keep_glimpse(Where::Beside), Some(g));
		assert_eq!(s.tab().expect("tab").root.leaves(), [a, b, g]);
		assert_eq!(s.focus_id(), Some(g));
		assert_eq!(s.glimpse(), None);
		let h = glimpse(&mut s, "two.rs");
		assert!(s.move_pane(h, a, Place::Edge(Dir::Left)));
		assert_eq!(s.tab().expect("tab").root.leaves(), [h, a, b, g]);
		let f = glimpse(&mut s, "three.rs");
		assert!(s.move_pane(f, b, Place::Float(Corner::TopLeft)));
		let tab = s.tab().expect("tab");
		assert_eq!(tab.pip(f).map(|p| (p.owner, p.corner)), Some((b, Corner::TopLeft)));
		let o = glimpse(&mut s, "four.rs");
		assert!(s.move_pane(o, b, Place::Swap));
		assert!(s.tab().expect("tab").root.contains(o));
		assert!(s.parked(b), "the pane under it waits until it closes");
	}

	#[test]
	fn opening_the_glimpsed_file_somewhere_keeps_the_glimpse_there() {
		let (mut s, a, b) = two();
		let g = glimpse(&mut s, "one.rs");
		let file = FileRef { host: hosts::LOCAL, path: PathBuf::from("/tmp/one.rs") };
		let opened = s.open_file(&Open::new(file, Where::Tab)).expect("opens");
		assert_eq!(opened.id, g);
		assert_eq!(s.tab().expect("new tab").root, Node::Leaf(g));
		assert_eq!(s.tabs[0].root.leaves(), [a, b]);
	}

	#[test]
	fn a_glimpse_ends_with_its_tab() {
		let (mut s, ..) = two();
		s.new_tab();
		let g = glimpse(&mut s, "one.rs");
		s.close_tab(s.nav.active);
		assert!(s.pane(g).is_none());
	}

	#[test]
	fn restarts_forget_a_clean_glimpse_and_bring_unsaved_text_back_floating() {
		let (mut s, ..) = two();
		let shells = s.structure(hosts::LOCAL).panes.len();
		let g = glimpse(&mut s, "one.rs");
		s.focus(g);
		let saved = s.structure(hosts::LOCAL);
		assert_eq!(saved.panes.len(), shells);
		assert!(saved.tabs[0].pips.is_empty());
		assert!(
			saved.panes.iter().any(|p| p.id == saved.tabs[0].focus),
			"focus is saved on a block that comes back"
		);
		edit(&mut s, g);
		let saved = s.structure(hosts::LOCAL);
		assert_eq!(saved.panes.len(), shells + 1);
		assert_eq!(saved.tabs[0].pips.len(), 1);
	}
}
