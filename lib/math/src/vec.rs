//! The float-vector API every vector type shares, defined once as macros:
//! [`impl_vec!`] for the methods, [`impl_vec_ops!`] for operators and
//! conversions. Each type's own file adds what only its dimension has
//! (`cross`, `perp`, `extend`, …).
//!
//! Every method loads the operands into a `Simd<T, N>`, computes there and
//! stores back. Horizontal sums (`dot`, `length`, `element_sum`) add the lanes
//! in the order glam did for the same type, passed in as `sum`, so results
//! match it bit for bit.

/// Implements the shared float-vector methods on `$Vec`.
///
/// - `$T`, `$N`: element type and lane count.
/// - `$M`: the integer type of `Simd<$T, $N>`'s mask (`i32` for `f32`).
/// - `$BVec`: the boolean vector comparisons return.
/// - `[field index with_field, …]`: the components in lane order.
/// - `sum`: horizontal sum of a `Simd<$T, $N>`.
macro_rules! impl_vec {
	(
		$Vec:ident, $T:ident, $N:literal, $M:ident, $BVec:ident,
		[$($f:ident $i:literal $with:ident),+],
		sum = $sum:expr
	) => {
		impl $Vec {
			/// All zeroes.
			pub const ZERO: Self = Self::splat(0.0);
			/// All ones.
			pub const ONE: Self = Self::splat(1.0);
			/// All negative ones.
			pub const NEG_ONE: Self = Self::splat(-1.0);
			/// All the smallest finite value.
			pub const MIN: Self = Self::splat($T::MIN);
			/// All the largest finite value.
			pub const MAX: Self = Self::splat($T::MAX);
			/// All NaN.
			pub const NAN: Self = Self::splat($T::NAN);
			/// All positive infinity.
			pub const INFINITY: Self = Self::splat($T::INFINITY);
			/// All negative infinity.
			pub const NEG_INFINITY: Self = Self::splat($T::NEG_INFINITY);

			/// A vector from its components.
			#[inline(always)]
			pub const fn new($($f: $T),+) -> Self {
				Self { $($f),+ }
			}

			/// Every component set to `v`.
			#[inline(always)]
			pub const fn splat(v: $T) -> Self {
				Self { $($f: v),+ }
			}

			/// A vector from its components in an array.
			#[inline(always)]
			pub const fn from_array(a: [$T; $N]) -> Self {
				let [$($f),+] = a;
				Self { $($f),+ }
			}

			/// The components as an array.
			#[inline(always)]
			pub const fn to_array(&self) -> [$T; $N] {
				[$(self.$f),+]
			}

			/// A vector from the first components of `slice`.
			///
			/// # Panics
			/// When `slice` is shorter than the vector.
			#[inline]
			pub const fn from_slice(slice: &[$T]) -> Self {
				Self::from_array(*slice.first_chunk().expect("slice shorter than the vector"))
			}

			/// Writes the components to the start of `slice`.
			///
			/// # Panics
			/// When `slice` is shorter than the vector.
			#[inline]
			pub const fn write_to_slice(self, slice: &mut [$T]) {
				*slice.first_chunk_mut().expect("slice shorter than the vector") = self.to_array();
			}

			$(
				#[doc = concat!("This vector with `", stringify!($f), "` replaced.")]
				#[inline(always)]
				pub const fn $with(mut self, $f: $T) -> Self {
					self.$f = $f;
					self
				}
			)+

			/// The lanes this vector computes in.
			#[inline(always)]
			pub(crate) const fn simd(self) -> ::std::simd::Simd<$T, $N> {
				::std::simd::Simd::from_array(self.to_array())
			}

			/// The vector stored from computed lanes.
			#[inline(always)]
			pub(crate) const fn of(v: ::std::simd::Simd<$T, $N>) -> Self {
				Self::from_array(v.to_array())
			}

			#[inline(always)]
			fn mask(m: $BVec) -> ::std::simd::Mask<$M, $N> {
				::std::simd::Mask::from_array(m.into())
			}

			#[inline(always)]
			fn bvec(m: ::std::simd::Mask<$M, $N>) -> $BVec {
				$BVec::from_array(m.to_array())
			}

			#[inline(always)]
			fn hsum(v: ::std::simd::Simd<$T, $N>) -> $T {
				let sum: fn(::std::simd::Simd<$T, $N>) -> $T = $sum;
				sum(v)
			}

			/// `f` applied to every component.
			#[inline]
			pub fn map(self, f: impl FnMut($T) -> $T) -> Self {
				Self::from_array(self.to_array().map(f))
			}

			/// Per component, `if_true` where `mask` is set, else `if_false`.
			#[inline(always)]
			pub fn select(mask: $BVec, if_true: Self, if_false: Self) -> Self {
				use ::std::simd::Select;
				Self::of(Self::mask(mask).select(if_true.simd(), if_false.simd()))
			}

			/// The dot product.
			#[inline(always)]
			pub fn dot(self, rhs: Self) -> $T {
				Self::hsum(self.simd() * rhs.simd())
			}

			/// The dot product in every component.
			#[inline(always)]
			pub fn dot_into_vec(self, rhs: Self) -> Self {
				Self::splat(self.dot(rhs))
			}

			/// The smaller of each pair of components (`rhs`'s when either is
			/// NaN or they tie).
			#[inline(always)]
			pub fn min(self, rhs: Self) -> Self {
				use ::std::simd::{Select, cmp::SimdPartialOrd};
				let (a, b) = (self.simd(), rhs.simd());
				Self::of(a.simd_lt(b).select(a, b))
			}

			/// The larger of each pair of components (`rhs`'s when either is
			/// NaN or they tie).
			#[inline(always)]
			pub fn max(self, rhs: Self) -> Self {
				use ::std::simd::{Select, cmp::SimdPartialOrd};
				let (a, b) = (self.simd(), rhs.simd());
				Self::of(a.simd_gt(b).select(a, b))
			}

			/// Each component clamped to `min..=max`.
			#[inline(always)]
			pub fn clamp(self, min: Self, max: Self) -> Self {
				debug_assert!(min.cmple(max).all(), "clamp: expected min <= max");
				self.max(min).min(max)
			}

			/// The smallest component (NaNs ignored).
			#[inline(always)]
			pub fn min_element(self) -> $T {
				use ::std::simd::num::SimdFloat;
				self.simd().reduce_min()
			}

			/// The largest component (NaNs ignored).
			#[inline(always)]
			pub fn max_element(self) -> $T {
				use ::std::simd::num::SimdFloat;
				self.simd().reduce_max()
			}

			/// The index of the first smallest component.
			#[inline]
			pub fn min_position(self) -> usize {
				let a = self.to_array();
				(1..$N).fold(0, |best, i| if a[i] < a[best] { i } else { best })
			}

			/// The index of the first largest component.
			#[inline]
			pub fn max_position(self) -> usize {
				let a = self.to_array();
				(1..$N).fold(0, |best, i| if a[i] > a[best] { i } else { best })
			}

			/// The sum of the components.
			#[inline(always)]
			pub fn element_sum(self) -> $T {
				Self::hsum(self.simd())
			}

			/// The product of the components.
			#[inline(always)]
			pub fn element_product(self) -> $T {
				self.to_array().into_iter().reduce(|a, b| a * b).unwrap_or(1.0)
			}

			/// Per component, `self == rhs`.
			#[inline(always)]
			pub fn cmpeq(self, rhs: Self) -> $BVec {
				use ::std::simd::cmp::SimdPartialEq;
				Self::bvec(self.simd().simd_eq(rhs.simd()))
			}

			/// Per component, `self != rhs`.
			#[inline(always)]
			pub fn cmpne(self, rhs: Self) -> $BVec {
				use ::std::simd::cmp::SimdPartialEq;
				Self::bvec(self.simd().simd_ne(rhs.simd()))
			}

			/// Per component, `self >= rhs`.
			#[inline(always)]
			pub fn cmpge(self, rhs: Self) -> $BVec {
				use ::std::simd::cmp::SimdPartialOrd;
				Self::bvec(self.simd().simd_ge(rhs.simd()))
			}

			/// Per component, `self > rhs`.
			#[inline(always)]
			pub fn cmpgt(self, rhs: Self) -> $BVec {
				use ::std::simd::cmp::SimdPartialOrd;
				Self::bvec(self.simd().simd_gt(rhs.simd()))
			}

			/// Per component, `self <= rhs`.
			#[inline(always)]
			pub fn cmple(self, rhs: Self) -> $BVec {
				use ::std::simd::cmp::SimdPartialOrd;
				Self::bvec(self.simd().simd_le(rhs.simd()))
			}

			/// Per component, `self < rhs`.
			#[inline(always)]
			pub fn cmplt(self, rhs: Self) -> $BVec {
				use ::std::simd::cmp::SimdPartialOrd;
				Self::bvec(self.simd().simd_lt(rhs.simd()))
			}

			/// The absolute value of each component.
			#[inline(always)]
			pub fn abs(self) -> Self {
				use ::std::simd::num::SimdFloat;
				Self::of(self.simd().abs())
			}

			/// Per component: `1.0` for positive values and `+0.0`, `-1.0` for
			/// negative values and `-0.0`, NaN for NaN.
			#[inline(always)]
			pub fn signum(self) -> Self {
				use ::std::simd::num::SimdFloat;
				Self::of(self.simd().signum())
			}

			/// Each component's magnitude with `rhs`'s sign.
			#[inline(always)]
			pub fn copysign(self, rhs: Self) -> Self {
				use ::std::simd::num::SimdFloat;
				Self::of(self.simd().copysign(rhs.simd()))
			}

			/// One bit per component, set where its sign bit is (lowest bit
			/// first).
			#[inline(always)]
			pub fn is_negative_bitmask(self) -> u32 {
				use ::std::simd::num::SimdFloat;
				self.simd().is_sign_negative().to_bitmask() as u32
			}

			/// Whether every component is finite.
			#[inline(always)]
			pub fn is_finite(self) -> bool {
				use ::std::simd::num::SimdFloat;

				use $crate::bvec::Reduce;
				self.simd().is_finite().reduce_all()
			}

			/// Per component, whether it is finite.
			#[inline(always)]
			pub fn is_finite_mask(self) -> $BVec {
				use ::std::simd::num::SimdFloat;
				Self::bvec(self.simd().is_finite())
			}

			/// Whether any component is NaN.
			#[inline(always)]
			pub fn is_nan(self) -> bool {
				use ::std::simd::num::SimdFloat;

				use $crate::bvec::Reduce;
				self.simd().is_nan().reduce_any()
			}

			/// Per component, whether it is NaN.
			#[inline(always)]
			pub fn is_nan_mask(self) -> $BVec {
				use ::std::simd::num::SimdFloat;
				Self::bvec(self.simd().is_nan())
			}

			/// The Euclidean length.
			#[inline(always)]
			pub fn length(self) -> $T {
				self.dot(self).sqrt()
			}

			/// The squared length (no square root).
			#[inline(always)]
			pub fn length_squared(self) -> $T {
				self.dot(self)
			}

			/// `1.0 / length()`.
			#[inline(always)]
			pub fn length_recip(self) -> $T {
				1.0 / self.length()
			}

			/// The distance to `rhs`.
			#[inline(always)]
			pub fn distance(self, rhs: Self) -> $T {
				(self - rhs).length()
			}

			/// The squared distance to `rhs`.
			#[inline(always)]
			pub fn distance_squared(self, rhs: Self) -> $T {
				(self - rhs).length_squared()
			}

			/// Per component, Euclidean division ([`f64::div_euclid`]).
			#[inline(always)]
			pub fn div_euclid(self, rhs: Self) -> Self {
				use ::std::simd::{Select, cmp::SimdPartialOrd};

				use $crate::round::Rounding;
				let (a, b) = (self.simd(), rhs.simd());
				let q = (a / b).trunc();
				let zero = ::std::simd::Simd::splat(0.0);
				let one = ::std::simd::Simd::splat(1.0);
				let step = b.simd_gt(zero).select(q - one, q + one);
				Self::of((a % b).simd_lt(zero).select(step, q))
			}

			/// Per component, the least non-negative remainder
			/// ([`f64::rem_euclid`]).
			#[inline(always)]
			pub fn rem_euclid(self, rhs: Self) -> Self {
				use ::std::simd::{Select, cmp::SimdPartialOrd, num::SimdFloat};
				let (a, b) = (self.simd(), rhs.simd());
				let r = a % b;
				Self::of(r.simd_lt(::std::simd::Simd::splat(0.0)).select(r + b.abs(), r))
			}

			/// This vector scaled to length one (non-finite for a zero or
			/// non-finite vector).
			#[inline(always)]
			pub fn normalize(self) -> Self {
				let normalized = self * self.length_recip();
				debug_assert!(normalized.is_finite(), "normalize of a zero or non-finite vector");
				normalized
			}

			/// This vector scaled to length one, `None` when that is not finite.
			#[inline(always)]
			pub fn try_normalize(self) -> Option<Self> {
				let rcp = self.length_recip();
				(rcp.is_finite() && rcp > 0.0).then(|| self * rcp)
			}

			/// This vector scaled to length one, `fallback` when that is not
			/// finite.
			#[inline(always)]
			pub fn normalize_or(self, fallback: Self) -> Self {
				self.try_normalize().unwrap_or(fallback)
			}

			/// This vector scaled to length one, zero when that is not finite.
			#[inline(always)]
			pub fn normalize_or_zero(self) -> Self {
				self.normalize_or(Self::ZERO)
			}

			/// This vector scaled to length one and its length before; `(ZERO,
			/// 0.0)` when that is not finite.
			#[inline(always)]
			pub fn normalize_and_length(self) -> (Self, $T) {
				let length = self.length();
				let rcp = 1.0 / length;
				if rcp.is_finite() && rcp > 0.0 { (self * rcp, length) } else { (Self::ZERO, 0.0) }
			}

			/// Whether the length is one, within `2e-4` of its square.
			#[inline(always)]
			pub fn is_normalized(self) -> bool {
				(self.length_squared() - 1.0).abs() <= 2e-4
			}

			/// The projection onto `rhs` (non-zero).
			#[inline(always)]
			pub fn project_onto(self, rhs: Self) -> Self {
				let rhs_len_sq = rhs.dot(rhs);
				debug_assert!(rhs_len_sq != 0.0, "project_onto a zero vector");
				rhs * (self.dot(rhs) / rhs_len_sq)
			}

			/// The part of this vector perpendicular to `rhs` (non-zero).
			#[inline(always)]
			pub fn reject_from(self, rhs: Self) -> Self {
				self - self.project_onto(rhs)
			}

			/// The projection onto `rhs`, which must have length one.
			#[inline(always)]
			pub fn project_onto_normalized(self, rhs: Self) -> Self {
				debug_assert!(rhs.is_normalized(), "rhs must be normalized");
				rhs * self.dot(rhs)
			}

			/// The part of this vector perpendicular to `rhs`, which must have
			/// length one.
			#[inline(always)]
			pub fn reject_from_normalized(self, rhs: Self) -> Self {
				self - self.project_onto_normalized(rhs)
			}

			/// Each component rounded half away from zero.
			#[inline(always)]
			pub fn round(self) -> Self {
				use $crate::round::Rounding;
				Self::of(self.simd().round())
			}

			/// Each component rounded down.
			#[inline(always)]
			pub fn floor(self) -> Self {
				use $crate::round::Rounding;
				Self::of(self.simd().floor())
			}

			/// Each component rounded up.
			#[inline(always)]
			pub fn ceil(self) -> Self {
				use $crate::round::Rounding;
				Self::of(self.simd().ceil())
			}

			/// Each component rounded toward zero.
			#[inline(always)]
			pub fn trunc(self) -> Self {
				use $crate::round::Rounding;
				Self::of(self.simd().trunc())
			}

			/// `self - self.trunc()`: negative for negative components.
			#[inline(always)]
			pub fn fract(self) -> Self {
				self - self.trunc()
			}

			/// `self - self.floor()`: GLSL's `fract`, never negative.
			#[inline(always)]
			pub fn fract_gl(self) -> Self {
				self - self.floor()
			}

			/// `e` raised to each component.
			#[inline(always)]
			pub fn exp(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().exp())
			}

			/// `2` raised to each component.
			#[inline(always)]
			pub fn exp2(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().exp2())
			}

			/// The natural logarithm of each component.
			#[inline(always)]
			pub fn ln(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().ln())
			}

			/// The base-2 logarithm of each component.
			#[inline(always)]
			pub fn log2(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().log2())
			}

			/// Each component raised to `n`.
			#[inline]
			pub fn powf(self, n: $T) -> Self {
				self.map(|v| v.powf(n))
			}

			/// The square root of each component.
			#[inline(always)]
			pub fn sqrt(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().sqrt())
			}

			/// The sine of each component.
			#[inline(always)]
			pub fn sin(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().sin())
			}

			/// The cosine of each component.
			#[inline(always)]
			pub fn cos(self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().cos())
			}

			/// The sine and the cosine of each component.
			#[inline(always)]
			pub fn sin_cos(self) -> (Self, Self) {
				(self.sin(), self.cos())
			}

			/// `1.0 / v` for each component.
			#[inline(always)]
			pub fn recip(self) -> Self {
				use ::std::simd::num::SimdFloat;
				Self::of(self.simd().recip())
			}

			/// `self` at `s == 0`, `rhs` at `s == 1`, extrapolated beyond.
			#[inline(always)]
			pub fn lerp(self, rhs: Self, s: $T) -> Self {
				self * (1.0 - s) + rhs * s
			}

			/// This vector moved toward `rhs` by at most `d`.
			#[inline]
			pub fn move_towards(self, rhs: Self, d: $T) -> Self {
				let a = rhs - self;
				let len = a.length();
				if len <= d || len <= 1e-4 {
					return rhs;
				}
				self + a / len * d
			}

			/// The point halfway to `rhs`.
			#[inline(always)]
			pub fn midpoint(self, rhs: Self) -> Self {
				(self + rhs) * 0.5
			}

			/// Whether every component differs from `rhs`'s by at most
			/// `max_abs_diff`.
			#[inline(always)]
			pub fn abs_diff_eq(self, rhs: Self, max_abs_diff: $T) -> bool {
				use ::std::simd::{cmp::SimdPartialOrd, num::SimdFloat};

				use $crate::bvec::Reduce;
				let max = ::std::simd::Simd::splat(max_abs_diff);
				(self.simd() - rhs.simd()).abs().simd_le(max).reduce_all()
			}

			/// This vector with its length clamped to `min..=max`.
			#[inline]
			pub fn clamp_length(self, min: $T, max: $T) -> Self {
				debug_assert!(0.0 <= min && min <= max, "clamp_length: expected 0 <= min <= max");
				let length_sq = self.length_squared();
				if length_sq < min * min {
					min * (self / length_sq.sqrt())
				} else if length_sq > max * max {
					max * (self / length_sq.sqrt())
				} else {
					self
				}
			}

			/// This vector with its length at most `max`.
			#[inline]
			pub fn clamp_length_max(self, max: $T) -> Self {
				debug_assert!(0.0 <= max, "clamp_length_max: expected 0 <= max");
				let length_sq = self.length_squared();
				if length_sq > max * max { max * (self / length_sq.sqrt()) } else { self }
			}

			/// This vector with its length at least `min`.
			#[inline]
			pub fn clamp_length_min(self, min: $T) -> Self {
				debug_assert!(0.0 <= min, "clamp_length_min: expected 0 <= min");
				let length_sq = self.length_squared();
				if length_sq < min * min { min * (self / length_sq.sqrt()) } else { self }
			}

			/// `self * a + b` per component, fused (one rounding).
			#[inline(always)]
			pub fn mul_add(self, a: Self, b: Self) -> Self {
				use ::std::simd::StdFloat;
				Self::of(self.simd().mul_add(a.simd(), b.simd()))
			}

			/// This vector reflected off the plane with unit `normal`.
			#[inline(always)]
			pub fn reflect(self, normal: Self) -> Self {
				debug_assert!(normal.is_normalized(), "reflect: normal must be normalized");
				self - 2.0 * self.dot(normal) * normal
			}

			/// This unit vector refracted through the plane with unit `normal`
			/// at ratio `eta`; zero on total internal reflection.
			#[inline]
			pub fn refract(self, normal: Self, eta: $T) -> Self {
				debug_assert!(self.is_normalized() && normal.is_normalized(), "refract: expected unit vectors");
				let n_dot_i = normal.dot(self);
				let k = 1.0 - eta * eta * (1.0 - n_dot_i * n_dot_i);
				if k >= 0.0 { eta * self - (eta * n_dot_i + k.sqrt()) * normal } else { Self::ZERO }
			}

			/// Per component, `0.0` where `rhs < self`, else `1.0`.
			#[inline(always)]
			pub fn step(self, rhs: Self) -> Self {
				Self::select(rhs.cmplt(self), Self::ZERO, Self::ONE)
			}

			/// Each component clamped to `0.0..=1.0`.
			#[inline(always)]
			pub fn saturate(self) -> Self {
				self.clamp(Self::ZERO, Self::ONE)
			}
		}

		impl ::std::ops::Index<usize> for $Vec {
			type Output = $T;

			#[inline(always)]
			fn index(&self, index: usize) -> &$T {
				match index {
					$($i => &self.$f,)+
					_ => panic!("index out of bounds"),
				}
			}
		}

		impl ::std::ops::IndexMut<usize> for $Vec {
			#[inline(always)]
			fn index_mut(&mut self, index: usize) -> &mut $T {
				match index {
					$($i => &mut self.$f,)+
					_ => panic!("index out of bounds"),
				}
			}
		}

		impl PartialEq for $Vec {
			#[inline(always)]
			fn eq(&self, rhs: &Self) -> bool {
				use ::std::simd::cmp::SimdPartialEq;

				use $crate::bvec::Reduce;
				self.simd().simd_eq(rhs.simd()).reduce_all()
			}
		}

		impl ::std::fmt::Debug for $Vec {
			fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
				f.debug_tuple(stringify!($Vec))$(.field(&self.$f))+.finish()
			}
		}

		impl ::std::fmt::Display for $Vec {
			fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
				f.write_str("[")?;
				for (i, v) in self.to_array().into_iter().enumerate() {
					if i > 0 {
						f.write_str(", ")?;
					}
					match f.precision() {
						Some(p) => write!(f, "{v:.p$}")?,
						None => write!(f, "{v}")?,
					}
				}
				f.write_str("]")
			}
		}

		impl From<::std::simd::Simd<$T, $N>> for $Vec {
			#[inline(always)]
			fn from(v: ::std::simd::Simd<$T, $N>) -> Self {
				Self::of(v)
			}
		}

		impl From<$Vec> for ::std::simd::Simd<$T, $N> {
			#[inline(always)]
			fn from(v: $Vec) -> Self {
				v.simd()
			}
		}

		impl ::std::ops::Neg for $Vec {
			type Output = Self;

			#[inline(always)]
			fn neg(self) -> Self {
				Self::of(-self.simd())
			}
		}

		impl ::std::ops::Neg for &$Vec {
			type Output = $Vec;

			#[inline(always)]
			fn neg(self) -> $Vec {
				-*self
			}
		}

		impl ::std::iter::Sum for $Vec {
			fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
				iter.fold(Self::ZERO, |a, b| a + b)
			}
		}

		impl<'a> ::std::iter::Sum<&'a $Vec> for $Vec {
			fn sum<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
				iter.fold(Self::ZERO, |a, b| a + *b)
			}
		}

		impl ::std::iter::Product for $Vec {
			fn product<I: Iterator<Item = Self>>(iter: I) -> Self {
				iter.fold(Self::ONE, |a, b| a * b)
			}
		}

		impl<'a> ::std::iter::Product<&'a $Vec> for $Vec {
			fn product<I: Iterator<Item = &'a Self>>(iter: I) -> Self {
				iter.fold(Self::ONE, |a, b| a * *b)
			}
		}

		$crate::vec::impl_bin_op!($Vec, $T, Add add AddAssign add_assign, +);
		$crate::vec::impl_bin_op!($Vec, $T, Sub sub SubAssign sub_assign, -);
		$crate::vec::impl_bin_op!($Vec, $T, Mul mul MulAssign mul_assign, *);
		$crate::vec::impl_bin_op!($Vec, $T, Div div DivAssign div_assign, /);
		$crate::vec::impl_bin_op!($Vec, $T, Rem rem RemAssign rem_assign, %);
	};
}

