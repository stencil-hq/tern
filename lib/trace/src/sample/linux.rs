//! Linux and Android: each thread that ran since the last turn is sent a
//! signal (`SIGPROF`, `tgkill`). Its handler hands the interrupted
//! registers over and parks the thread on a futex while the sampler walks
//! its frame-pointer chain, with reads that report failure instead of
//! faulting (`process_vm_readv` on this process), then lets it go. The
//! workspace builds Linux code with frame pointers (`.cargo/config.toml`);
//! system libraries built without them end a walk early.
//!
//! The handler does only what is async-signal-safe: atomics, `gettid` and
//! futex calls. While a thread is parked the sampler calls nothing that
//! could wait on it (no allocation, lock or log): only the futex and
//! `process_vm_readv` system calls, into buffers it owns.
//!
//! Which threads ran: each thread's CPU-time clock (`clock_gettime` on
//! `MAKE_THREAD_CPUCLOCK(tid)`), one system call a thread a turn, no file
//! opened. The thread list and names come from `/proc/self/task`, read
//! again every few turns.
//!
//! A frozen thread's one stack ([`Target::capture`]) gets two fallbacks. A
//! walk that ends within a few frames (stopped in a driver or the C library,
//! built without frame pointers) gives way to a scan of the stack for this
//! executable's frame records ([`scan`]). A thread that does not stop (it
//! blocks the signal, or waits in the kernel where no signal reaches it,
//! such as a driver's uninterruptible wait) is described by the kernel
//! instead ([`Task`]: its state, wait channel and system call), and its
//! stack scanned from where the kernel says user space stopped.

#[cfg(linux_desktop)]
use std::ffi::c_long;
use std::{
	ffi::{c_int, c_void},
	fs, io,
	mem::MaybeUninit,
	ops::Range,
	sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
	time::{Duration, Instant},
};

use libc::pid_t;

#[cfg(linux_desktop)]
use super::Capture;
use super::{MAX_DEPTH, Samples, Symbol};

/// The signal that stops a thread: the profiling signal, which nothing else
/// in the process uses.
const SIGNAL: c_int = libc::SIGPROF;

/// How many turns the thread list stays before it is read again.
const REFRESH: u32 = 16;

/// How long the sampler waits for a signalled thread to park: one that
/// does not (it blocks the signal, or did not get a CPU in time) is skipped.
const ANSWER: Duration = Duration::from_millis(2);

/// How long [`Target::capture`] waits instead: it takes the one stack a
/// report needs, such as a frozen thread's, so it rides out a busy CPU's
/// scheduling delay rather than skip the thread.
#[cfg(linux_desktop)]
const CAPTURE_ANSWER: Duration = Duration::from_millis(250);

/// How long a parked thread waits for the sampler at most (in futex waits
/// of a millisecond), so that a sampler gone wrong cannot hold it forever.
const PARK_ROUNDS: u32 = 100;

/// The CPU time (ns) a thread must use since it was last sampled to be
/// sampled again: being sampled costs it a few microseconds of handler,
/// which alone must not count as running.
const RAN: u64 = 50_000;

/// One read of a stack through `process_vm_readv`: a page's worth, aligned,
/// so a read never straddles a page that is mapped and one that is not.
const WINDOW: usize = 4096;

/// A frame-pointer walk shorter than this ended in code built without frame
/// pointers (a driver, the C library): [`Target::capture`] scans the stack
/// for this executable's frames instead.
const SHORT_WALK: usize = 3;

/// How far above the stack pointer [`scan`] looks for a frame record (bytes).
const SCAN: usize = 256 << 10;

/// The largest frame [`scan`] accepts between a record and the next (bytes).
const MAX_FRAME: usize = 1 << 20;

/// [`Capture::note`] when the frames past the first come from [`scan`].
#[cfg(linux_desktop)]
const SCANNED: &str = "frames past the first by stack scan: the frame-pointer walk ended early";

/// Return addresses saved by arm64 code built with pointer authentication
/// carry its code above the address bits: masked off.
#[cfg(target_arch = "aarch64")]
const ADDRESS_BITS: usize = (1 << 48) - 1;
#[cfg(not(target_arch = "aarch64"))]
const ADDRESS_BITS: usize = usize::MAX;

/// The request the sampler made: its number in the high half, the thread
/// to stop in the low half; the thread id 0 once the request is answered
/// or withdrawn. Numbers keep a late handler (its request withdrawn) from
/// taking another request for its own.
static REQUEST: AtomicU64 = AtomicU64::new(0);
/// The number of the last request whose thread parked (a futex word).
static PARKED: AtomicU32 = AtomicU32::new(0);
/// The number of the last request let go (a futex word).
static RELEASED: AtomicU32 = AtomicU32::new(0);
/// The last request's number, across samplers (0 is never used).
static NUMBER: AtomicU32 = AtomicU32::new(0);
/// The parked thread's registers, written before [`PARKED`].
static PC: AtomicUsize = AtomicUsize::new(0);
static SP: AtomicUsize = AtomicUsize::new(0);
static FP: AtomicUsize = AtomicUsize::new(0);
/// The previous signal action and its current users; also serializes stack
/// walks.
static SIGNAL_STATE: parking_lot::Mutex<Option<(libc::sigaction, usize)>> =
	parking_lot::Mutex::new(None);

/// The calling thread's system id, including on glibc before its `gettid`
/// wrapper.
fn thread_id() -> pid_t {
	// SAFETY: the gettid system call takes no arguments and returns a pid_t.
	pid_t::try_from(unsafe { libc::syscall(libc::SYS_gettid) }).unwrap_or_default()
}

/// The calling thread's system id (`gettid`).
pub fn current_tid() -> u64 {
	u64::try_from(thread_id()).unwrap_or_default()
}

/// The registers a walk starts from.
struct Regs {
	pc: usize,
	sp: usize,
	fp: usize,
}

/// The interrupted registers in a signal handler's `context`.
///
/// # Safety
/// `context` is the `ucontext_t` the kernel passed the handler.
#[cfg(target_arch = "x86_64")]
const unsafe fn interrupted(context: *const c_void) -> Regs {
	// SAFETY: the caller passes the handler's context.
	let gregs = unsafe { &(*context.cast::<libc::ucontext_t>()).uc_mcontext.gregs };
	Regs {
		pc: gregs[libc::REG_RIP as usize] as usize,
		sp: gregs[libc::REG_RSP as usize] as usize,
		fp: gregs[libc::REG_RBP as usize] as usize,
	}
}

/// The interrupted registers in a signal handler's `context` (x29 is the
/// frame pointer).
///
/// # Safety
/// `context` is the `ucontext_t` the kernel passed the handler.
#[cfg(target_arch = "aarch64")]
const unsafe fn interrupted(context: *const c_void) -> Regs {
	// SAFETY: the caller passes the handler's context.
	let mcontext = unsafe { &(*context.cast::<libc::ucontext_t>()).uc_mcontext };
	Regs { pc: mcontext.pc as usize, sp: mcontext.sp as usize, fp: mcontext.regs[29] as usize }
}

