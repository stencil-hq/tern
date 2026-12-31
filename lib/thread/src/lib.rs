//! Threads in an explicit quality-of-service class.
//!
//! macOS schedules a thread by its QoS class. One started without a class
//! runs in the default class, the one compilers run in: it may sit on an
//! efficiency core and, on a busy machine, wait tens of milliseconds for a
//! core. So every thread the workspace starts names its [`Qos`]:
//!
//! - [`Builder`]: a dedicated named thread, for long-lived loops that block
//!   (sockets, pipes, child processes, channels, the network, locks held across
//!   I/O).
//! - [`mod@blocking`]: recycled threads for one-off blocking calls (a name
//!   lookup, a sync library's request, waiting on a child), which start no
//!   thread once the pool has grown and wait for a busy one when the OS refuses
//!   a new thread.
//! - [`pool`]: a shared rayon pool per class, for short CPU-bound jobs
//!   (decoding, highlighting, planning, filtering). A job that blocks holds a
//!   pool thread hostage and stalls every job queued behind it; give it a
//!   [`Builder`] thread instead.
//! - [`fan_out`]: short CPU-bound batches a frame waits on; the calling thread
//!   works too, rather than waiting for a pool thread to start.
//! - [`PriorityMutex`]: for state the UI thread takes every frame and shares
//!   with lower-QoS threads.
//!
//! Async I/O (a tokio runtime per class, async child processes, bounded
//! helper-program output) lives in `stencil-os`, so this crate needs no tokio.
//!
//! Whatever runs there hands results to the thread that owns the state (a
//! window's UI thread) through a channel and a [`Wake`].
//!
//! `clippy.toml` bans `std::thread::spawn` and its kin, so new threads come
//! through here. Elsewhere than macOS the class is a no-op; a thread that
//! feeds or drains a sound device also takes [`audio`] priority, which
//! Windows needs. With the `ureq` feature, [`mod@ureq`] gives ureq agents
//! whose name lookups run on the blocking pool.
//!
//! # Example
//!
//! ```ignore
//! use rayon::prelude::*;
//! use stencil_thread::{Builder, Qos, fan_out, pool};
//!
//! let reader = Builder::new("pty-reader", Qos::User).spawn(move || drain(pty))?;
//! pool(Qos::Background).spawn(move || index(root));
//! let thumbs: Vec<_> = pool(Qos::User).install(|| paths.par_iter().map(decode).collect());
//! fan_out(Qos::Interactive, glyphs.chunks_mut(16), rasterize);
//! ```

#[cfg(native)]
use std::sync::{
	LazyLock,
	atomic::{AtomicUsize, Ordering},
};
#[cfg(native)]
use std::{any::Any, fmt, marker::PhantomData, panic, time::Duration};
use std::{
	io,
	sync::Arc,
	thread::{self, JoinHandle, Scope, ScopedJoinHandle},
};

#[cfg(native)]
use parking_lot::Condvar;
use parking_lot::Mutex;

#[cfg(native)]
pub mod blocking;
#[cfg(any(target_os = "linux", test))]
mod commit;
mod lock;
#[cfg(all(native, feature = "ureq"))]
pub mod ureq;

#[cfg(any(target_os = "linux", test))]
pub use commit::CommitGate;
pub use lock::{PriorityMutex, PriorityMutexGuard, RawPriorityMutex};

/// Wakes the thread that owns a worker's results, from any thread.
///
/// The worker queues what it has (a channel, shared state), then calls
/// [`Wake::wake`], and the owner drains on its own thread soon after (for a
/// window, its `Doc::refresh` on the UI thread).
///
/// Several wakes may end in one drain, so the owner takes everything queued
/// rather than one item per wake. A worker producing in bursts wakes once
/// per batch, not per item.
///
/// A field that may have nobody to wake yet is a `Wake` defaulting to
/// [`Wake::Noop`], not an `Option<Wake>`; one shared with workers before its
/// owner exists is a [`Later`].
///
/// # Example
///
/// ```ignore
/// let (tx, woken) = flume::bounded(1);
/// worker.set_wake(Wake::Channel(tx));
/// while woken.recv().is_ok() {
/// 	worker.drain();
/// }
/// ```
#[derive(Clone, Default)]
pub enum Wake {
	/// Wakes nobody: the owner polls on its own schedule (tests, one-shot
	/// tools, a worker started before its owner exists).
	#[default]
	Noop,
	/// Sends `()` on a channel the owner waits on (headless sessions, worker
	/// loops). A full bounded channel already holds a pending wake, so
	/// `flume::bounded(1)` coalesces wakes; a closed one is ignored.
	Channel(flume::Sender<()>),
	/// Calls a function: a window's event-loop proxy, or a wake composed from
	/// others (marking which source has news before waking the owner).
	Fn(Arc<dyn Fn() + Send + Sync>),
	/// Wakes whatever its [`Later`] is set to, once it is.
	Later(Later),
}

