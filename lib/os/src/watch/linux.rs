//! Linux: inotify. Trees get one shallow watch per directory the caller
//! lists (`add`); files get a watch each plus one per folder, so atomic
//! saves are seen. Each watch set has a thread polling its inotify
//! descriptor and an eventfd that wakes it to stop or re-time.

use std::{
	collections::HashMap,
	ffi::{CString, OsStr},
	io, mem,
	os::{
		fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
		unix::ffi::OsStrExt,
	},
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	thread::JoinHandle,
	time::Duration,
};

use parking_lot::Mutex;
use stencil_thread::{Builder, Qos};

use super::{
	Feed, Kind,
	files::{Change, FileSet, Id, Os},
};

/// What tree watches listen for: entries coming and going, their
/// attributes, a file written (once, as the writer closes it; a file kept
/// open while written to shows when it closes), and the directory itself
/// going.
const TREE_MASK: u32 = libc::IN_CREATE
	| libc::IN_DELETE
	| libc::IN_MOVED_FROM
	| libc::IN_MOVED_TO
	| libc::IN_ATTRIB
	| libc::IN_CLOSE_WRITE
	| libc::IN_DELETE_SELF
	| libc::IN_MOVE_SELF
	| libc::IN_ONLYDIR;
/// What file watches listen for.
const FILE_MASK: u32 = libc::IN_MODIFY
	| libc::IN_ATTRIB
	| libc::IN_CLOSE_WRITE
	| libc::IN_DELETE_SELF
	| libc::IN_MOVE_SELF;
/// What file watches' folders listen for.
const FOLDER_MASK: u32 = libc::IN_CREATE
	| libc::IN_DELETE
	| libc::IN_MOVED_FROM
	| libc::IN_MOVED_TO
	| libc::IN_DELETE_SELF
	| libc::IN_MOVE_SELF
	| libc::IN_ONLYDIR;
/// How often a lost root is looked for again.
const ROOT_RETRY: Duration = Duration::from_secs(1);
/// `statfs` magic numbers of network file systems, whose remote changes
/// inotify never sees (NFS, SMB, CIFS, SMB2, AFS, Ceph, 9P).
const NETWORK_FS: [i64; 7] =
	[0x6969, 0x517b, 0xff53_4d42, 0xfe53_4d42, 0x5346_414f, 0x00c3_6400, 0x0102_1997];

/// An inotify descriptor, its wake eventfd and the stop flag.
struct Channel {
	/// The inotify descriptor.
	inotify: OwnedFd,
	/// Wakes the thread.
	wake:    OwnedFd,
	/// Asks the thread to exit.
	stop:    AtomicBool,
}

impl Channel {
	/// A fresh inotify instance and eventfd.
	fn new() -> io::Result<Self> {
		// SAFETY: creates descriptors owned below.
		let inotify = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
		if inotify < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: a fresh descriptor owned by nothing else.
		let inotify = unsafe { OwnedFd::from_raw_fd(inotify) };
		// SAFETY: as above.
		let wake = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
		if wake < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: as above.
		let wake = unsafe { OwnedFd::from_raw_fd(wake) };
		Ok(Self { inotify, wake, stop: AtomicBool::new(false) })
	}

	/// Wakes the thread.
	fn wake(&self) {
		wake(self.wake.as_raw_fd());
	}

	/// Waits up to `timeout` (none: forever) for events; false once asked
	/// to stop or on a failed wait.
	fn wait(&self, timeout: Option<Duration>) -> bool {
		let mut fds = [
			libc::pollfd { fd: self.inotify.as_raw_fd(), events: libc::POLLIN, revents: 0 },
			libc::pollfd { fd: self.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
		];
		let millis = timeout.map_or(-1, |wait| {
			libc::c_int::try_from(wait.as_millis().max(1)).unwrap_or(libc::c_int::MAX)
		});
		loop {
			// SAFETY: two live pollfds.
			let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, millis) };
			if ready >= 0 {
				break;
			}
			let error = io::Error::last_os_error();
			if error.kind() != io::ErrorKind::Interrupted {
				tracing::warn!(error = %error, "poll failed, the inotify thread exits");
				return false;
			}
		}
		if fds[1].revents != 0 {
			let mut count = 0u64;
			// SAFETY: reads the eventfd's 8-byte counter to reset it.
			let _ = unsafe { libc::read(self.wake.as_raw_fd(), (&raw mut count).cast(), 8) };
		}
		!self.stop.load(Ordering::Acquire)
	}

	/// Reads the pending events into `buf`; the bytes read (0 when none).
	fn read(&self, buf: &mut [u64]) -> usize {
		// SAFETY: `buf` is writable for its byte length.
		let read = unsafe {
			libc::read(self.inotify.as_raw_fd(), buf.as_mut_ptr().cast(), mem::size_of_val(buf))
		};
		usize::try_from(read).unwrap_or(0)
	}
}

