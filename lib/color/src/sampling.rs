//! Sampling policies and filtering of byte-encoded premultiplied pixels.

/// How a drawn image is reconstructed from its texels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Sampling {
	/// Bilinear interpolation of the original pixels.
	#[default]
	Linear,
	/// Exact texel fetches with no interpolation or mip selection.
	Nearest,
	/// Bilinear magnification, and minification from the finest mip level
	/// that is not magnified (`sample_image` in gfx's `common.wgsl`).
	HighQuality,
}

/// Number of levels (including the original) in a GPU-compatible mip chain.
pub const fn mip_count([width, height]: [u32; 2]) -> u32 {
	let max = if width > height { width } else { height };
	max.bit_width()
}

/// Dimensions of the next GPU-compatible mip level, or `None` at 1×1 or empty.
pub const fn next_mip_size([w, h]: [u32; 2]) -> Option<[u32; 2]> {
	if w == 0 || h == 0 || (w == 1 && h == 1) {
		return None;
	}
	let dw = if w > 1 { w / 2 } else { 1 };
	let dh = if h > 1 { h / 2 } else { 1 };
	Some([dw, dh])
}

/// Check the full source extent before allocating the (no larger) mip or
/// computing any row offsets, including on 32-bit targets.
fn mip_for_source([w, h]: [u32; 2], len: usize) -> Option<[u32; 2]> {
	if (w as usize).checked_mul(h as usize)? > len {
		return None;
	}
	next_mip_size([w, h])
}

/// The next GPU-compatible mip: floor-halved dimensions with at least one
/// texel per axis. The filter covers the entire image even at odd sizes.
///
/// Returns `None` at 1×1, for an empty image or when `src` is too short.
pub fn next_mip<const N: usize>(
	src: &[[u8; N]],
	size: [u32; 2],
) -> Option<([u32; 2], Vec<[u8; N]>)> {
	let [dw, dh] = mip_for_source(size, src.len())?;
	let mut dst = vec![[0u8; N]; dw as usize * dh as usize];
	next_mip_rows(src, size, 0..dh as usize, None, None, &mut dst);
	Some(([dw, dh], dst))
}

