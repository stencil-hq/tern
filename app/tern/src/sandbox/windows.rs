//! The Windows sandbox: a job object per tab (`Local\<name>`), holding its
//! panes' programs and everything they start to the tab's ceilings (a hard
//! CPU rate cap, a job-wide memory limit).
//!
//! Each launcher opens the job (making it when it is the first), sets its
//! ceilings again (the tab's may have changed) and joins it, with a job of
//! its own that ends its process tree when the launcher exits. The last
//! launcher to exit closes the tab's job, which ends what is left in it.

use std::{
	io,
	os::windows::{
		ffi::OsStrExt as _,
		io::{AsRawHandle as _, BorrowedHandle, FromRawHandle as _, OwnedHandle},
	},
	process::{Command, ExitCode},
	sync::OnceLock,
	time::{Duration, Instant},
};

use windows_sys::{
	Win32::{
		Foundation::{FALSE, TRUE},
		System::{
			Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler},
			JobObjects::{
				AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
				JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_LIMIT_JOB_MEMORY,
				JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
				JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
				JobObjectBasicAccountingInformation, JobObjectCpuRateControlInformation,
				JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
			},
			Threading::GetCurrentProcess,
		},
	},
	core::BOOL,
};

use super::Args;
use crate::limits::Limits;

static TREE: OnceLock<OwnedHandle> = OnceLock::new();

/// Why the sandbox couldn't be made or the program run in it.
#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
	/// A system call failed.
	#[error("{what}: {source}")]
	Io {
		/// What was being done.
		what:   &'static str,
		/// Why it failed.
		#[source]
		source: io::Error,
	},
}

impl Error {
	/// The launcher's exit code.
	pub(super) const fn code(&self) -> u8 {
		match self {
			Self::Io { .. } => 1,
		}
	}
}

/// `what` failed with `source`.
const fn io(what: &'static str) -> impl FnOnce(io::Error) -> Error {
	move |source| Error::Io { what, source }
}

/// `what` failed with this thread's last error.
fn last_error(what: &'static str) -> Error {
	io(what)(io::Error::last_os_error())
}

/// Runs `args`' program in its tab's job, exiting with its exit code.
pub(super) fn run(args: Args) -> Result<ExitCode, Error> {
	let job = open_job(&args.name)?;
	limit(&job, args.limits)?;
	// SAFETY: both handles are open: the job's and this process's.
	if unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0 {
		return Err(last_error("can't join the sandbox's job"));
	}
	// Keep jobs open until exit: dropping one ends this process with code 0.
	std::mem::forget(job);
	// SAFETY: GetCurrentProcess returns this process's valid pseudo-handle.
	let tree = stencil_os::process::kill_on_close(
		unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) },
		stencil_os::process::Leaving::Never,
	);
	let Some(tree) = tree else {
		return Err(last_error("can't hold the program's tree"));
	};
	let _ = TREE.set(tree);
	// SAFETY: `swallow` is a valid handler for the process's life.
	if unsafe { SetConsoleCtrlHandler(Some(swallow), TRUE) } == 0 {
		return Err(last_error("can't leave Ctrl+C to the program"));
	}
	let status = Command::new(&args.program)
		.args(&args.arguments)
		.status()
		.map_err(io("the program didn't start"))?;
	let code = status.code().unwrap_or(1);
	// An exit code beyond a byte (an NTSTATUS) exits as it is.
	Ok(u8::try_from(code).map_or_else(|_| std::process::exit(code), ExitCode::from))
}

/// Swallows Ctrl+C/Break and waits on console close for the program tree.
unsafe extern "system" fn swallow(event: u32) -> BOOL {
	if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
		return TRUE;
	}
	if event == CTRL_CLOSE_EVENT {
		if let Some(tree) = TREE.get() {
			let deadline = Instant::now() + Duration::from_millis(4_500);
			while active_processes(tree) > 1 && Instant::now() < deadline {
				std::thread::sleep(Duration::from_millis(20));
			}
		}
		return TRUE;
	}
	FALSE
}

fn active_processes(job: &OwnedHandle) -> u32 {
	let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
	// SAFETY: `job` is open and `info` is the accounting structure.
	let ok = unsafe {
		QueryInformationJobObject(
			job.as_raw_handle(),
			JobObjectBasicAccountingInformation,
			(&raw mut info).cast(),
			size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
			std::ptr::null_mut(),
		)
	};
	if ok == 0 { 0 } else { info.ActiveProcesses }
}

