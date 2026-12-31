//! Every operation checked against glam, the library this crate replaced, on
//! seeded random inputs: equal where both evaluate the same formula in the
//! same order, within a few ULPs where glam's SIMD backend reorders or fuses.

use glam as g;
use stencil_math as m;

/// Seeded xorshift.
struct Rng(u64);

impl Rng {
	fn unit(&mut self) -> f64 {
		self.0 ^= self.0 << 13;
		self.0 ^= self.0 >> 7;
		self.0 ^= self.0 << 17;
		(self.0 >> 11) as f64 / (1u64 << 53) as f64
	}

	fn f64(&mut self) -> f64 {
		self.unit() * 20.0 - 10.0
	}

	fn f32(&mut self) -> f32 {
		self.f64() as f32
	}

	fn angle(&mut self) -> f64 {
		self.unit() * std::f64::consts::TAU - std::f64::consts::PI
	}
}

const CASES: usize = 2000;

/// Asserts `ours == theirs` element-wise, within `ulps` units of the larger
/// magnitude (`0`: exactly; NaNs match NaNs).
fn same<T: Into<f64> + Copy>(what: &str, ours: &[T], theirs: &[T], ulps: f64, eps: f64) {
	for (i, (&a, &b)) in ours.iter().zip(theirs).enumerate() {
		let (a, b): (f64, f64) = (a.into(), b.into());
		let ok = (a.is_nan() && b.is_nan())
			|| a == b
			|| (a - b).abs() <= ulps * eps * a.abs().max(b.abs()).max(1.0);
		assert!(
			ok,
			"{what}[{i}]: ours {a:e}, glam {b:e} (all: {:?} vs {:?})",
			to64(ours),
			to64(theirs)
		);
	}
}

fn to64<T: Into<f64> + Copy>(v: &[T]) -> Vec<f64> {
	v.iter().map(|&x| x.into()).collect()
}

macro_rules! check {
	($what:expr, $ours:expr, $theirs:expr,ulps = $ulps:expr,eps = $eps:expr) => {
		same($what, &$ours, &$theirs, $ulps, $eps)
	};
	($what:expr, $ours:expr, $theirs:expr,f32 $ulps:expr) => {
		check!($what, $ours, $theirs, ulps = $ulps, eps = f64::from(f32::EPSILON))
	};
	($what:expr, $ours:expr, $theirs:expr,f64 $ulps:expr) => {
		check!($what, $ours, $theirs, ulps = $ulps, eps = f64::EPSILON)
	};
}

