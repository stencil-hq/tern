//! File reads and stats a surface view asks of the window
//! ([`Output::ReadFile`], [`Output::StatFile`]).
//!
//! Reads are a full-screen diff's unchanged lines (`tern_surface::page`),
//! a peek at a file's text, a link's hover preview (its first bytes alone).
//! Each takes the file through its machine's hub ([`file::fetch_range`]),
//! resolved against the pane's working directory as a `media` node's path is
//! ([`surface_media::place`]; a `file://` URL as ⌘-click reads it), and goes
//! back to the view that asked as UTF-8 text, or why not
//! ([`View::file_read`]). A stat asks the hub what a link's path is, for the
//! icon the link wears and to dim one that leads nowhere
//! ([`View::file_stat`]). The hub then follows the path, so the view hears of
//! a file that goes or comes back, until it drops the stat ([`unstat`]).
//!
//! [`Output::ReadFile`]: tern_surface::Output::ReadFile
//! [`Output::StatFile`]: tern_surface::Output::StatFile
//! [`View::file_read`]: tern_surface::View::file_read
//! [`View::file_stat`]: tern_surface::View::file_stat

use stencil_i18n::tr;
use stencil_term::SurfaceId;
use tern_surface::{FileKind, ReadId};

use super::{Tern, file, surface_media};
use crate::{
	files::wire::{self, EntryKind},
	session::file::FileRef,
};

/// What a read's fetch key starts with. A read goes under the pane that
/// asked ([`file::fetch_bytes`] keeps answers only for blocks that are
/// panes), beside the pane's other reads (its images), so it takes back
/// only the keys it gave ([`file::fetched_bytes_under`]).
const KEY: &str = "surface-read:";

/// The reads under way.
#[derive(Default)]
pub struct SurfaceReads {
	/// Each read: its fetch key and who asked.
	asked: Vec<Asked>,
	/// The last fetch key given.
	last:  u64,
	/// The stats whose paths the views still draw links to.
	stats: Vec<Stated>,
}

/// The most paths followed for one surface; more are only looked at once.
const MAX_FOLLOWED: usize = 256;

/// A stat a view wants to stay current.
struct Stated {
	pane:    u64,
	surface: SurfaceId,
	id:      ReadId,
	/// The hub follows the path under this ticket, once it was looked at.
	follow:  Option<u64>,
	/// What the view was told last.
	told:    Option<FileKind>,
}

/// What a hub's answer to a stat says: only a path it looked for and did not
/// find is missing.
const fn kind_of(stat: &Result<wire::Stat, wire::Error>) -> FileKind {
	match stat {
		Ok(wire::Stat { kind: EntryKind::Dir, .. }) => FileKind::Dir,
		Ok(_) => FileKind::File,
		Err(wire::Error::NotFound) => FileKind::Missing,
		Err(_) => FileKind::Unknown,
	}
}

/// A read under way: the fetch's key, surface `surface` of pane `pane` that
/// asked under `id`, and the most bytes it reads.
struct Asked {
	key:     String,
	pane:    u64,
	surface: SurfaceId,
	id:      ReadId,
	limit:   Option<u64>,
}

/// The file `path` names for pane `pane`: a `file://` URL decoded, any other
/// path from the pane's working directory, on the pane's machine.
fn file_of(app: &Tern, pane: u64, path: &str) -> Result<file::HubPath, String> {
	let (host, cwd) = surface_media::place(app, pane)?;
	Ok(file::HubPath::at(host, path, cwd))
}

/// Most names go straight to the hub. If local resolution must run first,
/// keep the original pane's directory and request id, not its later focus.
fn submit(
	app: &mut Tern,
	pane: u64,
	surface: SurfaceId,
	id: ReadId,
	path: file::HubPath,
	send: impl FnOnce(&mut Tern, &FileRef) + 'static,
) {
	match path {
		file::HubPath::Ready(file) => send(app, &file),
		file::HubPath::Resolve(path) => file::worker_io(
			app,
			file::ReadOwner::Viewer(pane),
			move || file::HubPath::resolve(&path),
			move |app, file| {
				if app.session.pane(pane).is_some()
					&& app
						.stage
						.surfaces(pane)
						.is_some_and(|views| views.mounts(surface))
				{
					send(app, &file);
				} else {
					app.surface_reads.asked.retain(|a| a.id != id);
				}
			},
		),
	}
}