/// Other architectures: no registers, so no stacks.
///
/// # Safety
/// None needed.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const unsafe fn interrupted(_context: *const c_void) -> Regs {
	Regs { pc: 0, sp: 0, fp: 0 }
}

/// The signal's handler: when the request is for the calling thread, hands
/// its interrupted registers over and parks until the sampler lets it go.
/// Async-signal-safe: atomics and system calls only.
extern "C" fn on_signal(_signal: c_int, _info: *mut libc::siginfo_t, context: *mut c_void) {
	let errno = errno();
	// SAFETY: reading the thread-local `errno` this thread owns.
	let saved = unsafe { *errno };
	let request = REQUEST.load(Ordering::Acquire);
	let number = (request >> 32) as u32;
	let tid = request as u32 as pid_t;
	if tid != 0
		&& tid == thread_id()
		// Taken: a second signal, or the sampler withdrawing it, cannot.
		&& REQUEST
			.compare_exchange(request, u64::from(number) << 32, Ordering::AcqRel, Ordering::Relaxed)
			.is_ok()
	{
		// SAFETY: the kernel passed the handler its context.
		let regs = unsafe { interrupted(context) };
		PC.store(regs.pc, Ordering::Relaxed);
		SP.store(regs.sp, Ordering::Relaxed);
		FP.store(regs.fp, Ordering::Relaxed);
		PARKED.store(number, Ordering::Release);
		futex_wake(&PARKED);
		for _ in 0..PARK_ROUNDS {
			let released = RELEASED.load(Ordering::Acquire);
			// A newer walk can overwrite our release before we get a CPU
			// again. It could only start after we were let go.
			if released == number || NUMBER.load(Ordering::Relaxed) != number {
				break;
			}
			futex_wait(&RELEASED, released, Duration::from_millis(1));
		}
	}
	// SAFETY: as above; the handler must leave `errno` as it found it.
	unsafe { *errno = saved };
}

/// The calling thread's `errno`.
fn errno() -> *mut c_int {
	#[cfg(target_os = "android")]
	use libc::__errno as location;
	#[cfg(not(target_os = "android"))]
	use libc::__errno_location as location;
	// SAFETY: no preconditions; the pointer is the calling thread's.
	unsafe { location() }
}

/// Waits (`FUTEX_WAIT`) while `word` holds `expected`, at most `timeout`.
/// Async-signal-safe.
fn futex_wait(word: &AtomicU32, expected: u32, timeout: Duration) {
	let timeout = libc::timespec {
		tv_sec:  timeout.as_secs() as _,
		tv_nsec: timeout.subsec_nanos() as libc::c_long,
	};
	// SAFETY: `word` is a live, aligned futex word of this process and
	// `timeout` a valid relative time; the kernel only reads both.
	unsafe {
		libc::syscall(
			libc::SYS_futex,
			word.as_ptr(),
			libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
			expected,
			&raw const timeout,
		);
	}
}

/// Wakes the threads waiting on `word`. Async-signal-safe.
fn futex_wake(word: &AtomicU32) {
	// SAFETY: `word` is a live, aligned futex word of this process.
	unsafe {
		libc::syscall(
			libc::SYS_futex,
			word.as_ptr(),
			libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
			c_int::MAX,
		);
	}
}

/// Waits until `word` holds `value`, at most `timeout`: whether it did.
fn wait_for(word: &AtomicU32, value: u32, timeout: Duration) -> bool {
	let deadline = Instant::now() + timeout;
	loop {
		let now = word.load(Ordering::Acquire);
		if now == value {
			return true;
		}
		let Some(left) = deadline.checked_duration_since(Instant::now()) else {
			return false;
		};
		futex_wait(word, now, left);
	}
}

/// Thread `tid`'s CPU time (ns, user and system); `None` once it ended.
fn cpu_ns(tid: pid_t) -> Option<u64> {
	// The kernel's `MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_SCHED)`.
	let clock: libc::clockid_t = (!tid << 3) | 6;
	let mut time = MaybeUninit::<libc::timespec>::uninit();
	// SAFETY: `time` is writable; the kernel fills it when the clock exists.
	if unsafe { libc::clock_gettime(clock, time.as_mut_ptr()) } != 0 {
		return None;
	}
	// SAFETY: filled just above.
	let time = unsafe { time.assume_init() };
	Some(
		(time.tv_sec as u64)
			.saturating_mul(1_000_000_000)
			.saturating_add(time.tv_nsec as u64),
	)
}

/// Whether thread `tid` masks [`SIGNAL`] (its `SigBlk` in
/// `/proc/self/task/<tid>/status`). The caller holds [`SIGNAL_STATE`].
fn masked(tid: pid_t) -> bool {
	let Ok(status) = fs::read(format!("/proc/self/task/{tid}/status")) else {
		return false;
	};
	status
		.split(|&byte| byte == b'\n')
		.find_map(|line| line.strip_prefix(b"SigBlk:"))
		.and_then(|mask| std::str::from_utf8(mask).ok())
		.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
		.is_some_and(|mask| mask & (1 << (SIGNAL - 1)) != 0)
}

/// The profiler can skip a masked thread until the next refresh.
fn blocks_signal(tid: pid_t) -> bool {
	let _exchange = SIGNAL_STATE.lock();
	masked(tid)
}

/// The one freeze report cannot skip a turn. Even after the profiler has
/// released the thread, SIGPROF stays masked until the handler returns
/// through `rt_sigreturn`. Give it time to do so, without ever sending a
/// signal to a known masked thread. The caller holds [`SIGNAL_STATE`].
#[cfg(linux_desktop)]
fn stays_masked(tid: pid_t) -> bool {
	let deadline = Instant::now() + CAPTURE_ANSWER;
	let mut pause = Duration::from_micros(100);
	while masked(tid) {
		let Some(left) = deadline.checked_duration_since(Instant::now()) else {
			return true;
		};
		std::thread::sleep(pause.min(left));
		pause *= 2;
	}
	false
}

/// A thread the sampler knows.
struct Thread {
	/// Its system id.
	tid:  pid_t,
	/// Its CPU time (ns) when it was last sampled (or first seen).
	cpu:  u64,
	/// Whether it blocks the signal: skipped until a later thread list
	/// shows it no longer does.
	deaf: bool,
	/// Whether the last thread list named it.
	seen: bool,
}

/// A stack read through `process_vm_readv`, a [`WINDOW`] at a time.
struct Window {
	/// The window's address; `usize::MAX` for none.
	base:  usize,
	/// How many of its bytes were read (0 when it is not mapped).
	len:   usize,
	/// Its words.
	words: [usize; WINDOW / size_of::<usize>()],
}

/// What the kernel says a thread is doing (`/proc/self/task/<tid>`).
#[cfg(linux_desktop)]
#[derive(Debug, Default, PartialEq, Eq)]
struct Task {
	/// Its scheduler state (`stat`'s third field: `R`, `S`, `D`, …).
	state:   Option<char>,
	/// The kernel function it waits in (`wchan`), when it waits.
	wchan:   Option<String>,
	/// Its system call (`syscall`).
	syscall: Option<Syscall>,
}

