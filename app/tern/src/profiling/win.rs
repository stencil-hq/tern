//! Windows: an in-process sampler over `DbgHelp`, in the manner of Very
//! Sleepy. Every tick each thread of the target is suspended, its context
//! read and its stack walked with `StackWalk64` (raw return addresses only),
//! then resumed. Once sampling is over every distinct address is named once
//! with `SymFromAddrW` and the stacks are written as folded text.
//!
//! `DbgHelp` is not thread-safe: every call is made on the recording thread.

use std::{
	collections::{HashMap, hash_map::Entry},
	mem::offset_of,
	time::{Duration, Instant},
};

use windows_sys::Win32::{
	Foundation::{
		CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError, HANDLE,
		INVALID_HANDLE_VALUE, LocalFree,
	},
	System::{
		Diagnostics::{
			Debug::{
				AddrModeFlat, CONTEXT, GetThreadContext, IMAGEHLP_MODULEW64, STACKFRAME64,
				SYMBOL_INFOW, SYMOPT_DEFERRED_LOADS, SYMOPT_FAIL_CRITICAL_ERRORS, SYMOPT_NO_PROMPTS,
				SYMOPT_UNDNAME, StackWalk64, SymCleanup, SymFromAddrW, SymFunctionTableAccess64,
				SymGetModuleBase64, SymGetModuleInfoW64, SymInitializeW, SymSetOptions,
			},
			ToolHelp::{
				CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
			},
		},
		SystemInformation::{GetLocalTime, IMAGE_FILE_MACHINE_UNKNOWN},
		Threading::{
			GetCurrentProcessId, GetThreadDescription, IsWow64Process2, OpenProcess, OpenThread,
			PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
			QueryFullProcessImageNameW, ResumeThread, Sleep, SuspendThread, THREAD_GET_CONTEXT,
			THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
		},
	},
};

use super::{Error, Job, Meta, folded::Folder};

/// How often the thread list is refreshed.
const REFRESH: Duration = Duration::from_millis(100);
/// The deepest stack walked.
const MAX_FRAMES: usize = 256;
/// The longest symbol name read, in UTF-16 units.
const MAX_NAME: usize = 1024;

/// The machine `StackWalk64` walks.
#[cfg(target_arch = "x86_64")]
const MACHINE: u32 = windows_sys::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_AMD64 as u32;
/// The machine `StackWalk64` walks.
#[cfg(target_arch = "aarch64")]
const MACHINE: u32 = windows_sys::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_ARM64 as u32;

/// The registers `GetThreadContext` reads.
#[cfg(target_arch = "x86_64")]
const CONTEXT_FULL: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_FULL_AMD64;
/// The registers `GetThreadContext` reads.
#[cfg(target_arch = "aarch64")]
const CONTEXT_FULL: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_FULL_ARM64;

/// Samples `job.pid` into `job.out` as folded stacks.
pub(super) fn record(job: &Job) -> Result<(), Error> {
	// SAFETY: no arguments; always succeeds.
	if job.pid == unsafe { GetCurrentProcessId() } {
		// Suspending our own threads could freeze one holding the allocator's
		// lock.
		return Err(Error::Failed(
			stencil_i18n::tr!("cli.profiling_win.tern_can_t_sample_itself_on_windows").into_owned(),
		));
	}
	let process = open_process(job.pid)?;
	refuse_wow64(process.0)?;
	let path = image_path(process.0);
	let name = path
		.as_deref()
		.and_then(|p| p.rsplit(['\\', '/']).next())
		.map_or_else(
			|| {
				stencil_i18n::tr!(
					"cli.profiling_win.process",
					value_1 = stencil_i18n::Arg::display(&job.pid),
				)
			},
			str::to_owned,
		);
	let symbols = Symbols::new(process.0)?;

	let started = local_time();
	let (stacks, sampling) = sample(job, &symbols)?;
	job.symbolicating();

	let mut folder = Folder::new();
	let mut names = Names::default();
	for ((thread, addresses), count) in &stacks.counts {
		let thread = &stacks.threads[*thread];
		let frames: Vec<(String, Option<String>)> = addresses
			.iter()
			.enumerate()
			.rev()
			.map(|(i, &address)| names.resolve(&symbols, address, i == 0))
			.collect();
		folder.add(thread, frames.iter().map(|(n, m)| (n.as_str(), m.as_deref())), *count);
	}
	if folder.is_empty() {
		return Err(Error::Empty);
	}
	let meta = Meta {
		process: name,
		pid: job.pid,
		path,
		tool: String::from("dbghelp"),
		interval_us: average_interval_us(sampling.elapsed, sampling.ticks),
		duration_ms: u64::try_from(sampling.elapsed.as_millis()).unwrap_or(u64::MAX),
		time_weighted: false,
		started: Some(started),
	};
	folder.write(&job.out, &meta)?;
	Ok(())
}