/// The 2D and 3D vector checks, one expansion per precision: both evaluate
/// glam's scalar formulas, so results must be equal.
macro_rules! vectors {
	($name:ident, $T:ident, $V2:ident, $V3:ident, $V4:ident, $rand:ident) => {
		#[test]
		fn $name() {
			let mut r = Rng(0x9e37_79b9_7f4a_7c15);
			for _ in 0..CASES {
				let [a, b, c] = [(); 3].map(|()| [r.$rand(), r.$rand(), r.$rand()]);
				let s = r.$rand();
				let (a2, b2) = (m::$V2::new(a[0], a[1]), m::$V2::new(b[0], b[1]));
				let (ga2, gb2) = (g::$V2::new(a[0], a[1]), g::$V2::new(b[0], b[1]));
				check!("v2 arith", (a2 * b2 + a2 / s - b2 % 3.0).to_array(), (ga2 * gb2 + ga2 / s - gb2 % 3.0).to_array(), $T 0.0);
				check!("v2 dot len", [a2.dot(b2), a2.length(), a2.perp_dot(b2), a2.distance(b2)], [ga2.dot(gb2), ga2.length(), ga2.perp_dot(gb2), ga2.distance(gb2)], $T 0.0);
				check!("v2 normalize", a2.normalize().to_array(), ga2.normalize().to_array(), $T 0.0);
				check!("v2 rotate", a2.rotate(b2).to_array(), ga2.rotate(gb2).to_array(), $T 0.0);
				check!("v2 rotate_towards", a2.rotate_towards(b2, s).to_array(), ga2.rotate_towards(gb2, s).to_array(), $T 0.0);
				check!("v2 angle", [a2.angle_to(b2), a2.to_angle()], [ga2.angle_to(gb2), ga2.to_angle()], $T 0.0);
				check!("v2 from_angle", m::$V2::from_angle(s).to_array(), g::$V2::from_angle(s).to_array(), $T 0.0);
				check!("v2 lerp", a2.lerp(b2, s).to_array(), ga2.lerp(gb2, s).to_array(), $T 0.0);
				check!("v2 min max", [a2.min(b2).to_array(), a2.max(b2).to_array()].concat(), [ga2.min(gb2).to_array(), ga2.max(gb2).to_array()].concat(), $T 0.0);
				check!("v2 project", [a2.project_onto(b2).to_array(), a2.reject_from(b2).to_array()].concat(), [ga2.project_onto(gb2).to_array(), ga2.reject_from(gb2).to_array()].concat(), $T 0.0);
				check!("v2 rounding", [a2.floor(), a2.ceil(), a2.round(), a2.trunc(), a2.fract(), a2.fract_gl(), a2.signum(), a2.abs()].map(|v| v.to_array()).concat(), [ga2.floor(), ga2.ceil(), ga2.round(), ga2.trunc(), ga2.fract(), ga2.fract_gl(), ga2.signum(), ga2.abs()].map(|v| v.to_array()).concat(), $T 0.0);
				check!("v2 euclid", [a2.div_euclid(b2).to_array(), a2.rem_euclid(b2).to_array()].concat(), [ga2.div_euclid(gb2).to_array(), ga2.rem_euclid(gb2).to_array()].concat(), $T 0.0);
				check!("v2 clamp_length", a2.clamp_length(1.0, 4.0).to_array(), ga2.clamp_length(1.0, 4.0).to_array(), $T 0.0);
				check!("v2 move_towards", a2.move_towards(b2, 2.0).to_array(), ga2.move_towards(gb2, 2.0).to_array(), $T 0.0);
				assert_eq!(a2.cmplt(b2).bitmask(), ga2.cmplt(gb2).bitmask());
				assert_eq!(a2.is_negative_bitmask(), ga2.is_negative_bitmask());

				let (a3, b3, c3) = (m::$V3::from(a), m::$V3::from(b), m::$V3::from(c));
				let (ga3, gb3, gc3) = (g::$V3::from(a), g::$V3::from(b), g::$V3::from(c));
				check!("v3 arith", (a3 * b3 - c3 / s).to_array(), (ga3 * gb3 - gc3 / s).to_array(), $T 0.0);
				check!("v3 cross", a3.cross(b3).to_array(), ga3.cross(gb3).to_array(), $T 0.0);
				check!("v3 rotate_towards", a3.rotate_towards(b3, s).to_array(), ga3.rotate_towards(gb3, s).to_array(), $T 4.0);
				check!("v3 scalars", [a3.dot(b3), a3.length(), a3.angle_between(b3), a3.element_sum(), a3.min_element(), a3.max_element()], [ga3.dot(gb3), ga3.length(), ga3.angle_between(gb3), ga3.element_sum(), ga3.min_element(), ga3.max_element()], $T 0.0);
				check!("v3 normalize", a3.normalize_or_zero().to_array(), ga3.normalize_or_zero().to_array(), $T 0.0);
				check!("v3 orthonormal", a3.normalize().any_orthonormal_vector().to_array(), ga3.normalize().any_orthonormal_vector().to_array(), $T 0.0);
				check!("v3 reflect", a3.reflect(b3.normalize()).to_array(), ga3.reflect(gb3.normalize()).to_array(), $T 0.0);
				check!("v3 slerp", a3.slerp(b3, 0.3).to_array(), ga3.slerp(gb3, 0.3).to_array(), $T 0.0);

				let (a4, b4) = (m::$V4::from((a3, s)), m::$V4::from((b3, a[0])));
				let (ga4, gb4) = (g::$V4::from((ga3, s)), g::$V4::from((gb3, a[0])));
				check!("v4 arith", (a4 * b4 + a4 - b4 * s).to_array(), (ga4 * gb4 + ga4 - gb4 * s).to_array(), $T 0.0);
				// glam's SSE2 `Vec4` sums the products in another order: the
				// rounding error scales with the terms, not with a sum that
				// cancels down.
				let terms = f64::from((ga4 * gb4).abs().element_sum());
				let (dot, gdot) = (f64::from(a4.dot(b4)), f64::from(ga4.dot(gb4)));
				assert!((dot - gdot).abs() <= 2.0 * f64::from($T::EPSILON) * terms, "v4 dot: ours {dot:e}, glam {gdot:e}");
				check!("v4 length", [a4.length()], [ga4.length()], $T 2.0);
				check!("v4 normalize", a4.normalize().to_array(), ga4.normalize().to_array(), $T 2.0);
			}
		}
	};
}

