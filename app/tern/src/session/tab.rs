//! Named sessions ([`Space`]) and their tabs of split panes ([`Tab`]).

use super::*;

/// A named session ("session" in the UI): a group of tabs. The tab bar
/// and next/previous tab only see the current one's tabs; ⌘1–9 too, unless
/// [`Session::numbers_globally`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Space {
	/// Stable id.
	pub id:                  u64,
	/// What the user calls it ("drifting cedar").
	pub name:                String,
	/// The color the user labeled it with (tints the top bar while shown).
	pub color:               Option<TabColor>,
	/// The tab created with this session, while the two go by one name: this
	/// session's, whatever the tab has stored.
	pub(crate) shared_tab:   Option<u64>,
	/// Its own random key (128 bits, hex), made when it is created and kept
	/// in the published structure: what names its browser blocks' website
	/// data store ([`webdata`]), so the store outlives restarts and renames
	/// and no later session shares it.
	pub key:                 String,
	/// The raw Start folder override; `None` inherits its host's setting.
	pub(crate) start_folder: Option<String>,
	/// Locked by the user against closing (`view::guard`).
	pub locked:              bool,
	/// Tabs and blocks protected when locked. Later additions are temporary
	/// until the next lock; IDs share the host's allocator.
	pub(crate) protected:    Vec<u64>,
	/// Folded in the vertical tab list: its group shows only its head.
	pub folded:              bool,
	/// The session's note (`note:<id>`, [`Session::session_note`]): the
	/// structure names it, so it outlives every block showing it.
	pub note:                Option<String>,
	/// Its parked panes (the deck): out of every tab, their programs still
	/// running ([`park`]).
	pub park:                Park,
}

/// Renames a session independently, keeping the title on its linked tab.
pub fn override_space_name<'a>(
	name: &mut String,
	shared_tab: &mut Option<u64>,
	next: &str,
	tab_name: impl FnOnce(u64) -> Option<&'a mut Option<String>>,
) {
	if let Some(title) = shared_tab.take().and_then(tab_name) {
		*title = Some(std::mem::replace(name, next.to_owned()));
	} else {
		next.clone_into(name);
	}
}

/// Renames the session along with its linked tab `tab` when that is its only
/// one; otherwise (or with the name cleared) the two part. The caller gives
/// the tab the name either way: a tab keeps it when it leaves the session.
pub fn rename_shared_tab(
	name: &mut String,
	shared_tab: &mut Option<u64>,
	tab: u64,
	next: Option<&str>,
	is_alone: impl FnOnce() -> bool,
) {
	if *shared_tab != Some(tab) {
		return;
	}
	if let Some(next) = next
		&& is_alone()
	{
		next.clone_into(name);
	} else {
		*shared_tab = None;
	}
}

/// A collapsible named folder/group of tabs within a [`Space`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabFolder {
	/// Stable id (allocated on the space's host).
	pub id:        u64,
	/// The [`Space`] it belongs to.
	pub space:     u64,
	/// What the user calls the group/folder.
	pub name:      String,
	/// Optional color label (`data-tc`), shared as default tint for uncolored
	/// member tabs.
	pub color:     Option<TabColor>,
	/// Folded in tab bars and vertical tab lists: shows only its header.
	pub collapsed: bool,
}

/// A tab: panes in a split tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
	/// Stable id.
	pub id: u64,
	/// The [`Space`] it belongs to.
	pub space: u64,
	/// The [`TabFolder`] it belongs to (in the same `space`), if any.
	pub group: Option<u64>,
	/// The name the user gave it.
	pub name: Option<String>,
	/// The color the user labeled it with (the tab menu's swatches).
	pub color: Option<TabColor>,
	/// The resource ceilings its panes start under (the tab menu's
	/// sliders): each runs in the tab's sandbox ([`crate::limits`]).
	pub limits: Limits,
	/// The split tree.
	pub root: Node,
	/// The focused pane.
	pub focus: u64,
	/// The focused pane (or a focused `PiP`'s owner) fills the tab.
	pub zoomed: bool,
	/// Blocks floating over the tree, each bound to a leaf
	/// ([`crate::layout::Pip`], `session::pip`).
	pub pips: Vec<crate::layout::Pip>,
	/// The blocks lying on its Workplane's plane, each with what hangs off
	/// it ([`crate::layout::Sheet`], `session::workplane`); empty unless
	/// the tab's one leaf is a Workplane.
	pub sheets: Vec<crate::layout::Sheet>,
	/// The block shown over the whole tab for a look, in no split
	/// (`session::glimpse`).
	pub glimpse: Option<Glimpse>,
	/// The tab's interactive Glimpse shell, including while it is hidden.
	pub(crate) terminal_glimpse: Option<u64>,

	/// The Files pane width chosen for this tab, otherwise the window's default.
	pub files_width:         Option<u16>,
	/// Pane that opened this tab, to focus when this tab closes while active.
	pub(crate) return_focus: Option<u64>,
}