/// A thread's system call as `/proc/<pid>/task/<tid>/syscall` tells it.
#[cfg(linux_desktop)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Syscall {
	/// On a CPU: the kernel says nothing more.
	Running,
	/// Off the CPU in system call `number` (-1: in none, such as a page
	/// fault), with its second argument (an `ioctl`'s request, a futex's
	/// operation; 0 outside a call), and where user space stopped: its stack
	/// pointer and instruction.
	Waiting { number: c_long, arg1: usize, sp: usize, pc: usize },
}

#[cfg(linux_desktop)]
impl Syscall {
	/// `text` of a `syscall` file: `running`, `-1 sp pc`, or the number, six
	/// arguments, the stack pointer and the instruction, all but the number
	/// in `0x` hex.
	fn parse(text: &str) -> Option<Self> {
		let text = text.trim();
		if text == "running" {
			return Some(Self::Running);
		}
		let mut fields = text.split_ascii_whitespace();
		let number: c_long = fields.next()?.parse().ok()?;
		let mut values = [0_usize; 8];
		let mut count = 0;
		for field in fields {
			*values.get_mut(count)? = usize::from_str_radix(field.strip_prefix("0x")?, 16).ok()?;
			count += 1;
		}
		match (number < 0, count) {
			(true, 2) => Some(Self::Waiting { number, arg1: 0, sp: values[0], pc: values[1] }),
			(false, 8) => {
				Some(Self::Waiting { number, arg1: values[1], sp: values[6], pc: values[7] })
			},
			_ => None,
		}
	}
}

/// The state letter of a `stat` file: the field after the name, which is in
/// parentheses and may itself hold spaces and parentheses.
#[cfg(linux_desktop)]
fn stat_state(stat: &str) -> Option<char> {
	stat.rsplit_once(')')?.1.trim_start().chars().next()
}

/// A `wchan` file's function; none for `0` (running, or not waiting).
#[cfg(linux_desktop)]
fn wait_channel(wchan: &str) -> Option<String> {
	let wchan = wchan.trim();
	(!wchan.is_empty() && wchan != "0").then(|| wchan.to_owned())
}

#[cfg(linux_desktop)]
impl Task {
	/// What the kernel says thread `tid` of this process is doing.
	fn read(tid: pid_t) -> Self {
		let file = |name: &str| fs::read_to_string(format!("/proc/self/task/{tid}/{name}")).ok();
		Self {
			state:   file("stat").as_deref().and_then(stat_state),
			wchan:   file("wchan").as_deref().and_then(wait_channel),
			syscall: file("syscall").as_deref().and_then(Syscall::parse),
		}
	}

	/// Where user space stopped, when the kernel says: its instruction and
	/// stack pointer.
	const fn user(&self) -> Option<(usize, usize)> {
		match self.syscall {
			Some(Syscall::Waiting { pc, sp, .. }) if pc != 0 => Some((pc, sp)),
			_ => None,
		}
	}

	/// Why the thread did not stop, then what the kernel says.
	fn describe(&self, reason: NotStopped) -> String {
		let mut parts = Vec::new();
		if let Some(state) = self.state {
			let name = match state {
				'R' => " (running)",
				'S' => " (sleeping)",
				'D' => " (uninterruptible)",
				'T' => " (stopped)",
				't' => " (traced)",
				'Z' => " (zombie)",
				_ => "",
			};
			parts.push(format!("state {state}{name}"));
		}
		if let Some(wchan) = &self.wchan {
			parts.push(format!("wchan {wchan}"));
		}
		match self.syscall {
			Some(Syscall::Waiting { number, .. }) if number < 0 => {
				parts.push("outside a system call".to_owned());
			},
			Some(Syscall::Waiting { number, arg1, .. }) if number == libc::SYS_ioctl => {
				parts.push(format!("ioctl {arg1:#x}"));
			},
			Some(Syscall::Waiting { number, arg1, .. }) if number == libc::SYS_futex => {
				parts.push(format!("futex op {arg1:#x}"));
			},
			Some(Syscall::Waiting { number, .. }) => parts.push(format!("system call {number}")),
			Some(Syscall::Running) | None => {},
		}
		let cause = match reason {
			NotStopped::Blocked => "not stopped: it blocks SIGPROF",
			NotStopped::NoHandler => "not stopped: could not install the SIGPROF handler",
			NotStopped::SendFailed => "not stopped: could not send SIGPROF",
			NotStopped::TimedOut => "not stopped in time",
		};
		if parts.is_empty() {
			format!("{cause}; the kernel says nothing")
		} else {
			format!("{cause}; kernel: {}", parts.join(", "))
		}
	}
}

/// This executable's code: the executable mappings of the file mapped at
/// `inside` (an address of its code), from `/proc/self/maps`. Only the
/// metadata is ASCII. Paths need not be UTF-8, and a replaced (`(deleted)`)
/// executable still counts by device and inode.
#[cfg(linux_desktop)]
fn executable_text(maps: &[u8], inside: usize) -> Vec<Range<usize>> {
	let mappings = || {
		maps.split(|&byte| byte == b'\n').filter_map(|line| {
			let mut fields = line
				.split(u8::is_ascii_whitespace)
				.filter(|field| !field.is_empty());
			let (start, end) = std::str::from_utf8(fields.next()?).ok()?.split_once('-')?;
			let range = usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?;
			let executable = fields.next()?.contains(&b'x');
			// The offset, then the device and inode.
			let file = (fields.nth(1)?, fields.next()?);
			Some((range, executable, file))
		})
	};
	let Some(file) = mappings()
		.find(|(range, ..)| range.contains(&inside))
		.map(|(_, _, file)| file)
		.filter(|&(_, inode)| inode != b"0")
	else {
		return Vec::new();
	};
	mappings()
		.filter(|(_, executable, of)| *executable && *of == file)
		.map(|(range, ..)| range)
		.collect()
}

/// A single thread to sample on demand, even when it has not run.
#[cfg(linux_desktop)]
pub(crate) struct Target(pid_t);

#[cfg(linux_desktop)]
impl Target {
	/// Records the calling thread's Linux thread id.
	pub(crate) fn current() -> Self {
		Self(thread_id())
	}

	/// Samples this thread from another thread. A short walk gives way to a
	/// [`scan`]; a thread that does not stop is described by the kernel
	/// ([`Task`]) and its stack scanned from where user space stopped.
	pub(crate) fn capture(&self, frames: &mut [usize; MAX_DEPTH]) -> Capture {
		// Read before the thread stops: stopped, it may hold the allocator's
		// lock.
		let here: fn() -> usize = crate::image_base;
		let text =
			fs::read("/proc/self/maps").map_or_default(|maps| executable_text(&maps, here as usize));
		self.capture_with(Sampler::new().ok().as_mut(), frames, &text)
	}

