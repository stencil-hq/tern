//! Links to files that are not there.
//!
//! A clicked link's file is looked at first ([`follow`]): on this machine's
//! disk, else through its host's file hub. One that is there opens; one that
//! could not be looked at opens too, as a file that must exist, so its block
//! says what is wrong. One that is not there never opens as a new, empty
//! file: the hub looks for it ([`Files::locate`]) and the palette lists what
//! it found ([`Scope::Missing`]), nothing opening by itself. A deleted file's
//! last version shows in a git block, which is read-only.
//!
//! [`Files::locate`]: crate::files::client::Files::locate
//! [`Scope::Missing`]: super::palette::Scope::Missing

use std::path::PathBuf;

use stencil_git::{
	model::{DiffRequest, Scope, Whitespace},
	repo::OpenMode,
	repos::Place,
};
use stencil_i18n::tr;

use super::{
	Tern,
	file::{self, FileRef, Open, Where},
	palette,
};
use crate::files::wire::{EntryKind, Error, Located};

/// The missing file last looked for, and what was found.
#[derive(Default)]
pub struct Lost {
	/// The look under way ([`crate::files::client::Files::locate`]).
	ticket:           Option<u64>,
	/// The link followed.
	pub(super) link:  Option<Link>,
	/// What was found.
	pub(super) found: Located,
	/// Why nothing could be looked for.
	pub(super) error: Option<String>,
	/// A last version to show once its repository is open.
	opening:          Option<(Place, DiffRequest)>,
	/// The git block and path a last version opens in, and the line and column
	/// (0-based) its link named.
	landing:          Option<(u64, String, u32, u32)>,
}

/// A file link followed from a pane.
#[derive(Clone)]
pub struct Link {
	/// The file it leads to.
	pub file:    FileRef,
	/// Its path as written.
	pub written: String,
	/// Line (1-based).
	pub line:    Option<u32>,
	/// Column (1-based).
	pub col:     Option<u32>,
}

impl Lost {
	/// Whether the look for the file is still under way.
	pub(super) const fn searching(&self) -> bool {
		self.ticket.is_some()
	}
}

/// Follows `link`, clicked in pane `pane`: opens its file placed as `how`
/// (`routes`: the plugins' `tern.route.open` handlers decide first), shows a
/// folder in the Files pane, or looks for a file that is not there.
pub(super) fn follow(app: &mut Tern, pane: u64, link: Link, how: Where, routes: bool) {
	#[cfg(native)]
	if crate::session::hosts::on_this_machine(link.file.host) {
		let kind = match std::fs::metadata(&link.file.path) {
			Ok(meta) if meta.is_dir() => Ok(EntryKind::Dir),
			Ok(_) => Ok(EntryKind::File),
			Err(error) => Err(Error::of_stat(error)),
		};
		go(app, pane, link, how, routes, kind);
		return;
	}
	let file = link.file.clone();
	file::stat(app, &file, move |app, stat| {
		go(app, pane, link, how, routes, stat.map(|s| s.kind));
	});
}

/// Follows `link` now that its file was looked at.
fn go(
	app: &mut Tern,
	pane: u64,
	link: Link,
	how: Where,
	routes: bool,
	kind: Result<EntryKind, Error>,
) {
	if kind == Err(Error::NotFound) {
		look(app, pane, link);
		return;
	}
	app.session.focus(pane);
	// A plugin may handle the open without rendering the focus change.
	app.edited();
	if kind == Ok(EntryKind::Dir) {
		super::files::open_dir(app, &link.file);
		return;
	}
	let open = Open { file: link.file, line: link.line, col: link.col, how };
	file::open_link(app, open, routes, kind.is_err());
}

/// Looks for the missing file of `link`, listing what turns up in the
/// palette; a host too old to look only hears that the file is not there.
fn look(app: &mut Tern, pane: u64, link: Link) {
	let dir = file::pane_dir(app, pane).to_path_buf();
	stop(app);
	let FileRef { host, path } = &link.file;
	let Some(ticket) = file::locate(app, *host, &dir, path, link.written.clone()) else {
		app.session.out.toast(crate::session::Toast {
			level: stencil_kit::ToastLevel::Error,
			text:  tr!("core.view.file_not_found").into_owned(),
			sub:   link.file.path.display().to_string(),
			pane:  Some(pane),
		});
		app.render();
		return;
	};
	palette::open(app);
	app.lost = Lost { ticket: Some(ticket), link: Some(link), ..Lost::default() };
	palette::set_scope(app, palette::Scope::Missing);
}