/// A kernel handle, closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
	fn drop(&mut self) {
		// SAFETY: the handle is open and owned here.
		unsafe { CloseHandle(self.0) };
	}
}

/// Opens `pid` for reading its memory and threads.
fn open_process(pid: u32) -> Result<Handle, Error> {
	// SAFETY: plain call; a null result is checked.
	let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
	if !process.is_null() {
		return Ok(Handle(process));
	}
	// SAFETY: no arguments.
	match unsafe { GetLastError() } {
		ERROR_INVALID_PARAMETER => Err(Error::Gone),
		ERROR_ACCESS_DENIED => Err(Error::Denied(
			stencil_i18n::tr!("cli.profiling_win.it_runs_as_another_user_or_elevated").into_owned(),
		)),
		code => Err(Error::Failed(stencil_i18n::tr!(
			"cli.profiling_win.cannot_open_the_process",
			value_1 =
				stencil_i18n::Arg::display(&(std::io::Error::from_raw_os_error(code.cast_signed()))),
		))),
	}
}

/// Refuses a 32-bit process under WOW64: its stacks need a 32-bit walker.
fn refuse_wow64(process: HANDLE) -> Result<(), Error> {
	let mut machine = IMAGE_FILE_MACHINE_UNKNOWN;
	let mut native = IMAGE_FILE_MACHINE_UNKNOWN;
	// SAFETY: both out pointers are valid locals.
	let ok = unsafe { IsWow64Process2(process, &raw mut machine, &raw mut native) };
	if ok != 0 && machine != IMAGE_FILE_MACHINE_UNKNOWN {
		return Err(Error::Failed(
			stencil_i18n::tr!("cli.profiling_win.it_is_a_bit_process_tern_can").into_owned(),
		));
	}
	Ok(())
}