	/// Borrow the sampler: installing and dropping it also take the exchange
	/// lock. Keep the profiler out from the mask check through the kernel
	/// fallback, so neither can observe our own handler's futex wait.
	fn capture_with(
		&self,
		sampler: Option<&mut Sampler>,
		frames: &mut [usize; MAX_DEPTH],
		text: &[Range<usize>],
	) -> Capture {
		let _exchange = SIGNAL_STATE.lock();
		let reason = if stays_masked(self.0) {
			NotStopped::Blocked
		} else if let Some(sampler) = sampler {
			match stop_and_walk(sampler.pid, self.0, &mut sampler.window, frames, CAPTURE_ANSWER, text)
			{
				Ok(walked) => {
					return Capture {
						depth: walked.depth,
						note:  walked.scanned.then(|| SCANNED.to_owned()),
					};
				},
				Err(reason) => reason,
			}
		} else {
			NotStopped::NoHandler
		};
		let task = Task::read(self.0);
		let mut note = task.describe(reason);
		let Some((pc, sp)) = task.user() else {
			return Capture { depth: 0, note: Some(note) };
		};
		frames[0] = pc & ADDRESS_BITS;
		note.push_str("; frames: the kernel's instruction");
		if text.is_empty() {
			return Capture { depth: 1, note: Some(note) };
		}
		// Blocked in the kernel, the thread leaves its stack as it is.
		let mut window = Window::new();
		// SAFETY: `getpid` has no preconditions.
		let pid = unsafe { libc::getpid() };
		let depth = scan(sp, &mut |address| window.word(pid, address), text, frames);
		if depth > 1 {
			note.push_str(", then a stack scan");
		}
		Capture { depth, note: Some(note) }
	}
}

/// The sampler of this process's threads.
pub(super) struct Sampler {
	/// The threads known.
	threads: Vec<Thread>,
	/// Turns until the thread list is read again.
	refresh: u32,
	/// This process's id.
	pid:     pid_t,
	/// One walk's frames.
	frames:  [usize; MAX_DEPTH],
	/// The stack being walked.
	window:  Window,
}

impl Sampler {
	/// A sampler of this process's threads, sharing the signal handler.
	///
	/// # Errors
	/// The system refused the handler.
	pub(super) fn new() -> io::Result<Self> {
		let mut state = SIGNAL_STATE.lock();
		if let Some((_, users)) = &mut *state {
			*users += 1;
		} else {
			*state = Some((install_signal()?, 1));
		}
		Ok(Self {
			threads: Vec::new(),
			refresh: 0,
			// SAFETY: `getpid` has no preconditions.
			pid:     unsafe { libc::getpid() },
			frames:  [0; MAX_DEPTH],
			window:  Window::new(),
		})
	}

	/// Takes the stack of every thread but the caller that ran since the
	/// last turn into `out`, naming threads seen for the first time.
	pub(super) fn sample(&mut self, out: &mut Samples) {
		if self.refresh == 0 {
			self.refresh = REFRESH;
			self.list(out);
		}
		self.refresh -= 1;
		let me = thread_id();
		for i in 0..self.threads.len() {
			let thread = &mut self.threads[i];
			if thread.tid == me || thread.deaf {
				continue;
			}
			let Some(cpu) = cpu_ns(thread.tid) else {
				continue;
			};
			if cpu.saturating_sub(thread.cpu) <= RAN {
				continue;
			}
			thread.cpu = cpu;
			let tid = thread.tid;
			let result = {
				let _exchange = SIGNAL_STATE.lock();
				stop_and_walk(self.pid, tid, &mut self.window, &mut self.frames, ANSWER, &[])
			};
			match result {
				Ok(walked) => out.push(tid as u64, &self.frames[..walked.depth]),
				// Not scheduled in time, or it blocks the signal: then it is
				// skipped until it no longer does.
				Err(NotStopped::TimedOut) => self.threads[i].deaf = blocks_signal(tid),
				// A failed send (usually a thread that exited) costs no /proc read.
				Err(_) => {},
			}
		}
	}

	/// Reads the thread list: new threads are added (named in `out`), gone
	/// ones dropped, deaf ones heard again unless they block the signal.
	fn list(&mut self, out: &mut Samples) {
		let Ok(entries) = fs::read_dir("/proc/self/task") else {
			return;
		};
		for thread in &mut self.threads {
			thread.seen = false;
		}
		for entry in entries.flatten() {
			let Some(tid) = entry
				.file_name()
				.to_str()
				.and_then(|name| name.parse::<pid_t>().ok())
			else {
				continue;
			};
			if let Some(known) = self.threads.iter_mut().find(|t| t.tid == tid) {
				known.seen = true;
				if known.deaf {
					known.deaf = blocks_signal(tid);
				}
				continue;
			}
			let Some(cpu) = cpu_ns(tid) else {
				continue;
			};
			self
				.threads
				.push(Thread { tid, cpu, deaf: blocks_signal(tid), seen: true });
			if let Ok(name) = fs::read_to_string(format!("/proc/self/task/{tid}/comm")) {
				let name = name.trim_end();
				if !name.is_empty() {
					out.name(tid as u64, name.to_owned());
				}
			}
		}
		self.threads.retain(|thread| thread.seen);
	}
}

impl Drop for Sampler {
	fn drop(&mut self) {
		let mut state = SIGNAL_STATE.lock();
		let (previous, users) = state.as_mut().unwrap();
		*users -= 1;
		if *users != 0 {
			return;
		}
		// A signal still pending for a thread that never answered would meet
		// the default action, which ends the process: ignoring the signal
		// discards it first.
		if previous.sa_sigaction == libc::SIG_DFL {
			// SAFETY: `sigaction` is plain data, valid zeroed.
			let mut ignore: libc::sigaction = unsafe { std::mem::zeroed() };
			ignore.sa_sigaction = libc::SIG_IGN;
			// SAFETY: `ignore` is a valid action.
			unsafe { libc::sigaction(SIGNAL, &raw const ignore, std::ptr::null_mut()) };
		}
		// SAFETY: `previous` is the action `sigaction` reported at installation.
		unsafe { libc::sigaction(SIGNAL, previous, std::ptr::null_mut()) };
		*state = None;
	}
}

fn install_signal() -> io::Result<libc::sigaction> {
	// SAFETY: `sigaction` is plain data, valid zeroed.
	let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
	let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_signal;
	action.sa_sigaction = handler as libc::sighandler_t;
	action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART | libc::SA_ONSTACK;
	// SAFETY: as `action`.
	let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
	// SAFETY: `sa_mask` is writable; the handler is async-signal-safe and
	// `previous` writable.
	let installed = unsafe {
		libc::sigemptyset(&raw mut action.sa_mask);
		libc::sigaction(SIGNAL, &raw const action, &raw mut previous)
	};
	if installed == 0 {
		Ok(previous)
	} else {
		Err(io::Error::last_os_error())
	}
}

/// A walk's frames: how many, and whether those past the first come from a
/// [`scan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Walked {
	depth:   usize,
	scanned: bool,
}