/// The job `Local\<name>`, made when no launcher of the sandbox has it open.
fn open_job(name: &str) -> Result<OwnedHandle, Error> {
	let name = std::ffi::OsStr::new(&format!("Local\\{name}"))
		.encode_wide()
		.chain([0])
		.collect::<Vec<u16>>();
	// SAFETY: no attributes; `name` is NUL-terminated and alive for the
	// call. An existing job of that name is opened instead.
	let job = unsafe { CreateJobObjectW(std::ptr::null(), name.as_ptr()) };
	if job.is_null() {
		return Err(last_error("can't make the sandbox's job"));
	}
	// SAFETY: a fresh handle this function owns.
	Ok(unsafe { OwnedHandle::from_raw_handle(job) })
}

/// Sets `job`'s ceilings to `limits`, clearing an unset one; the job ends
/// what it holds when its last handle closes.
fn limit(job: &OwnedHandle, limits: Limits) -> Result<(), Error> {
	let mut memory = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
	memory.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
	if let Some(mib) = limits.memory_mib {
		memory.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
		memory.JobMemoryLimit = usize::try_from(u64::from(mib.get()) << 20)
			.map_err(|_| io("the memory limit")(io::ErrorKind::InvalidInput.into()))?;
	}
	set(job, JobObjectExtendedLimitInformation, &memory, "can't set the sandbox's memory limit")?;
	let mut cpu = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
	if let Some(cpus) = limits.cpus {
		cpu.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
		cpu.Anonymous.CpuRate = cpu_rate(cpus.get(), logical_cpus());
	}
	set(job, JobObjectCpuRateControlInformation, &cpu, "can't set the sandbox's CPU limit")
}

/// Sets `info` of class `class` on `job`.
fn set<T>(job: &OwnedHandle, class: i32, info: &T, what: &'static str) -> Result<(), Error> {
	let size =
		u32::try_from(size_of::<T>()).map_err(|_| io(what)(io::ErrorKind::InvalidInput.into()))?;
	// SAFETY: `info` is the structure `class` names, alive for the call; the
	// job's handle is open.
	let set = unsafe {
		SetInformationJobObject(job.as_raw_handle(), class, std::ptr::from_ref(info).cast(), size)
	};
	if set == 0 {
		Err(last_error(what))
	} else {
		Ok(())
	}
}

/// This machine's logical CPUs.
fn logical_cpus() -> u32 {
	std::thread::available_parallelism()
		.ok()
		.and_then(|count| u32::try_from(count.get()).ok())
		.unwrap_or(1)
}