/// The process's executable.
fn image_path(process: HANDLE) -> Option<String> {
	let mut buf = vec![0u16; 32 * 1024];
	let mut len = u32::try_from(buf.len()).ok()?;
	// SAFETY: `buf` holds `len` units.
	let ok = unsafe {
		QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &raw mut len)
	};
	(ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

/// Now in local time, as `2026-10-03 04:09:11`.
fn local_time() -> String {
	// SAFETY: plain call; returns the time by value.
	let t = unsafe {
		let mut t = std::mem::zeroed();
		GetLocalTime(&raw mut t);
		t
	};
	format!(
		"{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
		t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
	)
}

/// `DbgHelp` attached to a process; cleaned up when dropped.
struct Symbols {
	/// The process.
	process: HANDLE,
}

impl Symbols {
	/// Attaches `DbgHelp` to `process`, loading its modules (symbols are
	/// loaded on first use) from the default search path, which includes
	/// `_NT_SYMBOL_PATH`.
	fn new(process: HANDLE) -> Result<Self, Error> {
		// SAFETY: plain calls; the null search path asks for the default.
		let ok = unsafe {
			SymSetOptions(
				SYMOPT_UNDNAME
					| SYMOPT_DEFERRED_LOADS
					| SYMOPT_FAIL_CRITICAL_ERRORS
					| SYMOPT_NO_PROMPTS,
			);
			SymInitializeW(process, std::ptr::null(), 1)
		};
		if ok == 0 {
			return Err(Error::Failed(stencil_i18n::tr!(
				"cli.profiling_win.cannot_load_the_process_s_symbols",
				value_1 = stencil_i18n::Arg::display(&(std::io::Error::last_os_error())),
			)));
		}
		Ok(Self { process })
	}
}

impl Drop for Symbols {
	fn drop(&mut self) {
		// SAFETY: `SymInitializeW` succeeded for this process.
		unsafe { SymCleanup(self.process) };
	}
}

/// A thread being sampled.
struct Thread {
	/// Its handle.
	handle: Handle,
	/// Its index in [`Stacks::threads`].
	name:   usize,
	/// Seen in the latest snapshot.
	seen:   bool,
}

/// Stacks gathered while sampling.
#[derive(Default)]
struct Stacks {
	/// Thread names.
	threads: Vec<String>,
	/// Samples by thread (index) and return addresses (innermost first).
	counts:  HashMap<(usize, Vec<u64>), u64>,
}

/// How sampling went.
struct Sampling {
	/// Time spent sampling.
	elapsed: Duration,
	/// Ticks taken.
	ticks:   u64,
}

/// `CONTEXT`, aligned as `GetThreadContext` requires.
#[repr(C, align(16))]
struct Context(CONTEXT);

/// Samples every thread of the process each tick until the job's duration
/// or until it is stopped.
fn sample(job: &Job, symbols: &Symbols) -> Result<(Stacks, Sampling), Error> {
	let mut stacks = Stacks::default();
	let mut threads: HashMap<u32, Thread> = HashMap::new();
	let start = Instant::now();
	let deadline = start + job.duration;
	let mut refreshed: Option<Instant> = None;
	let mut ticks = 0u64;
	let mut addresses = Vec::with_capacity(MAX_FRAMES);
	while !job.stopping() && Instant::now() < deadline {
		if refreshed.is_none_or(|t| t.elapsed() >= REFRESH) {
			if !refresh(job.pid, &mut threads, &mut stacks) && refreshed.is_none() {
				return Err(Error::Gone);
			}
			refreshed = Some(Instant::now());
			if threads.is_empty() {
				break;
			}
		}
		for thread in threads.values() {
			addresses.clear();
			walk(symbols.process, thread.handle.0, &mut addresses);
			if addresses.is_empty() {
				continue;
			}
			match stacks.counts.entry((thread.name, addresses.clone())) {
				Entry::Occupied(mut e) => *e.get_mut() += 1,
				Entry::Vacant(e) => {
					e.insert(1);
				},
			}
		}
		ticks += 1;
		// SAFETY: plain call.
		unsafe { Sleep(1) };
	}
	Ok((stacks, Sampling { elapsed: start.elapsed(), ticks }))
}

/// Brings `threads` up to date with the process's threads: opens new ones
/// and drops those that exited. Whether the snapshot could be taken.
fn refresh(pid: u32, threads: &mut HashMap<u32, Thread>, stacks: &mut Stacks) -> bool {
	// SAFETY: plain call; the result is checked.
	let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
	if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
		tracing::debug!(error = %std::io::Error::last_os_error(), "thread snapshot failed");
		return false;
	}
	let snapshot = Handle(snapshot);
	for thread in threads.values_mut() {
		thread.seen = false;
	}
	let mut entry =
		THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
	// SAFETY: `entry` is a valid THREADENTRY32 with its size set.
	let mut more = unsafe { Thread32First(snapshot.0, &raw mut entry) } != 0;
	let mut any = false;
	while more {
		if entry.th32OwnerProcessID == pid {
			any = true;
			let tid = entry.th32ThreadID;
			if let Some(thread) = threads.get_mut(&tid) {
				thread.seen = true;
			} else if let Some(handle) = open_thread(tid) {
				let name = thread_name(handle.0).unwrap_or_else(|| {
					stencil_i18n::tr!("cli.profiling_win.thread", tid = stencil_i18n::Arg::display(&tid),)
				});
				stacks.threads.push(name);
				threads.insert(tid, Thread { handle, name: stacks.threads.len() - 1, seen: true });
			}
		}
		// SAFETY: as above.
		more = unsafe { Thread32Next(snapshot.0, &raw mut entry) } != 0;
	}
	threads.retain(|_, t| t.seen);
	any
}