vectors!(vectors_f32, f32, Vec2, Vec3, Vec4, f32);
vectors!(vectors_f64, f64, DVec2, DVec3, DVec4, f64);

// Where glam's squared lengths lose range, compare to known directions
// after dividing out the source magnitude, not with an absolute tolerance.
macro_rules! rotations {
	($name:ident, $T:ident, $V2:ident, $V3:ident, $small:expr, $large:expr) => {
		#[test]
		fn $name() {
			use std::$T::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, PI};

			use m::{$V2 as V2, $V3 as V3};

			let eps = 8.0 * $T::EPSILON;
			let diagonal = FRAC_1_SQRT_2;
			for (s, t) in [
				(2.0, 3.0),
				($small, $small),
				($large, $large),
				($small, $large),
				($large, $small),
				($T::MIN_POSITIVE, 1.0),
			] {
				let (a, b) = (V2::X * s, V2::new(t, -t));
				assert!((a.angle_to(b) + FRAC_PI_4).abs() < eps);
				let toward = a.rotate_towards(b, PI) / s;
				assert!(toward.abs_diff_eq(V2::new(diagonal, -diagonal), eps));
				let away = a.rotate_towards(b, -FRAC_PI_4) / s;
				assert!(away.abs_diff_eq(V2::new(diagonal, diagonal), eps));

				let (a, b) = (V3::X * s, V3::Z * t);
				assert!((a.angle_between(b) - FRAC_PI_2).abs() < eps);
				let toward = a.rotate_towards(b, FRAC_PI_4) / s;
				assert!(toward.abs_diff_eq(V3::new(diagonal, 0.0, diagonal), eps));
				let away = a.rotate_towards(b, -PI) / s;
				assert!(away.abs_diff_eq(V3::NEG_Z, eps));
				assert!((a.rotate_towards(-a, PI) / s).abs_diff_eq(V3::NEG_X, eps));
			}
			// Nearly opposite, but the small cross product still fixes the axis.
			let turn = V3::X.rotate_towards(V3::new(-1.0, 0.0, $small), FRAC_PI_2);
			assert!(turn.abs_diff_eq(V3::Z, eps));
			for angle in [1.0, -1.0] {
				assert_eq!(V2::X.rotate_towards(V2::ZERO, angle), V2::X);
				assert_eq!(V2::ZERO.rotate_towards(V2::Y, angle), V2::ZERO);
				assert_eq!(V3::X.rotate_towards(V3::ZERO, angle), V3::X);
				assert_eq!(V3::ZERO.rotate_towards(V3::Y, angle), V3::ZERO);
			}
			assert_eq!(V2::ZERO.angle_to(V2::X), 0.0);
			assert_eq!(V3::X.angle_between(V3::ZERO), 0.0);
			for bad in [$T::NAN, $T::INFINITY, $T::NEG_INFINITY] {
				let b2 = V2::new(bad, 1.0);
				let b3 = V3::new(1.0, bad, 0.0);
				assert_eq!(V2::X.angle_to(b2), 0.0);
				assert_eq!(b3.angle_between(V3::X), 0.0);
				assert_eq!(V2::X.rotate_towards(b2, 1.0), V2::X);
				assert_eq!(V3::X.rotate_towards(b3, 1.0), V3::X);
			}
			assert_eq!(V2::X.rotate_towards(V2::Y, $T::NAN), V2::X);
			assert_eq!(V3::X.rotate_towards(V3::Y, $T::NAN), V3::X);
		}
	};
}

rotations!(rotations_f32, f32, Vec2, Vec3, 1e-23, 1e20);
rotations!(rotations_f64, f64, DVec2, DVec3, 1e-160, 1e200);

