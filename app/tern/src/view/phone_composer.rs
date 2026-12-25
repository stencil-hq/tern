//! What a phone's composer has no room for in its one row: the sheet behind
//! its +.
//!
//! It lists what can be attached ([`super::attach`]), the branch with its
//! changes, its pull request and the folder, then the session's thinking
//! level and everything else the program puts in its composer bar
//! ([`tern_surface::View::composer_menu`]).

use stencil_i18n::tr;
use stencil_ui::{Document, NodeId};
use tern_icons::Icon;
use tern_surface::{
	Checkout,
	view::{ComposerAct, ComposerMenu, ComposerRow, EffortRow},
};

use super::{
	Tern, attach,
	commands::Command,
	phone_sheet::{self, Detent, Row, Spec},
	picker, softkeys, surface,
	touch::{self, Haptic},
};
use crate::{gitinfo, pulls::Pull};

/// Where the session works.
struct Repo {
	/// The checkout, and what changed in it.
	git:    Option<(Checkout, String)>,
	/// The branch as the program tells it.
	told:   Option<ComposerRow>,
	pull:   Option<Pull>,
	/// Its name and path.
	folder: Option<(String, String)>,
}

/// The + of pane `pane`'s composer: its sheet rises. A tmux pane mirror's
/// ([`super::tmux`]) lists its program's items alone, as its bar shows none
/// of Tern's chips.
pub fn open(app: &mut Tern, pane: u64) {
	let host = app.session.mirror_host(pane).unwrap_or(pane);
	if app.session.focus_id() != Some(host) {
		app.session.focus(host);
	}
	if app.session.pane(host).is_none() {
		return;
	}
	let offers = surface::offers(&app.session, pane);
	let mut menu = app
		.session
		.term_or_mirror_mut(pane)
		.and_then(|term| app.stage.surfaces(pane)?.composer_menu(term))
		.unwrap_or_default();
	// The sheet's own taps let go of the keys.
	let typing = softkeys::may_focus(app);
	let tags = app.session.chat_tags(pane);
	let without = menu.without;
	let repo = Repo {
		git:    app
			.session
			.git_of(pane)
			.filter(|_| !without.git)
			.map(|git| (gitinfo::chip(git), gitinfo::marks(git))),
		told:   menu.git.take(),
		pull:   tags.pull.filter(|_| !without.pull),
		folder: app
			.session
			.pane(pane)
			.filter(|_| offers.place && !without.place)
			.map(|p| {
				let place = app.session.place(p);
				(place.label, place.path)
			}),
	};
	touch::haptic(app, Haptic::Light);
	let spec = Spec::new(menu.title.clone())
		.class("ps-composer")
		.at(Detent::Medium);
	phone_sheet::open(app, spec, move |app, parts| {
		if offers.attach {
			attach_rows(&mut app.ui, parts.page, pane, typing);
		}
		repo_rows(app, parts.page, pane, repo);
		session_rows(&mut app.ui, parts.page, pane, &tags.profile, menu);
	});
}

/// Closes the sheet and runs `f`.
fn then(doc: &mut Document, f: impl FnOnce(&mut Tern) + 'static) {
	super::defer(doc, move |app| {
		phone_sheet::close(app);
		f(app);
	});
}

/// Photo Library, Take Photo, Choose Files; `typing`, whether the prompt has
/// the keys again after the picker.
fn attach_rows(ui: &mut Document, page: NodeId, pane: u64, typing: bool) {
	let group = phone_sheet::group(ui, page, &tr!("stage.attach.attach_files"));
	for (label, icon, source) in attach::sources() {
		Row::new(label)
			.icon(icon)
			.key("attach")
			.on_click(move |doc| then(doc, move |app| attach::pick(app, pane, source, typing)))
			.mount(ui, group);
	}
}