/// Reads file `path` (at most `limit` bytes of it) for read `id` of surface
/// `surface` of pane `pane`.
pub fn ask(
	app: &mut Tern,
	pane: u64,
	surface: SurfaceId,
	id: ReadId,
	path: &str,
	limit: Option<u64>,
) {
	let file = match file_of(app, pane, path) {
		Ok(file) => file,
		Err(why) => {
			if give(app, pane, surface, id, Err(why)) {
				app.render();
			}
			return;
		},
	};
	let reads = &mut app.surface_reads;
	reads.last += 1;
	let key = format!("{KEY}{}", reads.last);
	reads
		.asked
		.push(Asked { key: key.clone(), pane, surface, id, limit });
	submit(app, pane, surface, id, file, move |app, file| {
		tracing::debug!(pane, path = %file.path.display(), "surface file read asked");
		file::fetch_range(app, pane, file, 0..limit.unwrap_or(u64::MAX), key);
	});
}

/// Asks what `path` is for stat `id` of surface `surface` of pane `pane`.
pub fn stat(app: &mut Tern, pane: u64, surface: SurfaceId, id: ReadId, path: &str) {
	let Ok(file) = file_of(app, pane, path) else {
		give_stat(app, pane, surface, id, FileKind::Unknown, true);
		return;
	};
	app.surface_reads
		.stats
		.push(Stated { pane, surface, id, follow: None, told: None });
	// `file::poll` already runs one coalesced `app.render()` after draining all
	// stat replies in the batch; avoid triggering a full `view_render` per
	// reply.
	submit(app, pane, surface, id, file, move |app, file| {
		let asked = file.clone();
		file::stat(app, file, move |app, stat| {
			let kind = kind_of(&stat);
			let stats = &mut app.surface_reads.stats;
			let of = |s: &&Stated| s.pane == pane && s.surface == surface;
			let room = stats
				.iter()
				.filter(of)
				.filter(|s| s.follow.is_some())
				.count()
				< MAX_FOLLOWED;
			let Some(stated) = stats.iter_mut().find(|s| s.id == id) else {
				return;
			};
			stated.told = Some(kind);
			if room {
				let ticket = file::follow_path(app, &asked);
				if let Some(stated) = app.surface_reads.stats.iter_mut().find(|s| s.id == id) {
					stated.follow = Some(ticket);
				}
			}
			give_stat(app, pane, surface, id, kind, false);
		});
	});
}

/// The view draws no link to stat `id`'s path any more.
pub fn unstat(app: &mut Tern, id: ReadId) {
	drop_stats(app, |s| s.id == id);
}

/// Surface `surface` of pane `pane` is gone, and its links with it.
pub fn forget(app: &mut Tern, pane: u64, surface: SurfaceId) {
	drop_stats(app, |s| s.pane == pane && s.surface == surface);
}

fn drop_stats(app: &mut Tern, gone: impl Fn(&Stated) -> bool) {
	let dropped: Vec<Stated> = app
		.surface_reads
		.stats
		.extract_if(.., |s| gone(s))
		.collect();
	for ticket in dropped.into_iter().filter_map(|s| s.follow) {
		file::unfollow_path(app, ticket);
	}
}

/// Takes what the path followed under `ticket` is now: whether a view heard
/// something new; `None` when nothing of a surface follows it.
pub fn followed(
	app: &mut Tern,
	ticket: u64,
	stat: &Result<wire::Stat, wire::Error>,
) -> Option<bool> {
	let stated = app
		.surface_reads
		.stats
		.iter_mut()
		.find(|s| s.follow == Some(ticket))?;
	let kind = kind_of(stat);
	if stated.told.replace(kind) == Some(kind) {
		return Some(false);
	}
	let (pane, surface, id) = (stated.pane, stated.surface, stated.id);
	give_stat(app, pane, surface, id, kind, false);
	Some(true)
}

/// Hands stat `id`'s answer to surface `surface` of pane `pane`, when its
/// view is still there.
fn give_stat(
	app: &mut Tern,
	pane: u64,
	surface: SurfaceId,
	id: ReadId,
	kind: FileKind,
	render_now: bool,
) {
	let given = app
		.stage
		.surfaces_only_mut(pane)
		.is_some_and(|views| views.file_stat(surface, id, kind));
	if given && render_now {
		app.render();
	}
}