/// Signals eventfd `fd`.
fn wake(fd: RawFd) {
	let one = 1u64;
	// SAFETY: writes 8 bytes to an eventfd.
	let _ = unsafe { libc::write(fd, (&raw const one).cast(), 8) };
}

/// One raw inotify event.
struct Raw<'a> {
	/// The watch.
	wd:   i32,
	/// `IN_*` bits.
	mask: u32,
	/// The entry's name, empty for the watched item itself.
	name: &'a [u8],
}

/// Calls `each` for every event in the first `len` bytes of `buf`.
fn parse(buf: &[u64], len: usize, mut each: impl FnMut(Raw<'_>)) {
	// SAFETY: `buf` holds `len` initialized bytes.
	let bytes = unsafe {
		std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len.min(mem::size_of_val(buf)))
	};
	let header = mem::size_of::<libc::inotify_event>();
	let mut at = 0;
	while at + header <= bytes.len() {
		// SAFETY: a whole header lies at `at` (read unaligned).
		let event = unsafe {
			bytes
				.as_ptr()
				.add(at)
				.cast::<libc::inotify_event>()
				.read_unaligned()
		};
		let name_len = event.len as usize;
		let end = (at + header + name_len).min(bytes.len());
		let name = &bytes[at + header..end];
		let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
		each(Raw { wd: event.wd, mask: event.mask, name });
		at = end;
	}
}

/// Whether `path`'s file system sees every change (not a network one).
fn local(path: &Path) -> bool {
	let Ok(path) = c_path(path) else {
		return true;
	};
	// SAFETY: plain data that `statfs` fills.
	let mut stat: libc::statfs = unsafe { mem::zeroed() };
	// SAFETY: a NUL-terminated path and a buffer of the right type.
	if unsafe { libc::statfs(path.as_ptr(), &raw mut stat) } < 0 {
		return true;
	}
	#[allow(
		clippy::unnecessary_cast,
		clippy::cast_lossless,
		reason = "f_type's width varies by target"
	)]
	let kind = stat.f_type as i64;
	!NETWORK_FS.contains(&kind)
}

/// A tree's directory watches.
#[derive(Default)]
struct Dirs {
	/// Each watch's directory.
	by_wd:     HashMap<i32, PathBuf>,
	/// Each directory's watch.
	by_path:   HashMap<PathBuf, i32>,
	/// The root has no watch (it went): look for it again.
	root_lost: bool,
}

/// State shared by a tree watch and its thread.
struct TreeShared {
	/// The descriptors.
	channel: Channel,
	/// The root.
	root:    PathBuf,
	/// The watches.
	dirs:    Mutex<Dirs>,
	/// No add failed for lack of watches and the volume is local.
	live:    AtomicBool,
	/// Where events go.
	feed:    Feed,
}

impl TreeShared {
	/// Watches `dir`; false when it could not be watched.
	fn add(&self, dir: &Path) -> bool {
		let Ok(c_dir) = c_path(dir) else {
			return false;
		};
		// SAFETY: a live inotify descriptor and a NUL-terminated path.
		let wd = unsafe {
			libc::inotify_add_watch(self.channel.inotify.as_raw_fd(), c_dir.as_ptr(), TREE_MASK)
		};
		if wd < 0 {
			let error = io::Error::last_os_error();
			if !matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::EACCES))
				&& self.live.swap(false, Ordering::AcqRel)
			{
				// Only the first failure: a full watch table fails every directory.
				tracing::warn!(error = %error, "cannot add an inotify watch");
			}
			return false;
		}
		let mut dirs = self.dirs.lock();
		// The same directory under another path (renamed, or reached through
		// a link): the newest path names it.
		if let Some(old) = dirs.by_wd.insert(wd, dir.to_path_buf())
			&& old != dir
		{
			dirs.by_path.remove(&old);
		}
		if let Some(old) = dirs.by_path.insert(dir.to_path_buf(), wd)
			&& old != wd
		{
			dirs.by_wd.remove(&old);
		}
		if dir == self.root {
			dirs.root_lost = false;
		}
		true
	}
}