/// Why the sampler could not stop a thread.
enum NotStopped {
	#[cfg(linux_desktop)]
	Blocked,
	#[cfg(linux_desktop)]
	NoHandler,
	SendFailed,
	TimedOut,
}

/// Walks `tid` while it is parked in the signal handler and then releases it;
/// a short walk gives way to a [`scan`] for frames of `text` (none when it
/// is empty). The caller holds [`SIGNAL_STATE`] for the entire exchange.
fn stop_and_walk(
	pid: pid_t,
	tid: pid_t,
	window: &mut Window,
	frames: &mut [usize; MAX_DEPTH],
	answer: Duration,
	text: &[Range<usize>],
) -> Result<Walked, NotStopped> {
	let number = match NUMBER.fetch_add(1, Ordering::Relaxed).wrapping_add(1) {
		0 => NUMBER.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
		number => number,
	};
	let request = (u64::from(number) << 32) | u64::from(tid as u32);
	REQUEST.store(request, Ordering::Release);
	// SAFETY: plain system call; `tid` names a thread of this process or
	// none (then it fails).
	let sent = unsafe { libc::syscall(libc::SYS_tgkill, pid, tid, SIGNAL) } == 0;
	let parked = sent && wait_for(&PARKED, number, answer);
	// Withdraw unless the handler took it just now. Even if sending failed,
	// a late signal could have taken it: that handler must be released too.
	if !parked
		&& REQUEST
			.compare_exchange(request, 0, Ordering::AcqRel, Ordering::Acquire)
			.is_ok()
	{
		return Err(if sent {
			NotStopped::TimedOut
		} else {
			NotStopped::SendFailed
		});
	}
	// From here until the release, nothing allocates, locks or logs.
	let walked = if !sent {
		Err(NotStopped::SendFailed)
	} else if parked || wait_for(&PARKED, number, answer) {
		let regs = Regs {
			pc: PC.load(Ordering::Relaxed),
			sp: SP.load(Ordering::Relaxed),
			fp: FP.load(Ordering::Relaxed),
		};
		// Another thread's stack, or this one's since changed.
		window.base = usize::MAX;
		Ok(walk(&regs, &mut |address| window.word(pid, address), text, frames))
	} else {
		Err(NotStopped::TimedOut)
	};
	RELEASED.store(number, Ordering::Release);
	futex_wake(&RELEASED);
	walked
}

impl Window {
	/// A window holding nothing yet.
	const fn new() -> Self {
		Self { base: usize::MAX, len: 0, words: [0; WINDOW / size_of::<usize>()] }
	}

	/// The word at `address` (aligned) of process `pid`; `None` where it is
	/// not mapped.
	fn word(&mut self, pid: pid_t, address: usize) -> Option<usize> {
		let base = address & !(WINDOW - 1);
		if base != self.base {
			let local = libc::iovec { iov_base: self.words.as_mut_ptr().cast(), iov_len: WINDOW };
			let remote =
				libc::iovec { iov_base: std::ptr::without_provenance_mut(base), iov_len: WINDOW };
			// SAFETY: `local` is this window's buffer, `WINDOW` bytes; the
			// kernel reports an unmapped `remote` as a failure, never a fault.
			let read =
				unsafe { libc::process_vm_readv(pid, &raw const local, 1, &raw const remote, 1, 0) };
			self.base = base;
			self.len = usize::try_from(read).unwrap_or(0);
		}
		let offset = address - base;
		(offset + size_of::<usize>() <= self.len).then(|| self.words[offset / size_of::<usize>()])
	}
}

/// The frames from `regs`, reading the stack's words with `read` (`None`
/// where unmapped): the interrupted instruction, then each frame record's
/// return address while the chain climbs from the stack pointer and its
/// reads succeed (a stack ends where its mapping does). A chain shorter than
/// [`SHORT_WALK`] gives way to a [`scan`] for frames of `text` when that
/// finds more.
fn walk(
	regs: &Regs,
	read: &mut impl FnMut(usize) -> Option<usize>,
	text: &[Range<usize>],
	frames: &mut [usize; MAX_DEPTH],
) -> Walked {
	if regs.pc == 0 {
		return Walked { depth: 0, scanned: false };
	}
	frames[0] = regs.pc & ADDRESS_BITS;
	let depth = chain(regs.fp, regs.sp, read, frames, 1);
	if depth >= SHORT_WALK || text.is_empty() {
		return Walked { depth, scanned: false };
	}
	let mut walked = [0; SHORT_WALK];
	walked[..depth].copy_from_slice(&frames[..depth]);
	let scanned = scan(regs.sp, read, text, frames);
	if scanned > depth {
		Walked { depth: scanned, scanned: true }
	} else {
		frames[..depth].copy_from_slice(&walked[..depth]);
		Walked { depth, scanned: false }
	}
}

/// Puts in `frames` from `depth` on the return address of each frame record
/// from `fp` while the chain climbs from `floor` and its reads succeed: the
/// depth reached.
fn chain(
	mut fp: usize,
	floor: usize,
	read: &mut impl FnMut(usize) -> Option<usize>,
	frames: &mut [usize; MAX_DEPTH],
	mut depth: usize,
) -> usize {
	while depth < MAX_DEPTH && fp >= floor && fp.is_multiple_of(align_of::<usize>()) {
		let Some(next) = read(fp) else {
			break;
		};
		let Some(ret) = fp.checked_add(size_of::<usize>()).and_then(&mut *read) else {
			break;
		};
		let ret = ret & ADDRESS_BITS;
		if ret == 0 {
			break;
		}
		frames[depth] = ret;
		depth += 1;
		if next <= fp {
			break;
		}
		fp = next;
	}
	depth
}

/// The frames past `frames[0]` of a stack whose frame-pointer chain is lost
/// (code without frame pointers runs at `sp`): from `sp` up, within
/// [`SCAN`], the first frame record that returns into `text` (this
/// executable's code) and links to a record above it that does too, then
/// the chain from there. The depth; 1 when no such record turns up.
fn scan(
	sp: usize,
	read: &mut impl FnMut(usize) -> Option<usize>,
	text: &[Range<usize>],
	frames: &mut [usize; MAX_DEPTH],
) -> usize {
	const WORD: usize = size_of::<usize>();
	let end = sp.saturating_add(SCAN);
	let mut at = sp.next_multiple_of(WORD);
	while at < end {
		let Some(next) = read(at) else {
			break;
		};
		if next > at
			&& next - at <= MAX_FRAME
			&& next.is_multiple_of(WORD)
			&& returns_into(text, read, at)
			&& returns_into(text, read, next)
		{
			return chain(at, at, read, frames, 1);
		}
		at += WORD;
	}
	1
}

/// Whether the frame record at `record` returns into `text`.
fn returns_into(
	text: &[Range<usize>],
	read: &mut impl FnMut(usize) -> Option<usize>,
	record: usize,
) -> bool {
	record
		.checked_add(size_of::<usize>())
		.and_then(&mut *read)
		.is_some_and(|ret| {
			text
				.iter()
				.any(|range| range.contains(&(ret & ADDRESS_BITS)))
		})
}