impl Wake {
	/// A wake that calls `f`.
	pub fn new(f: impl Fn() + Send + Sync + 'static) -> Self {
		Self::Fn(Arc::new(f))
	}

	/// Wakes the owner.
	pub fn wake(&self) {
		match self {
			Self::Noop => {},
			Self::Channel(tx) => {
				let _ = tx.try_send(());
			},
			Self::Fn(f) => f(),
			Self::Later(later) => later.wake(),
		}
	}
}

/// A [`Wake`] target set after workers were handed the wake.
///
/// A worker started before its window exists wakes [`Wake::Later`], and the
/// window sets the target once it has one. A wake before that is held, and
/// [`Later::set`] delivers it. Clones share the target.
#[derive(Clone, Default)]
pub struct Later(Arc<Mutex<Slot>>);

/// Where a [`Later`] stands.
enum Slot {
	/// Not set yet; `true` once something woke it meanwhile.
	Unset(bool),
	/// Set to this wake.
	Set(Wake),
}

impl Default for Slot {
	fn default() -> Self {
		Self::Unset(false)
	}
}

impl Drop for Slot {
	fn drop(&mut self) {
		// Releasing the last handle to a long chain must be iterative too.
		let Self::Set(target) = self else { return };
		while let Wake::Later(next) = std::mem::take(target) {
			let Some(mut slot) = Arc::into_inner(next.0) else {
				break;
			};
			let Self::Set(link) = slot.get_mut() else {
				break;
			};
			*target = std::mem::take(link);
		}
	}
}

// Serialize the cycle check with installation, including competing A → B
// and B → A sets. An ordinary wake needs only its own slot lock.
static LINKS: Mutex<()> = Mutex::new(());

impl Later {
	/// Routes wakes to `target` from now on, waking it at once when a wake
	/// arrived before. A link that would form a cycle is ignored, leaving
	/// the previous target or pending wake intact.
	pub fn set(&self, target: Wake) {
		let links = LINKS.lock();
		if let Wake::Later(next) = &target
			&& next.reaches(self)
		{
			return;
		}
		let mut slot = self.0.lock();
		let missed = matches!(*slot, Slot::Unset(true)).then(|| target.clone());
		let old = std::mem::replace(&mut *slot, Slot::Set(target));
		// Both the callback and dropping a replaced callback can set a wake.
		drop(slot);
		drop(links);
		drop(old);
		if let Some(wake) = missed {
			wake.wake();
		}
	}

	/// Follows the current links without recording a wake on an unset slot.
	fn reaches(&self, destination: &Self) -> bool {
		let mut at = self.clone();
		while !Arc::ptr_eq(&at.0, &destination.0) {
			let next = match &*at.0.lock() {
				Slot::Set(Wake::Later(next)) => next.clone(),
				_ => return false,
			};
			at = next;
		}
		true
	}

	/// Takes one step, remembering a wake that arrived before [`Self::set`].
	fn target(&self) -> Wake {
		match &mut *self.0.lock() {
			Slot::Unset(missed) => {
				*missed = true;
				Wake::Noop
			},
			Slot::Set(target) => target.clone(),
		}
	}

	fn wake(&self) {
		let mut target = self.target();
		if matches!(target, Wake::Later(_)) {
			// Keep a moving chain from leading us back to a previous slot.
			let _links = LINKS.lock();
			while let Wake::Later(next) = target {
				target = next.target();
			}
		}
		target.wake();
	}
}

/// The scheduling class a thread runs in.
///
/// Pick by who waits: the frame, the user, a user watching its progress, or
/// nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Qos {
	/// The thread drawing frames, work a frame waits on (planning a canvas
	/// while the main thread blocks for it), and threads that feed or drain a
	/// sound device (with [`audio`]). macOS gives an app's main
	/// thread this class only when Launch Services starts it; started from a
	/// shell, it must ask ([`set`]) and lift the cap on its classes
	/// ([`uncap`]).
	Interactive,
	/// Work a user is waiting on: a pseudoterminal's output, typed keys, a
	/// search, diff, file or request they started, the loops carrying any of
	/// those to a window.
	User,
	/// Work a user watches progress through but does not wait on: a
	/// download, unpacking or rebuilding an update with its progress shown.
	/// macOS throttles its disk I/O lightly and, unlike [`Qos::Background`],
	/// keeps it running on a busy machine.
	Utility,
	/// Work nobody waits on: indexing, watching for changes that are not
	/// shown at once, prefetching, update checks, telemetry, flushing logs,
	/// reaping children. macOS also throttles its disk and network I/O.
	Background,
}

