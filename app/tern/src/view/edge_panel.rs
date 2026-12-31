//! Edge-reveal panel geometry and gesture state, independent of panel contents.

/// The velocity window in milliseconds, covering recent pointer movement.
const VELOCITY_MS: f64 = 100.0;
/// Samples covering 100 ms at 120 Hz, with room for the initial press.
const RECENT: usize = 16;

/// Tracks a pointer-driven hover reveal; the host owns timers and holds.
#[derive(Debug, Default)]
pub(super) struct Hover {
	/// Whether the pointer has revealed the panel.
	pub peek: bool,
	/// Whether the pointer is in the active edge or panel area.
	over:     bool,
}

impl Hover {
	/// Follows the pointer, using the full panel width when it is out.
	pub fn pointer(&mut self, x: Option<f32>, out: bool, strip: f32, width: f32) {
		self.over = x.is_some_and(|x| x <= if out { width } else { strip });
	}

	/// The desired pointer reveal state, with a hold keeping an open panel out.
	pub const fn wanted(&self, held: bool) -> bool {
		if self.peek {
			self.over || held
		} else {
			self.over
		}
	}

	/// Returns to the hidden state when auto-hide is disabled.
	pub const fn reset(&mut self) {
		self.peek = false;
		self.over = false;
	}
}

/// A left-edge drag, tracking normalized position and recent pointer speed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Drag {
	from:      f32,
	/// The initial pointer position, adjustable when a press becomes a drag.
	pub x0:    f32,
	/// Width of the panel in viewport pixels.
	pub width: f32,
	/// Current normalized position, from zero (hidden) to one (open).
	pub at:    f32,
	recent:    [(f32, f64); RECENT],
	len:       usize,
}

impl Drag {
	/// Starts at a normalized position and records the first pointer sample.
	pub fn new(from: f32, x: f32, width: f32, time: f64) -> Self {
		let mut drag = Self { from, x0: x, width, at: from, recent: [(0.0, 0.0); RECENT], len: 0 };
		drag.sample(x, time);
		drag
	}

	/// Follows the pointer and records its velocity sample.
	pub fn follow(&mut self, x: f32, time: f64) {
		self.at = (self.from + (x - self.x0) / self.width).clamp(0.0, 1.0);
		self.sample(x, time);
	}

	/// Settles in the direction of a fling, otherwise at the nearest endpoint.
	pub fn settles_open(&self, fling: f32) -> bool {
		let speed = self.speed();
		if speed.abs() > fling {
			speed > 0.0
		} else {
			self.at >= 0.5
		}
	}

	/// How far the pointer went from where it started, px (outward positive).
	pub fn travel(&self) -> f32 {
		self.recent[..self.len]
			.last()
			.map_or(0.0, |&(x, _)| x - self.x0)
	}

	/// The pointer's recent speed, px per ms (outward positive).
	pub fn speed(&self) -> f32 {
		let moves = &self.recent[..self.len];
		if let (Some(&(x0, t0)), Some(&(x1, t1))) = (moves.first(), moves.last()) {
			#[expect(clippy::cast_possible_truncation, reason = "a drag's milliseconds")]
			let dt = (t1 - t0) as f32;
			if dt < 1.0 { 0.0 } else { (x1 - x0) / dt }
		} else {
			0.0
		}
	}

	fn sample(&mut self, x: f32, t: f64) {
		if self.len > 0 && self.recent[self.len - 1].1 >= t {
			self.recent[self.len - 1] = (x, t);
		} else if self.len < self.recent.len() {
			self.recent[self.len] = (x, t);
			self.len += 1;
		} else {
			self.recent.rotate_left(1);
			self.recent[self.len - 1] = (x, t);
		}
		let stale = self.recent[..self.len]
			.iter()
			.take_while(|&&(_, at)| t - at > VELOCITY_MS)
			.count();
		self.recent.copy_within(stale..self.len, 0);
		self.len -= stale;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The phone drawer's fling threshold, px per ms.
	const FLING: f32 = 0.35;

	/// A drag at rest at `at` (how far out), from the pointer at 0 at time 0.
	fn drag(at: f32) -> Drag {
		let mut drag = Drag::new(0.0, 0.0, 300.0, 0.0);
		drag.at = at;
		drag
	}

	#[test]
	fn a_flick_wins_over_how_far_the_panel_is_out() {
		let settles = |at: f32, speed: f32| {
			let mut drag = drag(at);
			drag.sample(speed * 10.0, 10.0);
			drag.settles_open(FLING)
		};
		assert!(settles(0.2, FLING * 2.0), "a quick pull opens it from barely out");
		assert!(!settles(0.9, -FLING * 2.0), "a quick push closes it from nearly out");
		assert!(settles(0.5, 0.1), "a slow drag half out stays out");
		assert!(!settles(0.45, FLING * 0.9), "short of a flick, where it is decides");
	}

	/// A pull from the edge that slows in its last moves before the finger
	/// lifts flings by how fast it went over the last 100 ms; a finger that
	/// rested longer than that lifts without a flick.
	#[test]
	fn a_pull_slowing_as_it_lifts_still_flings() {
		let mut pull = drag(0.0);
		let (mut x, mut t) = (0.0, 0.0);
		for step in [7.0; 10].into_iter().chain([1.0; 4]) {
			x += step;
			t += 8.0;
			pull.sample(x, t);
		}
		pull.at = x / 320.0;
		assert!(pull.settles_open(FLING), "74 px in 112 ms, the last 32 ms slow, open it");
		pull.sample(x, t + 150.0);
		assert!(!pull.settles_open(FLING), "resting before the lift, where it is decides");
	}
}
