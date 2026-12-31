//! The contract's formats and states as OpenGL enums.

use super::super::types::{
	Address, Compare, Cull, Factor, Filter, Format, TextureDesc, Topology, Uses, VertexFormat,
};

/// How a texture is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// A `GL_TEXTURE_2D`.
	Plain,
	/// A `GL_TEXTURE_2D_ARRAY`.
	Array,
	/// A renderbuffer: multisampled or transient attachments, which no
	/// shader samples. Drivers of tile-based GPUs may give them no memory.
	Renderbuffer,
}

impl Kind {
	/// How a texture of `desc` is stored.
	#[must_use]
	pub const fn of(desc: &TextureDesc<'_>) -> Self {
		let sampled = desc.uses.contains(Uses::SAMPLED);
		let copied = desc.uses.contains(Uses::COPY_SRC) || desc.uses.contains(Uses::COPY_DST);
		if desc.samples > 1 || desc.uses.contains(Uses::TRANSIENT) || (!sampled && !copied) {
			Self::Renderbuffer
		} else if desc.layers.is_some() {
			Self::Array
		} else {
			Self::Plain
		}
	}

	/// The texture target it binds to; `GL_RENDERBUFFER` for renderbuffers.
	#[must_use]
	pub const fn target(self) -> u32 {
		match self {
			Self::Plain => glow::TEXTURE_2D,
			Self::Array => glow::TEXTURE_2D_ARRAY,
			Self::Renderbuffer => glow::RENDERBUFFER,
		}
	}
}

/// A format's sized internal format, and the format and type its texels
/// travel in between memory and the GL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Texels {
	/// The sized internal format.
	pub internal: u32,
	/// The pixel transfer format.
	pub format:   u32,
	/// The pixel transfer type.
	pub ty:       u32,
	/// Red and blue trade places between memory and the GL: `Bgra8` stored
	/// as RGBA where the GL takes no `GL_BGRA` (OpenGL ES).
	pub swap:     bool,
}

impl Texels {
	/// How `format` is stored and transferred; `es` contexts take no
	/// `GL_BGRA` texels. A `Bgra8` texture holds red, green, blue and alpha
	/// as any other: only its bytes in memory are in another order.
	#[must_use]
	pub const fn of(format: Format, es: bool) -> Self {
		let (internal, format_, ty, swap) = match format {
			Format::Rgba8 => (glow::RGBA8, glow::RGBA, glow::UNSIGNED_BYTE, false),
			Format::Bgra8 if es => (glow::RGBA8, glow::RGBA, glow::UNSIGNED_BYTE, true),
			Format::Bgra8 => (glow::RGBA8, glow::BGRA, glow::UNSIGNED_BYTE, false),
			Format::R8 => (glow::R8, glow::RED, glow::UNSIGNED_BYTE, false),
			Format::Rgba32F => (glow::RGBA32F, glow::RGBA, glow::FLOAT, false),
			Format::Depth32F => (glow::DEPTH_COMPONENT32F, glow::DEPTH_COMPONENT, glow::FLOAT, false),
		};
		Self { internal, format: format_, ty, swap }
	}
}

/// Swaps the first and third byte of every 4-byte texel of `texels`: BGRA
/// to RGBA and back.
pub fn swap_red_blue(texels: &mut [u8]) {
	for texel in texels.as_chunks_mut::<4>().0 {
		texel.swap(0, 2);
	}
}

/// Packs `height` rows of `row` bytes (each `stride` bytes apart in
/// `texels`) into tight rows, swapping red and blue when requested.
#[must_use]
pub fn pack_texels(texels: &[u8], row: usize, height: usize, stride: usize, swap: bool) -> Vec<u8> {
	let len = row * height;
	let mut tight = if stride == row {
		texels[..len].to_vec()
	} else {
		let mut tight = Vec::with_capacity(len);
		for y in 0..height {
			tight.extend_from_slice(&texels[y * stride..y * stride + row]);
		}
		tight
	};
	if swap {
		// Bulk-copy each row first so the in-place swizzle can vectorize
		// without a Vec capacity check and length update on every texel.
		swap_red_blue(&mut tight);
	}
	tight
}

/// A blend factor.
#[must_use]
pub const fn factor(factor: Factor) -> u32 {
	match factor {
		Factor::Zero => glow::ZERO,
		Factor::One => glow::ONE,
		Factor::SrcAlpha => glow::SRC_ALPHA,
		Factor::OneMinusSrcAlpha => glow::ONE_MINUS_SRC_ALPHA,
		Factor::Dst => glow::DST_COLOR,
		Factor::OneMinusDst => glow::ONE_MINUS_DST_COLOR,
		Factor::OneMinusSrc => glow::ONE_MINUS_SRC_COLOR,
		#[cfg(windows)]
		Factor::OneMinusSrc1 => glow::ONE_MINUS_SRC1_COLOR,
		Factor::OneMinusDstAlpha => glow::ONE_MINUS_DST_ALPHA,
	}
}

/// A primitive mode.
#[must_use]
pub const fn topology(topology: Topology) -> u32 {
	match topology {
		Topology::Triangles => glow::TRIANGLES,
		Topology::TriangleStrip => glow::TRIANGLE_STRIP,
		Topology::Lines => glow::LINES,
	}
}