/// Ends the look under way (the palette closed, another link was followed).
pub(super) fn stop(app: &mut Tern) {
	if let Some(ticket) = app.lost.ticket.take() {
		file::end_locate(app, ticket);
	}
}

/// Takes what look `ticket` found, or why it failed; false for another's.
pub(super) fn answer(app: &mut Tern, ticket: u64, found: Result<Located, &Error>) -> bool {
	if app.lost.ticket != Some(ticket) {
		return false;
	}
	app.lost.ticket = None;
	match found {
		Ok(found) => app.lost.found = found,
		Err(error) => app.lost.error = Some(error.to_string()),
	}
	palette::missing_changed(app);
	true
}

/// Shows the deleted file's last version in a git block over the tab, whole
/// and read-only.
pub(super) fn open_last_version(app: &mut Tern) {
	let (Some(last), Some(link)) = (app.lost.found.deleted.clone(), &app.lost.link) else {
		return;
	};
	let at = link
		.line
		.map(|line| (line.max(1) - 1, link.col.unwrap_or(1).max(1) - 1));
	let place = Place::new(link.file.host, PathBuf::from(last.root));
	let place = match super::git::block_root(app, &place) {
		Ok(place) => place,
		Err(why) => {
			app.session.out.toast(crate::session::Toast {
				level: stencil_kit::ToastLevel::Error,
				text:  super::git::cannot_open().into_owned(),
				sub:   why,
				pane:  None,
			});
			app.render();
			return;
		},
	};
	let git = app.session.new_git(place.clone(), Where::Glimpse);
	app.session.focus(git);
	app.lost.landing = at.map(|(line, col)| (git, last.path.clone(), line, col));
	app.lost.opening = Some((place, DiffRequest {
		path:       last.path,
		old_path:   None,
		scope:      Scope::Commit(last.rev),
		whitespace: Whitespace::default(),
	}));
	app.render();
	poll(app);
}

/// The line and column the last version `path`, just shown in git block `id`,
/// opens at; told once.
pub(super) fn landing(app: &mut Tern, id: u64, path: &str) -> Option<(u32, u32)> {
	let (.., line, col) = app
		.lost
		.landing
		.take_if(|(block, last, ..)| *block == id && last == path)?;
	Some((line, col))
}

/// Shows the last version waiting for its repository, once that is open.
pub fn poll(app: &mut Tern) {
	let open = app
		.lost
		.opening
		.as_ref()
		.is_some_and(|(place, _)| app.session.repos.get(place).is_some());
	let Some((place, request)) = app.lost.opening.take_if(|_| open) else {
		return;
	};
	app.session
		.repos
		.with(&place, |repo, _| repo.open_file(request, OpenMode::File));
	app.render_heard();
}

#[cfg(all(test, unix))]
pub(super) mod tests {
	use std::{
		path::Path,
		sync::Arc,
		time::{Duration, Instant},
	};

	use stencil_editor::Load;

	use super::*;
	use crate::{
		daemon::{client::Client, wire},
		files::hub::Hub,
		session::{
			Session,
			hosts::{HostId, LOCAL},
		},
		settings::Settings,
	};

