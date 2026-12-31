//! The recent databases whose files are still there, as a worker last found
//! them.
//!
//! The keymap reads the list on every window turn, and any of its files may
//! sit on a disk or network share that is slow to answer, or never does. An
//! entry counts as there until a worker finds its file gone; [`look_up`] asks
//! again when the window gets focus and when a menu shows the list.

use stencil_hash::HashSet;

use super::*;
#[cfg(native)]
use crate::pathlink::Kind;

/// What the disk last said about the recent files.
#[derive(Default)]
pub(super) struct Recents {
	/// Those found gone.
	gone:  HashSet<String>,
	/// Those a worker is asking about. A share that never answers holds one
	/// worker per file, however often the list is looked up.
	asked: HashSet<String>,
}

/// What becomes of an entry whose file is gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Gone {
	/// It stays out of [`list`] until its file is back.
	Hide,
	/// It leaves the settings.
	Forget,
}

/// The recent entries to offer, newest first, at most
/// [`SqliteSettings::max_recent`] (DB4S `updateRecentFileActions`). Never asks
/// the disk.
pub(super) fn list(app: &Tern) -> impl Iterator<Item = &prefs::Recent> {
	let settings = &app.session.settings.sqlite;
	settings
		.recent
		.iter()
		// The entries are files of this machine, which a browser tab lacks.
		.filter(|r| cfg!(native) && !app.sqlite.recents.gone.contains(&r.path))
		.take(usize::from(settings.max_recent))
}

/// Notes that the file at `path` just opened: an answer about it still on its
/// way is out of date. Whether it was thought gone.
pub(super) fn opened(app: &mut Tern, path: &str) -> bool {
	let recents = &mut app.sqlite.recents;
	recents.asked.remove(path);
	recents.gone.remove(path)
}

/// Has workers find which recent files are gone, one each: a file on a dead
/// share keeps no other waiting.
#[cfg(native)]
pub(in crate::view) fn look_up(app: &mut Tern, gone: Gone) {
	let asked = &mut app.sqlite.recents.asked;
	let paths: Vec<String> = app
		.session
		.settings
		.sqlite
		.recent
		.iter()
		.filter(|r| asked.insert(r.path.clone()))
		.map(|r| r.path.clone())
		.collect();
	if paths.is_empty() {
		return;
	}
	let (tx, rx) = flume::unbounded();
	let wake = app
		.ui
		.receive(app.stage.root(), rx, move |doc, (path, kind)| {
			crate::view::defer_tracked(doc, move |app| land(app, path, kind, gone));
		});
	for path in paths {
		let (tx, wake, file) = (tx.clone(), wake.clone(), path.clone());
		if let Err(error) = stencil_thread::blocking::run(stencil_thread::Qos::User, move || {
			let kind = Kind::of(Path::new(&file));
			if tx.send((file, kind)).is_ok() {
				wake.wake();
			}
		}) {
			tracing::warn!(%error, "cannot look up a recent database");
			app.sqlite.recents.asked.remove(&path);
		}
	}
}

/// A browser tab has no files to look up.
#[cfg(not(native))]
pub(in crate::view) const fn look_up(_app: &mut Tern, _gone: Gone) {}

/// Takes the disk's answer about the recent file at `path`; the menu bar and
/// the keys follow when it changes the list.
#[cfg(native)]
fn land(app: &mut Tern, path: String, kind: Kind, gone: Gone) {
	let recents = &mut app.sqlite.recents;
	if !recents.asked.remove(&path) {
		return;
	}
	if kind != Kind::Missing {
		if recents.gone.remove(&path) {
			relisted(app);
		}
		return;
	}
	match gone {
		Gone::Hide => {
			if recents.gone.insert(path) {
				relisted(app);
			}
		},
		Gone::Forget => {
			recents.gone.remove(&path);
			app.session
				.settings
				.sqlite
				.recent
				.retain(|r| r.path != path);
			recent_changed(app);
			app.render_heard();
		},
	}
}

/// Has the keys and the menu bar read [`list`] again.
#[cfg(native)]
fn relisted(app: &mut Tern) {
	app.session.settings_changed();
	app.bar.set_bar(crate::view::window::menu_bar(app));
	app.render_heard();
}

#[cfg(all(test, desktop))]
mod tests {
	use super::{Gone, Kind, land, list, look_up, opened};
	use crate::view::sqlite::host_tests::shortcut_app;

	/// An answer about a file that was opened since it was asked is out of
	/// date.
	#[test]
	fn a_database_opened_during_its_lookup_stays_listed() {
		let (_dir, mut app, _) = shortcut_app([]);
		for path in ["/nowhere/gone.db", "/nowhere/made.db"] {
			app.session.settings.sqlite.remember(path, false);
		}
		look_up(&mut app, Gone::Hide);
		opened(&mut app, "/nowhere/made.db");
		for path in ["/nowhere/gone.db", "/nowhere/made.db"] {
			land(&mut app, path.to_owned(), Kind::Missing, Gone::Hide);
		}
		let listed: Vec<&str> = list(&app).map(|r| r.path.as_str()).collect();
		assert_eq!(listed, ["/nowhere/made.db"]);
	}
}