#[cfg(native)]
impl Qos {
	/// The class's lowercase name, used in thread names here and by
	/// `stencil-os` for its runtime threads.
	pub const fn name(self) -> &'static str {
		match self {
			Self::Interactive => "interactive",
			Self::User => "user",
			Self::Utility => "utility",
			Self::Background => "background",
		}
	}
}

/// Puts the calling thread in `qos`.
///
/// For threads this crate did not start: the main thread (the macOS host
/// raises it to [`Qos::Interactive`]). [`Builder`] and [`pool`] threads set
/// their class themselves; a dedicated thread may also call it to do a
/// stretch of work in another class and then return to its own. In a
/// process macOS caps, a class above the default takes effect only once
/// [`uncap`] lifted the cap.
#[cfg_attr(
	not(target_os = "macos"),
	expect(clippy::missing_const_for_fn, reason = "the macOS body sets the QoS class")
)]
pub fn set(qos: Qos) {
	#[cfg(target_os = "macos")]
	{
		use libc::qos_class_t::{
			QOS_CLASS_BACKGROUND, QOS_CLASS_USER_INITIATED, QOS_CLASS_USER_INTERACTIVE,
			QOS_CLASS_UTILITY,
		};
		let class = match qos {
			Qos::Interactive => QOS_CLASS_USER_INTERACTIVE,
			Qos::User => QOS_CLASS_USER_INITIATED,
			Qos::Utility => QOS_CLASS_UTILITY,
			Qos::Background => QOS_CLASS_BACKGROUND,
		};
		// SAFETY: sets the calling thread's own class; no pointers.
		let status = unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
		if status != 0 {
			tracing::debug!(status, ?qos, "cannot set the thread's QoS class");
		}
	}
	#[cfg(not(target_os = "macos"))]
	let _ = qos;
}

/// The calling thread's audio priority ([`audio`]), given back on drop.
#[cfg(native)]
#[derive(Debug)]
pub struct AudioPriority {
	/// The multimedia class registration; null when Windows refused it.
	#[cfg(windows)]
	task:    windows_sys::Win32::Foundation::HANDLE,
	/// The priority belongs to the thread that asked: neither Send nor Sync.
	_thread: PhantomData<*const ()>,
}

/// Runs the calling thread at the system's audio priority until the guard
/// drops, so work filling every core cannot make sound run dry.
///
/// For threads that capture, encode or play live sound and do little work per
/// wake; start them in [`Qos::Interactive`], which is all macOS needs. Windows
/// schedules them through its multimedia class service. A no-op elsewhere.
#[cfg(native)]
#[must_use = "the priority ends when the guard drops"]
#[cfg_attr(
	not(windows),
	expect(clippy::missing_const_for_fn, reason = "the Windows body registers the thread")
)]
pub fn audio() -> AudioPriority {
	#[cfg(windows)]
	let task = {
		use windows_sys::{Win32::System::Threading::AvSetMmThreadCharacteristicsW, core::w};
		let mut index = 0;
		// SAFETY: the task name is a NUL-terminated constant and `index` is
		// writable for the call.
		let task = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &raw mut index) };
		if task.is_null() {
			tracing::debug!(error = %io::Error::last_os_error(), "cannot raise the audio thread");
		}
		task
	};
	AudioPriority {
		#[cfg(windows)]
		task,
		_thread: PhantomData,
	}
}

#[cfg(windows)]
impl Drop for AudioPriority {
	fn drop(&mut self) {
		if !self.task.is_null() {
			// SAFETY: the handle came from this thread's registration (the
			// guard cannot leave it) and is given back once.
			unsafe {
				windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.task)
			};
		}
	}
}

