//! macOS: `FSEvents` for trees (one recursive, directory-granularity stream
//! on a private serial dispatch queue) and kqueue `EVFILT_VNODE` for files
//! (one thread, woken by an `EVFILT_USER` event).

use std::{
	ffi::{CStr, CString, c_char, c_void},
	io, mem,
	os::{
		fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
		unix::ffi::OsStrExt,
	},
	path::Path,
	ptr, slice,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	thread::JoinHandle,
	time::Duration,
};

use dispatch2::{DispatchQueue, DispatchRetained};
use objc2_core_foundation::{CFArray, CFString};
use parking_lot::Mutex;
use stencil_thread::{Builder, Qos};

use super::{
	Feed, Kind,
	files::{Change, FileSet, Id, Os},
};

/// `FSEventStreamRef`.
type StreamRef = *mut c_void;

/// `FSEventStreamContext`.
#[repr(C)]
struct StreamContext {
	/// Always 0.
	version:          isize,
	/// Handed to the callback.
	info:             *mut c_void,
	/// Retains `info` (unused: the tree owns it).
	retain:           *const c_void,
	/// Releases `info` (unused).
	release:          *const c_void,
	/// Describes `info` (unused).
	copy_description: *const c_void,
}

/// `FSEventStreamCallback`.
type StreamCallback = unsafe extern "C" fn(
	stream: StreamRef,
	info: *mut c_void,
	count: usize,
	paths: *mut c_void,
	flags: *const u32,
	ids: *const u64,
);

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
	fn FSEventStreamCreate(
		allocator: *const c_void,
		callback: StreamCallback,
		context: *mut StreamContext,
		paths: *const c_void,
		since: u64,
		latency: f64,
		flags: u32,
	) -> StreamRef;
	fn FSEventStreamSetDispatchQueue(stream: StreamRef, queue: *mut c_void);
	fn FSEventStreamStart(stream: StreamRef) -> u8;
	fn FSEventStreamStop(stream: StreamRef);
	fn FSEventStreamInvalidate(stream: StreamRef);
	fn FSEventStreamRelease(stream: StreamRef);
}

/// `kFSEventStreamEventIdSinceNow`.
const SINCE_NOW: u64 = u64::MAX;
/// `kFSEventStreamCreateFlagNoDefer`: the first event after a quiet spell
/// comes at once (the pump does the batching).
const NO_DEFER: u32 = 0x02;
/// `kFSEventStreamCreateFlagWatchRoot`: report the root moving or going.
const WATCH_ROOT: u32 = 0x04;
/// `kFSEventStreamEventFlagMustScanSubDirs`.
const MUST_SCAN_SUB_DIRS: u32 = 0x01;
/// `kFSEventStreamEventFlagUserDropped`.
const USER_DROPPED: u32 = 0x02;
/// `kFSEventStreamEventFlagKernelDropped`.
const KERNEL_DROPPED: u32 = 0x04;
/// `kFSEventStreamEventFlagHistoryDone`.
const HISTORY_DONE: u32 = 0x10;
/// `kFSEventStreamEventFlagRootChanged`.
const ROOT_CHANGED: u32 = 0x20;
/// `kFSEventStreamEventFlagMount`.
const MOUNT: u32 = 0x40;
/// `kFSEventStreamEventFlagUnmount`.
const UNMOUNT: u32 = 0x80;

/// The stream callback's state.
struct Context {
	/// Where events go.
	feed:    Feed,
	/// The root as the caller spelled it.
	root:    Vec<u8>,
	/// The root as the kernel spells it (`/private/var/…`, on-disk case),
	/// which `FSEvents` reports.
	real:    Vec<u8>,
	/// Mapped paths, reused between events.
	scratch: Mutex<Vec<u8>>,
}

impl Context {
	/// `raw` (an event path) under `root` as the caller spelled it, or none
	/// outside the root.
	fn map<'a>(&self, raw: &[u8], out: &'a mut Vec<u8>) -> Option<&'a Path> {
		let raw = match raw {
			[rest @ .., b'/'] if !rest.is_empty() => rest,
			raw => raw,
		};
		let rest = [&self.real, &self.root].into_iter().find_map(|prefix| {
			raw.strip_prefix(prefix.as_slice())
				.filter(|rest| rest.is_empty() || rest[0] == b'/' || prefix.ends_with(b"/"))
		})?;
		out.clear();
		out.extend_from_slice(&self.root);
		out.extend_from_slice(rest);
		Some(Path::new(std::ffi::OsStr::from_bytes(out)))
	}
}

/// A recursive `FSEvents` stream of a tree.
pub struct Tree {
	/// The stream.
	stream:  StreamRef,
	/// The serial queue its callbacks run on.
	queue:   DispatchRetained<DispatchQueue>,
	/// The callback's state, freed after the stream.
	context: *mut Context,
	/// The volume reports every change (local).
	local:   bool,
}

