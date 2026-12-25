//! Keeps a phone from reopening, launch after launch, what ends it.
//!
//! A phone reopens the chat it showed last by itself. If that ends the app,
//! so does the next launch, before its user can go elsewhere. So a marker
//! stands while the app is in front and its hosts' screens come in, and a
//! launch that finds one ([`Guard::ended_early`]) opens the host list
//! instead of the last chat. Opening a host from there always works.
//!
//! Ended early is only what ends the app in front of its user: the marker
//! goes as the app stops being active, which closing it, quitting it from
//! the app switcher and the system ending it in the background all come
//! after. One of another build (an update) or from before the device last
//! started (it lost power) says nothing either. The marker goes for good
//! once a screen that came was drawn and nothing more came for
//! [`SETTLES_MS`]. While no screen comes (a host out of reach, a chat that
//! sleeps) it stands no longer than that after a host answers or sends
//! something.
//!
//! A worker writes and removes the file, so no frame waits for the disk;
//! only as the app leaves the front it is removed at once.
//! What a host sends waits for the worker instead: while the marker should
//! stand and does not yet ([`Guard::clear`]), the session takes no screen
//! ([`crate::session::Session::hold_restores`]).
//!
//! Desktops have a guard of their own ([`crate::launch_guard`]).

use std::{
	fs, io,
	path::{Path, PathBuf},
	sync::Arc,
	time::{Duration, SystemTime},
};

use parking_lot::Mutex;
use stencil_thread::{Qos, Wake, blocking};

/// The marker, in the state directory.
const FILE: &str = "restoring";

/// How long after the last screen came a launch counts as good (ms).
const SETTLES_MS: f64 = 10_000.0;

/// What the window has of its remote hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
	/// The hosts that answered.
	pub hosts:   usize,
	/// The screens that came from them so far, one that replaced another
	/// included.
	pub screens: u64,
}

/// A launch's marker.
pub struct Guard {
	marker:      Arc<Marker>,
	ended_early: bool,
	/// The app is in front and receives input.
	active:      bool,
	/// Screens came and were drawn: no marker any more.
	settled:     bool,
	/// What the window held when that last changed, and when it did; `None`
	/// before the first frame in front.
	held:        Option<(Held, f64)>,
}

impl Guard {
	/// Reads the marker the last launch left, if any. It stays until the app
	/// comes to the front: the system also starts it in the background, where
	/// its user sees nothing of what this launch does about it.
	#[cfg(not(hosts))]
	pub fn start() -> Option<Self> {
		let dir = crate::daemon::state_dir()?;
		let build = crate::commit().unwrap_or(crate::VERSION);
		Some(Self::start_in(&dir, build, SystemTime::now(), uptime()))
	}

	/// [`Self::start`] in `dir` for build `build` at `now`, the device
	/// running since `up`.
	fn start_in(dir: &Path, build: &str, now: SystemTime, up: Option<Duration>) -> Self {
		let path = dir.join(FILE);
		let left = fs::read_to_string(&path).is_ok_and(|of| of == build);
		let this_boot = || {
			let age = fs::metadata(&path)
				.and_then(|m| m.modified())
				.ok()
				.and_then(|at| now.duration_since(at).ok());
			// A clock set back since, or no answer: taken as this boot's.
			age.zip(up).is_none_or(|(age, up)| age <= up)
		};
		let ended_early = left && this_boot();
		Self {
			marker: Arc::new(Marker {
				path,
				build: build.to_owned(),
				file: Mutex::default(),
				wake: Mutex::default(),
			}),
			ended_early,
			active: false,
			settled: false,
			held: None,
		}
	}

	/// The last launch ended in front of its user while it restored.
	pub const fn ended_early(&self) -> bool {
		self.ended_early
	}

	/// The app came to the front (`active`) or left it.
	pub fn phase(&mut self, active: bool) {
		if self.active != active {
			self.active = active;
			self.held = None;
			if active {
				self.marker.set(false);
			} else {
				self.marker.remove();
			}
		}
	}