/// A tree watched one directory at a time.
pub struct Tree {
	/// State shared with the thread.
	shared: Arc<TreeShared>,
	/// The event thread.
	thread: Option<JoinHandle<()>>,
}

impl Tree {
	/// inotify watches single directories.
	pub const RECURSIVE: bool = false;

	/// Watches `root` (absolute) alone.
	pub fn new(root: &Path, _latency: Duration, feed: Feed) -> io::Result<Self> {
		let channel = Channel::new()?;
		let shared = Arc::new(TreeShared {
			channel,
			root: root.to_path_buf(),
			dirs: Mutex::default(),
			live: AtomicBool::new(local(root)),
			feed,
		});
		let c_root = c_path(root)?;
		// SAFETY: a live inotify descriptor and a NUL-terminated path.
		let wd = unsafe {
			libc::inotify_add_watch(shared.channel.inotify.as_raw_fd(), c_root.as_ptr(), TREE_MASK)
		};
		if wd < 0 {
			return Err(io::Error::last_os_error());
		}
		{
			let mut dirs = shared.dirs.lock();
			dirs.by_wd.insert(wd, root.to_path_buf());
			dirs.by_path.insert(root.to_path_buf(), wd);
		}
		let thread = {
			let shared = Arc::clone(&shared);
			Builder::new("stencil-watch-inotify", Qos::User).spawn(move || run_tree(&shared))?
		};
		Ok(Self { shared, thread: Some(thread) })
	}

	/// Also watches `dir`.
	pub fn add(&self, dir: &Path) {
		self.shared.add(dir);
	}

	/// Stops watching `dir`.
	pub fn remove(&self, dir: &Path) {
		let mut dirs = self.shared.dirs.lock();
		if let Some(wd) = dirs.by_path.remove(dir) {
			dirs.by_wd.remove(&wd);
			// SAFETY: a watch of this live inotify descriptor.
			unsafe { libc::inotify_rm_watch(self.shared.channel.inotify.as_raw_fd(), wd) };
		}
	}

	/// Whether every add succeeded and the volume is local.
	pub fn live(&self) -> bool {
		self.shared.live.load(Ordering::Acquire)
	}
}

impl Drop for Tree {
	fn drop(&mut self) {
		self.shared.channel.stop.store(true, Ordering::Release);
		self.shared.channel.wake();
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::error!("the inotify tree watch thread panicked");
		}
	}
}

/// A tree's event loop: each event names its watched directory (or, for
/// the directory itself, its parent); an overflow asks for a rescan; a lost
/// root is looked for every second.
fn run_tree(shared: &TreeShared) {
	tracing::debug!("inotify tree watch thread started");
	let mut buf = vec![0u64; 8192];
	let mut timeout = None;
	while shared.channel.wait(timeout) {
		loop {
			let len = shared.channel.read(&mut buf);
			if len == 0 {
				break;
			}
			let mut dirs = shared.dirs.lock();
			let dirs = &mut *dirs;
			let mut dead: Vec<i32> = Vec::new();
			shared.feed.batch(|batch| {
				parse(&buf, len, |event| {
					if event.mask & libc::IN_Q_OVERFLOW != 0 {
						tracing::warn!("inotify queue overflowed, rescanning the tree");
						batch.push(&shared.root, Kind::Rescan);
						return;
					}
					let Some(dir) = dirs.by_wd.get(&event.wd) else {
						return;
					};
					let is_root = *dir == shared.root;
					let gone =
						event.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0;
					if !event.name.is_empty() {
						batch.push(dir, Kind::Dir);
					} else if is_root {
						if gone {
							batch.push(dir, Kind::Rescan);
						}
					} else if let Some(parent) = dir.parent() {
						batch.push(parent, Kind::Dir);
					}
					if gone {
						dead.push(event.wd);
					}
				});
			});
			for wd in dead {
				if let Some(dir) = dirs.by_wd.remove(&wd) {
					dirs.by_path.remove(&dir);
					if dir == shared.root {
						dirs.root_lost = true;
					}
				}
				// A moved directory's watch lives on under its new name: drop it.
				// SAFETY: a watch of this live inotify descriptor (a gone one
				// fails harmlessly).
				unsafe { libc::inotify_rm_watch(shared.channel.inotify.as_raw_fd(), wd) };
			}
		}
		let lost = shared.dirs.lock().root_lost;
		if lost && shared.add(&shared.root) {
			shared.feed.push(&shared.root, Kind::Rescan);
		}
		timeout = shared.dirs.lock().root_lost.then_some(ROOT_RETRY);
	}
	tracing::debug!("inotify tree watch thread exiting");
}

