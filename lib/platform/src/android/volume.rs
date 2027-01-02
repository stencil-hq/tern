//! A volume press belongs to the app or to Android from down through up.

use std::cell::Cell;

/// The two buttons can be held independently.
#[derive(Default)]
pub(super) struct Buttons {
	up:   Cell<bool>,
	down: Cell<bool>,
}

impl Buttons {
	/// Only repeat a press the app took. If its target goes away, don't
	/// turn the rest of the same hold into a volume adjustment.
	pub(super) fn handle(
		&self,
		up: bool,
		pressed: bool,
		repeat: bool,
		dispatch: impl FnOnce() -> bool,
	) -> bool {
		let taken = if up { &self.up } else { &self.down };
		if !pressed {
			return taken.replace(false);
		}
		if !repeat {
			taken.set(dispatch());
		} else if taken.get() {
			dispatch();
		}
		taken.get()
	}

	/// Android may deliver the release to a different window.
	pub(super) fn reset(&self) {
		self.up.set(false);
		self.down.set(false);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn each_button_keeps_its_owner_until_release() {
		let buttons = Buttons::default();
		let unexpected = || panic!("only an owned repeat should dispatch");
		assert!(buttons.handle(true, true, false, || true));
		assert!(!buttons.handle(false, true, false, || false));
		let mut repeats = 0;
		assert!(buttons.handle(true, true, true, || {
			repeats += 1;
			false
		}));
		assert_eq!(repeats, 1);
		assert!(!buttons.handle(false, true, true, unexpected));
		assert!(buttons.handle(true, false, false, unexpected));
		assert!(!buttons.handle(false, false, false, unexpected));
		assert!(!buttons.handle(true, true, true, unexpected));
	}

	#[test]
	fn focus_loss_drops_both_holds() {
		let buttons = Buttons::default();
		for up in [true, false] {
			assert!(buttons.handle(up, true, false, || true));
		}
		buttons.reset();
		for up in [true, false] {
			assert!(!buttons.handle(up, true, true, || panic!("stale repeat")));
		}
	}
}