/// Lets this process's threads run in the classes they ask for.
///
/// A macOS process started by an app rather than by Launch Services or
/// launchd (Tern's session daemon spawned by a window, an app run from a
/// terminal) takes the app's type but not its role, and macOS runs every
/// thread of a role-less app in the default class at most, the class
/// compilers run in: [`set`] to [`Qos::User`] or [`Qos::Interactive`]
/// changes nothing, and on a busy machine the thread waits behind a build
/// for a core. This gives the process the default app role (an app that may
/// or may not be in front), which has no cap. A role the system gave stays,
/// and the processes this one starts begin without one, capped as before.
///
/// For long-lived processes a user waits on, with the main thread already
/// in its class: once the cap is gone, a thread whose class was never set
/// (an app's main thread, threads started outside this crate) may run as
/// high as [`Qos::Interactive`]. Elsewhere than macOS a no-op.
#[cfg_attr(
	not(target_os = "macos"),
	expect(clippy::missing_const_for_fn, reason = "the macOS body sets the task's role")
)]
pub fn uncap() {
	#[cfg(target_os = "macos")]
	{
		/// `TASK_CATEGORY_POLICY`: the task's role, one integer.
		const CATEGORY: u32 = 1;
		/// `TASK_UNSPECIFIED`: no role, as every process starts.
		const UNSPECIFIED: i32 = 0;
		/// `TASK_DEFAULT_APPLICATION`: an app that may or may not be in front.
		const DEFAULT_APPLICATION: i32 = 7;
		unsafe extern "C" {
			/// The task's own port.
			static mach_task_self_: libc::mach_port_t;
			fn task_policy_get(
				task: libc::mach_port_t,
				flavor: u32,
				info: *mut i32,
				count: *mut u32,
				get_default: *mut libc::c_int,
			) -> libc::kern_return_t;
			fn task_policy_set(
				task: libc::mach_port_t,
				flavor: u32,
				info: *mut i32,
				count: u32,
			) -> libc::kern_return_t;
		}
		let mut role = UNSPECIFIED;
		let mut count = 1;
		// False: the role the task has, not the one it would start with.
		let mut default = 0;
		// SAFETY: reads this task's current role into `role`, one integer as
		// `count` says; the port is this task's own.
		let status = unsafe {
			task_policy_get(mach_task_self_, CATEGORY, &raw mut role, &raw mut count, &raw mut default)
		};
		if status != libc::KERN_SUCCESS || role != UNSPECIFIED {
			return;
		}
		let mut role = DEFAULT_APPLICATION;
		// SAFETY: sets this task's own role from one integer; no pointer is
		// kept past the call.
		let status = unsafe { task_policy_set(mach_task_self_, CATEGORY, &raw mut role, 1) };
		if status != libc::KERN_SUCCESS {
			tracing::debug!(status, "cannot give the task an app role");
		}
	}
}

/// A dedicated named thread in a [`Qos`] class; `std::thread::Builder` with
/// a mandatory name and class.
#[derive(Debug)]
pub struct Builder {
	inner: thread::Builder,
	qos:   Qos,
}

impl Builder {
	/// A thread named `name` (shown by debuggers, profilers and traces)
	/// running in `qos`.
	pub fn new(name: impl Into<String>, qos: Qos) -> Self {
		Self { inner: thread::Builder::new().name(name.into()), qos }
	}

	/// Gives the thread a stack of `bytes` instead of the platform default.
	pub fn stack_size(self, bytes: usize) -> Self {
		Self { inner: self.inner.stack_size(bytes), ..self }
	}

	/// Starts the thread running `f`.
	///
	/// # Errors
	///
	/// The OS refused to create the thread (out of memory or thread slots).
	#[expect(clippy::disallowed_methods, reason = "the one place dedicated threads start")]
	pub fn spawn<F, T>(self, f: F) -> io::Result<JoinHandle<T>>
	where
		F: FnOnce() -> T + Send + 'static,
		T: Send + 'static,
	{
		let qos = self.qos;
		self.inner.spawn(move || {
			set(qos);
			f()
		})
	}

	/// Starts the thread running `f` inside `scope`, so it may borrow from
	/// the caller (see [`std::thread::scope`]).
	///
	/// # Errors
	///
	/// The OS refused to create the thread (out of memory or thread slots).
	#[expect(clippy::disallowed_methods, reason = "the one place dedicated threads start")]
	pub fn spawn_scoped<'scope, 'env, F, T>(
		self,
		scope: &'scope Scope<'scope, 'env>,
		f: F,
	) -> io::Result<ScopedJoinHandle<'scope, T>>
	where
		F: FnOnce() -> T + Send + 'scope,
		T: Send + 'scope,
	{
		let qos = self.qos;
		self.inner.spawn_scoped(scope, move || {
			set(qos);
			f()
		})
	}
}