/// Whether every read asked came back (`media wait` waits for it).
pub const fn settled(app: &Tern) -> bool {
	app.surface_reads.asked.is_empty()
}

/// Gives the views the reads that ended.
pub fn poll(app: &mut Tern) {
	let shut: Vec<u64> = app
		.surface_reads
		.stats
		.iter()
		.map(|s| s.pane)
		.filter(|&pane| app.session.pane(pane).is_none())
		.collect();
	if !shut.is_empty() {
		drop_stats(app, |s| shut.contains(&s.pane));
	}
	// A closed pane's reads end unanswered: their views went with it.
	let Tern { session, surface_reads, .. } = &mut *app;
	surface_reads
		.asked
		.retain(|a| session.pane(a.pane).is_some());
	let mut panes: Vec<u64> = surface_reads.asked.iter().map(|a| a.pane).collect();
	panes.sort_unstable();
	panes.dedup();
	let mut changed = false;
	for pane in panes {
		for (key, fetched) in file::fetched_bytes_under(app, pane, KEY) {
			let Some(at) = app.surface_reads.asked.iter().position(|a| a.key == key) else {
				continue;
			};
			let Asked { surface, id, limit, .. } = app.surface_reads.asked.swap_remove(at);
			tracing::debug!(pane, read = fetched.is_ok(), "surface file read ended");
			let text = fetched.and_then(|bytes| {
				// A read cut short ends at its last whole line.
				let whole = match limit {
					Some(limit) if u64::try_from(bytes.len()).is_ok_and(|n| n >= limit) => bytes
						.iter()
						.rposition(|&b| b == b'\n')
						.map_or(&bytes[..0], |end| &bytes[..=end]),
					_ => &bytes[..],
				};
				String::from_utf8(whole.to_vec())
					.map_err(|_| tr!("stage.surface_read.it_is_not_text").into_owned())
			});
			changed |= give(app, pane, surface, id, text);
		}
	}
	if changed {
		app.render_heard();
	}
}

/// Hands read `id`'s answer to surface `surface` of pane `pane`, when its
/// view is still there.
fn give(
	app: &mut Tern,
	pane: u64,
	surface: SurfaceId,
	id: ReadId,
	text: Result<String, String>,
) -> bool {
	app.stage
		.surfaces_only_mut(pane)
		.is_some_and(|views| views.file_read(surface, id, text))
}

#[cfg(test)]
mod tests {
	use std::path::Path;

	use super::{FileRef, file::HubPath};
	use crate::session::hosts::HostId;

	fn requested(host: HostId, cwd: &Path, path: &str) -> FileRef {
		match HubPath::at(host, path, cwd.to_owned()) {
			HubPath::Ready(file) => file,
			HubPath::Resolve(path) => HubPath::resolve(&path),
		}
	}

	#[test]
	fn remote_links_stay_on_the_panes_host() {
		let cwd = Path::new("/work/docs");
		for (written, expected) in [
			("../src/lib.rs", "/work/src/lib.rs"),
			("~/project/../../shared", "~/../shared"),
			("file://box/home/me/a%20b#L3", "/home/me/a b"),
		] {
			let file = requested(3, cwd, written);
			assert_eq!(file.host, 3);
			assert_eq!(file.path, Path::new(expected));
		}
	}