/// inotify watches of files and their folders.
pub struct Files {
	/// The watched files.
	pub set: Arc<Mutex<FileSet<Inotify>>>,
	/// The descriptors.
	channel: Arc<Channel>,
	/// The event thread.
	thread:  Option<JoinHandle<()>>,
}

impl Files {
	/// Starts the inotify instance and its thread.
	pub fn new(feed: Feed, regular: bool) -> io::Result<Self> {
		let channel = Arc::new(Channel::new()?);
		let os = Inotify { inotify: channel.inotify.as_raw_fd(), wake: channel.wake.as_raw_fd() };
		let set = Arc::new(Mutex::new(FileSet::new(os, feed, regular)));
		let thread = {
			let (set, channel) = (Arc::clone(&set), Arc::clone(&channel));
			Builder::new("stencil-watch-inotify", Qos::User)
				.spawn(move || run_files(&channel, &set))?
		};
		Ok(Self { set, channel, thread: Some(thread) })
	}
}

impl Drop for Files {
	fn drop(&mut self) {
		self.channel.stop.store(true, Ordering::Release);
		self.channel.wake();
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::error!("the inotify file watch thread panicked");
		}
	}
}

/// The files' event loop.
fn run_files(channel: &Channel, set: &Mutex<FileSet<Inotify>>) {
	tracing::debug!("inotify file watch thread started");
	let mut buf = vec![0u64; 1024];
	let mut timeout = set.lock().service();
	while channel.wait(timeout) {
		loop {
			let len = channel.read(&mut buf);
			if len == 0 {
				break;
			}
			let mut set = set.lock();
			// Repeats of one watch's unnamed change (a write in chunks) are one.
			let mut last: Option<(i32, bool)> = None;
			parse(&buf, len, |event| {
				if event.mask & libc::IN_Q_OVERFLOW != 0 {
					tracing::warn!("inotify queue overflowed, rescanning the files");
					set.rescan();
					last = None;
					return;
				}
				let id = Id::from(event.wd.cast_unsigned());
				if !event.name.is_empty() {
					set.change(id, Change::Entry(OsStr::from_bytes(event.name)));
					last = None;
					return;
				}
				let gone =
					event.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0;
				if last == Some((event.wd, gone)) {
					return;
				}
				last = Some((event.wd, gone));
				set.change(id, if gone { Change::Gone } else { Change::Changed });
			});
		}
		timeout = set.lock().service();
	}
	tracing::debug!("inotify file watch thread exiting");
}

/// The inotify side of [`FileSet`].
pub struct Inotify {
	/// The inotify descriptor.
	inotify: RawFd,
	/// The thread's wake eventfd.
	wake:    RawFd,
}

impl Inotify {
	/// Adds a watch of `path` for `mask`.
	fn watch(&self, path: &Path, mask: u32) -> Option<Id> {
		let path = c_path(path).ok()?;
		// SAFETY: a live inotify descriptor and a NUL-terminated path.
		let wd = unsafe { libc::inotify_add_watch(self.inotify, path.as_ptr(), mask) };
		(wd >= 0).then(|| Id::from(wd.cast_unsigned()))
	}
}

impl Os for Inotify {
	const DIR_SEES_WRITES: bool = false;

	fn watch_file(&mut self, path: &Path) -> Option<Id> {
		self.watch(path, FILE_MASK)
	}

	fn watch_dir(&mut self, dir: &Path) -> Option<Id> {
		self.watch(dir, FOLDER_MASK)
	}

	fn unwatch(&mut self, id: Id) {
		if let Ok(wd) = u32::try_from(id) {
			// SAFETY: a watch of this live descriptor (a gone one fails
			// harmlessly).
			unsafe { libc::inotify_rm_watch(self.inotify, wd.cast_signed()) };
		}
	}

	fn wake(&self) {
		wake(self.wake);
	}
}

/// `path` as a NUL-terminated C string.
fn c_path(path: &Path) -> io::Result<CString> {
	CString::new(path.as_os_str().as_bytes()).map_err(|_| {
		io::Error::new(io::ErrorKind::InvalidInput, stencil_i18n::tr!("watch.nul").into_owned())
	})
}