/// The job's CPU rate for `cpus` of `logical` CPUs, in hundredths of a
/// percent of the whole machine (1 to 10000).
fn cpu_rate(cpus: u16, logical: u32) -> u32 {
	(u32::from(cpus) * 10_000 / logical.max(1)).clamp(1, 10_000)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The rate is a share of the whole machine, never zero nor above it.
	#[test]
	fn cpu_rates_stay_in_range() {
		assert_eq!(cpu_rate(4, 16), 2500);
		assert_eq!(cpu_rate(1, 20_000), 1);
		assert_eq!(cpu_rate(32, 16), 10_000);
	}

	#[test]
	#[ignore = "runs as a subprocess"]
	fn sandbox_helper() {
		let Ok(name) = std::env::var("TERN_TEST_SANDBOX_NAME") else {
			return;
		};
		let args = Args {
			name,
			limits: Limits {
				cpus:       Some(std::num::NonZeroU16::new(1).unwrap()),
				memory_mib: None,
			},
			program: std::ffi::OsString::from("cmd.exe"),
			arguments: ["/c", "exit", "7"].map(std::ffi::OsString::from).to_vec(),
		};
		assert_eq!(run(args).expect("the sandbox starts the program"), ExitCode::from(7));
	}

	#[test]
	fn run_starts_the_program_and_propagates_its_exit_code() {
		let status = Command::new(std::env::current_exe().unwrap())
			.args(["--exact", "sandbox::windows::tests::sandbox_helper", "--ignored", "-q"])
			.env("TERN_TEST_SANDBOX_NAME", format!("tern-test-run-{}", std::process::id()))
			.status()
			.unwrap();
		assert!(status.success(), "the sandbox helper failed: {status}");
	}

	#[test]
	#[ignore = "runs as a subprocess"]
	fn sandbox_isolation_launcher() {
		let Ok(name) = std::env::var("TERN_TEST_SANDBOX_NAME") else {
			return;
		};
		let args = Args {
			name,
			limits: Limits {
				cpus:       Some(std::num::NonZeroU16::new(1).unwrap()),
				memory_mib: None,
			},
			program: std::env::current_exe().unwrap().into_os_string(),
			arguments: [
				"--exact",
				"sandbox::windows::tests::sandbox_isolation_program",
				"--ignored",
				"-q",
			]
			.map(std::ffi::OsString::from)
			.to_vec(),
		};
		let _ = run(args);
	}

	#[test]
	#[ignore = "runs as a subprocess"]
	#[allow(clippy::zombie_processes, reason = "the launcher's tree job ends the child")]
	fn sandbox_isolation_program() {
		use std::os::windows::process::CommandExt as _;

		use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

		let Ok(pid_file) = std::env::var("TERN_TEST_SANDBOX_PID_FILE") else {
			return;
		};
		let child = Command::new(std::env::current_exe().unwrap())
			.args(["--exact", "sandbox::windows::tests::sandbox_isolation_child", "--ignored", "-q"])
			.env("TERN_TEST_SANDBOX_CHILD", "1")
			.creation_flags(CREATE_NO_WINDOW)
			.spawn()
			.unwrap();
		let tmp = format!("{pid_file}.tmp");
		std::fs::write(&tmp, child.id().to_string()).unwrap();
		std::fs::rename(&tmp, &pid_file).unwrap();
		std::thread::sleep(std::time::Duration::from_secs(30));
	}

	#[test]
	#[ignore = "runs as a subprocess"]
	fn sandbox_isolation_child() {
		if std::env::var_os("TERN_TEST_SANDBOX_CHILD").is_none() {
			return;
		}
		std::thread::sleep(std::time::Duration::from_secs(30));
	}

	#[test]
	fn closing_one_sandboxed_pane_spares_its_sibling() {
		use std::{
			process::{Child, Stdio},
			time::{Duration, Instant},
		};

		use stencil_os::process::{Signal, exited_within, signal};

		struct Cleanup(Vec<Child>, Vec<u32>);
		impl Drop for Cleanup {
			fn drop(&mut self) {
				for pid in self.1.drain(..) {
					let _ = signal(pid, Signal::Kill);
					let _ = exited_within(pid, Duration::from_secs(2));
				}
				for child in &mut self.0 {
					let _ = child.kill();
					let _ = child.wait();
				}
			}
		}

		let base = tempfile::tempdir().expect("tempdir");
		let exe = std::env::current_exe().unwrap();
		let name = format!("tern-test-iso-{}", std::process::id());
		let mut cleanup = Cleanup(Vec::new(), Vec::new());
		let spawn_launcher = |pid_file: &std::path::Path| {
			let mut command = Command::new(&exe);
			command
				.args([
					"--exact",
					"sandbox::windows::tests::sandbox_isolation_launcher",
					"--ignored",
					"-q",
				])
				.env("TERN_TEST_SANDBOX_NAME", &name)
				.env("TERN_TEST_SANDBOX_PID_FILE", pid_file)
				.stdin(Stdio::null())
				.stdout(Stdio::null())
				.stderr(Stdio::null());
			command.spawn().expect("spawn sandbox launcher")
		};
		let pids_a = base.path().join("a.pid");
		let pids_b = base.path().join("b.pid");
		let launcher_a = spawn_launcher(&pids_a);
		let pid_a = launcher_a.id();
		cleanup.0.push(launcher_a);
		let launcher_b = spawn_launcher(&pids_b);
		let pid_b = launcher_b.id();
		cleanup.0.push(launcher_b);
		let deadline = Instant::now() + Duration::from_secs(10);
		let child_pid = |path: &std::path::Path| loop {
			if let Ok(text) = std::fs::read_to_string(path)
				&& let Ok(pid) = text.trim().parse::<u32>()
			{
				break pid;
			}
			assert!(Instant::now() < deadline, "helper never wrote {}", path.display());
			std::thread::sleep(Duration::from_millis(25));
		};
		let child_a = child_pid(&pids_a);
		cleanup.1.push(child_a);
		let child_b = child_pid(&pids_b);
		cleanup.1.push(child_b);
		assert!(stencil_os::process::alive(pid_a));
		assert!(stencil_os::process::alive(pid_b));
		assert!(stencil_os::process::alive(child_a));
		assert!(stencil_os::process::alive(child_b));

		let _ = cleanup.0[0].kill();
		let _ = cleanup.0[0].wait();
		assert!(exited_within(child_a, Duration::from_secs(2)), "pane A's descendant survived");
		std::thread::sleep(Duration::from_millis(100));
		assert!(stencil_os::process::alive(pid_b), "pane B's launcher died with pane A");
		assert!(stencil_os::process::alive(child_b), "pane B's descendant died with pane A");
	}
}