	/// The chat standing in for the session's becomes a page of its own when
	/// that one ends: another view draws it, and what the first one's links
	/// asked about ends with it.
	#[test]
	fn a_view_mounted_anew_takes_over_what_its_links_ask_about() {
		use serde_json::{Value, json};
		use stencil_window::Doc as _;

		use crate::{
			session::{Session, tests::heard_pane},
			settings::Settings,
			view::Tern,
		};

		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let pane = app.session.focus_id().unwrap();
		let (_inbox, _written) = heard_pane(&mut app.session, pane);
		let mut show = |messages: &[(&str, Value)]| {
			let term = app.session.pane_mut(pane).unwrap().term.as_mut().unwrap();
			for (verb, body) in messages {
				term
					.screen_mut()
					.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
			}
			for _ in 0..4 {
				app.render();
				let now = app.ui.now + 16.0;
				app.tick(now);
				stencil_window::update(&mut app, now);
				app.drain_deferred();
			}
			let mut ids: Vec<_> = app.surface_reads.stats.iter().map(|s| s.id).collect();
			ids.sort_unstable_by_key(|id| format!("{id:?}"));
			ids
		};
		let frame = |sf: &str| {
			let link = |id: &str| json!({"id": id, "k": "text", "p": {"spans": [{"t": id, "href": format!("src/{id}.rs")}]}});
			let dock =
				json!({"id": "dock", "k": "col", "c": [{"id": "d", "k": "text", "p": {"text": "d"}}]});
			json!({"sf": sf, "s": 1, "ops": [
				["add", "main", sf, null, {"id": "main", "k": "col", "c": [link("a"), link("b")]}],
				["add", "dock", sf, null, dock],
			]})
		};
		let first = show(&[
			("o", json!({"id": "s:1", "mode": "inline", "role": "omp.session"})),
			("o", json!({"id": "s:2", "mode": "screen", "inline": true, "role": "omp.session"})),
			("f", frame("s:2")),
		]);
		assert_eq!(first.len(), 2, "a path each");
		let then = show(&[("x", json!({"id": "s:1"}))]);
		assert_eq!(then.len(), 2, "only the new view's");
		assert!(then.iter().all(|id| !first.contains(id)), "another view asks");
	}

	#[cfg(unix)]
	#[test]
	fn parent_of_a_symlink_and_parent_of_a_missing_directory() {
		use crate::session::hosts::LOCAL;

		let dir = tempfile::tempdir().unwrap();
		let cwd = dir.path();
		std::fs::create_dir_all(cwd.join("other/sub")).unwrap();
		std::os::unix::fs::symlink("other/sub", cwd.join("link")).unwrap();
		std::fs::write(cwd.join("a"), b"here").unwrap();
		std::fs::write(cwd.join("other/a"), b"there").unwrap();
		let read = |path| std::fs::read(requested(LOCAL, cwd, path).path).unwrap();
		assert_eq!(read("link/../a"), b"there");
		assert_eq!(read("missing/../a"), b"here");
	}

	#[cfg(unix)]
	#[test]
	fn hub_stats_and_reads_the_alias_at_io_time() {
		use std::{os::unix::fs::symlink, sync::Arc, time::Duration};

		use crate::{
			files::{
				hub::{Access, Hub, Sink},
				wire::{Reply, Request},
			},
			session::hosts::LOCAL,
		};

		let dir = tempfile::tempdir().unwrap();
		let cwd = dir.path();
		let alias = cwd.join("alias");
		std::fs::write(cwd.join("before"), b"old").unwrap();
		std::fs::write(cwd.join("after"), b"current").unwrap();
		symlink("before", &alias).unwrap();
		let file = requested(LOCAL, cwd, "alias");
		// A file block still takes its canonical identity immediately.
		let block = super::file::resolve_at(LOCAL, &alias, || cwd.to_owned());
		std::fs::remove_file(&alias).unwrap();
		symlink("after", &alias).unwrap();
		assert_eq!(std::fs::read(block).unwrap(), b"old");

		let hub = Hub::start(None).unwrap();
		let (tx, rx) = flume::unbounded();
		let conn = hub.attach(
			Access::View,
			Sink::Values(Arc::new(move |reply| {
				tx.send(reply).unwrap();
			})),
		);
		let path = stencil_files::proto::path_string(&file.path);
		hub.request(conn, Request::Stat { id: 1, path: path.clone() });
		hub.request(conn, Request::Bytes { id: 2, path, offset: 0, len: 7 });
		let mut results = (None, None);
		for _ in 0..2 {
			match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
				Reply::Stat { id: 1, path, stat: Ok(_) } => results.0 = Some(path),
				Reply::Bytes { id: 2, bytes, .. } => results.1 = Some(bytes),
				other => panic!("unexpected reply: {other:?}"),
			}
		}
		assert_eq!(Path::new(&results.0.unwrap()), cwd.join("after").canonicalize().unwrap());
		assert_eq!(results.1.as_deref(), Some(&b"current"[..]));
	}
}
