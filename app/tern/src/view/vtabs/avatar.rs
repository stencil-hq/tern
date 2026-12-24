//! A session row's mark: the session name's first letter on a neutral
//! disc, the GitHub picture of the user or organization owning the
//! repository its tab works in painted over it once it arrives.
//!
//! The owner comes from what the window already knows of the session's
//! tab ([`Session::session_tab_id`]: the live one, or the one it was left
//! on): this machine's checkouts from the pane-header reader
//! ([`crate::gitinfo::Checkout::github`], read off the UI thread), any
//! host's from a repository a git view already opened there. Nothing is
//! read for the list itself. That reader forgets checkouts out of sight,
//! so a temporarily unknown owner can be reused only for the same pane,
//! host and working directory.
//!
//! Pictures go through the git views' avatar cache
//! ([`crate::view::git::avatar`]), asked of the session's own host, as
//! GitHub's account picture for the owner's login; until one arrives (or
//! offline, or for a host that fetches none) the letter shows.

use std::{cell::RefCell, rc::Rc};

use stencil_git::repos::Place;
use stencil_hash::HashMap;
use stencil_ui::{Document, NodeId, RetainedComponent};

use crate::{
	session::{
		Pane, Session,
		hosts::{self, HostId},
	},
	view::git::avatar::{Images, paint_picture, show_picture},
};

/// Every session's last known owner, kept on the document body.
#[derive(Default)]
struct Owners {
	by_space: HashMap<u64, Owner>,
	images:   Images,
}

struct Owner {
	pane:  u64,
	dir:   Place,
	login: String,
}

/// Only retain a previous lookup while the very same source is waiting for
/// its checkout reader. No pane, a different directory, and a negative
/// answer are all distinct from an expired background cache entry.
pub(super) fn sync<'a>(
	ui: &mut Document,
	s: &Session,
	images: Images,
	focused: impl Fn(u64) -> Option<&'a Pane>,
) {
	let body = ui.body();
	let mut owners = ui.take_state::<Owners>(body).unwrap_or_default();
	owners.images = images;
	owners.by_space.retain(|&id, old| {
		focused(id).is_some_and(|pane| {
			pane.id == old.pane && pane.dir.path == old.dir.root && host(s, pane) == Some(old.dir.host)
		})
	});
	for space in &s.spaces {
		let Some(pane) = focused(space.id) else {
			continue;
		};
		let Some(host) = host(s, pane) else { continue };
		let previous = owners.by_space.get(&space.id);
		let dir = &pane.dir.path;
		let remote;
		let login = if pane.dir.host.is_none() && hosts::on_this_machine(host) && s.git.has_read(dir)
		{
			s.git
				.get(dir)
				.and_then(|checkout| checkout.github.as_deref())
		} else {
			let place;
			let key = if let Some(old) = previous {
				&old.dir
			} else {
				place = Place::new(host, dir.clone());
				&place
			};
			let Some(repo) = s.repos.holding(key) else {
				continue;
			};
			remote = crate::github::repo_from_remotes(&repo.snap.remotes);
			remote.as_ref().map(|repo| repo.owner.as_str())
		};
		let Some(login) = login else {
			owners.by_space.remove(&space.id);
			continue;
		};
		if previous.is_some_and(|old| old.login == login) {
			continue;
		}
		if !s.ephemeral() {
			s.repos.avatar(host, &picture_email(login), None);
		}
		owners.by_space.insert(space.id, Owner {
			pane:  pane.id,
			dir:   Place::new(host, dir.clone()),
			login: login.to_owned(),
		});
	}
	ui.set_state(body, owners);
}

/// Mounts session `space`'s mark, named `name`, under `parent` (`.ws-av`
/// `.tn-session-av`; `.has-img` once its picture shows).
pub(super) fn mount(ui: &mut Document, parent: NodeId, space: u64, name: &str) -> NodeId {
	let props = props(ui, space, name);
	ui.mount_component::<SessionAvatar>(parent, props)
}

/// Brings session `space`'s mark at `root` up to date.
pub(super) fn patch(ui: &mut Document, root: NodeId, space: u64, name: &str) {
	let props = props(ui, space, name);
	ui.patch_component::<SessionAvatar>(root, props);
}

fn props(ui: &Document, space: u64, name: &str) -> SessionAvatar {
	let owners = ui.state::<Owners>(ui.body());
	SessionAvatar {
		initial: initial(name),
		owner:   owners
			.and_then(|owners| owners.by_space.get(&space))
			.map(|owner| owner.login.clone()),
		images:  owners
			.map(|owners| Rc::clone(&owners.images))
			.unwrap_or_default(),
	}
}

/// A nested SSH shell's directory belongs to its reported host, not
/// necessarily the one on which Tern started the pane.
fn host(s: &Session, pane: &Pane) -> Option<HostId> {
	if pane.is_carly() || pane.dir.path.as_os_str().is_empty() {
		return None;
	}
	let Some(name) = pane.dir.host.as_deref() else {
		return Some(hosts::host_of(pane.id));
	};
	let attached = s.hosts();
	attached
		.iter()
		.find(|host| hosts::names_machine_of(attached, host.id, name))
		.map(|host| host.id)
}