	/// A frame at `now` (ms), the window holding `held` of its remote hosts;
	/// `None`: it shows none. When to look again.
	pub fn frame(&mut self, held: Option<Held>, now: f64) -> Option<f64> {
		if self.settled || !self.active {
			return None;
		}
		let Some(held) = held else {
			self.held = None;
			self.marker.set(false);
			return None;
		};
		let since = match self.held {
			Some((last, since)) if last == held => since,
			_ => {
				self.held = Some((held, now));
				now
			},
		};
		let settles = since + SETTLES_MS;
		let restoring = now < settles;
		self.marker.set(restoring);
		self.settled = !restoring && held.screens > 0;
		restoring.then_some(settles)
	}

	/// Whether a host's screens may be taken: the marker stands, or none is
	/// needed.
	pub fn clear(&self) -> bool {
		self.settled || !self.active || self.marker.stands()
	}

	/// Something came from a host at `now` (ms) and waits for the marker.
	/// When to look again.
	pub fn arm(&mut self, now: f64) -> f64 {
		// The next frame counts from its own time.
		self.held = None;
		self.marker.set(true);
		now + SETTLES_MS
	}

	/// [`Self::start_in`] for the tests of the window.
	#[cfg(test)]
	pub fn for_test(dir: &Path) -> Self {
		Self::start_in(dir, "test", SystemTime::now(), None)
	}

	/// Waits for the worker to be done with the marker.
	#[cfg(test)]
	pub fn written(&self) {
		while self.marker.file.lock().busy {
			std::thread::yield_now();
		}
	}

	/// `wake`: called each time the file is as last asked.
	pub fn set_wake(&self, wake: Wake) {
		*self.marker.wake.lock() = wake.clone();
		wake.wake();
	}
}

/// The marker's file.
struct Marker {
	path:  PathBuf,
	build: String,
	file:  Mutex<File>,
	wake:  Mutex<Wake>,
}

/// What is known and wanted of the file; `None`: nothing yet.
#[derive(Debug, Default)]
struct File {
	wanted: Option<bool>,
	there:  Option<bool>,
	/// A worker is at it, and does what is wanted last.
	busy:   bool,
}

impl Marker {
	/// Whether the file is there and stays.
	fn stands(&self) -> bool {
		let file = self.file.lock();
		file.wanted == Some(true) && file.there == Some(true)
	}

	/// Has a worker put the file there (`on`) or remove it.
	fn set(self: &Arc<Self>, on: bool) {
		{
			let mut file = self.file.lock();
			if file.wanted.replace(on) == Some(on) || file.busy {
				return;
			}
			file.busy = true;
		}
		let worker = Arc::clone(self);
		if let Err(error) = blocking::run(Qos::User, move || worker.work()) {
			tracing::warn!(%error, "no thread to mark the launch");
			self.work();
		}
	}

	/// Removes the file before this returns, unless a worker is at it, which
	/// then does: the system may stop the app right after it left the front.
	fn remove(&self) {
		{
			let mut file = self.file.lock();
			file.wanted = Some(false);
			if file.busy {
				return;
			}
			file.busy = true;
		}
		self.work();
	}

	/// Makes the file as wanted, until it is.
	fn work(&self) {
		loop {
			let on = {
				let mut file = self.file.lock();
				match file.wanted {
					Some(on) if file.there != Some(on) => {
						// Not to be relied on while it changes.
						file.there = None;
						on
					},
					_ => {
						file.busy = false;
						break;
					},
				}
			};
			if let Err(error) = self.write(on) {
				tracing::warn!(%error, on, "cannot mark the launch");
			}
			// Not tried again, and nothing waits for a disk that fails.
			self.file.lock().there = Some(on);
		}
		let wake = self.wake.lock().clone();
		wake.wake();
	}

	fn write(&self, on: bool) -> io::Result<()> {
		if on {
			self.path.parent().map_or(Ok(()), fs::create_dir_all)?;
			return fs::write(&self.path, &self.build);
		}
		match fs::remove_file(&self.path) {
			Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
			_ => Ok(()),
		}
	}
}