/// Filters destination rows `y_range` of the next mip level into `dst` (which
/// holds `y_range.len() * dw` pixels). Passing precomputed `xs` (when `w` is
/// odd and `dw < w`) and `ys` (when either dimension is odd) lets callers fan
/// row bands across threads without recomputing tap tables.
///
/// Leaves `dst` unchanged if the source is incomplete, the band lies outside
/// the mip, `dst` has the wrong length or the filter footprints needed for
/// the band are missing or out of bounds.
pub fn next_mip_rows<const N: usize>(
	src: &[[u8; N]],
	[w, h]: [u32; 2],
	y_range: std::ops::Range<usize>,
	xs: Option<&[Taps]>,
	ys: Option<&[Taps]>,
	dst: &mut [[u8; N]],
) {
	let Some([dw, dh]) = mip_for_source([w, h], src.len()) else {
		return;
	};
	let (w_usize, dw_usize) = (w as usize, dw as usize);
	if y_range.is_empty() || y_range.end > dh as usize || dst.len() != y_range.len() * dw_usize {
		return;
	}
	if w.is_multiple_of(2) && h.is_multiple_of(2) {
		let src_band = &src[y_range.start * 2 * w_usize..y_range.end * 2 * w_usize];
		for (dst_row, rows) in dst
			.chunks_exact_mut(dw_usize)
			.zip(src_band.chunks_exact(w_usize * 2))
		{
			let (top, bottom) = rows.split_at(w_usize);
			for ((out, top), bottom) in dst_row
				.iter_mut()
				.zip(top.as_chunks::<2>().0)
				.zip(bottom.as_chunks::<2>().0)
			{
				*out = std::array::from_fn(|c| {
					((u16::from(top[0][c])
						+ u16::from(top[1][c])
						+ u16::from(bottom[0][c])
						+ u16::from(bottom[1][c])
						+ 2)
						>> 2) as u8
				});
			}
		}
		return;
	}
	// Separable pass over the exact 2D fixed-point weights: filter each
	// source row horizontally into `u32` (scaled by 256), then combine
	// the 1..=3 contributing rows vertically by `wy` and shift by 16.
	// Because each pixel is accumulated in exact `u32` arithmetic before
	// the single final `(sum + 32768) >> 16`, this is bit-identical to
	// the 2D convolution while reducing inner work from up to 9 taps per
	// output pixel to 2–3 horizontal + 2–3 vertical taps and touching
	// each source row sequentially.
	let owned_xs;
	let xs = match xs {
		Some(xs) => {
			if xs.len() != dw_usize || !xs.iter().all(|x| x.fits(w_usize)) {
				return;
			}
			Some(xs)
		},
		None if !w.is_multiple_of(2) && dw < w => {
			owned_xs = taps(w, dw);
			Some(owned_xs.as_slice())
		},
		None => None,
	};
	let owned_ys;
	let ys = match ys {
		Some(ys) => {
			let Some(band) = ys.get(y_range) else {
				return;
			};
			if !band.iter().all(|y| y.fits(h as usize)) {
				return;
			}
			band
		},
		None => {
			owned_ys = taps(h, dh);
			&owned_ys[y_range]
		},
	};
	// Sliding ring of horizontally-filtered source rows (at most 3 active
	// at any `y`, since `taps` spans at most 3 source rows and `y.first`
	// is monotonic).
	let mut ring_y = [usize::MAX; 3];
	let mut ring = [vec![[0u32; N]; dw_usize], vec![[0u32; N]; dw_usize], vec![[0u32; N]; dw_usize]];
	let horiz_row = |sy: usize, out: &mut [[u32; N]]| {
		let row = &src[sy * w_usize..(sy + 1) * w_usize];
		if let Some(xs) = xs {
			for (slot, x) in out.iter_mut().zip(xs) {
				let [w0, w1, w2] = x.weights;
				let p0 = row[x.first];
				let p1 = if w1 != 0 { row[x.first + 1] } else { [0; N] };
				let p2 = if w2 != 0 { row[x.first + 2] } else { [0; N] };
				*slot = std::array::from_fn(|c| {
					w0 * u32::from(p0[c]) + w1 * u32::from(p1[c]) + w2 * u32::from(p2[c])
				});
			}
		} else if dw == w {
			for (slot, p) in out.iter_mut().zip(row) {
				*slot = std::array::from_fn(|c| u32::from(p[c]) << 8);
			}
		} else {
			for (slot, pair) in out.iter_mut().zip(row.as_chunks::<2>().0) {
				*slot = std::array::from_fn(|c| (u32::from(pair[0][c]) + u32::from(pair[1][c])) << 7);
			}
		}
	};
	for (dst_row, y) in dst.chunks_exact_mut(dw_usize).zip(ys) {
		let [wy0, wy1, wy2] = y.weights;
		let mut active = [0usize; 3];
		let mut weights = [0u32; 3];
		let mut count = 0;
		for (j, wy) in [wy0, wy1, wy2].into_iter().enumerate() {
			if wy == 0 {
				continue;
			}
			let sy = y.first + j;
			let slot = sy % 3;
			if ring_y[slot] != sy {
				horiz_row(sy, &mut ring[slot]);
				ring_y[slot] = sy;
			}
			active[count] = slot;
			weights[count] = wy;
			count += 1;
		}
		match count {
			1 => {
				let r0 = &ring[active[0]];
				let w0 = weights[0];
				for (out, p0) in dst_row.iter_mut().zip(r0) {
					*out = std::array::from_fn(|c| ((p0[c] * w0 + 32768) >> 16) as u8);
				}
			},
			2 => {
				let (r0, r1) = (&ring[active[0]], &ring[active[1]]);
				let (w0, w1) = (weights[0], weights[1]);
				for ((out, p0), p1) in dst_row.iter_mut().zip(r0).zip(r1) {
					*out = std::array::from_fn(|c| ((p0[c] * w0 + p1[c] * w1 + 32768) >> 16) as u8);
				}
			},
			_ => {
				let (r0, r1, r2) = (&ring[active[0]], &ring[active[1]], &ring[active[2]]);
				let (w0, w1, w2) = (weights[0], weights[1], weights[2]);
				for (((out, p0), p1), p2) in dst_row.iter_mut().zip(r0).zip(r1).zip(r2) {
					*out = std::array::from_fn(|c| {
						((p0[c] * w0 + p1[c] * w1 + p2[c] * w2 + 32768) >> 16) as u8
					});
				}
			},
		}
	}
}

