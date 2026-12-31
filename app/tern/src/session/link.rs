//! Linked panes: one running terminal shown in several tabs
//! ([`Session::link_pane_to_tab`]).
//!
//! A linked pane is a leaf of more than one tab's split tree, by the same
//! id: there is one program, one screen and one stage view, which takes the
//! size of its split in whichever tab shows. Everything else about the tabs
//! (splits, focus, zoom, what floats) stays each tab's own.
//!
//! Only leaves link. A pane that floats, is parked, lies on a Workplane or
//! goes to another window is in one place, so a linked one does none of
//! those until its other views close. An operation on a linked pane means
//! its view in the shown tab, else its first ([`Session::tab_of`]).

use super::{Session, Tab, hosts};
use crate::daemon::client::Client;

impl Session {
	/// Whether several tabs show pane `id`.
	pub fn is_linked(&self, id: u64) -> bool {
		self.tabs.iter().filter(|t| t.holds(id)).nth(1).is_some()
	}

	/// Whether pane `pane` can show in more tabs: a terminal tiled in one. A
	/// block opened over a pane gives its slot back to that pane, and tmux
	/// lays out a `tmux -CC` pane's tab, so neither links.
	pub fn can_link(&self, pane: u64) -> bool {
		self
			.pane(pane)
			.is_some_and(|p| p.body.is_program() && p.plugin.is_none())
			&& self
				.tab_of(pane)
				.is_some_and(|at| self.tabs[at].root.contains(pane))
			&& self.covered(pane).is_none()
			&& !self.in_tmux_cc(pane)
	}

	/// Whether tab `index` can show a view of pane `pane`: one on its host
	/// that does not show it yet and whose focused leaf splits. A window
	/// showing every window's sessions links within a session only, as each
	/// window keeps a pane of its own sessions.
	pub fn takes_link(&self, pane: u64, index: usize) -> bool {
		let Some(tab) = self.tabs.get(index) else {
			return false;
		};
		let every = self.client_of(pane).is_some_and(Client::shows_every);
		!tab.holds(pane)
			&& hosts::host_of(tab.id) == hosts::host_of(pane)
			&& !self.indivisible(tab.focused_leaf())
			&& (!every || self.pane_space(pane) == Some(tab.space))
	}

	/// Shows pane `pane` in tab `index` too, where automatic placement puts
	/// a block opened beside that tab's focused pane, and focuses it there;
	/// the tab shown stays. False, nothing changed, when either cannot
	/// ([`Self::can_link`], [`Self::takes_link`]).
	pub fn link_pane_to_tab(&mut self, pane: u64, index: usize) -> bool {
		if !self.can_link(pane) || !self.takes_link(pane, index) {
			return false;
		}
		let place = self.placement(index, self.tabs[index].focused_leaf());
		let split = self.id_on(hosts::host_of(pane));
		let tab = &mut self.tabs[index];
		tab.root.place(place, pane, split);
		tab.focus = pane;
		tab.zoomed = false;
		tracing::debug!(id = pane, tab = tab.id, "pane linked to a tab");
		self.touch();
		true
	}

	/// Shows pane `pane` alone in a new last tab of its session too, without
	/// revealing it; that tab's index, `None` when it cannot link
	/// ([`Self::can_link`]).
	pub fn link_pane_to_new_tab(&mut self, pane: u64) -> Option<usize> {
		let space = self.pane_space(pane).filter(|_| self.can_link(pane))?;
		let id = self.id_on(hosts::host_of(pane));
		tracing::debug!(id = pane, tab = id, "pane linked to a new tab");
		self.push_tab(Tab::alone(id, space, pane));
		self.touch();
		Some(self.tabs.len() - 1)
	}

	/// The tab a pane moved onto pane `target` goes to: one holding both
	/// (the shown one first), else [`Self::tab_of`] `target`.
	pub(super) fn tab_for(&self, pane: u64, target: u64) -> Option<usize> {
		let both = |t: &Tab| t.holds(pane) && t.holds(target);
		self
			.tab()
			.filter(|t| both(t))
			.map(|_| self.nav.active)
			.or_else(|| self.tabs.iter().position(both))
			.or_else(|| self.tab_of(target))
	}

	/// Closes every view of pane `id` and ends its program: it exited, or a
	/// caller means the program and not one tab's view
	/// ([`Self::close_pane`]).
	pub fn end_pane(&mut self, id: u64) {
		while self.is_linked(id) {
			self.close_pane(id);
		}
		self.close_pane(id);
	}