/// How long the device has been running, sleep included.
#[cfg(not(hosts))]
fn uptime() -> Option<Duration> {
	#[cfg(target_os = "android")]
	const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
	// Apple's goes on while the device sleeps.
	#[cfg(not(target_os = "android"))]
	const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
	let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
	// SAFETY: `clock_gettime` writes a `timespec` through a valid pointer.
	let failed = unsafe { libc::clock_gettime(CLOCK, &raw mut time) } != 0;
	(!failed).then(|| Duration::from_secs(u64::try_from(time.tv_sec).unwrap_or(0)))
}

#[cfg(test)]
mod tests {
	use super::*;

	const DAY: Duration = Duration::from_hours(24);

	fn launch(dir: &Path) -> Guard {
		Guard::start_in(dir, "one", SystemTime::now(), Some(DAY))
	}

	/// The app ends, the marker as the launch left it.
	fn end(guard: Guard) {
		guard.written();
		drop(guard);
	}

	/// A host that answered, and `screens` from it.
	const fn screens(screens: u64) -> Held {
		Held { hosts: 1, screens }
	}

	/// A launch in front of its user whose first screens came at 1000 ms.
	fn restoring(dir: &Path) -> Guard {
		let mut guard = launch(dir);
		guard.phase(true);
		guard.frame(Some(screens(0)), 0.0);
		guard.frame(Some(screens(1)), 1000.0);
		guard
	}

	#[test]
	fn an_end_in_front_while_restoring_counts_once() {
		let dir = tempfile::tempdir().unwrap();
		assert!(!launch(dir.path()).ended_early(), "the first launch");
		end(restoring(dir.path()));
		assert!(launch(dir.path()).ended_early());
		let mut guard = launch(dir.path());
		assert!(guard.ended_early(), "started in the background, it told nobody");
		guard.phase(false);
		end(guard);
		let mut guard = launch(dir.path());
		assert!(guard.ended_early());
		guard.phase(true);
		end(guard);
		assert!(!launch(dir.path()).ended_early(), "nothing was restored since");
	}

	#[test]
	fn an_end_before_any_screen_came_counts() {
		let dir = tempfile::tempdir().unwrap();
		let mut guard = launch(dir.path());
		guard.phase(true);
		guard.frame(Some(screens(0)), 0.0);
		end(guard);
		assert!(launch(dir.path()).ended_early());
	}

	/// Closing it, quitting it from the app switcher, a sheet over it and the
	/// system ending it in the background: it stops being active first.
	#[test]
	fn an_end_away_from_the_front_does_not_count() {
		let dir = tempfile::tempdir().unwrap();
		let mut guard = restoring(dir.path());
		guard.written();
		guard.phase(false);
		assert!(!dir.path().join(FILE).exists(), "gone at once");
		guard.frame(Some(screens(2)), 1500.0);
		end(guard);
		assert!(!launch(dir.path()).ended_early());
		// Back in front it restores on, and counts again.
		let mut guard = restoring(dir.path());
		guard.phase(false);
		guard.phase(true);
		guard.frame(Some(screens(2)), 2000.0);
		end(guard);
		assert!(launch(dir.path()).ended_early());
	}

	#[test]
	fn an_end_never_in_front_does_not_count() {
		let dir = tempfile::tempdir().unwrap();
		let mut guard = launch(dir.path());
		guard.frame(Some(screens(3)), 0.0);
		end(guard);
		assert!(!launch(dir.path()).ended_early());
	}

	#[test]
	fn an_update_or_a_device_that_restarted_does_not_count() {
		let dir = tempfile::tempdir().unwrap();
		end(restoring(dir.path()));
		let now = SystemTime::now();
		assert!(!Guard::start_in(dir.path(), "two", now, Some(DAY)).ended_early());
		end(restoring(dir.path()));
		// It lost power an hour ago and has run for a minute.
		let (later, up) = (now + Duration::from_hours(1), Duration::from_mins(1));
		assert!(!Guard::start_in(dir.path(), "one", later, Some(up)).ended_early());
	}

