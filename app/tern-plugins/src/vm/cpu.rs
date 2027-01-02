//! The calling thread's CPU clock: what a call's budget of native calls
//! counts, so a thread the system starves or naps (App Nap, a busy machine)
//! does not run out of time it never got.

use std::time::Duration;

/// CPU time the calling thread has run (`CLOCK_THREAD_CPUTIME_ID`).
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android"))]
pub(super) fn thread_cpu() -> Duration {
	stencil_os::cpu::thread_time().unwrap_or(Duration::ZERO)
}

/// CPU time the calling thread has run, kernel and user (`GetThreadTimes`,
/// which advances at scheduler ticks: fine for budgets of 100s of ms).
#[cfg(windows)]
pub(super) fn thread_cpu() -> Duration {
	use std::ffi::c_void;
	/// `FILETIME`: 100 ns units.
	#[repr(C)]
	#[derive(Default)]
	struct FileTime {
		/// Low 32 bits.
		low:  u32,
		/// High 32 bits.
		high: u32,
	}
	impl FileTime {
		/// Its 100 ns units.
		fn ticks(&self) -> u64 {
			u64::from(self.high) << 32 | u64::from(self.low)
		}
	}
	#[link(name = "kernel32")]
	unsafe extern "system" {
		/// The pseudo handle of the calling thread.
		safe fn GetCurrentThread() -> *mut c_void;
		/// The thread's creation, exit, kernel and user times.
		fn GetThreadTimes(
			thread: *mut c_void,
			creation: *mut FileTime,
			exit: *mut FileTime,
			kernel: *mut FileTime,
			user: *mut FileTime,
		) -> i32;
	}
	let (mut creation, mut exit, mut kernel, mut user) =
		(FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
	// SAFETY: every out pointer is writable; the pseudo handle is always valid.
	unsafe {
		GetThreadTimes(
			GetCurrentThread(),
			&raw mut creation,
			&raw mut exit,
			&raw mut kernel,
			&raw mut user,
		);
	}
	Duration::from_nanos((kernel.ticks() + user.ticks()) * 100)
}

/// Wall time since the thread first asked: no thread CPU clock here.
#[cfg(not(any(
	target_os = "macos",
	target_os = "ios",
	target_os = "linux",
	target_os = "android",
	windows
)))]
pub(super) fn thread_cpu() -> Duration {
	use std::time::Instant;
	thread_local! {
		/// The clock's origin.
		static ORIGIN: Instant = Instant::now();
	}
	ORIGIN.with(Instant::elapsed)
}
