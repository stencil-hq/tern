//! Calling-thread CPU time clocks.

use std::time::Duration;

/// CPU time the calling thread has run (`CLOCK_THREAD_CPUTIME_ID`), or
/// `None` if reading the clock fails.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[must_use]
pub fn thread_time() -> Option<Duration> {
	/// `CLOCK_THREAD_CPUTIME_ID` in `<time.h>`.
	const CLOCK_THREAD_CPUTIME_ID: u32 = 16;
	unsafe extern "C" {
		/// libSystem's `clock_gettime_nsec_np`: nanoseconds on `clock`.
		safe fn clock_gettime_nsec_np(clock: u32) -> u64;
	}
	Some(Duration::from_nanos(clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)))
}

/// CPU time the calling thread has run (`CLOCK_THREAD_CPUTIME_ID`), or
/// `None` if `clock_gettime` fails.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[must_use]
pub fn thread_time() -> Option<Duration> {
	let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
	// SAFETY: `time` points to valid writable storage for `libc::timespec`.
	if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) } != 0 {
		return None;
	}
	// SAFETY: `clock_gettime` returned 0, so `time` is initialized.
	let time = unsafe { time.assume_init() };
	let secs = u64::try_from(time.tv_sec).ok()?;
	let nanos = u32::try_from(time.tv_nsec).ok()?;
	if nanos >= 1_000_000_000 {
		return None;
	}
	Some(Duration::new(secs, nanos))
}

#[cfg(all(
	test,
	any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android")
))]
mod tests {
	use super::*;

	#[test]
	fn thread_time_advances_strictly_with_cpu_work() {
		let before = thread_time().expect("thread CPU clock should succeed");
		let mut after = before;
		let mut acc = 0u64;
		for round in 0..200u64 {
			for i in 0..100_000u64 {
				acc = acc.wrapping_add(std::hint::black_box(i ^ round).wrapping_mul(31));
			}
			std::hint::black_box(acc);
			after = thread_time().expect("thread CPU clock should succeed");
			if after > before {
				break;
			}
		}
		assert!(
			after > before,
			"expected strictly positive CPU time advancement: before={before:?}, after={after:?}"
		);
	}
}