// SAFETY: the stream is only started and torn down (on drop); callbacks run
// on its own serial queue and touch only `Context`, which is `Sync`.
unsafe impl Send for Tree {}
// SAFETY: `&Tree` offers only `live`, a plain read.
unsafe impl Sync for Tree {}

impl Tree {
	/// `FSEvents` covers the whole tree.
	pub const RECURSIVE: bool = true;

	/// Starts the stream on `root` (absolute).
	pub fn new(root: &Path, latency: Duration, feed: Feed) -> io::Result<Self> {
		let c_root = c_path(root)?;
		let dir = open(&c_root, libc::O_RDONLY | libc::O_DIRECTORY)?;
		let real = get_path(&dir)?;
		let local = is_local(&dir);
		drop(dir);
		let root_bytes = root.as_os_str().as_bytes().to_vec();
		let real_str = std::str::from_utf8(&real).map_err(|_| {
			io::Error::new(
				io::ErrorKind::InvalidInput,
				stencil_i18n::tr!("watch.root_encoding", encoding = "UTF-8"),
			)
		})?;
		let paths = CFArray::from_retained_objects(&[CFString::from_str(real_str)]);
		let context = Box::into_raw(Box::new(Context {
			feed,
			root: root_bytes,
			real,
			scratch: Mutex::new(Vec::new()),
		}));
		let mut stream_context = StreamContext {
			version:          0,
			info:             context.cast(),
			retain:           ptr::null(),
			release:          ptr::null(),
			copy_description: ptr::null(),
		};
		// SAFETY: the context is copied by the call; `paths` is a CFArray of
		// CFStrings; `context` stays alive until after the stream is released.
		let stream = unsafe {
			FSEventStreamCreate(
				ptr::null(),
				callback,
				&raw mut stream_context,
				ptr::from_ref(&*paths).cast(),
				SINCE_NOW,
				latency.as_secs_f64(),
				NO_DEFER | WATCH_ROOT,
			)
		};
		if stream.is_null() {
			// SAFETY: allocated above and never shared.
			drop(unsafe { Box::from_raw(context) });
			return Err(io::Error::other(stencil_i18n::tr!(
				"watch.operation",
				operation = "FSEventStreamCreate",
			)));
		}
		let queue = DispatchQueue::new("stencil.watch.fsevents", None);
		// SAFETY: a live stream and a live serial queue.
		let started = unsafe {
			FSEventStreamSetDispatchQueue(stream, ptr::from_ref(&*queue).cast_mut().cast());
			FSEventStreamStart(stream) != 0
		};
		let tree = Self { stream, queue, context, local };
		if started {
			Ok(tree)
		} else {
			Err(io::Error::other(stencil_i18n::tr!(
				"watch.operation",
				operation = "FSEventStreamStart",
			)))
		}
	}

	/// No-op: the stream is recursive.
	#[expect(
		clippy::unused_self,
		clippy::missing_const_for_fn,
		reason = "the API of Linux's per-directory watches"
	)]
	pub fn add(&self, _dir: &Path) {}

	/// No-op: the stream is recursive.
	#[expect(
		clippy::unused_self,
		clippy::missing_const_for_fn,
		reason = "the API of Linux's per-directory watches"
	)]
	pub fn remove(&self, _dir: &Path) {}

	/// Whether the volume is local (`FSEvents` misses other machines'
	/// changes on network volumes).
	#[expect(clippy::missing_const_for_fn, reason = "not const on other platforms")]
	pub fn live(&self) -> bool {
		self.local
	}
}

impl Drop for Tree {
	fn drop(&mut self) {
		// SAFETY: the stream is live; stopping and invalidating it unschedules
		// it, and the empty synchronous block waits out any callback already
		// on the queue before the context is freed.
		unsafe {
			FSEventStreamStop(self.stream);
			FSEventStreamInvalidate(self.stream);
			self.queue.exec_sync(|| {});
			FSEventStreamRelease(self.stream);
			drop(Box::from_raw(self.context));
		}
	}
}

