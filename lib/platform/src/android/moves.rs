//! How long a frame waits for the finger it follows.
//!
//! Android hands a finger's moves to the activity's Java thread once per
//! vsync, and that thread passes them on to the one drawing frames. The
//! drawing thread wakes for the same vsync: starting right away, it draws
//! every frame a millisecond too early, with the finger where it was a
//! refresh ago.

use std::cell::Cell;

/// How long after its vsync a frame that something else asked for draws
/// without them (seconds). On a Pixel 10 Pro 96% come by then.
const LATEST: f64 = 0.005;

/// The moves of the fingers on screen. All times are seconds on the host
/// clock.
#[derive(Default)]
pub struct Moves {
	/// When the newest was read, while they keep coming.
	read: Cell<Option<f64>>,
}

impl Moves {
	/// A move was read at `now`.
	pub fn moved(&self, now: f64) {
		self.read.set(Some(now));
	}

	/// The last finger lifted.
	pub fn ended(&self) {
		self.read.set(None);
	}

	/// How much longer than `now` the frame of the vsync at `vsync` waits for
	/// that vsync's moves; `None` when they are read or none come. Unless the
	/// frame is `asked` for already, the moves are what will ask for it: it
	/// has the whole refresh. A finger that rests sends none, so nothing waits
	/// again until the next move.
	pub fn wait(&self, vsync: f64, period: f64, asked: bool, now: f64) -> Option<f64> {
		self.read.get().filter(|&read| read < vsync)?;
		let most = if asked { period.min(LATEST) } else { period };
		let left = vsync + most - now;
		if left <= 0.0 {
			self.read.set(None);
			return None;
		}
		Some(left)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const PERIOD: f64 = 1.0 / 120.0;

	#[test]
	fn a_frame_waits_for_the_moves_of_its_own_vsync() {
		let moves = Moves::default();
		assert_eq!(moves.wait(0.0, PERIOD, false, 0.0), None, "nothing moves");
		// Read just after the vsync before, or just before this one: either
		// way it says where the finger was a refresh ago.
		for read in [0.0004, PERIOD - 0.0001] {
			moves.moved(read);
			assert!(moves.wait(PERIOD, PERIOD, true, PERIOD).is_some());
		}
		moves.moved(PERIOD + 0.0005);
		assert_eq!(moves.wait(PERIOD, PERIOD, true, PERIOD + 0.0006), None);
	}

	/// The Java thread can take several milliseconds. Dropping the vsync by
	/// then would skip a refresh: the late move asks for the frame.
	#[test]
	fn only_a_frame_something_else_asked_for_goes_without_a_late_move() {
		let moves = Moves::default();
		moves.moved(0.0005);
		let late = PERIOD + LATEST + 0.001;
		assert!(moves.wait(PERIOD, PERIOD, false, late).is_some(), "nothing else to draw");
		assert_eq!(moves.wait(PERIOD, PERIOD, true, late), None, "an animation goes on");
	}

	#[test]
	fn a_resting_or_lifted_finger_holds_up_nothing() {
		let moves = Moves::default();
		moves.moved(0.0005);
		assert_eq!(moves.wait(PERIOD, PERIOD, false, PERIOD * 2.0), None, "no move came");
		assert_eq!(moves.wait(PERIOD * 2.0, PERIOD, false, PERIOD * 2.0), None);
		moves.moved(PERIOD * 2.1);
		assert!(
			moves
				.wait(PERIOD * 3.0, PERIOD, false, PERIOD * 3.0)
				.is_some(),
			"it moves again"
		);
		moves.ended();
		assert_eq!(moves.wait(PERIOD * 3.0, PERIOD, false, PERIOD * 3.0), None);
	}
}
