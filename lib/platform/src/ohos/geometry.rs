#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Geometry {
	pub pixels: [u32; 2],
	pub insets: [u32; 5],
	pub scale:  f64,
}

impl Default for Geometry {
	fn default() -> Self {
		Self { pixels: [0; 2], insets: [0; 5], scale: 1.0 }
	}
}

impl Geometry {
	pub fn content(self) -> [u32; 4] {
		let [w, h] = self.pixels;
		let [left, top, right, bottom, keyboard] = self.insets;
		[
			left.min(w),
			top.min(h),
			w.saturating_sub(left).saturating_sub(right),
			h.saturating_sub(top).saturating_sub(bottom.max(keyboard)),
		]
	}

	pub fn position(self, x: f32, y: f32) -> crate::DVec2 {
		let [l, t, ..] = self.content();
		crate::DVec2::new(
			(f64::from(x) - f64::from(l)) / self.scale,
			(f64::from(y) - f64::from(t)) / self.scale,
		)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn keyboard_overlaps_navigation_area_and_touch_starts_inside_safe_area() {
		let mut view = Geometry { pixels: [1080, 2400], insets: [30, 90, 0, 48, 900], scale: 3.0 };
		assert_eq!(view.content(), [30, 90, 1050, 1410]);
		assert_eq!(view.position(60., 150.), crate::DVec2::new(10., 20.));
		view.insets[4] = 0;
		assert_eq!(view.content(), [30, 90, 1050, 2262]);
		view.pixels = [0, 0];
		assert_eq!(view.content(), [0; 4]);
	}
}