/// The stream's callback: each event path is a directory whose entries
/// changed; dropped events and a moved root ask for a rescan.
unsafe extern "C" fn callback(
	_stream: StreamRef,
	info: *mut c_void,
	count: usize,
	paths: *mut c_void,
	flags: *const u32,
	_ids: *const u64,
) {
	// SAFETY: FSEvents hands the context given at creation and `count` C
	// string paths and flags.
	let (context, paths, flags) = unsafe {
		(
			&*info.cast::<Context>(),
			slice::from_raw_parts(paths.cast::<*const c_char>(), count),
			slice::from_raw_parts(flags, count),
		)
	};
	let mut scratch = context.scratch.lock();
	context.feed.batch(|batch| {
		for (&path, &flag) in paths.iter().zip(flags) {
			if flag & HISTORY_DONE != 0 {
				continue;
			}
			let root = Path::new(std::ffi::OsStr::from_bytes(&context.root));
			if flag & (USER_DROPPED | KERNEL_DROPPED | ROOT_CHANGED) != 0 {
				if flag & (USER_DROPPED | KERNEL_DROPPED) != 0 {
					tracing::warn!(flags = flag, "fsevents dropped events, rescanning");
				}
				batch.push(root, Kind::Rescan);
				continue;
			}
			// SAFETY: FSEvents' paths are NUL-terminated.
			let raw = unsafe { CStr::from_ptr(path) }.to_bytes();
			let Some(mapped) = context.map(raw, &mut scratch) else {
				continue;
			};
			let kind = if flag & (MUST_SCAN_SUB_DIRS | MOUNT | UNMOUNT) != 0 {
				Kind::Rescan
			} else {
				Kind::Dir
			};
			batch.push(mapped, kind);
		}
	});
}

/// kqueue vnode watches of files and their folders.
pub struct Files {
	/// The watched files.
	pub set: Arc<Mutex<FileSet<Kq>>>,
	/// The queue (closed after the thread exits).
	kq:      Arc<OwnedFd>,
	/// Asks the thread to exit.
	stop:    Arc<AtomicBool>,
	/// The event thread.
	thread:  Option<JoinHandle<()>>,
}

impl Files {
	/// Starts the kqueue and its thread.
	pub fn new(feed: Feed, regular: bool) -> io::Result<Self> {
		// SAFETY: creates a descriptor this takes ownership of.
		let raw = unsafe { libc::kqueue() };
		if raw < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: a fresh descriptor owned by nothing else.
		let kq = Arc::new(unsafe { OwnedFd::from_raw_fd(raw) });
		crate::fd::set_on_exec(&*kq, crate::fd::OnExec::Close)?;
		register(raw, &user_event(libc::EV_ADD | libc::EV_CLEAR, 0))?;
		let set = Arc::new(Mutex::new(FileSet::new(Kq { kq: raw }, feed, regular)));
		let stop = Arc::new(AtomicBool::new(false));
		let thread = {
			let (set, stop, kq) = (Arc::clone(&set), Arc::clone(&stop), Arc::clone(&kq));
			Builder::new("stencil-watch-kqueue", Qos::User)
				.spawn(move || run(kq.as_raw_fd(), &set, &stop))?
		};
		Ok(Self { set, kq, stop, thread: Some(thread) })
	}
}

impl Drop for Files {
	fn drop(&mut self) {
		self.stop.store(true, Ordering::Release);
		if let Err(error) = register(self.kq.as_raw_fd(), &user_event(0, libc::NOTE_TRIGGER)) {
			tracing::warn!(error = %error, "cannot wake the kqueue thread");
		}
		if let Some(thread) = self.thread.take()
			&& thread.join().is_err()
		{
			tracing::error!("the kqueue watch thread panicked");
		}
	}
}

/// The event loop: waits for vnode events (or the next poll) and hands
/// them to the set.
fn run(kq: RawFd, set: &Mutex<FileSet<Kq>>, stop: &AtomicBool) {
	// SAFETY: plain data.
	let mut events: [libc::kevent; 32] = unsafe { mem::zeroed() };
	tracing::debug!("kqueue watch thread started");
	let mut timeout = set.lock().service();
	loop {
		let spec = timeout.map(|wait| libc::timespec {
			tv_sec:  libc::time_t::try_from(wait.as_secs()).unwrap_or(libc::time_t::MAX),
			tv_nsec: libc::c_long::from(wait.subsec_nanos()),
		});
		let spec_ptr = spec.as_ref().map_or(ptr::null(), ptr::from_ref);
		// SAFETY: `events` has room for its length; `spec_ptr` is null or
		// points at a live timespec.
		let count = unsafe {
			libc::kevent(
				kq,
				ptr::null(),
				0,
				events.as_mut_ptr(),
				events.len() as libc::c_int,
				spec_ptr,
			)
		};
		if stop.load(Ordering::Acquire) {
			tracing::debug!("kqueue watch thread exiting");
			return;
		}
		if count < 0 {
			let error = io::Error::last_os_error();
			if error.kind() == io::ErrorKind::Interrupted {
				continue;
			}
			tracing::warn!(error = %error, "kevent failed, the kqueue watch thread exits");
			return;
		}
		let mut set = set.lock();
		for event in &events[..usize::try_from(count).unwrap_or(0)] {
			if event.filter == libc::EVFILT_USER {
				continue;
			}
			let gone = event.fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE) != 0;
			set.change(event.ident as Id, if gone { Change::Gone } else { Change::Changed });
		}
		timeout = set.service();
	}
}

