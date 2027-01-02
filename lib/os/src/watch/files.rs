//! The platform-independent half of file watches: which OS watches cover
//! each file (its own and its folder's), what an OS event means for the
//! files it touches, and the once-a-second polling of files no OS watch
//! covers.

use std::{
	collections::HashMap,
	ffi::OsStr,
	fs,
	path::{Path, PathBuf},
	time::{Duration, Instant, SystemTime},
};

use super::{Feed, Kind};

/// An OS watch's handle (a descriptor, an inotify watch or a key).
pub type Id = u64;

/// How often files without an OS watch are polled.
const POLL: Duration = Duration::from_secs(1);

/// The OS side of file watches.
pub trait Os {
	/// Whether a folder watch also reports writes to its files by name
	/// (Windows), so files need no watch of their own.
	const DIR_SEES_WRITES: bool;
	/// Starts watching file `path`'s content and its removal.
	fn watch_file(&mut self, path: &Path) -> Option<Id>;
	/// Starts watching folder `dir`'s entries.
	fn watch_dir(&mut self, dir: &Path) -> Option<Id>;
	/// Stops a watch.
	fn unwatch(&mut self, id: Id);
	/// Wakes the event thread so it picks up a new poll deadline.
	fn wake(&self);
}

/// What an OS watch saw.
#[derive(Clone, Copy)]
pub enum Change<'a> {
	/// A file's content or metadata, or a folder's entries (unnamed).
	Changed,
	/// The watched file or folder was removed or renamed away.
	Gone,
	/// This entry of a watched folder changed.
	#[cfg_attr(target_os = "macos", expect(dead_code, reason = "kqueue names no entries"))]
	Entry(&'a OsStr),
}

/// What a file looked like when last seen.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Sig {
	/// Its size.
	len:      u64,
	/// Its modification time.
	modified: Option<SystemTime>,
	/// Its inode (0 where there is none): a new one means a new file.
	ino:      u64,
}

impl Sig {
	/// `path`'s signature, if it exists (and is a regular file when
	/// `regular` is set).
	fn of(path: &Path, regular: bool) -> Option<Self> {
		let meta = fs::metadata(path).ok()?;
		if regular && !meta.is_file() {
			return None;
		}
		#[cfg(unix)]
		let ino = std::os::unix::fs::MetadataExt::ino(&meta);
		#[cfg(not(unix))]
		let ino = 0;
		Some(Self { len: meta.len(), modified: meta.modified().ok(), ino })
	}
}

/// A watched file.
struct Watched {
	/// Its own OS watch.
	file:   Option<Id>,
	/// How it looked when last seen (none: missing).
	sig:    Option<Sig>,
	/// No OS watch covers it: polled.
	polled: bool,
}

/// A watched folder, shared by the watched files inside it.
struct Folder {
	/// Its OS watch.
	id:   Option<Id>,
	/// How many watched files are inside.
	refs: usize,
}

/// What an OS watch is for.
#[derive(PartialEq, Eq)]
enum Owner {
	/// A watched file.
	File(PathBuf),
	/// A watched file's folder.
	Dir(PathBuf),
}

/// The watched files and the OS watches covering them.
pub struct FileSet<O: Os> {
	/// The OS side.
	pub os:    O,
	/// Watched files by path.
	files:     HashMap<PathBuf, Watched>,
	/// Their folders by path.
	dirs:      HashMap<PathBuf, Folder>,
	/// What each OS watch covers (several owners when paths share an inode).
	ids:       HashMap<Id, Vec<Owner>>,
	/// Where events go.
	feed:      Feed,
	/// How many files are polled.
	polled:    usize,
	/// When they are next polled.
	next_poll: Instant,
	/// Paths to check, reused between events.
	scratch:   Vec<PathBuf>,
	/// Whether non-regular files count as missing.
	regular:   bool,
}

impl<O: Os> FileSet<O> {
	/// No files yet.
	pub fn new(os: O, feed: Feed, regular: bool) -> Self {
		Self {
			os,
			files: HashMap::new(),
			dirs: HashMap::new(),
			ids: HashMap::new(),
			feed,
			polled: 0,
			next_poll: Instant::now(),
			scratch: Vec::new(),
			regular,
		}
	}