/// Waits until `thread` has ended, however it ended, and frees it.
///
/// [`JoinHandle::join`] also takes the thread's result, and panics ("threads
/// should not terminate unexpectedly") for a thread that ended without
/// returning, which a library can do to the thread it runs on (a raw exit,
/// a seccomp kill, `pthread_exit` past frames it cannot unwind). Callers that
/// hand the result over another way wait here to learn the thread is gone,
/// as stencil-window's GPU opening does.
#[cfg(native)]
pub fn wait_exit<T>(thread: JoinHandle<T>) {
	#[cfg(unix)]
	{
		use std::os::unix::thread::JoinHandleExt as _;
		let thread = thread.into_pthread_t();
		// std's `RawPthread` follows std's own libc, which disagrees with this
		// crate's on musl: an integer there, a pointer here.
		#[allow(clippy::unnecessary_cast, reason = "a no-op where both libcs agree")]
		let thread = thread as libc::pthread_t;
		// SAFETY: `into_pthread_t` hands over a joinable thread that nothing
		// else joins or detaches; its exit value is not read.
		unsafe { libc::pthread_join(thread, std::ptr::null_mut()) };
	}
	#[cfg(windows)]
	{
		use std::os::windows::io::IntoRawHandle as _;

		use windows_sys::Win32::{
			Foundation::CloseHandle,
			System::Threading::{INFINITE, WaitForSingleObject},
		};
		let handle = thread.into_raw_handle();
		// SAFETY: `into_raw_handle` hands over the thread's own handle, which
		// is waited on and then closed once.
		unsafe {
			WaitForSingleObject(handle, INFINITE);
			CloseHandle(handle);
		}
	}
}

/// The shared pool of `qos`, started on first use with a thread per core
/// (`RAYON_NUM_THREADS` overrides), threads named `stencil-<class>-N`.
///
/// When the OS refuses that many threads (out of memory or thread slots) the
/// pool starts with fewer, down to one, and the first caller waits until the
/// OS gives it that one.
///
/// For short CPU-bound jobs: `pool(q).spawn(job)` runs one in the
/// background, `pool(q).scope(..)` / `pool(q).join(..)` fork and wait (use
/// [`fan_out`] when a frame is waiting), and `pool(q).install(..)` runs rayon's
/// parallel iterators on this pool instead of rayon's global one. A panic
/// from `spawn` is logged; `scope`, `join` and `install` re-raise it to the
/// caller.
#[cfg(native)]
pub fn pool(qos: Qos) -> &'static rayon::ThreadPool {
	static INTERACTIVE: LazyLock<rayon::ThreadPool> = LazyLock::new(|| start(Qos::Interactive));
	static USER: LazyLock<rayon::ThreadPool> = LazyLock::new(|| start(Qos::User));
	static UTILITY: LazyLock<rayon::ThreadPool> = LazyLock::new(|| start(Qos::Utility));
	static BACKGROUND: LazyLock<rayon::ThreadPool> = LazyLock::new(|| start(Qos::Background));
	match qos {
		Qos::Interactive => &INTERACTIVE,
		Qos::User => &USER,
		Qos::Utility => &UTILITY,
		Qos::Background => &BACKGROUND,
	}
}