impl Tab {
	/// Tab `id` of session `space` with pane `pane` alone in it, focused,
	/// unnamed and with no ceilings: a new tab's.
	pub const fn alone(id: u64, space: u64, pane: u64) -> Self {
		Self {
			id,
			space,
			group: None,
			name: None,
			color: None,
			limits: Limits::NONE,
			root: Node::Leaf(pane),
			focus: pane,
			zoomed: false,
			pips: Vec::new(),
			sheets: Vec::new(),
			glimpse: None,
			terminal_glimpse: None,
			files_width: None,
			return_focus: None,
		}
	}

	/// The blocks drawn: the tree's panes ([`Tab::laid`]), the `PiPs` over
	/// them that are not stashed, what lies on its plane and the glimpse.
	pub fn visible(&self) -> Vec<u64> {
		let laid = self.laid();
		let pips: Vec<u64> = self
			.pips
			.iter()
			.filter(|p| p.stashed.is_none() && laid.contains(&p.owner))
			.map(|p| p.pane)
			.collect();
		let mut out = laid;
		out.extend(pips);
		out.extend(self.plane_panes());
		out.extend(self.glimpse.map(|g| g.pane));
		out
	}
}

/// A tab's color label, picked from the tab menu: a dot beside its title
/// and a tint on its fill wherever the tab shows (`styles/tabs.css`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[allow(missing_docs, reason = "each variant is the color it names")]
pub enum TabColor {
	Red,
	Orange,
	Yellow,
	Green,
	Teal,
	Blue,
	Purple,
	Pink,
}

impl TabColor {
	/// Every color, in swatch order.
	pub const ALL: [Self; 8] = [
		Self::Red,
		Self::Orange,
		Self::Yellow,
		Self::Green,
		Self::Teal,
		Self::Blue,
		Self::Purple,
		Self::Pink,
	];

	/// Its key: the stylesheets' `data-tc` value, as the structure saves it.
	pub const fn key(self) -> &'static str {
		match self {
			Self::Red => "red",
			Self::Orange => "orange",
			Self::Yellow => "yellow",
			Self::Green => "green",
			Self::Teal => "teal",
			Self::Blue => "blue",
			Self::Purple => "purple",
			Self::Pink => "pink",
		}
	}

	/// What the swatch is called.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Red => "Red",
			Self::Orange => "Orange",
			Self::Yellow => "Yellow",
			Self::Green => "Green",
			Self::Teal => "Teal",
			Self::Blue => "Blue",
			Self::Purple => "Purple",
			Self::Pink => "Pink",
		}
	}
}

impl Session {
	/// The active tab's Files width before it is fit to the viewport.
	pub(crate) fn files_width(&self) -> u16 {
		self
			.tab()
			.and_then(|tab| tab.files_width)
			.unwrap_or(self.window_chrome.files.width)
	}

	/// Resizing Files leaves the window default and every other tab alone.
	pub(crate) fn set_files_width(&mut self, width: u16) {
		let width = crate::settings::clamp_files_width(width);
		if let Some(tab) = self.tab_mut()
			&& tab.files_width != Some(width)
		{
			tab.files_width = Some(width);
			self.touch();
		}
	}

	/// Tab `id`, in whichever space it belongs to.
	pub fn tab_by_id(&self, id: u64) -> Option<&Tab> {
		self.tabs.iter().find(|t| t.id == id)
	}

	/// Tab `id`, mutably.
	pub fn tab_by_id_mut(&mut self, id: u64) -> Option<&mut Tab> {
		self.tabs.iter_mut().find(|t| t.id == id)
	}

	/// Where tab `id` is in [`Session::tabs`].
	pub fn tab_index(&self, id: u64) -> Option<usize> {
		self.tabs.iter().position(|t| t.id == id)
	}