/// [`super::symbol`] for Linux and Android: the module and offset by
/// `dladdr`; the name from the executable's own symbol table where it has
/// one, else the loader's symbol only where `address` lies inside it
/// (`dladdr1`'s symbol size; Android's loader gives none, so its nearest
/// symbol stands).
pub(super) fn symbol(address: usize) -> Option<Symbol> {
	let symbol = super::dladdr_symbol(address)?;
	cfg_select! {
		all(target_os = "linux", target_env = "gnu") => {
			Some(Symbol { name: executable::name(address).or_else(|| sized_name(address)), ..symbol })
		},
		_ => Some(symbol),
	}
}

/// The name of the loader's symbol containing `address` (`dladdr1` with
/// the symbol's table entry, for its size).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn sized_name(address: usize) -> Option<String> {
	/// `RTLD_DL_SYMENT`: `dladdr1`'s extra answer is the symbol's entry.
	const SYMENT: c_int = 1;
	#[cfg(target_pointer_width = "64")]
	type Sym = libc::Elf64_Sym;
	#[cfg(not(target_pointer_width = "64"))]
	type Sym = libc::Elf32_Sym;

	let mut info = MaybeUninit::<libc::Dl_info>::zeroed();
	let mut entry: *mut c_void = std::ptr::null_mut();
	// SAFETY: `info` and `entry` are writable; `dladdr1` only reads the
	// loader's tables and fills them.
	let found = unsafe {
		libc::dladdr1(
			std::ptr::without_provenance(address),
			info.as_mut_ptr(),
			&raw mut entry,
			SYMENT,
		)
	};
	if found == 0 || entry.is_null() {
		return None;
	}
	// SAFETY: `dladdr1` succeeded, so it filled `info`.
	let info = unsafe { info.assume_init() };
	// SAFETY: `entry` points at the symbol's table entry, in the module's
	// mapping, which stays while the module is loaded.
	let size = unsafe { (*entry.cast::<Sym>()).st_size } as usize;
	let start = info.dli_saddr.addr();
	if info.dli_sname.is_null() || !(start..start.saturating_add(size)).contains(&address) {
		return None;
	}
	// SAFETY: `dli_sname` is the symbol's name, a C string the loader keeps
	// while the module is loaded.
	Some(
		unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }
			.to_string_lossy()
			.into_owned(),
	)
}