	/// Tern in a repository holding `src/a.rs`, `old/b.rs` and `new/b.rs`.
	pub(in crate::view) fn tern() -> (tempfile::TempDir, Tern) {
		let dir = tempfile::tempdir().expect("a folder");
		for file in ["src/a.rs", "old/b.rs", "new/b.rs"] {
			let path = dir.path().join(file);
			std::fs::create_dir_all(path.parent().expect("a parent")).expect("folders");
			std::fs::write(path, "one\ntwo\nthree\n").expect("a file");
		}
		let init = std::process::Command::new("git")
			.args(["init", "-q"])
			.current_dir(dir.path())
			.status();
		assert!(init.expect("git runs").success());
		let mut app = Tern::new(Session::new(Settings::default(), dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.files
			.serve_local(&Arc::new(Hub::start(None).expect("a hub")));
		(dir, app)
	}

	/// Attaches a host served from this machine, speaking protocol `level`.
	fn attach(app: &mut Tern, dir: &Path, level: u32) -> HostId {
		let socket = crate::daemon::private_socket(dir);
		let path = socket.clone();
		stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
			.spawn(move || crate::daemon::serve(&path))
			.expect("a daemon thread");
		let deadline = Instant::now() + Duration::from_secs(5);
		let (client, welcome) = loop {
			match Client::connect_to(&socket) {
				Ok(attached) => break attached,
				Err(error) => {
					assert!(Instant::now() < deadline, "no daemon: {error}");
					std::thread::sleep(Duration::from_millis(5));
				},
			}
		};
		client.pretend_level(level);
		let host = app
			.session
			.attach_client("box", client, welcome)
			.expect("the host attaches");
		// Rendering connects the file client to it.
		app.render();
		host
	}

	/// Clicks a link to `path` on `host` as [`crate::view::follow_link`] does.
	fn click(app: &mut Tern, host: HostId, path: &Path) {
		let pane = app.session.focused().expect("a pane").id;
		let written = path
			.file_name()
			.expect("a name")
			.to_string_lossy()
			.into_owned();
		let file = FileRef { host, path: path.to_path_buf() };
		let link = Link { file, written, line: Some(2), col: None };
		follow(app, pane, link, Where::Default, false);
	}

	fn until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while !done(app) {
			assert!(Instant::now() < deadline, "waited for {what}");
			file::poll(app);
			app.render();
			std::thread::sleep(Duration::from_millis(2));
		}
	}

	/// Follows a link to `path` on this machine that could not be looked at.
	fn click_unchecked(app: &mut Tern, path: &Path) {
		let pane = app.session.focused().expect("a pane").id;
		let file = FileRef { host: LOCAL, path: path.to_path_buf() };
		let link = Link { file, written: String::new(), line: None, col: None };
		let down = Err(Error::Io(String::from("the link is down")));
		go(app, pane, link, Where::Default, false, down);
	}

	/// Opens `path` on this machine on purpose; its block.
	fn open(app: &mut Tern, path: &Path) -> u64 {
		let file = FileRef { host: LOCAL, path: path.to_path_buf() };
		file::open(app, Open::new(file, Where::Default)).expect("a block")
	}

	fn loaded(app: &Tern, block: u64) -> bool {
		app.files.load_of(block) == Some(&Load::Ready)
	}

	fn listed(app: &Tern) -> Vec<&str> {
		app.lost
			.found
			.near
			.iter()
			.map(|near| near.path.rsplit_once('/').expect("a folder").0)
			.map(|dir| dir.rsplit_once('/').expect("a parent").1)
			.collect()
	}

	fn opened(app: &Tern, host: HostId, path: &Path) -> bool {
		let file = FileRef { host, path: path.to_path_buf() };
		!app.session.blocks_showing(&file).is_empty()
	}

	/// Clicks links to a missing file and to an existing one on `host`.
	fn follows_links(app: &mut Tern, host: HostId, root: &Path) {
		let gone = root.join("b.rs");
		click(app, host, &gone);
		until(app, "the look", |app| app.lost.link.is_some() && !app.lost.searching());
		assert_eq!(app.lost.error, None);
		let mut dirs = listed(app);
		dirs.sort_unstable();
		assert_eq!(dirs, ["new", "old"]);
		assert!(palette::is_open(app), "the matches are listed");
		assert!(!opened(app, host, &gone), "no new file in its place");
		assert!(!opened(app, host, &root.join("new/b.rs")), "nothing opens by itself");
		palette::close(app);
		let here = root.join("src/a.rs");
		click(app, host, &here);
		until(app, "the file", |app| opened(app, host, &here));
	}

	#[test]
	fn a_look_at_a_host_that_cannot_be_asked_asks_to_be_heard() {
		use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

		let (dir, mut app) = tern();
		let woken = Arc::new(AtomicBool::new(false));
		let wake = Arc::clone(&woken);
		app.files
			.set_wake(stencil_thread::Wake::new(move || wake.store(true, Relaxed)));
		woken.store(false, Relaxed);
		let file = FileRef { host: 7, path: dir.path().join("src/a.rs") };
		let told = Arc::new(AtomicBool::new(false));
		let tell = Arc::clone(&told);
		file::stat(&mut app, &file, move |_, stat| tell.store(stat.is_err(), Relaxed));
		assert!(woken.load(Relaxed), "nothing else polls for the failure");
		file::poll(&mut app);
		assert!(told.load(Relaxed));
	}

	#[test]
	fn a_link_to_an_open_file_leaves_later_opens_alone() {
		let (dir, mut app) = tern();
		let path = dunce::canonicalize(dir.path())
			.expect("a folder")
			.join("src/a.rs");
		let shown = open(&mut app, &path);
		until(&mut app, "the file", |app| loaded(app, shown));
		click_unchecked(&mut app, &path);
		assert!(file::close_pane(&mut app, shown));
		app.render();
		std::fs::remove_file(&path).expect("the file");
		let new = open(&mut app, &path);
		until(&mut app, "a new file", |app| loaded(app, new));
	}

	#[test]
	fn a_missing_file_a_link_could_not_check_is_new_only_on_purpose() {
		let (dir, mut app) = tern();
		let path = dunce::canonicalize(dir.path())
			.expect("a folder")
			.join("none.rs");
		click_unchecked(&mut app, &path);
		let file = FileRef { host: LOCAL, path: path.clone() };
		let [shown] = app.session.blocks_showing(&file)[..] else {
			panic!("one block");
		};
		until(&mut app, "the error", |app| matches!(app.files.load_of(shown), Some(Load::Failed(_))));
		assert_eq!(open(&mut app, &path), shown);
		until(&mut app, "a new file", |app| loaded(app, shown));
	}

	#[test]
	fn a_link_to_a_missing_file_lists_files_with_its_name() {
		let (dir, mut app) = tern();
		let root = dunce::canonicalize(dir.path()).expect("a folder");
		follows_links(&mut app, LOCAL, &root);
	}

	#[test]
	fn a_link_below_what_is_a_file_now_is_looked_for() {
		let (dir, mut app) = tern();
		let gone = dir.path().join("src/a.rs/b.rs");
		click(&mut app, LOCAL, &gone);
		until(&mut app, "the look", |app| app.lost.link.is_some() && !app.lost.searching());
		assert_eq!(listed(&app).len(), 2);
		assert!(!opened(&app, LOCAL, &gone));
	}

	#[test]
	fn a_listed_file_that_went_since_does_not_open_as_a_new_one() {
		let (dir, mut app) = tern();
		let root = dunce::canonicalize(dir.path()).expect("a folder");
		click(&mut app, LOCAL, &root.join("b.rs"));
		until(&mut app, "the look", |app| app.lost.link.is_some() && !app.lost.searching());
		let rows = palette::find(&mut app, palette::Scope::Missing, "new");
		std::fs::remove_file(root.join("new/b.rs")).expect("the file");
		palette::run_found(&mut app, &rows[0], "new");
		let file = FileRef { host: LOCAL, path: root.join("new/b.rs") };
		let [shown] = app.session.blocks_showing(&file)[..] else {
			panic!("one block");
		};
		until(&mut app, "an answer", |app| {
			matches!(app.files.load_of(shown), Some(Load::Ready | Load::Failed(_)))
		});
		assert!(!loaded(&app, shown), "an empty new file");
	}

	#[test]
	fn a_link_on_a_remote_host_is_looked_for_there() {
		let (dir, mut app) = tern();
		let root = dunce::canonicalize(dir.path()).expect("a folder");
		let host = attach(&mut app, &root, wire::VERSION);
		let pane = app.session.focused().expect("a pane").id;
		app.session.pane_mut(pane).expect("a pane").dir.path = root.clone();
		follows_links(&mut app, host, &root);
	}

	#[test]
	fn a_host_too_old_to_look_says_the_file_is_not_there() {
		let (dir, mut app) = tern();
		let root = dunce::canonicalize(dir.path()).expect("a folder");
		let host = attach(&mut app, &root, wire::LOCATE_LEVEL - 1);
		let gone = root.join("b.rs");
		click(&mut app, host, &gone);
		until(&mut app, "the toast", |app| {
			app.ui
				.query_all(".toast")
				.is_ok_and(|toasts| !toasts.is_empty())
		});
		assert!(!palette::is_open(&app));
		assert!(!opened(&app, host, &gone), "no new file in its place");
		let here = root.join("src/a.rs");
		click(&mut app, host, &here);
		until(&mut app, "the file", |app| opened(app, host, &here));
	}
}