/// Runs `job` on every item and returns when all ran: the calling thread starts
/// on them at once and idle threads of `qos`'s pool take what it has not
/// started.
///
/// A pool with no idle thread takes none and the caller runs every item
/// itself: the batch never waits for a pool thread to become free, so it is
/// safe under a lock or a once-cell the pool's threads may wait on.
///
/// Use this for short CPU-bound work on a thread that a frame waits on.
/// `pool(qos).scope(..)` parks a caller outside the pool until a worker picks
/// up the scope; `fan_out` starts work on the caller and at the end waits
/// only for the items other threads are running.
/// Execution order is unspecified. Where there are no threads (wasm) every
/// item runs inline, and neither the items nor `job` need to cross threads.
///
/// # Panics
///
/// Propagates panics from `job` to the caller.
///
/// # Example
///
/// ```
/// use stencil_thread::{Qos, fan_out};
///
/// let mut pixels = [0; 16];
/// fan_out(Qos::Interactive, pixels.chunks_mut(4), |row| row.fill(255));
/// assert_eq!(pixels, [255; 16]);
/// ```
#[cfg(native)]
pub fn fan_out<T: Send>(qos: Qos, items: impl IntoIterator<Item = T>, job: impl Fn(T) + Sync) {
	let mut items = items.into_iter();
	let Some(first) = items.next() else { return };
	let Some(second) = items.next() else {
		job(first);
		return;
	};

	let slots: Vec<_> = [first, second]
		.into_iter()
		.chain(items)
		.map(|item| Mutex::new(Some(item)))
		.collect();
	let cursor = AtomicUsize::new(0);
	let drain = || {
		// Each index has one owner, so no slot lock contends.
		while let Some(slot) = slots.get(cursor.fetch_add(1, Ordering::Relaxed)) {
			let item = slot.lock().take().expect("each slot is claimed once");
			job(item);
		}
	};

	let pool = pool(qos);
	// Rayon can leave one injected job for an idle worker still yielding.
	// Queuing another behind it makes Rayon wake a sleeper, if there is one.
	let helpers = (slots.len() - 1).min(pool.current_num_threads()).max(2);
	// SAFETY: only the borrow's lifetime changes, and it is kept as a
	// pointer. Helpers call through it only while `Batch::close`, which runs
	// before this frame ends (`Closing`), still waits for them.
	let shared: *const (dyn Fn() + Sync) =
		unsafe { std::mem::transmute::<&(dyn Fn() + Sync + '_), &'static (dyn Fn() + Sync)>(&drain) };
	let batch =
		Arc::new(Batch { drain: shared, helpers: Mutex::default(), idle: Condvar::new() });
	for _ in 0..helpers {
		let batch = Arc::clone(&batch);
		pool.spawn(move || batch.help());
	}
	let closing = Closing(&batch);
	drain();
	drop(closing);
	let panicked = batch.helpers.lock().panic.take();
	if let Some(payload) = panicked {
		panic::resume_unwind(payload);
	}
}

/// What [`fan_out`]'s caller shares with the helpers it queued on the pool.
/// A helper the pool starts after the caller finished finds the batch closed
/// and touches nothing of the caller's.
#[cfg(native)]
struct Batch {
	/// Runs the batch's items until none is left. Borrows the caller's
	/// frame: valid until [`Self::close`] returns.
	drain:   *const (dyn Fn() + Sync),
	helpers: Mutex<Helpers>,
	/// Signalled when the last running helper ends.
	idle:    Condvar,
}

/// The helpers of a [`Batch`].
#[cfg(native)]
#[derive(Default)]
struct Helpers {
	/// Helpers inside [`Batch::drain`].
	running: usize,
	/// The caller ran out of items: no helper may start.
	closed:  bool,
	/// The first panic of a helper's item, for the caller to re-raise.
	panic:   Option<Box<dyn Any + Send>>,
}

// SAFETY: `drain` is `Sync`, and is called only while the caller's frame is
// alive (`Batch::help`).
#[cfg(native)]
unsafe impl Send for Batch {}
// SAFETY: as for `Send`.
#[cfg(native)]
unsafe impl Sync for Batch {}

#[cfg(native)]
impl Batch {
	/// A pool thread's share of the batch: nothing once it is closed.
	fn help(&self) {
		{
			let mut helpers = self.helpers.lock();
			if helpers.closed {
				return;
			}
			helpers.running += 1;
		}
		// SAFETY: `running` rose while the batch was open, and `close`
		// returns only once it is back to zero: the caller's frame is alive.
		let result = panic::catch_unwind(panic::AssertUnwindSafe(|| unsafe { (*self.drain)() }));
		let mut helpers = self.helpers.lock();
		helpers.running -= 1;
		if let Err(payload) = result {
			helpers.panic.get_or_insert(payload);
		}
		if helpers.running == 0 {
			self.idle.notify_all();
		}
	}

	/// Lets no further helper start, then waits for the running ones.
	fn close(&self) {
		let mut helpers = self.helpers.lock();
		helpers.closed = true;
		while helpers.running > 0 {
			self.idle.wait(&mut helpers);
		}
	}
}

/// Closes its [`Batch`] as the caller's frame ends, also when the caller's
/// own item panicked.
#[cfg(native)]
struct Closing<'a>(&'a Batch);

#[cfg(native)]
impl Drop for Closing<'_> {
	fn drop(&mut self) {
		self.0.close();
	}
}

/// [`fan_out`] where there are no threads: every item runs inline.
#[cfg(not(native))]
pub fn fan_out<T>(qos: Qos, items: impl IntoIterator<Item = T>, job: impl Fn(T)) {
	let _ = qos;
	for item in items {
		job(item);
	}
}