/// The kqueue side of [`FileSet`]: one `O_EVTONLY` descriptor per watch.
pub struct Kq {
	/// The queue.
	kq: RawFd,
}

impl Kq {
	/// Opens `path` for events and registers `fflags` for it.
	fn watch(&self, path: &Path, fflags: u32) -> Option<Id> {
		let fd = open(&c_path(path).ok()?, libc::O_EVTONLY).ok()?;
		let raw = fd.as_raw_fd();
		// SAFETY: plain data, filled below.
		let mut change: libc::kevent = unsafe { mem::zeroed() };
		change.ident = raw as usize;
		change.filter = libc::EVFILT_VNODE;
		change.flags = libc::EV_ADD | libc::EV_CLEAR;
		change.fflags = fflags;
		if let Err(error) = register(self.kq, &change) {
			tracing::warn!(error = %error, "cannot register a kqueue watch");
			return None;
		}
		// The descriptor lives until `unwatch` closes it.
		mem::forget(fd);
		Some(raw as Id)
	}
}

impl Os for Kq {
	const DIR_SEES_WRITES: bool = false;

	fn watch_file(&mut self, path: &Path) -> Option<Id> {
		self.watch(
			path,
			libc::NOTE_WRITE
				| libc::NOTE_EXTEND
				| libc::NOTE_ATTRIB
				| libc::NOTE_DELETE
				| libc::NOTE_RENAME
				| libc::NOTE_REVOKE,
		)
	}

	fn watch_dir(&mut self, dir: &Path) -> Option<Id> {
		self.watch(dir, libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE)
	}

	fn unwatch(&mut self, id: Id) {
		// SAFETY: `id` is a descriptor `watch` opened and kept; closing it
		// removes its kqueue registration.
		unsafe { libc::close(id as RawFd) };
	}

	fn wake(&self) {
		if let Err(error) = register(self.kq, &user_event(0, libc::NOTE_TRIGGER)) {
			tracing::warn!(error = %error, "cannot wake the kqueue thread");
		}
	}
}

/// The `EVFILT_USER` wake event with `flags` and `fflags`.
const fn user_event(flags: u16, fflags: u32) -> libc::kevent {
	// SAFETY: plain data, filled below.
	let mut event: libc::kevent = unsafe { mem::zeroed() };
	event.filter = libc::EVFILT_USER;
	event.flags = flags;
	event.fflags = fflags;
	event
}

/// Applies one change to kqueue `kq`.
fn register(kq: RawFd, change: &libc::kevent) -> io::Result<()> {
	// SAFETY: one change in, no events out.
	let done = unsafe { libc::kevent(kq, change, 1, ptr::null_mut(), 0, ptr::null()) };
	if done < 0 {
		Err(io::Error::last_os_error())
	} else {
		Ok(())
	}
}

/// Opens `path` with `flags` (close-on-exec).
fn open(path: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
	// SAFETY: a NUL-terminated path; the descriptor is owned below.
	let fd = unsafe { libc::open(path.as_ptr(), flags | libc::O_CLOEXEC) };
	if fd < 0 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: a fresh descriptor owned by nothing else.
	Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The kernel's path of an open descriptor (`F_GETPATH`: symbolic links
/// and firmlinks resolved, on-disk case).
fn get_path(fd: &OwnedFd) -> io::Result<Vec<u8>> {
	let mut buf = vec![0u8; libc::PATH_MAX as usize];
	// SAFETY: `buf` holds `MAXPATHLEN` bytes as `F_GETPATH` requires.
	if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } < 0 {
		return Err(io::Error::last_os_error());
	}
	let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
	buf.truncate(len);
	Ok(buf)
}

/// Whether `fd`'s volume is local (`MNT_LOCAL`).
fn is_local(fd: &OwnedFd) -> bool {
	// SAFETY: plain data that `fstatfs` fills.
	let mut stat: libc::statfs = unsafe { mem::zeroed() };
	// SAFETY: a live descriptor and a buffer of the right type.
	if unsafe { libc::fstatfs(fd.as_raw_fd(), &raw mut stat) } < 0 {
		return true;
	}
	stat.f_flags & libc::MNT_LOCAL as u32 != 0
}

/// `path` as a NUL-terminated C string.
fn c_path(path: &Path) -> io::Result<CString> {
	CString::new(path.as_os_str().as_bytes()).map_err(|_| {
		io::Error::new(io::ErrorKind::InvalidInput, stencil_i18n::tr!("watch.nul").into_owned())
	})
}