/// The matrix, quaternion and affine checks, one expansion per precision.
/// glam's `f32` `Mat4` and `Quat` vectorize (fusing and reordering on NEON
/// and SSE2), so those get a few ULPs; `f64` evaluates the same scalar
/// formulas.
macro_rules! transforms {
	(
		$name:ident, $T:ident, $V2:ident, $V3:ident, $V4:ident, $M2:ident, $M3:ident, $M4:ident,
		$Q:ident, $A2:ident, $rand:ident, simd_ulps = $su:expr
	) => {
		#[test]
		fn $name() {
			let mut r = Rng(0x2545_f491_4f6c_dd1d);
			let v3 = |r: &mut Rng| [r.$rand(), r.$rand(), r.$rand()];
			for _ in 0..CASES {
				let (axis, angle) = (v3(&mut r), r.angle() as $T);
				let axis_m = m::$V3::from(axis).normalize();
				let axis_g = g::$V3::from(axis).normalize();
				let (q, gq) = (m::$Q::from_axis_angle(axis_m, angle), g::$Q::from_axis_angle(axis_g, angle));
				let (axis2, angle2) = (v3(&mut r), r.angle() as $T);
				let q2 = m::$Q::from_axis_angle(m::$V3::from(axis2).normalize(), angle2);
				let gq2 = g::$Q::from_axis_angle(g::$V3::from(axis2).normalize(), angle2);
				check!("quat axis", q.to_array(), gq.to_array(), $T 0.0);
				check!("quat mul", (q * q2).to_array(), (gq * gq2).to_array(), $T $su);
				let p = v3(&mut r);
				check!("quat mul_vec3", (q * m::$V3::from(p)).to_array(), (gq * g::$V3::from(p)).to_array(), $T 4.0 * $su);
				check!("quat slerp", q.slerp(q2, 0.4).to_array(), gq.slerp(gq2, 0.4).to_array(), $T 64.0 * $su);
				check!("quat lerp", q.lerp(q2, 0.4).to_array(), gq.lerp(gq2, 0.4).to_array(), $T 2.0 * $su);
				check!("quat arc", m::$Q::from_rotation_arc(axis_m, m::$V3::from(axis2).normalize()).to_array(), g::$Q::from_rotation_arc(axis_g, g::$V3::from(axis2).normalize()).to_array(), $T 2.0 * $su);
				let (ax, an) = q.to_axis_angle();
				let (gax, gan) = gq.to_axis_angle();
				check!("quat to_axis_angle", ax.extend(an).to_array(), gax.extend(gan).to_array(), $T 2.0 * $su);

				let (s, t) = (m::$V3::from(v3(&mut r)), m::$V3::from(v3(&mut r)));
				let (gs, gt) = (g::$V3::from(s.to_array()), g::$V3::from(t.to_array()));
				let mm = m::$M4::from_scale_rotation_translation(s, q, t);
				let gm = g::$M4::from_scale_rotation_translation(gs, gq, gt);
				check!("mat4 srt", mm.to_cols_array(), gm.to_cols_array(), $T 0.0);
				let mm2 = m::$M4::from_cols_array(&[(); 16].map(|()| r.$rand()));
				let gm2 = g::$M4::from_cols_array(&mm2.to_cols_array());
				check!("mat4 mul", (mm * mm2).to_cols_array(), (gm * gm2).to_cols_array(), $T 0.0);
				check!("mat4 transpose", mm2.transpose().to_cols_array(), gm2.transpose().to_cols_array(), $T 0.0);
				check!("mat4 det", [mm2.determinant()], [gm2.determinant()], $T 4096.0);
				check!("mat4 inverse", mm.inverse().to_cols_array(), gm.inverse().to_cols_array(), $T 16.0 * $su);
				check!("mat4 inverse general", mm2.inverse().to_cols_array(), gm2.inverse().to_cols_array(), $T 1024.0);
				check!("mat4 point", [mm.transform_point3(t).to_array(), mm.transform_vector3(t).to_array(), mm2.project_point3(t).to_array()].concat(), [gm.transform_point3(gt).to_array(), gm.transform_vector3(gt).to_array(), gm2.project_point3(gt).to_array()].concat(), $T 0.0);
				check!("mat4 vec4", (mm2 * m::$V4::from((t, 1.0))).to_array(), (gm2 * g::$V4::from((gt, 1.0))).to_array(), $T 0.0);
				check!("mat4 axis_angle", m::$M4::from_axis_angle(axis_m, angle).to_cols_array(), g::$M4::from_axis_angle(axis_g, angle).to_cols_array(), $T 0.0);
				let (ss, sq, st) = mm.to_scale_rotation_translation();
				let (gss, gsq, gst) = gm.to_scale_rotation_translation();
				check!("mat4 decompose", [ss.to_array(), st.to_array()].concat(), [gss.to_array(), gst.to_array()].concat(), $T 2.0 * $su);
				check!("mat4 decompose rotation", sq.to_array(), gsq.to_array(), $T 64.0 * $su);

				let m3 = m::$M3::from_quat(q);
				let g3 = g::$M3::from_quat(gq);
				check!("mat3 quat", m3.to_cols_array(), g3.to_cols_array(), $T 0.0);
				let m3b = m::$M3::from_cols_array(&[(); 9].map(|()| r.$rand()));
				let g3b = g::$M3::from_cols_array(&m3b.to_cols_array());
				check!("mat3 mul", (m3 * m3b).to_cols_array(), (g3 * g3b).to_cols_array(), $T 0.0);
				check!("mat3 inverse", m3b.inverse().to_cols_array(), g3b.inverse().to_cols_array(), $T 0.0);
				check!("mat3 det", [m3b.determinant()], [g3b.determinant()], $T 0.0);
				check!("quat from_mat3", m::$Q::from_mat3(&m3).to_array(), g::$Q::from_mat3(&g3).to_array(), $T 0.0);

				let (sc, an2, tr) = (m::$V2::new(r.$rand(), r.$rand()), r.angle() as $T, m::$V2::new(r.$rand(), r.$rand()));
				let (gsc, gtr) = (g::$V2::from(sc.to_array()), g::$V2::from(tr.to_array()));
				let a = m::$A2::from_scale_angle_translation(sc, an2, tr);
				let ga = g::$A2::from_scale_angle_translation(gsc, an2, gtr);
				check!("affine2 sat", a.to_cols_array(), ga.to_cols_array(), $T 0.0);
				let b = m::$A2::from_cols_array(&[(); 6].map(|()| r.$rand()));
				let gb = g::$A2::from_cols_array(&b.to_cols_array());
				check!("affine2 mul", (a * b).to_cols_array(), (ga * gb).to_cols_array(), $T 0.0);
				check!("affine2 inverse", b.inverse().to_cols_array(), gb.inverse().to_cols_array(), $T 0.0);
				check!("affine2 point", [b.transform_point2(tr).to_array(), b.transform_vector2(tr).to_array()].concat(), [gb.transform_point2(gtr).to_array(), gb.transform_vector2(gtr).to_array()].concat(), $T 0.0);
				let (s2, a2, t2) = a.to_scale_angle_translation();
				let (gs2, ga2, gt2) = ga.to_scale_angle_translation();
				check!("affine2 decompose", [s2.x, s2.y, a2, t2.x, t2.y], [gs2.x, gs2.y, ga2, gt2.x, gt2.y], $T 0.0);
				check!("mat3 from affine", m::$M3::from(b).to_cols_array(), g::$M3::from(gb).to_cols_array(), $T 0.0);
				check!("mat3 point2", m::$M3::from(b).transform_point2(tr).to_array(), g::$M3::from(gb).transform_point2(gtr).to_array(), $T 0.0);
				check!("mat2 det", [b.matrix2.determinant()], [gb.matrix2.determinant()], $T 0.0);
			}
		}
	};
}