	#[test]
	fn a_launch_is_good_once_the_last_screen_stayed_a_while() {
		let dir = tempfile::tempdir().unwrap();
		let mut guard = restoring(dir.path());
		assert_eq!(guard.frame(Some(screens(2)), 9000.0), Some(9000.0 + SETTLES_MS));
		assert_eq!(guard.frame(Some(screens(2)), 9000.0 + SETTLES_MS), None);
		guard.frame(Some(screens(3)), 60_000.0);
		end(guard);
		assert!(!launch(dir.path()).ended_early());
	}

	#[test]
	fn a_host_opened_from_the_list_is_watched_too() {
		let dir = tempfile::tempdir().unwrap();
		end(restoring(dir.path()));
		let mut guard = launch(dir.path());
		assert!(guard.ended_early());
		guard.phase(true);
		assert_eq!(guard.frame(None, 0.0), None);
		guard.written();
		assert!(!dir.path().join(FILE).exists(), "the list alone restores nothing");
		guard.frame(Some(screens(1)), 5000.0);
		end(guard);
		assert!(launch(dir.path()).ended_early());
	}
	/// A host out of reach, then one that answers with only sleeping chats:
	/// the marker does not stand for as long as the app is open.
	#[test]
	fn a_launch_without_a_screen_does_not_wait_for_one() {
		let dir = tempfile::tempdir().unwrap();
		let marked = || dir.path().join(FILE).exists();
		let mut guard = launch(dir.path());
		guard.phase(true);
		let none = Some(Held { hosts: 0, screens: 0 });
		assert_eq!(guard.frame(none, 500.0), Some(500.0 + SETTLES_MS));
		guard.written();
		assert!(marked());
		assert_eq!(guard.frame(none, 500.0 + SETTLES_MS), None);
		guard.written();
		assert!(!marked());
		guard.frame(Some(screens(0)), 60_000.0);
		guard.written();
		assert!(marked(), "the host answers: its screens may come now");
		guard.frame(Some(screens(0)), 60_000.0 + SETTLES_MS);
		guard.written();
		assert!(!marked());
		guard.frame(Some(screens(1)), 90_000.0);
		guard.written();
		assert!(marked());
	}

	/// A screen that replaces another one is one more that came.
	#[test]
	fn a_screen_just_before_the_end_of_the_wait_starts_it_again() {
		let dir = tempfile::tempdir().unwrap();
		let mut guard = restoring(dir.path());
		let late = 1000.0 + SETTLES_MS - 100.0;
		assert_eq!(guard.frame(Some(screens(2)), late), Some(late + SETTLES_MS));
		guard.frame(Some(screens(2)), 1000.0 + SETTLES_MS);
		end(guard);
		assert!(launch(dir.path()).ended_early());
	}

	/// While the disk is slow no frame waits, and no screen is taken.
	#[cfg(unix)]
	#[test]
	fn screens_wait_until_the_marker_is_there_and_frames_do_not() {
		use std::os::unix::ffi::OsStrExt as _;

		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join(FILE);
		let mut guard = launch(dir.path());
		assert!(guard.clear(), "in the background nothing is marked");
		guard.phase(true);
		guard.written();
		assert!(!guard.clear());

		// Writing to a pipe takes until someone reads it.
		let pipe = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
		// SAFETY: `pipe` is a NUL-terminated path that outlives the call.
		assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
		let (tx, rx) = flume::bounded(1);
		let frame = stencil_thread::Builder::new("frame", Qos::User)
			.spawn(move || {
				guard.frame(Some(screens(0)), 0.0);
				tx.send(()).unwrap();
				guard
			})
			.unwrap();
		let returned = rx.recv_timeout(Duration::from_secs(10)).is_ok();
		if !returned {
			// Lets the frame go, for the test to end.
			fs::read_to_string(&path).unwrap();
		}
		let guard = frame.join().unwrap();
		assert!(returned, "the frame waited for the disk");
		assert!(!guard.clear(), "nothing is taken before the marker is there");

		let (tx, rx) = flume::bounded(8);
		guard.set_wake(Wake::Channel(tx));
		rx.recv().unwrap();
		assert_eq!(fs::read_to_string(&path).unwrap(), "one");
		rx.recv_timeout(Duration::from_secs(10))
			.expect("the window hears of it");
		assert!(guard.clear());
	}
}