	/// Tab group `id`, in whichever space it belongs to.
	pub fn group_of(&self, id: u64) -> Option<&TabFolder> {
		self.groups.iter().find(|g| g.id == id)
	}

	/// Tab group `id`, mutably.
	pub fn group_of_mut(&mut self, id: u64) -> Option<&mut TabFolder> {
		self.groups.iter_mut().find(|g| g.id == id)
	}

	/// The tab groups in space `space`, in the order their first tab appears.
	pub fn space_groups(&self, space: u64) -> Vec<&TabFolder> {
		let mut groups = Vec::new();
		let mut previous = None;
		for tab in self.tabs.iter().filter(|t| t.space == space) {
			if let Some(id) = tab.group
				&& tab.group != previous
				&& let Some(group) = self.group_of(id)
			{
				groups.push(group);
			}
			previous = tab.group;
		}
		groups
	}

	/// Indices into [`Session::tabs`] of every tab in group `group`.
	pub fn group_tabs(&self, group: u64) -> Vec<usize> {
		self
			.tabs
			.iter()
			.enumerate()
			.filter_map(|(i, t)| (t.group == Some(group)).then_some(i))
			.collect()
	}

	/// The color a tab displays: its own explicit color, falling back to its
	/// group's color when uncolored.
	pub fn effective_tab_color(&self, tab: &Tab) -> Option<TabColor> {
		tab.color
			.or_else(|| tab.group.and_then(|gid| self.group_of(gid)?.color))
	}

	/// Creates a new tab group containing `tab_ids` (filtered to the first
	/// valid tab's space), packing them contiguously at the first member's
	/// position. Returns the new group's id, or `None` if no valid tab was
	/// given.
	pub fn create_group(
		&mut self,
		tab_ids: &[u64],
		name: String,
		color: Option<TabColor>,
	) -> Option<u64> {
		let first_id = tab_ids
			.iter()
			.copied()
			.find(|&id| self.tab_by_id(id).is_some())?;
		let space = self.tab_by_id(first_id)?.space;
		let members: Vec<u64> = tab_ids
			.iter()
			.copied()
			.filter(|&id| self.tab_by_id(id).is_some_and(|t| t.space == space))
			.collect();
		if members.is_empty() {
			return None;
		}
		let host = hosts::host_of(space);
		let id = self.id_on(host);
		let name = name.trim().to_owned();
		let color = color.or_else(|| self.tab_by_id(first_id).and_then(|t| t.color));
		self
			.groups
			.push(TabFolder { id, space, name, color, collapsed: false });
		// Set group on each member; `normalize_groups` packs them contiguously
		// at the first member's position and removes any emptied old groups.
		for &tid in &members {
			if let Some(tab) = self.tab_by_id_mut(tid) {
				tab.group = Some(id);
			}
		}
		self.normalize_groups();
		self.touch();
		Some(id)
	}

	/// Names tab group `id`.
	pub fn rename_group(&mut self, id: u64, name: String) {
		let name = name.trim().to_owned();
		if let Some(group) = self.group_of_mut(id) {
			group.name = name;
			self.touch();
		}
	}

	/// Sets or clears tab group `id`'s color label.
	pub fn color_group(&mut self, id: u64, color: Option<TabColor>) {
		if let Some(group) = self.group_of_mut(id) {
			group.color = color;
			self.touch();
		}
	}

	/// Collapses or expands tab group `id`.
	pub fn set_group_collapsed(&mut self, id: u64, collapsed: bool) {
		if let Some(group) = self.group_of_mut(id)
			&& group.collapsed != collapsed
		{
			group.collapsed = collapsed;
			self.touch();
		}
	}

	/// Toggles tab group `id`'s collapsed state.
	pub fn toggle_group_collapsed(&mut self, id: u64) {
		if let Some(group) = self.group_of_mut(id) {
			group.collapsed = !group.collapsed;
			self.touch();
		}
	}

	/// Adds tab `tab_id` to group `group_id` (same space only), moving it to
	/// the end of that group's contiguous run and expanding the group if it
	/// was collapsed.
	pub fn add_tab_to_group(&mut self, tab_id: u64, group_id: u64) -> bool {
		let Some((slots, from)) = self.tab_position(tab_id) else {
			return false;
		};
		let Some(last) = slots
			.iter()
			.rposition(|&i| self.tabs[i].group == Some(group_id))
		else {
			return false;
		};
		if self.tabs[slots[from]].group == Some(group_id) {
			return true;
		}
		if let Some(group) = self.group_of_mut(group_id) {
			group.collapsed = false;
		}
		let to = last + usize::from(from > last);
		self.reorder_tab(&slots, from, to, Some(group_id));
		true
	}