transforms!(
	transforms_f32,
	f32,
	Vec2,
	Vec3,
	Vec4,
	Mat2,
	Mat3,
	Mat4,
	Quat,
	Affine2,
	f32,
	simd_ulps = 8.0
);
transforms!(
	transforms_f64,
	f64,
	DVec2,
	DVec3,
	DVec4,
	DMat2,
	DMat3,
	DMat4,
	DQuat,
	DAffine2,
	f64,
	simd_ulps = 0.0
);

#[test]
fn camera_matches_glam() {
	use g::camera::rh::{proj::directx as gp, view as gv};
	use m::camera::rh::{proj::directx as mp, view as mv};
	let eye = [1.0, 2.0, 5.0];
	let view = mv::look_at_mat4(m::Vec3::from(eye), m::Vec3::ZERO, m::Vec3::Y);
	let gview = gv::look_at_mat4(g::Vec3::from(eye), g::Vec3::ZERO, g::Vec3::Y);
	check!("look_at", view.to_cols_array(), gview.to_cols_array(), f32 0.0);
	check!("perspective", mp::perspective(1.1, 1.6, 0.1, 100.0).to_cols_array(), gp::perspective(1.1, 1.6, 0.1, 100.0).to_cols_array(), f32 0.0);
	check!("orthographic", mp::orthographic(-2.0, 3.0, -1.0, 4.0, 0.5, 9.0).to_cols_array(), gp::orthographic(-2.0, 3.0, -1.0, 4.0, 0.5, 9.0).to_cols_array(), f32 0.0);
}