/// One output pixel's footprint along an axis: the first source pixel and
/// the weights (summing to 256) of it and the next two.
#[derive(Clone, Copy)]
pub struct Taps {
	/// First source pixel of the footprint.
	pub first:   usize,
	/// Fixed-point weights for the first pixel and its two successors.
	pub weights: [u32; 3],
}

impl Taps {
	/// A caller-supplied footprint must fit the source axis and keep the
	/// fixed-point accumulators in range.
	const fn fits(self, len: usize) -> bool {
		let [a, b, c] = self.weights;
		self.first < len
			&& (b == 0 || len - self.first > 1)
			&& (c == 0 || len - self.first > 2)
			&& a as u64 + b as u64 + c as u64 == 256
	}
}

/// The footprints of `dst` output pixels over `src` source pixels
/// (floor- or ceil-halved): exact overlaps, rounded to 1/256 with the
/// rounding error folded into the largest weight.
///
/// Empty if either length is zero.
pub fn taps(src: u32, dst: u32) -> Vec<Taps> {
	if src == 0 || dst == 0 {
		return Vec::new();
	}
	let (src, dst) = (u64::from(src), u64::from(dst));
	(0..dst)
		.map(|i| {
			// Output pixel `i` covers source `[i·src, (i+1)·src)` in units of
			// 1/dst source pixels; source pixel `j` is `[j·dst, (j+1)·dst)`.
			let (lo, hi) = (i * src, (i + 1) * src);
			let first = lo / dst;
			let mut weights = [0u32; 3];
			for (k, weight) in weights.iter_mut().enumerate() {
				let j = first + k as u64;
				let overlap = hi.min((j + 1) * dst).saturating_sub(lo.max(j * dst));
				*weight = u32::try_from((overlap * 256 + src / 2) / src).unwrap_or(256);
			}
			let sum: u32 = weights.iter().sum();
			let largest = (0..3).max_by_key(|&k| weights[k]).unwrap_or(0);
			weights[largest] = (weights[largest] + 256).saturating_sub(sum);
			Taps { first: first as usize, weights }
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn reference_next_mip<const N: usize>(
		src: &[[u8; N]],
		[w, h]: [u32; 2],
	) -> Option<([u32; 2], Vec<[u8; N]>)> {
		if w == 0 || h == 0 || (w == 1 && h == 1) {
			return None;
		}
		let (dw, dh) = ((w / 2).max(1), (h / 2).max(1));
		let mut dst = Vec::with_capacity(dw as usize * dh as usize);
		let xs = taps(w, dw);
		for y in taps(h, dh) {
			for x in &xs {
				let mut sum = [0u32; N];
				for (j, wy) in y.weights.into_iter().enumerate().filter(|&(_, w)| w != 0) {
					let row = (y.first + j) * w as usize + x.first;
					for (i, wx) in x.weights.into_iter().enumerate().filter(|&(_, w)| w != 0) {
						for (sum, byte) in sum.iter_mut().zip(src[row + i]) {
							*sum += wx * wy * u32::from(byte);
						}
					}
				}
				dst.push(sum.map(|value| ((value + 32768) >> 16) as u8));
			}
		}
		Some(([dw, dh], dst))
	}

	#[test]
	fn empty_axes_have_no_footprints() {
		assert!(taps(0, 1).is_empty());
		assert!(taps(1, 0).is_empty());
		let one = taps(1, 1);
		assert_eq!(one[0].first, 0);
		assert_eq!(one[0].weights, [256, 0, 0]);
	}

	#[test]
	fn next_mip_requires_a_complete_source_before_allocation() {
		assert_eq!(next_mip(&[[0; 4]; 15], [4, 4]), None);
		assert_eq!(next_mip(&[[0; 4]; 8], [3, 3]), None);
		assert_eq!(next_mip::<4>(&[], [u32::MAX, u32::MAX]), None);
		let src = [[4], [8], [12], [16], [255]];
		assert_eq!(next_mip(&src, [2, 2]), Some(([1, 1], vec![[10]])));
	}

	#[test]
	fn invalid_mip_bands_leave_the_destination_untouched() {
		for size in [[4, 4], [5, 5]] {
			let src = [[42]; 25];
			let mut dst = [[7]; 4];
			next_mip_rows(&src[..15], size, 0..2, None, None, &mut dst);
			next_mip_rows(&src, size, 0..2, None, None, &mut dst[..3]);
			next_mip_rows(&src, size, 1..3, None, None, &mut dst);
			next_mip_rows(&src, size, 0..usize::MAX, None, None, &mut dst);
			assert_eq!(dst, [[7]; 4]);
			next_mip_rows(&src, size, 1..2, None, None, &mut dst[2..]);
			assert_eq!(dst, [[7], [7], [42], [42]]);
		}
	}

	#[test]
	fn precomputed_footprints_must_cover_the_band_and_fit_the_source() {
		let src = [[42]; 25];
		let mut dst = [[7]; 4];
		let axis = taps(5, 2);
		let mut bad = axis.clone();
		bad[1].first = 4;
		let mut wrong_sum = axis.clone();
		wrong_sum[0].weights = [u32::MAX, 0, 0];
		for table in [&axis[..1], &bad, &wrong_sum] {
			next_mip_rows(&src, [5, 5], 0..2, Some(table), Some(&axis), &mut dst);
			next_mip_rows(&src, [5, 5], 0..2, Some(&axis), Some(table), &mut dst);
			assert_eq!(dst, [[7]; 4]);
		}
	}

	#[test]
	fn separable_next_mip_matches_2d_reference_for_even_and_odd_sizes() {
		for (w, h) in [
			(1, 1),
			(2, 2),
			(3, 3),
			(4, 3),
			(3, 4),
			(1, 7),
			(7, 1),
			(15, 13),
			(16, 9),
			(17, 16),
			(31, 29),
		] {
			let rgba: Vec<[u8; 4]> = (0..(w * h) as usize)
				.map(|i| {
					[
						((i * 37 + 11) % 256) as u8,
						((i * 73 + 29) % 256) as u8,
						((i * 131 + 53) % 256) as u8,
						((i * 19 + 200) % 256) as u8,
					]
				})
				.collect();
			assert_eq!(
				next_mip(&rgba, [w, h]),
				reference_next_mip(&rgba, [w, h]),
				"RGBA8 mismatch at {w}x{h}"
			);
			let a8: Vec<[u8; 1]> = (0..(w * h) as usize)
				.map(|i| [((i * 53 + 7) % 256) as u8])
				.collect();
			assert_eq!(
				next_mip(&a8, [w, h]),
				reference_next_mip(&a8, [w, h]),
				"A8 mismatch at {w}x{h}"
			);
		}
	}

	#[test]
	fn banded_next_mip_rows_matches_whole_next_mip() {
		for [w, h] in [[16, 14], [17, 15], [31, 29]] {
			let src: Vec<[u8; 4]> = (0..(w * h) as usize)
				.map(|i| [(i % 251) as u8, ((i * 7) % 251) as u8, ((i * 13) % 251) as u8, 255])
				.collect();
			let ([dw, dh], whole) = next_mip(&src, [w, h]).unwrap();
			let xs = (!w.is_multiple_of(2) && dw < w).then(|| taps(w, dw));
			let ys = (!w.is_multiple_of(2) || !h.is_multiple_of(2)).then(|| taps(h, dh));
			let mut banded = vec![[0u8; 4]; dw as usize * dh as usize];
			let band_rows = 3usize;
			for (idx, chunk) in banded.chunks_mut(band_rows * dw as usize).enumerate() {
				let start = idx * band_rows;
				let end = (start + band_rows).min(dh as usize);
				next_mip_rows(&src, [w, h], start..end, xs.as_deref(), ys.as_deref(), chunk);
			}
			assert_eq!(banded, whole, "banded mismatch at {w}x{h}");
		}
	}
}
