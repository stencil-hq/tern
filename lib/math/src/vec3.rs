//! 3D vectors: [`Vec3`] in `f32`, [`DVec3`] in `f64`, computed in 3-lane
//! SIMD vectors so they keep their 12- and 24-byte layouts.

use std::simd::{Simd, simd_swizzle};

use bytemuck::{Pod, Zeroable};

use crate::{BVec3, DQuat, DVec2, DVec4, Quat, Vec2, Vec4, float::AcosApprox, vec::impl_vec};

/// A 3D vector in `f32`.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct Vec3 {
	/// The x component.
	pub x: f32,
	/// The y component.
	pub y: f32,
	/// The z component.
	pub z: f32,
}

/// A 3D vector in `f64`.
#[derive(Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub struct DVec3 {
	/// The x component.
	pub x: f64,
	/// The y component.
	pub y: f64,
	/// The z component.
	pub z: f64,
}

macro_rules! vec3 {
	($Vec3:ident, $T:ident, $M:ident, $Vec2:ident, $Vec4:ident, $Quat:ident) => {
		impl_vec!(
			$Vec3, $T, 3, $M, BVec3, [x 0 with_x, y 1 with_y, z 2 with_z],
			sum = |v: Simd<$T, 3>| v[0] + v[1] + v[2]
		);

		impl $Vec3 {
			/// The unit vector along +x.
			pub const X: Self = Self::new(1.0, 0.0, 0.0);
			/// The unit vector along +y.
			pub const Y: Self = Self::new(0.0, 1.0, 0.0);
			/// The unit vector along +z.
			pub const Z: Self = Self::new(0.0, 0.0, 1.0);
			/// The unit vector along -x.
			pub const NEG_X: Self = Self::new(-1.0, 0.0, 0.0);
			/// The unit vector along -y.
			pub const NEG_Y: Self = Self::new(0.0, -1.0, 0.0);
			/// The unit vector along -z.
			pub const NEG_Z: Self = Self::new(0.0, 0.0, -1.0);
			/// The unit axes.
			pub const AXES: [Self; 3] = [Self::X, Self::Y, Self::Z];

			/// A 4D vector from this one and `w`.
			#[inline(always)]
			pub const fn extend(self, w: $T) -> $Vec4 {
				$Vec4::new(self.x, self.y, self.z, w)
			}

			/// The `x` and `y` components.
			#[inline(always)]
			pub const fn truncate(self) -> $Vec2 {
				$Vec2::new(self.x, self.y)
			}

			/// The cross product.
			#[inline(always)]
			pub fn cross(self, rhs: Self) -> Self {
				let (a, b) = (self.simd(), rhs.simd());
				Self::of(
					simd_swizzle!(a, [1, 2, 0]) * simd_swizzle!(b, [2, 0, 1])
						- simd_swizzle!(b, [1, 2, 0]) * simd_swizzle!(a, [2, 0, 1]),
				)
			}

			crate::vec::impl_angle!($T);

			/// The unsigned angle to `rhs` in `0..=π`, zero if either vector is zero or non-finite.
			#[inline]
			pub fn angle_between(self, rhs: Self) -> $T {
				self.angle_parts(rhs).map_or(0.0, |(_, _, angle, _)| angle)
			}

			/// Some vector perpendicular to this non-zero one (not normalized).
			#[inline]
			pub fn any_orthogonal_vector(self) -> Self {
				if self.x.abs() > self.y.abs() {
					Self::new(-self.z, 0.0, self.x)
				} else {
					Self::new(0.0, self.z, -self.y)
				}
			}

			/// Some unit vector perpendicular to this unit one.
			#[inline]
			pub fn any_orthonormal_vector(self) -> Self {
				debug_assert!(self.is_normalized(), "any_orthonormal_vector: expected a unit vector");
				let sign = self.z.signum();
				let a = -1.0 / (sign + self.z);
				let b = self.x * self.y * a;
				Self::new(b, sign + self.y * self.y * a, -self.y)
			}

			/// Two unit vectors perpendicular to this unit one and to each
			/// other.
			#[inline]
			pub fn any_orthonormal_pair(self) -> (Self, Self) {
				debug_assert!(self.is_normalized(), "any_orthonormal_pair: expected a unit vector");
				let sign = self.z.signum();
				let a = -1.0 / (sign + self.z);
				let b = self.x * self.y * a;
				(
					Self::new(1.0 + sign * self.x * self.x * a, sign * b, -sign * self.x),
					Self::new(b, sign + self.y * self.y * a, -self.y),
				)
			}

			/// Spherical interpolation from this vector to `rhs` (both
			/// non-zero): the direction turns at a constant rate while the
			/// length interpolates linearly.
			#[inline]
			pub fn slerp(self, rhs: Self, s: $T) -> Self {
				let self_length = self.length();
				let rhs_length = rhs.length();
				let dot = self.dot(rhs) / (self_length * rhs_length);
				let result_length = self_length + (rhs_length - self_length) * s;
				if dot.abs() < 1.0 - 3e-7 {
					let theta = dot.acos_approx();
					let sin_theta = theta.sin();
					let t1 = (theta * (1.0 - s)).sin();
					let t2 = (theta * s).sin();
					return (self * (result_length / self_length) * t1
						+ rhs * (result_length / rhs_length) * t2)
						* (1.0 / sin_theta);
				}
				if dot < 0.0 {
					let axis = self.any_orthogonal_vector().normalize();
					let rotation = $Quat::from_axis_angle(axis, ::std::f64::consts::PI as $T * s);
					rotation * self * (result_length / self_length)
				} else {
					self.lerp(rhs, s)
				}
			}

			/// This vector turned toward `rhs` by at most `max_angle` radians
			/// (a negative angle turns away, up to π). A zero or non-finite vector
			/// on either side, or a NaN `max_angle`, leaves `self` unchanged.
			#[inline]
			pub fn rotate_towards(self, rhs: Self, max_angle: $T) -> Self {
				let Some((a, b, angle, scale)) = self.rotation_parts(rhs, max_angle) else {
					return self;
				};
				let mut axis = a.cross(b);
				if axis == Self::ZERO {
					axis = a.any_orthogonal_vector();
				}
				// Nearly parallel directions can still have a nonzero cross
				// product too small to square accurately.
				if !axis.length_squared().is_normal() {
					axis /= axis.abs().max_element();
				}
				$Quat::from_axis_angle(axis.normalize(), angle) * a * scale
			}
		}

		impl From<($T, $T, $T)> for $Vec3 {
			#[inline(always)]
			fn from((x, y, z): ($T, $T, $T)) -> Self {
				Self::new(x, y, z)
			}
		}

		impl From<$Vec3> for ($T, $T, $T) {
			#[inline(always)]
			fn from(v: $Vec3) -> Self {
				(v.x, v.y, v.z)
			}
		}

		impl From<($Vec2, $T)> for $Vec3 {
			#[inline(always)]
			fn from((v, z): ($Vec2, $T)) -> Self {
				Self::new(v.x, v.y, z)
			}
		}
	};
}

vec3!(Vec3, f32, i32, Vec2, Vec4, Quat);
vec3!(DVec3, f64, i64, DVec2, DVec4, DQuat);

impl Vec3 {
	/// This vector in `f64`.
	#[inline(always)]
	pub fn as_dvec3(self) -> DVec3 {
		use std::simd::num::SimdFloat;
		DVec3::of(self.simd().cast())
	}
}

impl DVec3 {
	/// This vector in `f32` (rounded to nearest).
	#[inline(always)]
	pub fn as_vec3(self) -> Vec3 {
		use std::simd::num::SimdFloat;
		Vec3::of(self.simd().cast())
	}
}

impl From<Vec3> for DVec3 {
	#[inline(always)]
	fn from(v: Vec3) -> Self {
		v.as_dvec3()
	}
}
