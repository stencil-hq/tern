//! When to look whether macOS shows its window overview (Mission Control or
//! App Exposé), and what the overview looks like in the system's window list.
//!
//! macOS 27 announces the overview to no one: the app stays active, its window
//! stays key, and the mouse's moves over the window's thumbnail still reach it
//! as hovers. A window does report a move as the overview opens and closes, so
//! [`Watch`] looks for a moment after each. While the overview shows, only the
//! hovers it holds back make it look again: nothing polls while the pointer
//! rests, and a close that no window reported ends it too.

use std::{
	mem,
	time::{Duration, Instant},
};

/// Time between two looks.
pub const INTERVAL: Duration = Duration::from_millis(100);
/// Looks after a window moved: the overview's window comes up a moment later.
const LOOKS: u8 = 5;

/// What a finished look leads to ([`Watch::looked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
	/// The overview just came up: what the pointer hovers is let go.
	Opened,
	/// Look again after [`INTERVAL`].
	Again,
	/// Nothing until a window moves or a hover is held back.
	Rest,
}

/// Whether the overview shows, as last seen, and the looks still due. At most
/// one look is under way.
#[derive(Debug)]
pub struct Watch {
	/// The last look found the overview.
	shown:   bool,
	/// A look is under way, or waits for its [`INTERVAL`].
	looking: bool,
	/// Looks left since a window last moved.
	left:    u8,
	/// When the last look ended.
	at:      Option<Instant>,
}

impl Watch {
	/// No overview, as at launch.
	pub const fn new() -> Self {
		Self { shown: false, looking: false, left: 0, at: None }
	}

	/// A window moved and no mouse button moved it. Whether to look now.
	pub const fn window_moved(&mut self) -> bool {
		self.left = LOOKS;
		!mem::replace(&mut self.looking, true)
	}

	/// Whether the overview shows, so hovers are not the app's.
	pub const fn shown(&self) -> bool {
		self.shown
	}

	/// A hover was held back at `now`. Whether to look now if the overview
	/// still shows.
	pub fn held_back(&mut self, now: Instant) -> bool {
		let due = self
			.at
			.is_none_or(|at| now.saturating_duration_since(at) >= INTERVAL);
		due && !mem::replace(&mut self.looking, true)
	}

	/// The look under way ended at `now` and found the overview, or not.
	pub const fn looked(&mut self, found: bool, now: Instant) -> Next {
		let opened = !mem::replace(&mut self.shown, found) && found;
		self.at = Some(now);
		self.left = if found {
			0
		} else {
			self.left.saturating_sub(1)
		};
		self.looking = self.left > 0;
		if opened {
			Next::Opened
		} else if self.looking {
			Next::Again
		} else {
			Next::Rest
		}
	}

	/// A look could not run: hovers are the app's again rather than lost.
	pub const fn failed(&mut self) {
		self.shown = false;
		self.looking = false;
		self.left = 0;
	}
}

/// Whether a window on screen is the shield the system draws under the
/// overview: `WindowManager`'s, at its level and as large as one of
/// `displays`. Stage Manager's icons can be at that level too, but are small.
/// The window's name would tell as well, but reading it takes the Screen
/// Recording permission; these don't.
pub fn is_shield(owner: &str, level: i32, size: (f64, f64), displays: &[(f64, f64)]) -> bool {
	/// The shield's window level.
	const LEVEL: i32 = 19;
	owner == "WindowManager"
		&& level == LEVEL
		&& displays.iter().any(|&(w, h)| size.0 >= w && size.1 >= h)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A watch that saw the overview come up at `now`.
	fn open(now: Instant) -> Watch {
		let mut watch = Watch::new();
		assert!(watch.window_moved());
		assert_eq!(watch.looked(true, now), Next::Opened);
		watch
	}

	#[test]
	fn an_overview_that_comes_up_late_is_found() {
		let now = Instant::now();
		let mut watch = Watch::new();
		assert!(watch.window_moved());
		assert_eq!(watch.looked(false, now), Next::Again);
		assert_eq!(watch.looked(false, now), Next::Again);
		assert!(!watch.shown());
		assert_eq!(watch.looked(true, now), Next::Opened);
		assert!(watch.shown());
	}

	#[test]
	fn a_window_moved_otherwise_stops_the_looks() {
		let now = Instant::now();
		let mut watch = Watch::new();
		assert!(watch.window_moved());
		let again = (0..100)
			.take_while(|_| watch.looked(false, now) == Next::Again)
			.count();
		assert_eq!(again, usize::from(LOOKS) - 1);
		assert!(watch.window_moved(), "the next move looks again");
	}

	#[test]
	fn moves_during_a_look_start_no_second_one() {
		let mut watch = Watch::new();
		assert!(watch.window_moved());
		assert!(!watch.window_moved());
		assert!(!watch.held_back(Instant::now()));
	}

	#[test]
	fn held_back_hovers_find_the_overview_gone() {
		let now = Instant::now();
		let mut watch = open(now);
		assert!(!watch.held_back(now), "just looked");
		let later = now + INTERVAL;
		assert!(watch.held_back(later));
		assert_eq!(watch.looked(true, later), Next::Rest);
		assert!(watch.shown(), "still up");
		let later = later + INTERVAL;
		assert!(watch.held_back(later));
		assert_eq!(watch.looked(false, later), Next::Rest);
		assert!(!watch.shown());
	}

	#[test]
	fn the_closing_animation_does_not_keep_hovers_back() {
		let now = Instant::now();
		let mut watch = open(now);
		// The window's move as the overview closes, its shield still up.
		assert!(watch.window_moved());
		assert_eq!(watch.looked(true, now), Next::Rest);
		assert!(watch.held_back(now + INTERVAL));
		assert_eq!(watch.looked(false, now + INTERVAL), Next::Rest);
		assert!(!watch.shown());
	}

	#[test]
	fn a_look_that_cannot_run_gives_hovers_back() {
		let now = Instant::now();
		let mut watch = open(now);
		assert!(watch.held_back(now + INTERVAL));
		watch.failed();
		assert!(!watch.shown());
		assert!(watch.window_moved());
	}

	#[test]
	fn only_a_display_sized_shield_is_the_overview() {
		let displays = [(1512.0, 982.0), (2560.0, 1440.0)];
		assert!(is_shield("WindowManager", 19, (1512.0, 982.0), &displays));
		assert!(is_shield("WindowManager", 19, (2560.0, 1440.0), &displays));
		assert!(!is_shield("WindowManager", 19, (66.0, 82.0), &displays), "a Stage Manager icon");
		assert!(!is_shield("WindowManager", 18, (1512.0, 982.0), &displays), "another level");
		assert!(!is_shield("Dock", 19, (1512.0, 982.0), &displays), "another app's");
		assert!(!is_shield("WindowManager", 19, (1512.0, 982.0), &[]), "no display");
	}
}
