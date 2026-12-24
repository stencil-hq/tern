//! Sessions are destinations here, not expandable tab groups. The normal
//! tab bar continues to own tab selection and shortcuts.

use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_textbuf::fuzzy::fuzzy;
use stencil_ui::{Document, EventKind, Key, NodeId, PointerButton, ui};
use tern_icons::Icon;

use super::{Group, SpaceKey, attach_session, avatar};
use crate::{
	session::{Pane, Session},
	view::{Tern, commands::Command, deck::Mark, defer, menus, stage},
};

pub(super) struct Summary {
	mark:   Option<Mark>,
	branch: Option<String>,
}

#[derive(Default)]
struct Activity<'a> {
	total:   usize,
	focused: Option<&'a Pane>,
	mark:    Option<Mark>,
}

/// Pane ids are not vector indices. Index them once, then walk each tab's
/// blocks and each parked deck once, including panes outside the split tree.
fn activity(s: &Session) -> HashMap<u64, Activity<'_>> {
	let panes: HashMap<_, _> = s.panes.iter().map(|p| (p.id, p)).collect();
	let mut by_space = HashMap::default();
	let fold = |row: &mut Activity<'_>, id: u64| {
		if let Some(mark) = panes
			.get(&id)
			.and_then(|p| Mark::of(p))
			.filter(|m| *m != Mark::Done)
		{
			row.mark = Some(row.mark.map_or(mark, |old| old.min(mark)));
		}
	};
	for tab in &s.tabs {
		let row: &mut Activity<'_> = by_space.entry(tab.space).or_default();
		if row.total == 0 || s.session_tab_id(tab.space) == Some(tab.id) {
			row.focused = panes.get(&tab.focus).copied();
		}
		row.total += 1;
		tab.root.for_each_leaf(&mut |id| fold(row, id));
		for id in tab
			.pips
			.iter()
			.map(|p| p.pane)
			.chain(tab.plane_panes())
			.chain(tab.glimpse.map(|g| g.pane))
		{
			fold(row, id);
		}
	}
	for space in &s.spaces {
		if !space.park.is_empty() {
			let row = by_space.entry(space.id).or_default();
			for id in space.park.cards() {
				fold(row, id);
			}
		}
	}
	by_space
}

pub(super) fn groups(app: &mut Tern, input: NodeId) -> Vec<Group> {
	let s = &app.session;
	let mut activity = activity(s);
	avatar::sync(&mut app.ui, s, app.git.avatars.images(), |id| activity.get(&id)?.focused);
	let query = app.ui.input_value(input).trim();
	s.listed_spaces()
		.into_iter()
		.filter(|sp| query.is_empty() || fuzzy(query, &sp.name).is_some())
		.map(|sp| {
			let Activity { total, focused, mark } = activity.remove(&sp.id).unwrap_or_default();
			let branch = focused
				.and_then(|pane| s.pane_git(pane))
				.and_then(|git| git.branch.clone());
			Group {
				space: sp.id,
				name: sp.name.clone(),
				current: sp.id == s.space,
				rows: Vec::new(),
				total,
				folded: false,
				summary: Some(Summary { mark, branch }),
			}
		})
		.collect()
}

pub(super) fn select(app: &mut Tern, space: u64) {
	// Re-selecting the current session must not restore its old tab.
	if space != app.session.space {
		app.session.switch_space(space);
	}
	app.render();
	stage::focus_grid(app);
}

pub(super) fn mount(ui: &mut Document, parent: NodeId, space: u64) -> NodeId {
	// The keyed list owns identity. A retained template on the list itself
	// would hand every session the same button.
	let root = ui.create(stencil_ui::Tag::Button);
	ui.append(parent, root);
	ui.add_class(root, "tn-session-row");
	ui.set_state(root, SpaceKey(space));
	attach_session(ui, root, space);
	ui.on_event(root, EventKind::KeyDown, move |doc, ev| {
		let m = ev.mods;
		if matches!(ev.key, Some(Key::Enter | Key::Space)) && !(m.primary || m.secondary || m.alt) {
			ev.prevent();
			ev.stop();
			defer(doc, move |app| select(app, space));
		}
	});
	ui.on_event(root, EventKind::Click, move |doc, ev| {
		if ev.button != PointerButton::Primary {
			return;
		}
		let rename = ev.clicks == 2;
		defer(doc, move |app| {
			if rename {
				menus::rename_session(app, space, root);
			} else {
				select(app, space);
			}
		});
	});
	root
}