	/// Removes tab `tab_id` from its group, placing it right after the group's
	/// remaining tabs so the group stays contiguous.
	pub fn remove_tab_from_group(&mut self, tab_id: u64) {
		if let Some((slots, from)) = self.tab_position(tab_id)
			&& self.tabs[slots[from]].group.is_some()
		{
			let to = self.group_edge(&slots, from, true);
			self.reorder_tab(&slots, from, to, None);
		}
	}

	/// Dissolves group `id`, leaving all of its tabs in place ungrouped.
	pub fn ungroup(&mut self, id: u64) {
		if self.group_of(id).is_none() {
			return;
		}
		for tab in &mut self.tabs {
			if tab.group == Some(id) {
				tab.group = None;
			}
		}
		self.groups.retain(|g| g.id != id);
		self.touch();
	}

	/// Opens a new tab at the end of group `group_id` (switching to its space
	/// and expanding the group if needed).
	pub fn new_tab_in_group(&mut self, group_id: u64) {
		let Some(last) = self.tabs.iter().rposition(|t| t.group == Some(group_id)) else {
			return;
		};
		let space = self.tabs[last].space;
		if self.space != space {
			self.switch_space(space);
		}
		self.open_tab(space, self.tab_dir(), Some(last));
	}

	/// Where to insert an ungrouped tab after tab `at` without splitting
	/// its group.
	pub(super) fn after_tab(&self, at: usize) -> usize {
		let Some(id) = self.tabs[at].group else {
			return at + 1;
		};
		let last = self.tabs.iter().rposition(|t| t.group == Some(id));
		last.unwrap_or(at) + 1
	}

	/// The slots in tab `id`'s space and its position among them.
	pub(super) fn tab_position(&self, id: u64) -> Option<(Vec<usize>, usize)> {
		let at = self.tab_index(id)?;
		let slots = self.space_tabs(self.tabs[at].space);
		let from = slots.iter().position(|&i| i == at)?;
		Some((slots, from))
	}

	/// First or last position of the group at `at` within its space.
	pub(super) fn group_edge(&self, slots: &[usize], at: usize, last: bool) -> usize {
		let group = self.tabs[slots[at]].group;
		let member = |&i: &usize| self.tabs[i].group == group;
		if last {
			slots.iter().rposition(member).unwrap_or(at)
		} else {
			slots.iter().position(member).unwrap_or(at)
		}
	}

	/// Drops a dragged tab at `nth` in its space with the target's group.
	/// Only an explicit drop can adopt a different group.
	pub fn move_tab_to_with_group(&mut self, id: u64, nth: usize, group: Option<u64>) {
		let Some((slots, from)) = self.tab_position(id) else {
			return;
		};
		let space = self.tabs[slots[from]].space;
		let group = group.filter(|&id| self.group_of(id).is_some_and(|g| g.space == space));
		self.reorder_tab(&slots, from, nth.min(slots.len() - 1), group);
	}

	/// Move within one space's slots, leaving every other space and the
	/// shown tab alone. Don't split a group we aren't joining.
	pub(super) fn reorder_tab(
		&mut self,
		slots: &[usize],
		from: usize,
		mut to: usize,
		group: Option<u64>,
	) {
		let old = self.tabs[slots[from]].group;
		if from == to && old == group {
			return;
		}
		let target = self.tabs[slots[to]].group;
		if target.is_some() && target != old && target != group {
			to = self.group_edge(slots, to, from < to);
		}
		let active = self.tabs.get(self.nav.active).map(|t| t.id);
		if from < to {
			for k in from..to {
				self.tabs.swap(slots[k], slots[k + 1]);
			}
		} else {
			for k in (to..from).rev() {
				self.tabs.swap(slots[k], slots[k + 1]);
			}
		}
		self.tabs[slots[to]].group = group;
		if let Some(at) = active.and_then(|id| self.tab_index(id)) {
			self.nav.active = at;
		}
		if group != old || (group.is_some() && target != group) {
			self.normalize_groups();
		}
		self.touch();
	}