/// Builds the pool [`pool`] returns for `qos`, with fewer threads when the OS
/// refuses some (see [`degrade`]).
#[cfg(native)]
fn start(qos: Qos) -> rayon::ThreadPool {
	let cores = thread::available_parallelism().map_or(1, std::num::NonZero::get);
	// Cap `Qos::Interactive` so short frame-rate `fan_out` bursts do not wake
	// all cores into rayon's `swtch_pri` yield spin loop at highest priority.
	let target = if matches!(qos, Qos::Interactive) {
		(cores / 2).clamp(2, 6).min(cores)
	} else {
		cores
	};
	degrade(
		qos.name(),
		target,
		|threads| {
			let n = if threads == 0 && matches!(qos, Qos::Interactive) {
				target
			} else {
				threads
			};
			build(qos, n)
		},
		thread::sleep,
	)
}

/// Calls `build` with a thread count: 0 (rayon's default) first, then, each
/// time it fails because the OS refused a thread, half as many as last time
/// (half of `cores` after the default), down to one. Once even one thread is
/// refused it asks for one again after a `wait` that doubles up to a second,
/// until the OS gives one: queued work needs a thread, and an OS out of
/// threads or memory usually recovers once a burst of threads ends.
#[cfg(native)]
fn degrade<T, E: fmt::Display>(
	pool: &str,
	cores: usize,
	mut build: impl FnMut(usize) -> Result<T, E>,
	mut wait: impl FnMut(Duration),
) -> T {
	const FIRST_PAUSE: Duration = Duration::from_millis(10);
	let mut threads = 0;
	let mut pause = FIRST_PAUSE;
	loop {
		match build(threads) {
			Ok(built) => return built,
			Err(error) if threads != 1 => {
				threads = (if threads == 0 { cores } else { threads } / 2).max(1);
				tracing::warn!(pool, threads, %error, "the OS refused a pool thread; starting fewer");
			},
			Err(error) => {
				if pause == FIRST_PAUSE {
					tracing::error!(pool, %error, "the OS refused the pool's only thread; asking again");
				}
				wait(pause);
				pause = (pause * 2).min(Duration::from_secs(1));
			},
		}
	}
}

/// A pool of `qos` with `threads` threads (0: rayon's default).
#[cfg(native)]
fn build(qos: Qos, threads: usize) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
	#[expect(clippy::disallowed_methods, reason = "the one place pools start")]
	let builder = rayon::ThreadPoolBuilder::new();
	builder
		.num_threads(threads)
		.thread_name(move |i| format!("stencil-{}-{i}", qos.name()))
		.start_handler(move |_| set(qos))
		.panic_handler(move |payload| {
			let message = payload
				.downcast_ref::<&str>()
				.copied()
				.or_else(|| payload.downcast_ref::<String>().map(String::as_str))
				.unwrap_or("non-string payload");
			tracing::error!(pool = qos.name(), message, "pool job panicked");
		})
		.build()
}

#[cfg(test)]
mod tests {
	#[cfg(native)]
	use std::thread;

	#[cfg(native)]
	use super::{Builder, PriorityMutex, degrade};
	use super::{Later, Qos, Wake, fan_out};

	#[test]
	fn later_rejects_cycles_without_replacing_the_target() {
		let (tx, rx) = flume::unbounded();
		let first = Later::default();
		let last = Later::default();
		let wake = Wake::Later(first.clone());
		last.set(Wake::Channel(tx));
		last.set(Wake::Later(last.clone()));
		assert!(!rx.is_disconnected());
		first.set(Wake::Later(last.clone()));
		last.set(wake.clone());
		assert!(!rx.is_disconnected());
		wake.wake();
		assert_eq!(rx.try_recv(), Ok(()));
		drop((first, last, wake));
		assert!(rx.is_disconnected());
	}

	#[test]
	fn later_keeps_a_missed_wake_and_follows_retargeting() {
		let first = Later::default();
		let last = Later::default();
		let wake = Wake::Later(first.clone());
		wake.wake();
		wake.wake();
		first.set(Wake::Later(last.clone()));
		last.set(wake.clone());
		let (tx, rx) = flume::unbounded();
		last.set(Wake::Channel(tx));
		assert_eq!(rx.drain().count(), 1);
		let (tx, other) = flume::unbounded();
		last.set(Wake::Channel(tx));
		wake.wake();
		wake.wake();
		assert!(rx.is_disconnected());
		assert_eq!(other.drain().count(), 2);
	}

	#[test]
	fn later_delivers_and_releases_a_long_chain() {
		let mut tail = Later::default();
		let wake = Wake::Later(tail.clone());
		for _ in 0..4096 {
			let next = Later::default();
			tail.set(Wake::Later(next.clone()));
			tail = next;
		}
		let (tx, rx) = flume::unbounded();
		tail.set(Wake::Channel(tx));
		drop(tail);
		assert!(rx.is_empty());
		wake.wake();
		drop(wake);
		assert_eq!(rx.try_recv(), Ok(()));
		assert!(rx.is_disconnected());
	}