/// The angle and rotation operations shared by 2D and 3D vectors.
macro_rules! impl_angle {
	($T:ident) => {
		/// The directions to take the dot and cross products of, their unsigned
		/// angle, and the scale to restore after rotating the first vector.
		#[inline]
		fn angle_parts(self, rhs: Self) -> Option<(Self, Self, $T, $T)> {
			let (aa, bb) = (self.length_squared(), rhs.length_squared());
			let product = aa * bb;
			// Keep glam's exact arithmetic in the ordinary range. If either
			// square or their product loses range, bring each vector's largest
			// component to one before computing the angle *and* the axis.
			let (a, b, product, scale) = if aa.is_normal() && bb.is_normal() && product.is_normal() {
				(self, rhs, product, 1.0)
			} else {
				let (s, t) = (self.abs().max_element(), rhs.abs().max_element());
				if s == 0.0 || t == 0.0 || !self.is_finite() || !rhs.is_finite() {
					return None;
				}
				let (a, b) = (self / s, rhs / t);
				(a, b, a.length_squared() * b.length_squared(), s)
			};
			let angle = (a.dot(b) / product.sqrt()).acos_approx();
			Some((a, b, angle, scale))
		}

		/// A positive turn stops at the target, a negative one opposite it.
		#[inline]
		fn rotation_parts(self, rhs: Self, max_angle: $T) -> Option<(Self, Self, $T, $T)> {
			let (a, b, between, scale) = self.angle_parts(rhs)?;
			let angle = max_angle.clamp(between - ::std::f64::consts::PI as $T, between);
			(angle != 0.0 && !angle.is_nan()).then_some((a, b, angle, scale))
		}
	};
}