/// The faces culled; `None` culls none.
#[must_use]
pub const fn cull(cull: Cull) -> Option<u32> {
	match cull {
		Cull::None => None,
		Cull::Front => Some(glow::FRONT),
		Cull::Back => Some(glow::BACK),
	}
}

/// A depth function.
#[must_use]
pub const fn compare(compare: Compare) -> u32 {
	match compare {
		Compare::Less => glow::LESS,
		Compare::Always => glow::ALWAYS,
	}
}

/// A wrap mode.
#[must_use]
pub const fn address(address: Address) -> i32 {
	(match address {
		Address::Clamp => glow::CLAMP_TO_EDGE,
		Address::Repeat => glow::REPEAT,
		Address::Mirror => glow::MIRRORED_REPEAT,
	}) as i32
}

/// The minification filter of `filter` between texels and `mips` between
/// levels.
#[must_use]
pub const fn min_filter(filter: Filter, mips: Filter) -> i32 {
	(match (filter, mips) {
		(Filter::Nearest, Filter::Nearest) => glow::NEAREST_MIPMAP_NEAREST,
		(Filter::Nearest, Filter::Linear) => glow::NEAREST_MIPMAP_LINEAR,
		(Filter::Linear, Filter::Nearest) => glow::LINEAR_MIPMAP_NEAREST,
		(Filter::Linear, Filter::Linear) => glow::LINEAR_MIPMAP_LINEAR,
	}) as i32
}

/// The magnification filter of `filter`.
#[must_use]
pub const fn mag_filter(filter: Filter) -> i32 {
	(match filter {
		Filter::Nearest => glow::NEAREST,
		Filter::Linear => glow::LINEAR,
	}) as i32
}

/// A vertex attribute's components, their type, whether they are
/// normalized and whether the shader reads integers.
#[must_use]
pub const fn attribute(format: VertexFormat) -> (i32, u32, bool, bool) {
	match format {
		VertexFormat::F32 => (1, glow::FLOAT, false, false),
		VertexFormat::F32x2 => (2, glow::FLOAT, false, false),
		VertexFormat::F32x3 => (3, glow::FLOAT, false, false),
		VertexFormat::F32x4 => (4, glow::FLOAT, false, false),
		VertexFormat::Unorm8x4 => (4, glow::UNSIGNED_BYTE, true, false),
		VertexFormat::U32 => (1, glow::UNSIGNED_INT, false, true),
		VertexFormat::I32x2 => (2, glow::INT, false, true),
	}
}

#[cfg(test)]
mod tests {
	use super::{Format, Kind, Texels, TextureDesc, Uses, pack_texels, swap_red_blue};

	#[test]
	fn only_sampled_or_copied_single_sample_textures_are_textures() {
		let desc = |uses, samples, layers| TextureDesc {
			samples,
			layers,
			..TextureDesc::new("t", Format::Rgba8, [4, 4], uses)
		};
		assert_eq!(Kind::of(&desc(Uses::TARGET | Uses::SAMPLED, 1, None)), Kind::Plain);
		assert_eq!(Kind::of(&desc(Uses::SAMPLED | Uses::COPY_DST, 1, Some(1))), Kind::Array);
		assert_eq!(Kind::of(&desc(Uses::TARGET, 1, None)), Kind::Renderbuffer);
		assert_eq!(Kind::of(&desc(Uses::TARGET | Uses::COPY_SRC, 1, None)), Kind::Plain);
		assert_eq!(Kind::of(&desc(Uses::TARGET | Uses::TRANSIENT, 4, None)), Kind::Renderbuffer);
		assert_eq!(Kind::of(&desc(Uses::TARGET, 4, None)), Kind::Renderbuffer);
	}

	#[test]
	fn bgra_texels_are_rgba_in_the_gl() {
		assert!(Texels::of(Format::Bgra8, true).swap);
		assert_eq!(Texels::of(Format::Bgra8, false).format, glow::BGRA);
		assert_eq!(Texels::of(Format::Bgra8, false).internal, glow::RGBA8);
		let mut texels = [1, 2, 3, 4, 5, 6, 7, 8];
		swap_red_blue(&mut texels);
		assert_eq!(texels, [3, 2, 1, 4, 7, 6, 5, 8]);
	}

	#[test]
	fn pack_texels_removes_row_padding_and_swizzles_bgra() {
		// Two rows of 2 BGRA texels (8 bytes per row), 12-byte stride.
		let src = [
			1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, // row 0 + padding
			9, 10, 11, 12, 13, 14, 15, 16, 88, 88, 88, 88, // row 1 + padding
		];
		assert_eq!(pack_texels(&src, 8, 2, 12, false), [
			1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16
		]);
		assert_eq!(pack_texels(&src, 8, 2, 12, true), [
			3, 2, 1, 4, 7, 6, 5, 8, 11, 10, 9, 12, 15, 14, 13, 16
		]);
		// Tight rows without swap copy in one slice; with swap still swizzles.
		let tight = [1, 2, 3, 4, 5, 6, 7, 8];
		assert_eq!(pack_texels(&tight, 8, 1, 8, false), [1, 2, 3, 4, 5, 6, 7, 8]);
		assert_eq!(pack_texels(&tight, 8, 1, 8, true), [3, 2, 1, 4, 7, 6, 5, 8]);
	}
}
