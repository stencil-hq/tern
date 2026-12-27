//! A driver can take the whole process with it in a native present. The window
//! runtime shares the count with the next launch; no signal handler, allocation
//! or file operation on either render thread.

#[cfg(linux_desktop)]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(linux_desktop)]
static CALLS: OnceLock<&'static AtomicU32> = OnceLock::new();

/// Counts outstanding window-system calls in the launch monitor's shared word.
/// Install once, before opening the first window's device.
#[cfg(linux_desktop)]
pub fn watch_presents(calls: &'static AtomicU32) {
	let _ = CALLS.set(calls);
}

/// Keeps the call visible until the driver has returned, including on unwind.
#[cfg(linux_desktop)]
pub fn presenting() -> impl Drop {
	Present::enter(CALLS.get().copied())
}

struct Present<'a>(Option<&'a AtomicU32>);

impl<'a> Present<'a> {
	fn enter(calls: Option<&'a AtomicU32>) -> Self {
		if let Some(calls) = calls {
			calls.fetch_add(1, Ordering::Relaxed);
		}
		Self(calls)
	}
}

impl Drop for Present<'_> {
	fn drop(&mut self) {
		if let Some(calls) = self.0 {
			calls.fetch_sub(1, Ordering::Relaxed);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn overlapping_windows_stay_in_flight_until_both_drivers_return() {
		let calls = AtomicU32::new(0);
		let first = Present::enter(Some(&calls));
		let second = Present::enter(Some(&calls));
		drop(first);
		assert_eq!(calls.load(Ordering::Relaxed), 1);
		drop(second);
		assert_eq!(calls.load(Ordering::Relaxed), 0);
	}
}