/// Implements one arithmetic operator on `$Vec` with every operand mix:
/// vector or scalar, by value or by reference, on either side, and its
/// compound assignment.
macro_rules! impl_bin_op {
	($Vec:ident, $T:ident, $Op:ident $op:ident $OpAssign:ident $op_assign:ident, $sym:tt) => {
		impl ::std::ops::$Op for $Vec {
			type Output = Self;

			#[inline(always)]
			fn $op(self, rhs: Self) -> Self {
				Self::of(self.simd() $sym rhs.simd())
			}
		}

		impl ::std::ops::$Op<$T> for $Vec {
			type Output = Self;

			#[inline(always)]
			fn $op(self, rhs: $T) -> Self {
				Self::of(self.simd() $sym ::std::simd::Simd::splat(rhs))
			}
		}

		impl ::std::ops::$Op<$Vec> for $T {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: $Vec) -> $Vec {
				$Vec::of(::std::simd::Simd::splat(self) $sym rhs.simd())
			}
		}

		impl ::std::ops::$Op<&$Vec> for $Vec {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: &$Vec) -> $Vec {
				self $sym *rhs
			}
		}

		impl ::std::ops::$Op<$Vec> for &$Vec {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: $Vec) -> $Vec {
				*self $sym rhs
			}
		}

		impl ::std::ops::$Op<&$Vec> for &$Vec {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: &$Vec) -> $Vec {
				*self $sym *rhs
			}
		}

		impl ::std::ops::$Op<&$T> for $Vec {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: &$T) -> $Vec {
				self $sym *rhs
			}
		}

		impl ::std::ops::$Op<$T> for &$Vec {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: $T) -> $Vec {
				*self $sym rhs
			}
		}

		impl ::std::ops::$Op<&$Vec> for $T {
			type Output = $Vec;

			#[inline(always)]
			fn $op(self, rhs: &$Vec) -> $Vec {
				self $sym *rhs
			}
		}

		impl ::std::ops::$OpAssign for $Vec {
			#[inline(always)]
			fn $op_assign(&mut self, rhs: Self) {
				*self = *self $sym rhs;
			}
		}

		impl ::std::ops::$OpAssign<&$Vec> for $Vec {
			#[inline(always)]
			fn $op_assign(&mut self, rhs: &Self) {
				*self = *self $sym *rhs;
			}
		}

		impl ::std::ops::$OpAssign<$T> for $Vec {
			#[inline(always)]
			fn $op_assign(&mut self, rhs: $T) {
				*self = *self $sym rhs;
			}
		}
	};
}

pub(crate) use impl_angle;
pub(crate) use impl_bin_op;
pub(crate) use impl_vec;