/// The address GitHub `login`'s account picture is fetched by
/// (`login@users.noreply.github.com`, as the GitHub views ask it).
fn picture_email(login: &str) -> String {
	format!("{login}@users.noreply.github.com")
}

/// The first letter or digit of session name `name`, uppercase; its first
/// other character without one, `?` when blank.
fn initial(name: &str) -> String {
	let name = name.trim();
	name
		.chars()
		.find(|c| c.is_alphanumeric())
		.or_else(|| name.chars().next())
		.map_or_else(|| String::from("?"), |c| c.to_uppercase().collect())
}

/// A session's mark (props).
#[derive(Clone)]
struct SessionAvatar {
	/// The session name's first letter ([`initial`]).
	initial: String,
	/// The owner's login, when known.
	owner:   Option<String>,
	/// The uploaded pictures.
	images:  Images,
}

/// A mounted [`SessionAvatar`]: the picture it paints.
struct SessionAvatarState {
	/// The owner's picture key (empty without one), read by the painter.
	key:    Rc<RefCell<String>>,
	/// The pictures the painter reads.
	images: Images,
}

impl SessionAvatar {
	fn kit(&self) -> stencil_kit::Avatar {
		let mark = stencil_kit::Avatar::new(self.initial.as_str())
			.kind(stencil_kit::AvatarKind::Workspace)
			.class("tn-session-av");
		match &self.owner {
			Some(login) => mark.title(login.as_str()),
			None => mark,
		}
	}

	fn key(&self) -> String {
		self
			.owner
			.as_deref()
			.map(|login| picture_email(login).to_lowercase())
			.unwrap_or_default()
	}
}

impl RetainedComponent for SessionAvatar {
	type Action = std::convert::Infallible;
	type Props<'a> = Self;
	type State = SessionAvatarState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self) -> (NodeId, SessionAvatarState) {
		let root = doc.mount_component::<stencil_kit::Avatar>(parent, props.kit());
		let key = Rc::new(RefCell::new(props.key()));
		paint_picture(doc, root, Rc::clone(&props.images), Rc::clone(&key));
		(root, SessionAvatarState { key, images: props.images })
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut SessionAvatarState, props: Self) {
		let key = props.key();
		if *state.key.borrow() != key {
			*state.key.borrow_mut() = key;
		}
		if !Rc::ptr_eq(&state.images, &props.images) {
			paint_picture(doc, root, Rc::clone(&props.images), Rc::clone(&state.key));
			state.images = Rc::clone(&props.images);
		}
		doc.patch_component::<stencil_kit::Avatar>(root, props.kit());
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut SessionAvatarState) {
		show_picture(doc, root, &state.images, state.key.borrow().as_str());
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[cfg(native)]
	#[test]
	fn an_unknown_checkout_only_keeps_the_avatar_for_the_same_pane_and_directory() {
		use crate::{
			settings::{Settings, TabOrientation},
			view::Tern,
		};
		// Exercise the visible empty row, not a session that closes with
		// its final tab and plays the window's power-off transition.
		let settings = Settings {
			tabs: TabOrientation::Sessions,
			close_empty_sessions: false,
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, "/tmp".into(), true));
		let space = app.session.space;
		app.session.rename_space(space, "Project".into());
		let pane = app.session.focus_id().unwrap();
		let other = app.session.new_space(Some("Other".into()));
		app.session.switch_space(space);
		app.render();

		// Simulate the checkout reader evicting a previously read directory.
		let seed = |app: &mut Tern| {
			let body = app.ui.body();
			let old = Owner { pane, dir: Place::local("/tmp".into()), login: "original".into() };
			app.ui
				.state_mut::<Owners>(body)
				.unwrap()
				.by_space
				.insert(space, old);
		};
		let picture = |app: &Tern| {
			app.ui
				.query_all(".tn-session-row.on .tn-session-av")
				.unwrap()[0]
		};
		let title = |app: &Tern| {
			app.ui
				.attr(picture(app), "title")
				.and_then(|v| v.text())
				.map(|v| v.into_owned())
		};
		seed(&mut app);
		app.render();
		assert_eq!(title(&app).as_deref(), Some("original"));
		app.session.pane_mut(pane).unwrap().dir.path = "/tmp/elsewhere".into();
		app.render();
		assert!(title(&app).is_none());

		app.session.pane_mut(pane).unwrap().dir.path = "/tmp".into();
		seed(&mut app);
		app.session.new_tab_in("/tmp".into());
		app.render();
		assert!(title(&app).is_none(), "another pane at the same path");
		app.session.close_focused();
		seed(&mut app);
		let tab = app.session.tab().unwrap().id;
		assert!(app.session.move_tab_to_space(tab, other));
		app.render();
		assert_eq!(app.session.space, space);
		assert!(app.session.tab().is_none());
		assert!(title(&app).is_none());
		assert_eq!(app.ui.text_content(picture(&app)), "P");
	}

	#[test]
	fn the_letter_is_the_names_first_letter_and_never_blank() {
		assert_eq!(initial("drifting cedar"), "D");
		assert_eq!(initial("  #42 release"), "4");
		assert_eq!(initial("ölçüm"), "Ö");
		assert_eq!(initial("🚀"), "🚀");
		assert_eq!(initial("   "), "?");
	}
}