#[cfg(feature = "serde")]
#[test]
fn serde_matches_glam() {
	let json = |v: &dyn erased::Json| v.json();
	assert_eq!(json(&m::DVec2::new(1.5, -2.0)), json(&g::DVec2::new(1.5, -2.0)));
	assert_eq!(json(&m::Vec3::new(1.0, 2.0, 3.0)), json(&g::Vec3::new(1.0, 2.0, 3.0)));
	let a = m::DAffine2::from_scale_angle_translation(
		m::DVec2::new(2.0, 3.0),
		0.5,
		m::DVec2::new(4.0, 5.0),
	);
	let ga = g::DAffine2::from_scale_angle_translation(
		g::DVec2::new(2.0, 3.0),
		0.5,
		g::DVec2::new(4.0, 5.0),
	);
	assert_eq!(json(&a), json(&ga));
	let q = m::Quat::from_rotation_y(0.7);
	assert_eq!(json(&q), json(&g::Quat::from_rotation_y(0.7)));
	assert_eq!(
		json(&m::Mat4::from_quat(q)),
		json(&g::Mat4::from_quat(g::Quat::from_rotation_y(0.7)))
	);

	let back: m::DAffine2 = serde_json::from_str(&json(&ga)).expect("glam's JSON loads");
	assert_eq!(back, a);
	assert!(serde_json::from_str::<m::Vec3>("[1.0, 2.0]").is_err(), "too few components");
}

#[cfg(feature = "serde")]
mod erased {
	/// Serializes to JSON through a trait object, so both libraries' values
	/// go through one helper.
	pub trait Json {
		fn json(&self) -> String;
	}

	impl<T: serde::Serialize> Json for T {
		fn json(&self) -> String {
			serde_json::to_string(self).expect("serializes")
		}
	}
}

#[test]
fn rect_geometry() {
	let a = m::Rect::new(0.0, 0.0, 10.0, 10.0);
	let b = m::Rect::new(10.0, 5.0, 4.0, 4.0);
	assert!(!a.intersects(&b), "a shared edge is no overlap");
	assert!(a.touches(&b));
	assert_eq!(a.intersect(&b), m::Rect::new(10.0, 5.0, 0.0, 4.0));
	assert_eq!(a.union(&b), m::Rect::new(0.0, 0.0, 14.0, 10.0));
	assert!(a.contains(m::Vec2::new(0.0, 9.5)) && !a.contains(m::Vec2::new(10.0, 5.0)));
	assert!(a.contains_inclusive(m::Vec2::new(10.0, 10.0)));
	assert_eq!(
		m::Rect::from_corners(m::Vec2::new(5.0, 1.0), m::Vec2::new(2.0, 7.0)),
		m::Rect::new(2.0, 1.0, 3.0, 6.0)
	);
	assert_eq!(a.outset(-6.0).size(), m::Size::new(-2.0, -2.0));
	assert!(a.outset(-6.0).is_empty() && m::Rect::new(0.0, 0.0, 1.0, 0.0).is_empty());
	let turned = a.transform(&m::Affine2::from_angle(std::f32::consts::FRAC_PI_2));
	assert!(
		turned.origin().abs_diff_eq(m::Vec2::new(-10.0, 0.0), 1e-5)
			&& turned.max().abs_diff_eq(m::Vec2::new(0.0, 10.0), 1e-5)
	);
	assert_eq!(m::DRect::from_points([]), None);
}
