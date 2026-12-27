use crate::DVec2;

#[derive(Default)]
pub(super) struct Refresh {
	last:  Option<(usize, DVec2, f64)>,
	until: Option<f64>,
}

impl Refresh {
	pub fn touch(&mut self, action: i32, id: usize, pos: DVec2, time: f64, now: f64) {
		match action {
			0 => self.last = Some((id, pos, time)),
			1 => self.last = None,
			2 => {
				if let Some((key, old, start)) = self.last.replace((id, pos, time)) {
					let dt = time - start;
					if key == id && dt > 0. && pos.distance(old) > 240. * dt {
						self.until = Some(now + 0.25);
					}
				}
			},
			_ => *self = Self::default(),
		}
	}

	pub fn requested(&mut self, now: f64, limit: Option<f64>) -> (i32, Option<f64>) {
		let hz = limit.unwrap_or(120.).min(120.) as i32;
		if let Some(until) = self.until
			&& until > now
			&& hz > 60
		{
			return (hz, Some(until - now));
		}
		self.until = None;
		(0, None)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fast_motion_boosts_through_lift_then_releases_even_when_idle() {
		let mut rate = Refresh::default();
		rate.touch(0, 1, DVec2::ZERO, 1., 10.);
		rate.touch(2, 1, DVec2::new(1., 0.), 1.02, 10.02);
		assert_eq!(rate.requested(10.02, None), (0, None));
		rate.touch(2, 1, DVec2::new(1., 20.), 1.04, 10.04);
		rate.touch(1, 1, DVec2::new(1., 20.), 1.05, 10.05);
		let (hz, wait) = rate.requested(10.06, Some(90.));
		assert_eq!(hz, 90);
		assert_eq!(rate.requested(10.06 + wait.unwrap(), None), (0, None));
	}

	#[test]
	fn ignores_new_finger_and_respects_cap_and_cancel() {
		let mut rate = Refresh::default();
		rate.touch(0, 4, DVec2::ZERO, 1., 1.);
		rate.touch(2, 5, DVec2::new(99., 0.), 1.02, 1.02);
		assert_eq!(rate.requested(1.02, None), (0, None));
		rate.touch(2, 5, DVec2::ZERO, 1.04, 1.04);
		assert_eq!(rate.requested(1.04, Some(60.)), (0, None));
		rate.touch(2, 5, DVec2::new(99., 0.), 1.06, 1.06);
		assert!(rate.requested(1.06, None).0 > 60);
		rate.touch(3, 5, DVec2::ZERO, 1.07, 1.07);
		assert_eq!(rate.requested(1.07, None), (0, None));
	}
}