/// Opens thread `tid` for suspending and reading its registers.
fn open_thread(tid: u32) -> Option<Handle> {
	// SAFETY: plain call; a null result is checked.
	let handle = unsafe {
		OpenThread(
			THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
			0,
			tid,
		)
	};
	(!handle.is_null()).then_some(Handle(handle))
}

/// The thread's description, when it has one.
fn thread_name(thread: HANDLE) -> Option<String> {
	let mut text = std::ptr::null_mut();
	// SAFETY: `text` receives a LocalAlloc'd string, freed below.
	let hr = unsafe { GetThreadDescription(thread, &raw mut text) };
	if hr < 0 || text.is_null() {
		return None;
	}
	// SAFETY: `text` is a NUL-terminated wide string.
	let name = unsafe {
		let mut len = 0;
		while *text.add(len) != 0 {
			len += 1;
		}
		String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
	};
	// SAFETY: allocated by GetThreadDescription with LocalAlloc.
	unsafe { LocalFree(text.cast()) };
	let name = name.trim();
	(!name.is_empty()).then(|| name.to_owned())
}

/// Suspends `thread`, walks its stack into `addresses` (innermost first)
/// and resumes it. Leaves `addresses` empty when it cannot.
fn walk(process: HANDLE, thread: HANDLE, addresses: &mut Vec<u64>) {
	// SAFETY: `thread` is open with THREAD_SUSPEND_RESUME.
	if unsafe { SuspendThread(thread) } == u32::MAX {
		return;
	}
	// SAFETY: CONTEXT is plain data; zero is a valid start.
	let mut context: Context = unsafe { std::mem::zeroed() };
	context.0.ContextFlags = CONTEXT_FULL;
	// SAFETY: `context` is 16-byte aligned with its flags set.
	if unsafe { GetThreadContext(thread, &raw mut context.0) } != 0 {
		let mut frame = first_frame(&context.0);
		while addresses.len() < MAX_FRAMES {
			// SAFETY: the thread is suspended; `frame` and `context` are valid
			// and the default memory reader is used.
			let ok = unsafe {
				StackWalk64(
					MACHINE,
					process,
					thread,
					&raw mut frame,
					(&raw mut context.0).cast(),
					None,
					Some(SymFunctionTableAccess64),
					Some(SymGetModuleBase64),
					None,
				)
			};
			let pc = frame.AddrPC.Offset;
			if ok == 0 || pc == 0 {
				break;
			}
			addresses.push(pc);
		}
	}
	// SAFETY: suspended above; always resumed.
	unsafe { ResumeThread(thread) };
}

/// The walk's start from the thread's registers.
fn first_frame(context: &CONTEXT) -> STACKFRAME64 {
	let mut frame = STACKFRAME64::default();
	#[cfg(target_arch = "x86_64")]
	let (pc, fp, sp) = (context.Rip, context.Rbp, context.Rsp);
	// SAFETY: the union's two views are the same integer registers.
	#[cfg(target_arch = "aarch64")]
	let (pc, fp, sp) = (context.Pc, unsafe { context.Anonymous.X[29] }, context.Sp);
	frame.AddrPC.Offset = pc;
	frame.AddrPC.Mode = AddrModeFlat;
	frame.AddrFrame.Offset = fp;
	frame.AddrFrame.Mode = AddrModeFlat;
	frame.AddrStack.Offset = sp;
	frame.AddrStack.Mode = AddrModeFlat;
	frame
}

/// `SYMBOL_INFOW` with room for its name.
#[repr(C)]
struct SymbolBuf {
	/// The header; its `Name` is the name's first unit.
	info:  SYMBOL_INFOW,
	/// The rest of the name.
	_tail: [u16; MAX_NAME],
}

/// Frame names, each address resolved once.
#[derive(Default)]
struct Names {
	/// Name and module by (address, leaf).
	cache:   HashMap<(u64, bool), (String, Option<String>)>,
	/// Module file name by base.
	modules: HashMap<u64, Option<String>>,
}

