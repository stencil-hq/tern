//! The process's wall clock and random seed, which a headless run pins.
//!
//! Apps read the time ([`now`]) and seed their randomness ([`seed`]) here
//! rather than from the system, so the headless harness can [`pin`] both
//! before an app boots and every shot comes out the same. Unpinned (a live
//! window), they follow the system clock.
//!
//! Durations an app shows (how long a command ran) are measured on
//! [`instant`], which follows a headless session's virtual time on the thread
//! it drives ([`set_virtual`]) and the system's monotonic clock elsewhere.

use std::{cell::Cell, sync::OnceLock, time::Duration};

use web_time::Instant;

/// The pinned instant and seed, once [`pin`]ned.
static PIN: OnceLock<(jiff::Timestamp, u64)> = OnceLock::new();

thread_local! {
	/// This thread's virtual clock while a headless session drives it
	/// ([`set_virtual`]): its real origin and current virtual instant.
	static VIRTUAL: Cell<Option<(Instant, Instant)>> = const { Cell::new(None) };
}

/// The current instant: the pinned one, else the system clock's.
pub fn now() -> jiff::Timestamp {
	pinned().unwrap_or_else(jiff::Timestamp::now)
}

/// The pinned instant, `None` when the clock runs on the system's.
pub fn pinned() -> Option<jiff::Timestamp> {
	PIN.get().map(|&(at, _)| at)
}

/// The time zone dates and clock times are told in: UTC while the clock is
/// pinned, so shots match on every machine, else the system's.
pub fn zone() -> jiff::tz::TimeZone {
	if pinned().is_some() {
		jiff::tz::TimeZone::UTC
	} else {
		system_zone()
	}
}

/// The system's time zone.
#[cfg(not(target_os = "ios"))]
fn system_zone() -> jiff::tz::TimeZone {
	jiff::tz::TimeZone::system()
}

/// The system's time zone, from Foundation: iOS keeps no time zone database
/// where jiff looks for one (`/usr/share/zoneinfo`), so
/// `TimeZone::system` reads UTC there. The zone's rules are parsed again only
/// when its name changes (the device moved to another zone).
#[cfg(target_os = "ios")]
fn system_zone() -> jiff::tz::TimeZone {
	use std::sync::Mutex;

	use objc2_foundation::NSTimeZone;

	static LAST: Mutex<Option<(String, jiff::tz::TimeZone)>> = Mutex::new(None);
	let local = NSTimeZone::localTimeZone();
	let name = local.name().to_string();
	let mut last = LAST
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner);
	if let Some((known, tz)) = last.as_ref()
		&& *known == name
	{
		return tz.clone();
	}
	let tz = jiff::tz::TimeZone::tzif(&name, &local.data().to_vec())
		.unwrap_or_else(|_| jiff::tz::TimeZone::system());
	*last = Some((name, tz.clone()));
	tz
}

/// [`now`] in [`zone`].
pub fn zoned() -> jiff::Zoned {
	now().to_zoned(zone())
}

/// A random seed: the pinned one, else one from the system clock's
/// nanoseconds (different every run).
#[expect(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	reason = "folds the nanoseconds' bits into a seed"
)]
pub fn seed() -> u64 {
	PIN.get().map_or_else(
		|| {
			let nanos = jiff::Timestamp::now().as_nanosecond();
			// Fold the i128 into 64 bits: the low half varies fastest.
			(nanos as u64) ^ ((nanos >> 64) as u64)
		},
		|&(_, seed)| seed,
	)
}

/// Pins the clock at `at` and the seed at `seed` for the rest of the process.
///
/// The first pin wins: later calls (even with other values) are ignored, so
/// every reader sees one instant and one seed.
pub fn pin(at: jiff::Timestamp, seed: u64) {
	let _ = PIN.set((at, seed));
}

/// Now on the monotonic clock durations are measured on.
///
/// The system's, or, while a headless session drives this thread
/// ([`set_virtual`]), a point that moves only with the session's virtual
/// time, so what a run measures is a function of its script.
pub fn instant() -> Instant {
	VIRTUAL
		.with(Cell::get)
		.map_or_else(Instant::now, |(_, now)| now)
}

/// The time since `at` (an [`instant`]) on the same clock; zero for an
/// instant ahead of it.
pub fn since(at: Instant) -> Duration {
	instant().saturating_duration_since(at)
}

/// Sets this thread's virtual clock to `ms`, the time of the headless session
/// that drives it.
///
/// From then on [`instant`] follows the session's time, not the system's.
/// The session calls it whenever its virtual time moves. Negative, nonfinite
/// or unrepresentable times reset the clock to the session's origin.
pub fn set_virtual(ms: f64) {
	VIRTUAL.with(|clock| {
		let origin = clock.get().map_or_else(Instant::now, |(origin, _)| origin);
		let now = Duration::try_from_secs_f64(ms / 1_000.0)
			.ok()
			.and_then(|offset| origin.checked_add(offset))
			.unwrap_or(origin);
		clock.set(Some((origin, now)));
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn virtual_clock_recovers_at_the_same_origin_after_invalid_times() {
		let previous = VIRTUAL.take();
		set_virtual(0.0);
		let origin = instant();
		for ms in [
			-1.0,
			f64::NAN,
			f64::INFINITY,
			f64::NEG_INFINITY,
			1e25,
			// Fits a Duration but not a Linux Instant's signed seconds.
			#[cfg(target_os = "linux")]
			1e22,
		] {
			set_virtual(42.5);
			let later = instant();
			assert_eq!(since(origin), Duration::from_micros(42_500));
			set_virtual(ms);
			assert_eq!(instant(), origin);
			assert_eq!(since(later), Duration::ZERO);
		}
		VIRTUAL.set(previous);
	}
}