	/// Starts watching `path` (absolute).
	pub fn add(&mut self, path: &Path) {
		if self.files.contains_key(path) {
			return;
		}
		if let Some(dir) = path.parent() {
			if let Some(folder) = self.dirs.get_mut(dir) {
				folder.refs += 1;
			} else {
				let id = self.os.watch_dir(dir);
				if let Some(id) = id {
					self
						.ids
						.entry(id)
						.or_default()
						.push(Owner::Dir(dir.to_path_buf()));
				} else {
					tracing::debug!(dir = %dir.display(), "cannot watch a folder, polling its files");
				}
				self.dirs.insert(dir.to_path_buf(), Folder { id, refs: 1 });
			}
		}
		let sig = Sig::of(path, self.regular);
		let file = if sig.is_some() && !O::DIR_SEES_WRITES {
			self.open(path)
		} else {
			None
		};
		self
			.files
			.insert(path.to_path_buf(), Watched { file, sig, polled: false });
		self.cover(path);
	}

	/// Stops watching `path`.
	pub fn remove(&mut self, path: &Path) {
		let Some(watched) = self.files.remove(path) else {
			return;
		};
		if watched.polled {
			self.polled -= 1;
		}
		if let Some(id) = watched.file {
			self.release(id, &Owner::File(path.to_path_buf()));
		}
		let Some(dir) = path.parent() else {
			return;
		};
		let Some(folder) = self.dirs.get_mut(dir) else {
			return;
		};
		folder.refs -= 1;
		if folder.refs == 0 {
			let id = folder.id;
			self.dirs.remove(dir);
			if let Some(id) = id {
				self.release(id, &Owner::Dir(dir.to_path_buf()));
			}
		}
	}

	/// Handles what OS watch `id` saw.
	pub fn change(&mut self, id: Id, change: Change<'_>) {
		let Some(owners) = self.ids.get(&id) else {
			return;
		};
		let mut todo = std::mem::take(&mut self.scratch);
		let mut dirs = false;
		for owner in owners {
			match owner {
				Owner::File(path) => todo.push(path.clone()),
				Owner::Dir(dir) => {
					dirs = true;
					let named = match change {
						Change::Entry(name) => Some(name),
						Change::Changed | Change::Gone => None,
					};
					todo.extend(
						self
							.files
							.keys()
							.filter(|path| {
								path.parent() == Some(dir)
									&& named.is_none_or(|name| {
										path.file_name().is_some_and(|own| same_name(own, name))
									})
							})
							.cloned(),
					);
				},
			}
		}
		match change {
			Change::Gone => {
				// The OS watch is dead for every owner.
				self.os.unwatch(id);
				if let Some(owners) = self.ids.remove(&id) {
					for owner in owners {
						match owner {
							Owner::File(path) => {
								if let Some(watched) = self.files.get_mut(&path) {
									watched.file = None;
								}
							},
							Owner::Dir(dir) => {
								if let Some(folder) = self.dirs.get_mut(&dir) {
									folder.id = None;
								}
							},
						}
					}
				}
				for path in &todo {
					self.check(path, false);
				}
			},
			Change::Changed => {
				for path in &todo {
					// A file's own watch saw a change; a folder's only that
					// something inside changed.
					self.check(path, !dirs);
				}
			},
			Change::Entry(_) => {
				for path in &todo {
					self.check(path, O::DIR_SEES_WRITES);
				}
			},
		}
		todo.clear();
		self.scratch = todo;
	}