impl Names {
	/// The name and module of the code at `address`; a return address
	/// (not the `leaf`) is looked up one byte back, inside its call.
	fn resolve(&mut self, symbols: &Symbols, address: u64, leaf: bool) -> (String, Option<String>) {
		if let Some(hit) = self.cache.get(&(address, leaf)) {
			return hit.clone();
		}
		let lookup = if leaf {
			address
		} else {
			address.saturating_sub(1)
		};
		// SAFETY: plain call.
		let base = unsafe { SymGetModuleBase64(symbols.process, lookup) };
		let module = if base == 0 {
			None
		} else {
			self
				.modules
				.entry(base)
				.or_insert_with(|| module_name(symbols.process, base))
				.clone()
		};
		let name = symbol_name(symbols.process, lookup)
			.unwrap_or_else(|| fallback_name(address, (base != 0).then_some(base), module.as_deref()));
		let hit = (name, module);
		self.cache.insert((address, leaf), hit.clone());
		hit
	}
}

/// The symbol at `address`.
fn symbol_name(process: HANDLE, address: u64) -> Option<String> {
	// SAFETY: plain data; zero is a valid start.
	let mut buf: SymbolBuf = unsafe { std::mem::zeroed() };
	buf.info.SizeOfStruct = size_of::<SYMBOL_INFOW>() as u32;
	buf.info.MaxNameLen = MAX_NAME as u32;
	let mut displacement = 0u64;
	let base = &raw mut buf;
	// SAFETY: `info` is first in the C layout. Derive both pointers from the
	// whole buffer since the variable-length name extends beyond `info`.
	if unsafe { SymFromAddrW(process, address, &raw mut displacement, base.cast()) } == 0 {
		return None;
	}
	let len = (buf.info.NameLen as usize).min(MAX_NAME);
	// SAFETY: DbgHelp wrote `len` UTF-16 units at `Name`, within `buf`.
	let name = unsafe {
		let start = base.byte_add(offset_of!(SYMBOL_INFOW, Name)).cast::<u16>();
		std::slice::from_raw_parts(start, len)
	};
	let name = String::from_utf16_lossy(name);
	(!name.is_empty()).then_some(name)
}

/// The file name of the module at `base`.
fn module_name(process: HANDLE, base: u64) -> Option<String> {
	let mut info = IMAGEHLP_MODULEW64 {
		SizeOfStruct: size_of::<IMAGEHLP_MODULEW64>() as u32,
		..Default::default()
	};
	// SAFETY: `info` is valid with its size set.
	if unsafe { SymGetModuleInfoW64(process, base, &raw mut info) } == 0 {
		return None;
	}
	let image = wide(&info.ImageName);
	let file = image.rsplit(['\\', '/']).next().unwrap_or_default();
	if file.is_empty() {
		Some(wide(&info.ModuleName)).filter(|m| !m.is_empty())
	} else {
		Some(file.to_owned())
	}
}

/// A NUL-terminated wide string in a fixed buffer.
fn wide(units: &[u16]) -> String {
	let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
	String::from_utf16_lossy(&units[..len])
}

/// A name for code with no symbol: `module + 0xoffset`, or the bare
/// address.
fn fallback_name(address: u64, base: Option<u64>, module: Option<&str>) -> String {
	match (base, module) {
		(Some(base), Some(module)) if address >= base => format!("{module} + {:#x}", address - base),
		_ => format!("{address:#x}"),
	}
}

/// The average time between `ticks` samples over `elapsed`, in µs (0 when
/// none were taken).
fn average_interval_us(elapsed: Duration, ticks: u64) -> u64 {
	if ticks == 0 {
		return 0;
	}
	u64::try_from(elapsed.as_micros() / u128::from(ticks)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fallback_names() {
		assert_eq!(
			fallback_name(0x7ff8_0000_1234, Some(0x7ff8_0000_0000), Some("ntdll.dll")),
			"ntdll.dll + 0x1234"
		);
		assert_eq!(fallback_name(0x1234, None, None), "0x1234");
		assert_eq!(fallback_name(0x1234, Some(0x2000), Some("a.dll")), "0x1234");
	}

	#[test]
	fn average_interval() {
		assert_eq!(average_interval_us(Duration::from_millis(5), 5), 1000);
		assert_eq!(average_interval_us(Duration::from_millis(5), 0), 0);
	}

	#[test]
	fn wide_strings() {
		assert_eq!(wide(&[u16::from(b'a'), u16::from(b'b'), 0, u16::from(b'c')]), "ab");
	}
}
