//! 2D vectors: [`Vec2`] in `f32`, [`DVec2`] in `f64`. A position is a
//! `Vec2` too.

use std::simd::{Simd, simd_swizzle};

use bytemuck::{Pod, Zeroable};

use crate::{BVec2, DVec3, Vec3, float::AcosApprox, vec::impl_vec};

/// A 2D vector in `f32`: a position, an offset or a direction.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct Vec2 {
	/// Horizontal component (rightward in logical px).
	pub x: f32,
	/// Vertical component (downward in logical px).
	pub y: f32,
}

/// A 2D vector in `f64`.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct DVec2 {
	/// Horizontal component.
	pub x: f64,
	/// Vertical component.
	pub y: f64,
}

macro_rules! vec2 {
	($Vec2:ident, $T:ident, $M:ident, $Vec3:ident) => {
		impl_vec!($Vec2, $T, 2, $M, BVec2, [x 0 with_x, y 1 with_y], sum = |v: Simd<$T, 2>| v[0] + v[1]);

		impl $Vec2 {
			/// The unit vector along +x.
			pub const X: Self = Self::new(1.0, 0.0);
			/// The unit vector along +y.
			pub const Y: Self = Self::new(0.0, 1.0);
			/// The unit vector along -x.
			pub const NEG_X: Self = Self::new(-1.0, 0.0);
			/// The unit vector along -y.
			pub const NEG_Y: Self = Self::new(0.0, -1.0);
			/// The unit axes.
			pub const AXES: [Self; 2] = [Self::X, Self::Y];

			/// A 3D vector from this one and `z`.
			#[inline(always)]
			pub const fn extend(self, z: $T) -> $Vec3 {
				$Vec3::new(self.x, self.y, z)
			}

			/// This vector rotated a quarter turn counterclockwise (in y-up
			/// axes): `(-y, x)`.
			#[inline(always)]
			pub fn perp(self) -> Self {
				Self::new(-self.y, self.x)
			}

			/// The 2D cross product: `x * rhs.y - y * rhs.x`, the signed area
			/// of the parallelogram the two span.
			#[inline(always)]
			pub fn perp_dot(self, rhs: Self) -> $T {
				let p = self.simd() * simd_swizzle!(rhs.simd(), [1, 0]);
				p[0] - p[1]
			}

			/// `rhs` rotated by this vector's angle and scaled by its length
			/// (complex multiplication); `rotate(Self::from_angle(a))` turns by
			/// `a`.
			#[inline(always)]
			pub fn rotate(self, rhs: Self) -> Self {
				let v = self.simd();
				Self::of(v * Simd::splat(rhs.x) + simd_swizzle!(v, [1, 0]) * Simd::from_array([-rhs.y, rhs.y]))
			}

			/// The unit vector at `angle` radians from +x toward +y.
			#[inline(always)]
			pub fn from_angle(angle: $T) -> Self {
				let (sin, cos) = angle.sin_cos();
				Self::new(cos, sin)
			}

			/// The angle from +x toward +y in `-π..=π`.
			#[inline(always)]
			pub fn to_angle(self) -> $T {
				self.y.atan2(self.x)
			}

			crate::vec::impl_angle!($T);

			/// The signed angle from this vector to `rhs` in `-π..=π`, zero
			/// if either vector is zero or non-finite.
			#[inline]
			pub fn angle_to(self, rhs: Self) -> $T {
				self.angle_parts(rhs).map_or(0.0, |(a, b, angle, _)| angle * a.perp_dot(b).signum())
			}

			/// This vector turned toward `rhs` by at most `max_angle` radians
			/// (a negative angle turns away, up to π). A zero or non-finite vector
			/// on either side, or a NaN `max_angle`, leaves `self` unchanged.
			#[inline]
			pub fn rotate_towards(self, rhs: Self, max_angle: $T) -> Self {
				let Some((a, b, angle, scale)) = self.rotation_parts(rhs, max_angle) else {
					return self;
				};
				Self::from_angle(angle * a.perp_dot(b).signum()).rotate(a) * scale
			}
		}

		impl From<($T, $T)> for $Vec2 {
			#[inline(always)]
			fn from((x, y): ($T, $T)) -> Self {
				Self::new(x, y)
			}
		}

		impl From<$Vec2> for ($T, $T) {
			#[inline(always)]
			fn from(v: $Vec2) -> Self {
				(v.x, v.y)
			}
		}
	};
}

vec2!(Vec2, f32, i32, Vec3);
vec2!(DVec2, f64, i64, DVec3);

impl Vec2 {
	/// This vector in `f64`.
	#[inline(always)]
	pub fn as_dvec2(self) -> DVec2 {
		use std::simd::num::SimdFloat;
		DVec2::of(self.simd().cast())
	}
}

impl DVec2 {
	/// This vector in `f32` (rounded to nearest).
	#[inline(always)]
	pub fn as_vec2(self) -> Vec2 {
		use std::simd::num::SimdFloat;
		Vec2::of(self.simd().cast())
	}
}

impl From<Vec2> for DVec2 {
	#[inline(always)]
	fn from(v: Vec2) -> Self {
		v.as_dvec2()
	}
}