	/// Whether pane `id` is one tmux lays out ([`Self::hear_tmux_cc`]).
	fn in_tmux_cc(&self, id: u64) -> bool {
		self.attached.tmux_cc.values().any(|ids| ids.contains(&id))
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;
	use crate::{
		layout::{Axis, Corner, Dir, Node, Place},
		settings::Settings,
	};

	/// `a | b` in tab 0 and `c` in tab 1, shown, no shell started.
	fn session() -> (Session, [u64; 3]) {
		let mut s = Session::new(Settings::default(), PathBuf::from("/tmp"), true);
		let a = s.focus_id().expect("a pane");
		s.split(Axis::Row);
		let b = s.focus_id().expect("a second pane");
		s.new_tab();
		let c = s.focus_id().expect("a third pane");
		(s, [a, b, c])
	}

	fn leaves(s: &Session) -> Vec<Vec<u64>> {
		s.tabs.iter().map(|t| t.root.leaves()).collect()
	}

	#[test]
	fn a_link_keeps_the_original_and_each_tab_its_own_splits() {
		let (mut s, [a, b, c]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		assert_eq!(leaves(&s), [vec![a, b], vec![c, b]]);
		assert_eq!(s.panes.len(), 3, "no second pane");
		assert!(!s.link_pane_to_tab(b, 1), "that tab shows it already");
		let first = s.tabs[0].root.clone();
		s.resize_pane(b, Dir::Left, 0.2, crate::layout::Floor::NONE);
		assert_ne!(s.tabs[1].root.share(b), Some(0.5));
		assert_eq!(s.tabs[0].root, first);
	}

	#[test]
	fn focusing_a_linked_pane_stays_in_the_shown_tab() {
		let (mut s, [_, b, _]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		for at in [0, 1] {
			s.select_tab(at);
			s.focus(b);
			assert_eq!((s.nav.active, s.focus_id()), (at, Some(b)));
		}
	}

	#[test]
	fn closing_either_view_first_keeps_the_pane_and_the_last_ends_it() {
		for (first, second) in [(0, 1), (1, 0)] {
			let (mut s, [a, b, c]) = session();
			assert!(s.link_pane_to_tab(b, 1));
			s.select_tab(first);
			s.close_pane(b);
			assert!(s.pane(b).is_some() && !s.is_linked(b));
			assert_eq!(s.nav.active, first, "the tab closed in stays shown");
			assert!(s.tabs[second].holds(b) && !s.tabs[first].holds(b));
			s.select_tab(second);
			s.close_pane(b);
			assert!(s.pane(b).is_none());
			assert_eq!(leaves(&s), [vec![a], vec![c]]);
		}
	}

	#[test]
	fn closing_either_tab_first_keeps_the_pane_and_the_last_ends_it() {
		for first in [0, 1] {
			let (mut s, [_, b, _]) = session();
			assert!(s.link_pane_to_tab(b, 1));
			s.close_tab(first);
			assert!(s.pane(b).is_some() && s.tabs[0].holds(b));
			assert_eq!(s.panes.len(), s.tabs[0].root.count(), "the closed tab's other panes ended");
			s.close_tab(0);
			assert!(s.panes.is_empty());
		}
	}

	#[test]
	fn a_session_closing_with_both_views_ends_the_pane() {
		let (mut s, [_, b, _]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		s.close_space(s.space);
		assert!(s.pane(b).is_none());
	}

	#[test]
	fn an_ended_pane_leaves_every_tab() {
		let (mut s, [a, b, c]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		assert_eq!(s.link_pane_to_new_tab(b), Some(2));
		s.end_pane(b);
		assert_eq!(leaves(&s), [vec![a], vec![c]]);
		assert!(s.pane(b).is_none());
	}

	#[test]
	fn a_closed_tab_reopens_showing_the_same_pane() {
		let (mut s, [_, b, _]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		s.close_tab(1);
		assert!(s.reopen_closed_tab(None));
		assert!(s.is_linked(b), "no second program");

		// Both closed: the pane that comes back first is the one the other
		// tab shows again.
		s.close_tab(1);
		s.close_tab(0);
		assert!(s.pane(b).is_none());
		assert!(s.reopen_closed_tab(None) && s.reopen_closed_tab(None));
		assert_eq!(s.panes.len(), 3);
		let both = s.tabs[0].root.leaves();
		assert!(s.tabs[1].root.leaves().iter().any(|id| both.contains(id)));
	}

	#[test]
	fn a_closed_tab_reopens_around_a_pane_since_parked() {
		let (mut s, [_, b, _]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		s.close_tab(1);
		assert!(s.park_pane(b));
		assert!(s.reopen_closed_tab(None));
		assert!(s.parked(b) && s.tab_of(b).is_none());
		assert_eq!(s.tabs[1].root.count(), 1);
	}

	#[test]
	fn moving_a_linked_pane_moves_one_view_and_never_doubles_it() {
		let (mut s, [a, b, c]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		s.new_tab();
		let d = s.focus_id().expect("a pane");
		assert!(!s.move_pane_to_tab(b, 1), "that tab shows it already");
		// Beside a pane of tab 1, the view there moves.
		assert!(s.move_pane(b, c, Place::Edge(Dir::Left)));
		assert_eq!(leaves(&s), [vec![a, b], vec![b, c], vec![d]]);
		s.select_tab(0);
		assert!(s.move_pane_to_tab(b, 2));
		assert_eq!(leaves(&s), [vec![a], vec![b, c], vec![d, b]]);
	}

	#[test]
	fn a_pane_moves_beside_the_view_in_the_tab_it_goes_to() {
		let (mut s, [a, b, _]) = session();
		// Tab 2 shows `b` alone, and so does the shown tab 0.
		assert_eq!(s.link_pane_to_new_tab(b), Some(2));
		s.select_tab(0);
		assert!(s.move_pane_to_tab(a, 2));
		assert_eq!(s.tabs[0].root, Node::Leaf(b));
		assert_eq!(s.tabs[2].root.leaves(), [b, a]);
	}

	#[test]
	fn a_linked_pane_neither_floats_nor_parks_until_one_view_is_left() {
		let (mut s, [a, b, _]) = session();
		assert!(s.link_pane_to_tab(b, 1));
		s.select_tab(0);
		assert!(!s.float(b, None, None));
		assert!(!s.move_pane(b, a, Place::Float(Corner::TopLeft)));
		assert!(!s.park_pane(b));
		s.close_pane(b);
		s.select_tab(1);
		assert!(s.float(b, None, None));
		assert!(!s.can_link(b), "a floating pane is in one place");
	}
}