	/// Re-checks every file (events were lost).
	#[cfg_attr(
		not(target_os = "linux"),
		expect(dead_code, reason = "only inotify's queue overflows for the whole set")
	)]
	pub fn rescan(&mut self) {
		let mut todo = std::mem::take(&mut self.scratch);
		todo.extend(self.files.keys().cloned());
		tracing::debug!(count = todo.len(), "rechecking all watched files");
		for path in &todo {
			self.check(path, false);
		}
		todo.clear();
		self.scratch = todo;
	}

	/// Polls the uncovered files when due (re-arming OS watches that can be
	/// made again); how long until the next poll, or none when nothing is
	/// polled.
	pub fn service(&mut self) -> Option<Duration> {
		if self.polled == 0 {
			return None;
		}
		let now = Instant::now();
		if now >= self.next_poll {
			self.next_poll = now + POLL;
			let mut todo = std::mem::take(&mut self.scratch);
			todo.extend(
				self
					.files
					.iter()
					.filter(|(_, watched)| watched.polled)
					.map(|(path, _)| path.clone()),
			);
			for path in &todo {
				self.rearm_dir(path);
				self.check(path, false);
			}
			todo.clear();
			self.scratch = todo;
			if self.polled == 0 {
				return None;
			}
		}
		Some(self.next_poll.saturating_duration_since(now))
	}

	/// Compares `path` with how it last looked and reports the difference
	/// (`force`: report a change even when size and time look the same);
	/// re-opens its OS watch on a new file.
	fn check(&mut self, path: &Path, force: bool) {
		let now = Sig::of(path, self.regular);
		let Some(watched) = self.files.get_mut(path) else {
			return;
		};
		let before = watched.sig;
		let replaced = now.is_some_and(|now| before.is_none_or(|before| before.ino != now.ino));
		let stale = watched.file.filter(|_| now.is_none() || replaced);
		if stale.is_some() {
			watched.file = None;
		}
		watched.sig = now;
		let reopen = now.is_some() && watched.file.is_none() && !O::DIR_SEES_WRITES;
		if let Some(id) = stale {
			self.release(id, &Owner::File(path.to_path_buf()));
		}
		if reopen {
			let id = self.open(path);
			if let Some(watched) = self.files.get_mut(path) {
				watched.file = id;
			}
		}
		match now {
			None if before.is_some() => self.feed.push(path, Kind::Removed),
			Some(now) if force || before != Some(now) => self.feed.push(path, Kind::File),
			_ => {},
		}
		self.cover(path);
	}

	/// Opens `path`'s own OS watch.
	fn open(&mut self, path: &Path) -> Option<Id> {
		let id = self.os.watch_file(path)?;
		self
			.ids
			.entry(id)
			.or_default()
			.push(Owner::File(path.to_path_buf()));
		Some(id)
	}

	/// Tries again to watch the folder of a polled file.
	fn rearm_dir(&mut self, path: &Path) {
		let Some(dir) = path.parent() else {
			return;
		};
		let Some(folder) = self.dirs.get_mut(dir) else {
			return;
		};
		if folder.id.is_some() {
			return;
		}
		folder.id = self.os.watch_dir(dir);
		if let Some(id) = folder.id {
			self
				.ids
				.entry(id)
				.or_default()
				.push(Owner::Dir(dir.to_path_buf()));
		}
	}

	/// Updates whether `path` needs polling: when its folder has no watch,
	/// or it exists without a watch of its own where folders miss writes.
	fn cover(&mut self, path: &Path) {
		let folder = path
			.parent()
			.and_then(|dir| self.dirs.get(dir))
			.and_then(|folder| folder.id);
		let Some(watched) = self.files.get_mut(path) else {
			return;
		};
		let polled = folder.is_none()
			|| (!O::DIR_SEES_WRITES && watched.sig.is_some() && watched.file.is_none());
		if polled != watched.polled {
			watched.polled = polled;
			if polled {
				self.polled += 1;
				if self.polled == 1 {
					self.next_poll = Instant::now() + POLL;
					self.os.wake();
				}
			} else {
				self.polled -= 1;
			}
		}
	}

	/// Drops `owner` from OS watch `id`, stopping it once nothing uses it.
	fn release(&mut self, id: Id, owner: &Owner) {
		let Some(owners) = self.ids.get_mut(&id) else {
			return;
		};
		if let Some(at) = owners.iter().position(|own| own == owner) {
			owners.swap_remove(at);
		}
		if owners.is_empty() {
			self.ids.remove(&id);
			self.os.unwatch(id);
		}
	}
}

impl<O: Os> Drop for FileSet<O> {
	fn drop(&mut self) {
		for &id in self.ids.keys() {
			self.os.unwatch(id);
		}
	}
}

/// Whether two file names are the same entry (case-insensitively on
/// Windows).
fn same_name(own: &OsStr, reported: &OsStr) -> bool {
	if cfg!(windows) {
		own.eq_ignore_ascii_case(reported)
	} else {
		own == reported
	}
}