	/// Moves group `group_id` before `target_tab_id` among the non-members
	/// (after it if `after`); `None` means the start or end of the space.
	pub fn move_group_to(&mut self, group_id: u64, target_tab_id: Option<u64>, after: bool) {
		let Some(space) = self.group_of(group_id).map(|g| g.space) else {
			return;
		};
		let active = self.tabs.get(self.nav.active).map(|t| t.id);
		let space_slots = self.space_tabs(space);
		let mut members = Vec::new();
		let mut others = Vec::new();
		for &idx in &space_slots {
			if self.tabs[idx].group == Some(group_id) {
				members.push(self.tabs[idx].clone());
			} else {
				others.push(self.tabs[idx].clone());
			}
		}
		if members.is_empty() {
			return;
		}
		let insert_at = match target_tab_id {
			Some(tid) => match others.iter().position(|t| t.id == tid) {
				Some(pos) => pos + usize::from(after),
				None => others.len(),
			},
			None => {
				if after {
					others.len()
				} else {
					0
				}
			},
		};
		let mut reordered = Vec::with_capacity(space_slots.len());
		reordered.extend(others[..insert_at].iter().cloned());
		reordered.extend(members);
		reordered.extend(others[insert_at..].iter().cloned());
		for (slot, tab) in space_slots.into_iter().zip(reordered) {
			self.tabs[slot] = tab;
		}
		if let Some(at) = active.and_then(|a| self.tab_index(a)) {
			self.nav.active = at;
		}
		self.normalize_groups();
		self.touch();
	}

	/// A tab has left `group`; discard the folder if that was its last tab.
	pub(super) fn prune_group(&mut self, group: Option<u64>) {
		if let Some(id) = group
			&& !self.tabs.iter().any(|t| t.group == group)
		{
			self.groups.retain(|g| g.id != id);
		}
	}

	/// Repairs a restored layout or a change to group membership/order,
	/// keeping the shown tab by id.
	pub(super) fn normalize_groups(&mut self) {
		let active = self.tabs.get(self.nav.active).map(|t| t.id);
		pack_groups(
			&mut self.tabs,
			&mut self.groups,
			|t| (t.space, &mut t.group),
			|g| (g.id, g.space),
		);
		if let Some(at) = active.and_then(|id| self.tab_index(id)) {
			self.nav.active = at;
		}
	}

	/// Every group is one nonempty run in its own space.
	#[cfg(debug_assertions)]
	pub(super) fn check_groups(&self) {
		for tab in &self.tabs {
			if let Some(id) = tab.group {
				debug_assert_eq!(self.group_of(id).map(|g| g.space), Some(tab.space), "tab {}", tab.id);
			}
		}
		for group in &self.groups {
			let mut tabs = self.tabs.iter().filter(|t| t.space == group.space);
			let member = |t: &Tab| t.group == Some(group.id);
			let has_member = tabs.any(member);
			debug_assert!(has_member, "empty group {}", group.id);
			let split = tabs.skip_while(|t| member(t)).any(member);
			debug_assert!(!split, "split group {}", group.id);
		}
	}
}

/// Restore the same group invariants for live tabs and saved tabs during
/// rebase. Slide later members up to the first, swapping only slots in the
/// same space. Other spaces can be interleaved with this one.
pub(super) fn pack_groups<T, G>(
	tabs: &mut [T],
	groups: &mut Vec<G>,
	member: fn(&mut T) -> (u64, &mut Option<u64>),
	folder: fn(&G) -> (u64, u64),
) {
	let mut spaces = HashMap::new();
	groups.retain(|group| {
		let (id, space) = folder(group);
		if let std::collections::hash_map::Entry::Vacant(entry) = spaces.entry(id) {
			entry.insert(space);
			true
		} else {
			false
		}
	});
	for tab in &mut *tabs {
		let (space, group) = member(tab);
		if group.is_some_and(|id| spaces.get(&id) != Some(&space)) {
			*group = None;
		}
	}
	groups.retain(|group| {
		let (id, space) = folder(group);
		let mut last = None;
		for i in 0..tabs.len() {
			if *member(&mut tabs[i]).1 != Some(id) {
				continue;
			}
			let mut at = i;
			if let Some(previous) = last {
				for j in (previous + 1..i).rev() {
					if member(&mut tabs[j]).0 == space {
						tabs.swap(j, at);
						at = j;
					}
				}
			}
			last = Some(at);
		}
		last.is_some()
	});
}