/// The branch with its changes (a tap opens Git), its pull request and the
/// folder (a tap moves the session).
fn repo_rows(app: &mut Tern, page: NodeId, pane: u64, repo: Repo) {
	if repo.git.is_none() && repo.told.is_none() && repo.pull.is_none() && repo.folder.is_none() {
		return;
	}
	let git_ok = Command::NewGitBlock.available(app);
	let ui = &mut app.ui;
	let group = phone_sheet::group(ui, page, &tr!("git.pages.branch"));
	if let Some((git, changes)) = &repo.git {
		let (icon, name) = match (&git.branch, &git.commit) {
			(Some(branch), _) => (Icon::Branch, branch.clone()),
			(None, Some(commit)) => (Icon::Commit, commit.chars().take(7).collect()),
			(None, None) => (Icon::Commit, String::from("HEAD")),
		};
		Row::new(name)
			.icon(icon)
			.value(changes.as_str())
			.title(git.describe())
			.disabled(!git_ok)
			.key("git")
			.on_click(|doc| then(doc, |app| Command::NewGitBlock.run(app)))
			.mount(ui, group);
	} else if let Some(told) = repo.told {
		item_row(told, pane, "git").mount(ui, group);
	}
	if let Some(Pull { number, url, title, .. }) = repo.pull {
		Row::new(format!("#{number} {title}"))
			.icon(Icon::Merge)
			.key("pull")
			.on_click(move |doc| {
				let url = url.clone();
				then(doc, move |app| {
					super::open_url(app, pane, &url, stencil_ui::Modifiers::default());
				});
			})
			.mount(ui, group);
	}
	if let Some((label, path)) = repo.folder {
		Row::new(label)
			.icon(Icon::Folder)
			.title(path)
			.key("folder")
			.on_click(|doc| {
				then(doc, |app| picker::open_browse(app, picker::Browse::MoveSession));
			})
			.mount(ui, group);
	}
}

/// The thinking level, then the program's own: the context, facts, modes and
/// spending of its composer bar.
fn session_rows(ui: &mut Document, page: NodeId, pane: u64, profile: &str, menu: ComposerMenu) {
	if menu.effort.is_none() && menu.rows.is_empty() && profile.is_empty() {
		return;
	}
	let group = phone_sheet::group(ui, page, &tr!("phone.switch.session"));
	if let Some(effort) = menu.effort {
		effort_row(ui, group, pane, effort);
	}
	for item in menu.rows {
		item_row(item, pane, "fact").mount(ui, group);
	}
	if !profile.is_empty() {
		Row::new(profile)
			.icon(Icon::PiMark)
			.key("profile")
			.mount(ui, group);
	}
}

/// One of the composer bar's items; a tap runs its action.
fn item_row(item: ComposerRow, pane: u64, key: &'static str) -> Row {
	let mut row = Row::new(item.label).title(item.title).key(key);
	if let Some(icon) = item.icon {
		row = row.icon(icon);
	}
	if !item.value.is_empty() {
		row = row.value(item.value);
	}
	if let Some(act) = item.act {
		row = row.on_click(move |doc| run(doc, pane, act.clone()));
	}
	row
}

/// The thinking level: a tap offers the others, or takes the next one when
/// the program only steps through them.
fn effort_row(ui: &mut Document, group: NodeId, pane: u64, effort: EffortRow) {
	let EffortRow { label, level, levels, step, .. } = effort;
	let row = Row::new(label.clone())
		.icon(Icon::Brain)
		.value(level.clone())
		.key("effort");
	let row = if levels.is_empty() {
		match step {
			Some(step) => row.on_click(move |doc| run(doc, pane, step.clone())),
			None => row,
		}
	} else {
		row.chevron().on_click(move |doc| {
			let (label, level, levels) = (label.clone(), level.clone(), levels.clone());
			super::defer(doc, move |app| {
				phone_sheet::push(app, label.clone(), move |app, page| {
					let group = phone_sheet::group(&mut app.ui, page, &label);
					for (name, act) in levels {
						let mut row = Row::new(name.clone()).key("level");
						if name == level {
							row = row.value("✓");
						}
						row.on_click(move |doc| run(doc, pane, act.clone()))
							.mount(&mut app.ui, group);
					}
				});
			});
		})
	};
	row.mount(ui, group);
}

/// Closes the sheet and runs an action of pane (or tmux pane mirror) `pane`'s
/// composer; asleep, the pane wakes with it
/// ([`surface::Ask::WakeWithAction`]).
fn run(doc: &mut Document, pane: u64, act: ComposerAct) {
	then(doc, move |app| {
		let Tern { session, stage, .. } = &mut *app;
		if let Some(term) = session.term_or_mirror_mut(pane)
			&& stage
				.surfaces_only_mut(pane)
				.is_some_and(|views| views.run_composer_row(term, &act))
		{
			app.render();
		}
	});
}