pub(super) fn patch(ui: &mut Document, root: NodeId, group: &Group, summary: &Summary) {
	let count = tr!("core.palette.tabs_count", count = group.total);
	let mut label = format!("{}, {count}", group.name);
	if let Some(branch) = &summary.branch {
		label.push_str(", ");
		label.push_str(branch);
	}
	if let Some(mark) = summary.mark {
		label.push_str(", ");
		label.push_str(&mark.label());
	}
	let working = summary.mark == Some(Mark::Working);
	let mut picture = None;
	ui!(patch ui, root =>
		<button class:on={group.current} class:busy={working} class:attention={summary.mark.is_some() && !working}
			aria-label={label} aria-current={group.current.then_some("page")}>
			<span ref={&mut picture} class="tn-session-picture" aria-hidden="true"/>
			<span class="tn-session-status" aria-hidden="true"/>
			<span class="tn-session-name">{group.name.as_str()}</span>
			<span class="tn-session-count">{group.total.to_string()}</span>
			if let Some(branch) = &summary.branch {
				<span class="tn-session-branch"><i:branch/><span>{branch.as_str()}</span></span>
			}
		</button>
	);
	let slot = picture.expect("session picture slot");
	if let Some(&disc) = ui.children(slot).first() {
		avatar::patch(ui, disc, group.space, &group.name);
	} else {
		avatar::mount(ui, slot, group.space, &group.name);
	}
}

/// Use the same feature gates and command handlers as the palette. In
/// particular, checking for a build never restarts a running terminal.
pub(super) fn tools(app: &mut Tern, visible: bool) {
	let root = app.vtabs.tools;
	let limits = visible && crate::view::widgets::limits_available();
	let pulls = visible && Command::ListPullRequests.available(app);
	let updates = visible && Command::CheckForUpdates.available(app);
	let usage = tr!("widgets.editor_groups.usage");
	ui!(patch &mut app.ui, root =>
		<div hidden={!(limits || pulls || updates)}>
			if visible {
				if limits {
					<button class="icon-btn tn-session-usage" title={usage.as_ref()} aria-label={usage.as_ref()}
						aria-haspopup="dialog" on:click={|doc, ev| {
							let anchor = ev.current;
							defer(doc, move |app| crate::view::widgets::show_limits(app, anchor));
						}}><i:gauge/></button>
				}
				if pulls {
					<button class="icon-btn tn-session-pulls" title={Command::ListPullRequests.title()}
						aria-label={tr!("core.commands.list_pull_requests")}
						on:click={|doc, _| defer(doc, |app| Command::ListPullRequests.run(app))}><i:pull-request/></button>
				}
				if updates {
					<button class="icon-btn tn-session-update" title={Command::CheckForUpdates.title()}
						aria-label={tr!("core.commands.check_for_updates")}
						on:click={|doc, _| defer(doc, |app| Command::CheckForUpdates.run(app))}><i:refresh/></button>
				}
			}
		</div>
	);
}

#[cfg(native)]
pub(super) fn add(app: &mut Tern, anchor: NodeId) {
	use stencil_kit::MenuItem;
	let items = vec![
		MenuItem::new(Command::NewSession.title())
			.lead(Icon::Plus)
			.on_click(|doc| defer(doc, |app| Command::NewSession.run(app))),
		MenuItem::new(tr!("core.vtabs.new_session_in_folder"))
			.lead(Icon::Folder)
			.on_click(|doc| defer(doc, pick_folder)),
	];
	menus::toggle_below(app, anchor, items);
}

#[cfg(wasm)]
pub(super) fn add(app: &mut Tern, _: NodeId) {
	Command::NewSession.run(app);
}

#[cfg(native)]
fn pick_folder(app: &mut Tern) {
	use stencil_window::system::{DialogResult, OpenDialog, Pick};
	let dialog = OpenDialog {
		title: Some(tr!("core.vtabs.new_session_in_folder").into_owned()),
		pick: Pick::Directories,
		..OpenDialog::default()
	};
	app.system
		.open_dialog_then(dialog, |app: &mut Tern, result| {
			if let DialogResult::Open { files, .. } = result
				&& let Some(path) = files.into_iter().next()
			{
				let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
				app.session.new_space_in(name, Some(path));
				app.render();
				stage::focus_grid(app);
			}
		});
}

#[cfg(all(test, native))]
mod tests {
	use super::*;
	use crate::{layout::Axis, session::Alert, settings::Settings};

	#[test]
	fn activity_tracks_split_floating_and_parked_panes_without_changing_tab_counts() {
		let mut s = Session::new(Settings::default(), "/tmp".into(), true);
		let home = s.space;
		let first = s.focus_id().unwrap();
		s.split(Axis::Row);
		let second = s.focus_id().unwrap();
		s.pane_mut(first).unwrap().signals.alert = Some(Alert::Failed);
		s.pane_mut(second).unwrap().signals.alert = Some(Alert::Waiting);
		assert_eq!(activity(&s)[&home].mark, Some(Mark::Waiting));
		assert!(s.float(second, Some(first), None));
		assert_eq!(activity(&s)[&home].mark, Some(Mark::Waiting));
		s.new_tab();
		let parked = s.focus_id().unwrap();
		assert!(s.park_pane(parked));
		s.pane_mut(parked).unwrap().signals.alert = Some(Alert::Waiting);
		s.pane_mut(second).unwrap().signals.alert = None;
		let away = s.new_space(Some("Other".into()));
		let snapshot = activity(&s);
		assert_eq!(snapshot[&home].total, 1);
		assert_eq!(snapshot[&home].mark, Some(Mark::Waiting));
		assert_eq!(snapshot[&away].mark, None);
		s.pane_mut(parked).unwrap().signals.alert = None;
		assert_eq!(activity(&s)[&home].mark, Some(Mark::Failed));
	}
}
