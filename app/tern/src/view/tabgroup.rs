//! A keyed tab group/folder header button, shared by the tab strip
//! ([`super::tabbar`], including Rail) and the vertical tab list
//! ([`super::vtabs`]).

use std::borrow::Borrow;

use stencil_ui::{Document, Event, EventKind, Key, NodeId, PointerButton, Tag, ui};
use tern_icons::Icon;

use super::{
	menus, tabdrag,
	tabdrag::List,
	touch::{self, Haptic},
};
use crate::session::TabColor;

/// Inputs compared across patches for a mounted group header.
#[derive(Default, PartialEq, Eq)]
struct State {
	group:      u64,
	color:      Option<TabColor>,
	count:      usize,
	collapsed:  bool,
	has_active: bool,
	bar:        bool,
	locale:     u64,
	name:       String,
}

fn remember<T: PartialEq + ToOwned + ?Sized>(stored: &mut T::Owned, value: &T) -> bool {
	let old: &T = (*stored).borrow();
	if old == value {
		return false;
	}
	value.clone_into(stored);
	true
}

/// The tab group id mounted on `root`, if `root` is a group header.
pub(super) fn id(doc: &Document, root: NodeId) -> Option<u64> {
	doc.state::<State>(root).map(|s| s.group)
}

enum Action {
	Toggle(u64),
	Rename(u64, NodeId),
	AddTab(u64),
}

/// Handles group header actions emitted inside `owner`.
pub(super) fn listen(doc: &mut Document, owner: NodeId) {
	doc.on_action::<Action>(owner, |doc, action| {
		match *action {
			Action::Toggle(group) => super::defer(doc, move |app| {
				app.session.toggle_group_collapsed(group);
				app.render();
			}),
			Action::Rename(group, anchor) => super::defer(doc, move |app| {
				menus::rename_group(app, group, anchor);
			}),
			Action::AddTab(group) => super::defer(doc, move |app| {
				app.session.new_tab_in_group(group);
				app.render();
			}),
		}
		true
	});
}

fn open_menu(doc: &mut Document, ev: &mut Event, group: u64, root: NodeId) {
	ev.prevent();
	ev.stop();
	let (x, y) = (ev.x, ev.y);
	super::defer(doc, move |app| {
		touch::haptic(app, Haptic::Medium);
		menus::group_menu(app, group, root, x, y);
		app.render();
	});
}

/// Mounts a group header button for `group` inside `parent`.
pub(super) fn mount(doc: &mut Document, parent: NodeId, group: u64, list: List) -> NodeId {
	let root = doc.create(Tag::Button);
	doc.append(parent, root);
	doc.set_state(root, State { group, ..State::default() });
	doc.on_event(root, EventKind::KeyDown, move |doc, ev| {
		let m = ev.mods;
		if matches!(ev.key, Some(Key::Enter | Key::Space)) && !(m.primary || m.secondary || m.alt) {
			ev.prevent();
			ev.stop();
			doc.emit(root, Action::Toggle(group));
		}
	});
	doc.on_event(root, EventKind::PointerDown, move |doc, ev| {
		let secondary =
			ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary);
		if secondary {
			open_menu(doc, ev, group, root);
			return;
		}
		if ev.button == PointerButton::Primary && !doc.direct(ev.pointer) {
			let event = ev.clone();
			super::defer(doc, move |app| tabdrag::arm_group(app, list, group, &event));
		}
	});
	// Only the chevron folds the group. The first click of a rename must
	// leave the member buttons mounted and in place.
	doc.on_event(root, EventKind::Click, move |doc, ev| {
		if ev.clicks == 2 && !(ev.mods.shift || ev.mods.primary || ev.mods.secondary || ev.mods.alt) {
			doc.emit(root, Action::Rename(group, root));
		}
	});
	root
}

/// Projection for a mounted group header.
pub(super) struct Props<'a> {
	/// Group id.
	pub group:      u64,
	/// Group name (empty displays fallback label).
	pub name:       &'a str,
	/// Optional color label.
	pub color:      Option<TabColor>,
	/// Total number of tabs in this group.
	pub count:      usize,
	/// Whether the group is collapsed.
	pub collapsed:  bool,
	/// Whether the active tab is inside this group.
	pub has_active: bool,
	/// Mounted in the tab bar (`true`) vs vertical sidebar (`false`).
	pub bar:        bool,
}

/// Updates a mounted group header, returning whether its projection changed.
pub(super) fn patch(doc: &mut Document, root: NodeId, row: Props<'_>) -> bool {
	let locale = stencil_i18n::revision();
	let last = doc.state_mut::<State>(root).expect("mounted tab group");
	let mut changed = last.group != row.group
		|| last.color != row.color
		|| last.count != row.count
		|| last.collapsed != row.collapsed
		|| last.has_active != row.has_active
		|| last.bar != row.bar
		|| last.locale != locale;
	changed |= remember(&mut last.name, row.name);
	if !changed {
		return false;
	}
	last.group = row.group;
	last.color = row.color;
	last.count = row.count;
	last.collapsed = row.collapsed;
	last.has_active = row.has_active;
	last.bar = row.bar;
	last.locale = locale;

	let group = row.group;
	let fallback = stencil_i18n::tr!("core.menus.group_default");
	let label = if row.name.trim().is_empty() {
		fallback.as_ref()
	} else {
		row.name
	};
	let spoken = format!("{label}, {}", row.count);
	let add_label = stencil_i18n::tr!("core.menus.new_tab_in_group");
	let toggle_label = if row.collapsed {
		stencil_i18n::tr!("core.menus.expand_group")
	} else {
		stencil_i18n::tr!("core.menus.collapse_group")
	};
	ui!(patch doc, root =>
		<button class="tn-tg" class:bar={row.bar} class:collapsed={row.collapsed}
			class:has-active={row.has_active} data-tc={row.color.map(TabColor::key)}
			aria-expanded={if row.collapsed { "false" } else { "true" }}
			aria-label={spoken}>
			<button class="tn-tg-chev" tabindex="-1" aria-label={toggle_label}
				on:pointerdown={|_, ev| {
					if ev.button == PointerButton::Primary && !(cfg!(target_os = "macos") && ev.mods.secondary) {
						ev.stop();
					}
				}}
				on:click={move |doc, ev| { ev.stop(); doc.emit(root, Action::Toggle(group)); }}>
				<i:chev/>
			</button>
			<span class="tn-tg-ico" aria-hidden="true">
				if row.collapsed { <i:folder/> } else { <i:folder-open/> }
			</span>
			<span class="tn-tg-name">{label}</span>
			<span class="tn-tg-n">{row.count.to_string()}</span>
			<button class="tn-tg-add" tabindex="-1" title={add_label.clone()}
				aria-label={add_label}
				on:pointerdown={|_, ev| ev.stop()}
				on:click={move |doc, ev| { ev.stop(); doc.emit(root, Action::AddTab(group)); }}>
				<i:plus/>
			</button>
		</button>
	);
	true
}