/// The executable's own symbol table (`.symtab`, from `/proc/self/exe`):
/// the loader's tables name only the few symbols it exports. A shipped
/// executable has none.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod executable {
	use std::{fs::File, os::unix::fs::FileExt, sync::LazyLock};

	/// `PT_LOAD`.
	const LOAD: u32 = 1;
	/// `PT_PHDR`.
	const PHDR: u32 = 6;
	/// `SHT_SYMTAB`.
	const SYMTAB: u32 = 2;
	/// `STT_FUNC`.
	const FUNC: u8 = 2;
	/// The size of an `Elf64_Sym`.
	const SYM_SIZE: usize = 24;

	/// A function of the table: link-time addresses.
	struct Function {
		start: usize,
		end:   usize,
		/// Its name's offset in the string table.
		name:  u32,
	}

	/// The executable's functions, read once.
	struct Executable {
		/// The file, to read names from as they are asked for.
		file:      File,
		/// Run-time address minus link-time address.
		bias:      usize,
		/// The link-time extent of its loaded segments.
		extent:    (usize, usize),
		/// Its sized functions, by start.
		functions: Vec<Function>,
		/// The string table's file offset and size.
		names:     (u64, u64),
	}

	/// The table, read at the first name asked for.
	static EXECUTABLE: LazyLock<Option<Executable>> = LazyLock::new(Executable::read);

	/// The name of the executable's function containing `address`; `None`
	/// outside the executable or its sized functions, or in a shipped build.
	pub(super) fn name(address: usize) -> Option<String> {
		if cfg!(stencil_shipping) {
			return None;
		}
		EXECUTABLE.as_ref()?.name(address)
	}

	/// `N` bytes of `bytes` at `at`.
	fn bytes<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
		bytes.get(at..at.checked_add(N)?)?.try_into().ok()
	}

	fn u16_at(data: &[u8], at: usize) -> Option<u16> {
		bytes(data, at).map(u16::from_le_bytes)
	}

	fn u32_at(data: &[u8], at: usize) -> Option<u32> {
		bytes(data, at).map(u32::from_le_bytes)
	}

	fn u64_at(data: &[u8], at: usize) -> Option<usize> {
		bytes(data, at)
			.map(u64::from_le_bytes)
			.map(|value| value as usize)
	}

	/// `len` bytes of `file` at `offset`.
	fn read_at(file: &File, offset: usize, len: usize) -> Option<Vec<u8>> {
		let mut data = vec![0; len];
		file.read_exact_at(&mut data, offset as u64).ok()?;
		Some(data)
	}

	impl Executable {
		/// Reads `/proc/self/exe`'s headers and symbol table (ELF64,
		/// little-endian); `None` when it has no symbol table.
		fn read() -> Option<Self> {
			let file = File::open("/proc/self/exe").ok()?;
			let header = read_at(&file, 0, 64)?;
			if header[..4] != *b"\x7fELF" || header[4] != 2 || header[5] != 1 {
				return None;
			}
			let (phoff, shoff) = (u64_at(&header, 0x20)?, u64_at(&header, 0x28)?);
			let (phentsize, phnum) =
				(u16_at(&header, 0x36)? as usize, u16_at(&header, 0x38)? as usize);
			let (shentsize, shnum) =
				(u16_at(&header, 0x3a)? as usize, u16_at(&header, 0x3c)? as usize);

			// Where the program headers are at run time (the auxiliary
			// vector) against where they are linked: the load bias.
			let programs = read_at(&file, phoff, phentsize.checked_mul(phnum)?)?;
			let mut extent = (usize::MAX, 0);
			let (mut phdr, mut loaded_phdr) = (None, None);
			for program in programs.chunks_exact(phentsize) {
				let (kind, offset) = (u32_at(program, 0)?, u64_at(program, 8)?);
				let (vaddr, filesz, memsz) =
					(u64_at(program, 16)?, u64_at(program, 32)?, u64_at(program, 40)?);
				match kind {
					LOAD => {
						extent = (extent.0.min(vaddr), extent.1.max(vaddr.saturating_add(memsz)));
						if (offset..offset.saturating_add(filesz)).contains(&phoff) {
							loaded_phdr = Some(vaddr + (phoff - offset));
						}
					},
					PHDR => phdr = Some(vaddr),
					_ => {},
				}
			}
			// SAFETY: `getauxval` only reads the auxiliary vector.
			let at_phdr = unsafe { libc::getauxval(libc::AT_PHDR) } as usize;
			if at_phdr == 0 {
				return None;
			}
			let bias = at_phdr.wrapping_sub(phdr.or(loaded_phdr)?);

			// Many sections count in section 0's size instead.
			let shnum = match shnum {
				0 => u64_at(&read_at(&file, shoff, shentsize)?, 32)?,
				n => n,
			};
			let sections = read_at(&file, shoff, shentsize.checked_mul(shnum)?)?;
			let section = |index: usize| sections.get(index * shentsize..(index + 1) * shentsize);
			let symtab = sections
				.chunks_exact(shentsize)
				.find(|section| u32_at(section, 4) == Some(SYMTAB))?;
			let strtab = section(u32_at(symtab, 40)? as usize)?;
			let names = (u64_at(strtab, 24)? as u64, u64_at(strtab, 32)? as u64);
			let entsize = u64_at(symtab, 56)?.max(SYM_SIZE);
			let symbols = read_at(&file, u64_at(symtab, 24)?, u64_at(symtab, 32)?)?;
			let mut functions: Vec<Function> = symbols
				.chunks_exact(entsize)
				.filter_map(|sym| {
					let (info, shndx) = (sym[4], u16_at(sym, 6)?);
					let (start, size) = (u64_at(sym, 8)?, u64_at(sym, 16)?);
					(info & 0xf == FUNC && shndx != 0 && size != 0).then(|| Function {
						start,
						end: start.saturating_add(size),
						name: u32_at(sym, 0).unwrap_or_default(),
					})
				})
				.collect();
			functions.sort_unstable_by_key(|function| function.start);
			Some(Self { file, bias, extent, functions, names })
		}

		/// The name of the function containing run-time `address`.
		fn name(&self, address: usize) -> Option<String> {
			let address = address.wrapping_sub(self.bias);
			if !(self.extent.0..self.extent.1).contains(&address) {
				return None;
			}
			let index = self
				.functions
				.partition_point(|f| f.start <= address)
				.checked_sub(1)?;
			let function = &self.functions[index];
			(address < function.end).then(|| self.string(function.name))?
		}

		/// The NUL-terminated string at `offset` of the string table.
		fn string(&self, offset: u32) -> Option<String> {
			let (table, size) = self.names;
			let mut name = Vec::new();
			let mut at = u64::from(offset);
			let mut chunk = [0_u8; 256];
			loop {
				let len = size
					.checked_sub(at)
					.filter(|&left| left > 0)?
					.min(chunk.len() as u64) as usize;
				self
					.file
					.read_exact_at(&mut chunk[..len], table + at)
					.ok()?;
				if let Some(end) = chunk[..len].iter().position(|&byte| byte == 0) {
					name.extend_from_slice(&chunk[..end]);
					return String::from_utf8(name).ok();
				}
				name.extend_from_slice(&chunk[..len]);
				at += len as u64;
			}
		}
	}
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
	use std::sync::{
		Arc, Barrier,
		atomic::{AtomicBool, AtomicI32},
	};

	use super::*;

	const WORD: usize = size_of::<usize>();
	/// This executable's code, in the fake stacks.
	const TEXT: Range<usize> = 0x40_0000..0x50_0000;
	/// A system library's code.
	const LIBC: usize = 0x7f00_0000;
	/// The fake stack's lowest address: its stack pointer.
	const SP: usize = 0x1000;

	/// What a driver built without frame pointers leaves above the stack
	/// pointer, under a chain of three frame records, the outermost into the
	/// C library.
	fn stack() -> Vec<usize> {
		let mut words = vec![0; 32];
		for (index, word) in [
			// A local, then a stale address of our code under no record.
			(0, 5),
			(1, 0x48_0000),
			// A pointer up the stack above a return into the driver.
			(2, SP + 0x30),
			(3, LIBC + 0x10),
			// Our innermost record, its caller's, and the outermost.
			(4, SP + 0x40),
			(5, 0x40_1000),
			(8, SP + 0x80),
			(9, 0x40_2000),
			(16, 0),
			(17, LIBC + 0x20),
		] {
			words[index] = word;
		}
		words
	}

	/// Walks [`stack`] from a driver's instruction with frame pointer `fp`.
	fn walk_from(fp: usize, text: &[Range<usize>]) -> (Walked, Vec<usize>) {
		let words = stack();
		let mut read = |address: usize| {
			let offset = address.checked_sub(SP)?;
			(offset % WORD == 0).then(|| words.get(offset / WORD).copied())?
		};
		let mut frames = [0; MAX_DEPTH];
		let regs = Regs { pc: LIBC + 0x1234, sp: SP, fp };
		let walked = walk(&regs, &mut read, text, &mut frames);
		(walked, frames[..walked.depth].to_vec())
	}

	#[test]
	fn a_walk_lost_in_code_without_frame_pointers_resumes_at_our_frames() {
		// The driver's frame-pointer register holds data, not a record.
		let (walked, frames) = walk_from(0xdead_beef, &[TEXT]);
		assert_eq!(walked, Walked { depth: 4, scanned: true });
		assert_eq!(
			frames,
			[LIBC + 0x1234, 0x40_1000, 0x40_2000, LIBC + 0x20],
			"the stale address and the pointer above a driver's return are passed over"
		);
	}

	#[test]
	fn a_scan_replaces_only_a_short_walk_and_only_when_it_finds_more() {
		let (walked, frames) = walk_from(SP + 0x20, &[TEXT]);
		assert_eq!(walked, Walked { depth: 4, scanned: false }, "a whole chain needs no scan");
		assert_eq!(frames[1], 0x40_1000);
		let (walked, frames) = walk_from(SP + 0x80, &[0x90_0000..0x91_0000]);
		assert_eq!(walked, Walked { depth: 2, scanned: false }, "nothing of our code on the stack");
		assert_eq!(frames, [LIBC + 0x1234, LIBC + 0x20], "the walk's frames stand");
		let (walked, _) = walk_from(0xdead_beef, &[]);
		assert_eq!(walked, Walked { depth: 1, scanned: false }, "the profiler never scans");
	}

	#[test]
	fn the_kernels_files_parse() {
		assert_eq!(
			stat_state("4242 (tern (ui) ) D 1 4242 0"),
			Some('D'),
			"a name holds ( ) and spaces"
		);
		assert_eq!(wait_channel("0\n"), None, "0: not waiting");
		assert_eq!(
			wait_channel("dma_fence_default_wait\n").as_deref(),
			Some("dma_fence_default_wait")
		);
		assert_eq!(Syscall::parse("running\n"), Some(Syscall::Running));
		assert_eq!(
			Syscall::parse("-1 0x7ffc1000 0x7f001234\n"),
			Some(Syscall::Waiting { number: -1, arg1: 0, sp: 0x7ffc_1000, pc: 0x7f00_1234 })
		);
		assert_eq!(
			Syscall::parse("16 0x9 0xc0186444 0x7ffc2000 0x0 0x0 0x0 0x7ffc1000 0x7f001234\n"),
			Some(Syscall::Waiting {
				number: 16,
				arg1:   0xc018_6444,
				sp:     0x7ffc_1000,
				pc:     0x7f00_1234,
			})
		);
		assert_eq!(Syscall::parse("16 0x9 0xc0186444"), None, "cut short");
	}

	#[test]
	fn a_thread_in_a_driver_wait_is_described_by_the_kernel() {
		let task = Task {
			state:   Some('D'),
			wchan:   Some("i915_gem_wait_ioctl".to_owned()),
			syscall: Some(Syscall::Waiting {
				number: libc::SYS_ioctl,
				arg1:   0xc010_646c,
				sp:     0x7ffc_1000,
				pc:     0x7f00_1234,
			}),
		};
		assert_eq!(
			task.describe(NotStopped::TimedOut),
			"not stopped in time; kernel: state D (uninterruptible), wchan i915_gem_wait_ioctl, \
			 ioctl 0xc010646c"
		);
		assert_eq!(task.user(), Some((0x7f00_1234, 0x7ffc_1000)));
		let running = Task { state: Some('R'), syscall: Some(Syscall::Running), ..Task::default() };
		assert_eq!(running.user(), None, "a running thread's registers are unknown");
		assert_eq!(
			Task::default().describe(NotStopped::Blocked),
			"not stopped: it blocks SIGPROF; the kernel says nothing"
		);
	}

	#[test]
	fn the_executables_code_is_known_by_its_file_even_once_replaced() {
		let maps = b"\
55000000-55100000 r--p 00000000 fd:01 1311 /opt/tern/tern (deleted)
55100000-55400000 r-xp 00100000 fd:01 1311 /opt/tern/\xfftern (deleted)
55400000-55500000 rw-p 00400000 fd:01 1311 /opt/tern/tern (deleted)
55600000-55700000 rw-p 00000000 00:00 0 
7c000000-7c100000 r-xp 00028000 fd:01 2222 /usr/lib/\xfelibc.so.6
7ff00000-7ff10000 rw-p 00000000 00:00 0                          [stack]
";
		assert_eq!(executable_text(maps, 0x5520_0000), [0x5510_0000..0x5540_0000]);
		assert!(executable_text(maps, 0x5560_0000).is_empty(), "anonymous memory is no file");
		assert!(executable_text(maps, 0x10).is_empty(), "unmapped");
	}

	#[test]
	fn a_failed_send_describes_the_live_thread_instead_of_returning_an_empty_walk() {
		let mut sampler = Sampler::new().unwrap();
		// tgkill rejects a zero process id even when the thread exists.
		sampler.pid = 0;
		let capture = sample_sleeper(libc::SIG_UNBLOCK, |target, frames| {
			target.capture_with(Some(&mut sampler), frames, &[])
		});
		let note = capture.note.unwrap();
		assert!(note.starts_with("not stopped: could not send SIGPROF; kernel: state S"), "{note}");
		assert!(note.contains("futex op"), "{note}");
		assert_eq!(capture.depth, 1, "the kernel's instruction alone without text ranges");
		assert!(!note.contains("stack scan"), "{note}");
	}

	#[test]
	fn a_profilers_transient_mask_does_not_hide_the_interrupted_stack() {
		let _profiler = Sampler::new().unwrap();
		let watchdog = thread_id();
		let tid = Arc::new(AtomicI32::new(0));
		let done = Arc::new(AtomicBool::new(false));
		let thread = stencil_thread::Builder::new("resuming-test", stencil_thread::Qos::Utility)
			.spawn({
				let (tid, done) = (Arc::clone(&tid), Arc::clone(&done));
				move || {
					// Model the interval between the profiler releasing its lock
					// and rt_sigreturn restoring the thread's original mask.
					let exchange = SIGNAL_STATE.lock();
					set_mask(libc::SIG_BLOCK);
					tid.store(thread_id(), Ordering::Release);
					// Let the watchdog reach the exchange, but never hold the
					// lock indefinitely if /proc cannot show its system call.
					let deadline = Instant::now() + CAPTURE_ANSWER;
					while Instant::now() < deadline && !in_futex(watchdog) {
						std::thread::yield_now();
					}
					drop(exchange);
					// Keep the mask through the watchdog's first observation.
					while !done.load(Ordering::Acquire) {
						if SIGNAL_STATE.is_locked() && Task::read(watchdog).state == Some('S') {
							set_mask(libc::SIG_UNBLOCK);
							break;
						}
						std::thread::yield_now();
					}
					while !done.load(Ordering::Acquire) {
						std::thread::yield_now();
					}
				}
			})
			.unwrap();
		while tid.load(Ordering::Acquire) == 0 {
			std::thread::yield_now();
		}
		let target = Target(tid.load(Ordering::Acquire));
		let mut frames = [0; MAX_DEPTH];
		let capture = target.capture(&mut frames);
		done.store(true, Ordering::Release);
		thread.join().unwrap();
		assert!(matches!(capture.note.as_deref(), None | Some(SCANNED)), "{capture:?}");
		#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
		assert_ne!(frames[0], 0);
	}

	fn set_mask(how: c_int) {
		let mut set = MaybeUninit::<libc::sigset_t>::uninit();
		// SAFETY: `sigemptyset` fills `set` before the others read it;
		// the mask is this worker thread's own.
		unsafe {
			libc::sigemptyset(set.as_mut_ptr());
			libc::sigaddset(set.as_mut_ptr(), SIGNAL);
			libc::pthread_sigmask(how, set.as_ptr(), std::ptr::null_mut());
		}
	}

	fn in_futex(tid: pid_t) -> bool {
		matches!(
			Task::read(tid).syscall,
			Some(Syscall::Waiting { number, .. }) if number == libc::SYS_futex
		)
	}

	fn sample_sleeper(
		mask: c_int,
		sample: impl FnOnce(&Target, &mut [usize; MAX_DEPTH]) -> Capture,
	) -> Capture {
		let tid = Arc::new(AtomicI32::new(0));
		let release = Arc::new(Barrier::new(2));
		let thread = stencil_thread::Builder::new("sleeper-test", stencil_thread::Qos::Utility)
			.spawn({
				let (tid, release) = (Arc::clone(&tid), Arc::clone(&release));
				move || {
					set_mask(mask);
					tid.store(thread_id(), Ordering::Release);
					release.wait();
				}
			})
			.unwrap();
		let deadline = Instant::now() + Duration::from_secs(10);
		while !in_futex(tid.load(Ordering::Acquire)) {
			assert!(Instant::now() < deadline, "the thread never waited");
			std::thread::sleep(Duration::from_millis(1));
		}
		let target = Target(tid.load(Ordering::Acquire));
		let mut frames = [0; MAX_DEPTH];
		let capture = sample(&target, &mut frames);
		release.wait();
		thread.join().unwrap();
		assert_ne!(frames[0], 0, "the kernel's instruction");
		capture
	}

	#[test]
	fn a_thread_that_blocks_the_signal_is_reported_from_the_kernel() {
		let capture = sample_sleeper(libc::SIG_BLOCK, Target::capture);
		let note = capture.note.unwrap();
		assert!(note.starts_with("not stopped: it blocks SIGPROF; kernel: state S"), "{note}");
		assert!(note.contains("futex op"), "{note}");
		assert!(capture.depth > 1, "the test's frames, found on the stack: {note}");
	}
}