	#[cfg(native)]
	#[test]
	fn priority_mutex_serializes_updates() {
		let count = PriorityMutex::new(0);
		thread::scope(|scope| {
			for _ in 0..4 {
				let _worker = Builder::new("priority-lock-counter", Qos::User)
					.spawn_scoped(scope, || {
						for _ in 0..1000 {
							*count.lock() += 1;
						}
					})
					.unwrap();
			}
		});
		assert_eq!(count.into_inner(), 4000);
	}

	#[cfg(native)]
	#[test]
	fn priority_mutex_try_lock_respects_ownership() {
		let mutex = PriorityMutex::new(());
		thread::scope(|scope| {
			let guard = mutex.lock();
			let contender = Builder::new("priority-lock-contender", Qos::User)
				.spawn_scoped(scope, || mutex.try_lock().is_none())
				.unwrap();
			assert!(contender.join().unwrap());
			drop(guard);
		});
		assert!(mutex.try_lock().is_some());
	}

	#[test]
	fn fan_out_processes_each_borrowed_chunk_once() {
		for chunks in [0, 1, 64] {
			let mut data = vec![0; chunks * 4];
			fan_out(Qos::Interactive, data.chunks_mut(4), |chunk| {
				for value in chunk {
					*value += 1;
				}
			});
			assert!(data.iter().all(|&value| value == 1));
		}
	}

	#[cfg(native)]
	#[test]
	fn a_pool_the_os_refuses_threads_starts_with_fewer() {
		let mut asked = Vec::new();
		let threads = degrade(
			"test",
			12,
			|threads| {
				asked.push(threads);
				if threads > 0 && threads <= 3 {
					Ok(threads)
				} else {
					Err("refused")
				}
			},
			|_| panic!("a pool that got threads waits for none"),
		);
		assert_eq!((threads, asked), (3, vec![0, 6, 3]));
	}

	#[cfg(native)]
	#[test]
	fn a_pool_refused_every_thread_waits_for_one() {
		let mut asked = Vec::new();
		let mut waits = Vec::new();
		let threads = degrade(
			"test",
			4,
			|threads| {
				asked.push(threads);
				if asked.len() == 8 {
					Ok(threads)
				} else {
					Err("refused")
				}
			},
			|pause| waits.push(pause.as_millis()),
		);
		assert_eq!((threads, asked), (1, vec![0, 2, 1, 1, 1, 1, 1, 1]));
		assert_eq!(waits, [10, 20, 40, 80, 160]);
	}

	#[cfg(native)]
	#[test]
	#[should_panic(expected = "fan-out job panicked")]
	fn fan_out_propagates_panics() {
		fan_out(Qos::Interactive, [false, true], |fail| {
			assert!(!fail, "fan-out job panicked");
		});
	}

	#[cfg(native)]
	#[test]
	fn fan_out_finishes_while_every_pool_thread_is_blocked() {
		use std::{
			sync::atomic::{AtomicUsize, Ordering},
			time::Duration,
		};

		let pool = super::pool(Qos::Interactive);
		let threads = pool.current_num_threads();
		let (started, starts) = flume::bounded(threads);
		let (release, held) = flume::bounded::<()>(0);
		for _ in 0..threads {
			let (started, held) = (started.clone(), held.clone());
			pool.spawn(move || {
				let _ = started.send(());
				let _ = held.recv();
			});
		}
		for _ in 0..threads {
			starts
				.recv_timeout(Duration::from_secs(30))
				.expect("a pool thread took its job");
		}
		let ran = AtomicUsize::new(0);
		let (done, finished) = flume::bounded(1);
		thread::scope(|scope| {
			// On a thread of its own: a batch that waits for the pool fails
			// the test here instead of hanging it.
			let _caller = Builder::new("fan-out-caller", Qos::User)
				.spawn_scoped(scope, || {
					fan_out(Qos::Interactive, 0..8, |_| {
						ran.fetch_add(1, Ordering::Relaxed);
					});
					let _ = done.send(());
				})
				.unwrap();
			let finished = finished.recv_timeout(Duration::from_secs(10));
			// Frees the pool either way, so the scope joins the caller.
			drop(release);
			assert!(finished.is_ok(), "the batch waited for a pool thread");
		});
		assert_eq!(ran.into_inner(), 8);
	}
}
