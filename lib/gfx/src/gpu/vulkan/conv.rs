//! The contract's values as Vulkan's.

use ash::vk;

use crate::gpu::{
	Address, Compare, Cull, EntryKind, Factor, Filter, Format, Stages, Step, Topology, VertexFormat,
};

/// The Vulkan format of `format`; `depth` is the depth format the device
/// renders [`Format::Depth32F`] with.
pub const fn format(format: Format, depth: vk::Format) -> vk::Format {
	match format {
		Format::Rgba8 => vk::Format::R8G8B8A8_UNORM,
		Format::Bgra8 => vk::Format::B8G8R8A8_UNORM,
		Format::R8 => vk::Format::R8_UNORM,
		Format::Rgba32F => vk::Format::R32G32B32A32_SFLOAT,
		Format::Depth32F => depth,
	}
}

/// The contract format of a swapchain format, for the 8-bit ones it offers.
pub const fn surface_format(format: vk::Format) -> Option<Format> {
	match format {
		vk::Format::B8G8R8A8_UNORM => Some(Format::Bgra8),
		vk::Format::R8G8B8A8_UNORM => Some(Format::Rgba8),
		_ => None,
	}
}

/// The sample count flag of `samples`.
pub const fn samples(samples: u32) -> vk::SampleCountFlags {
	match samples {
		2 => vk::SampleCountFlags::TYPE_2,
		4 => vk::SampleCountFlags::TYPE_4,
		8 => vk::SampleCountFlags::TYPE_8,
		16 => vk::SampleCountFlags::TYPE_16,
		_ => vk::SampleCountFlags::TYPE_1,
	}
}

/// The contract's sample-count bits (bit `n` for `n` samples, of 2, 4 and 8)
/// of Vulkan's sample count flags.
pub const fn sample_bits(flags: vk::SampleCountFlags) -> u32 {
	let mut bits = 1 << 1;
	if flags.contains(vk::SampleCountFlags::TYPE_2) {
		bits |= 1 << 2;
	}
	if flags.contains(vk::SampleCountFlags::TYPE_4) {
		bits |= 1 << 4;
	}
	if flags.contains(vk::SampleCountFlags::TYPE_8) {
		bits |= 1 << 8;
	}
	bits
}

/// The shader stages of `stages`.
pub const fn stages(stages: Stages) -> vk::ShaderStageFlags {
	match stages {
		Stages::Vertex => vk::ShaderStageFlags::VERTEX,
		Stages::Fragment => vk::ShaderStageFlags::FRAGMENT,
		Stages::Both => vk::ShaderStageFlags::ALL_GRAPHICS,
	}
}

/// The descriptor type of an entry of `kind`, bound with a dynamic offset
/// when `dynamic`.
pub const fn descriptor(kind: EntryKind, dynamic: bool) -> vk::DescriptorType {
	match kind {
		EntryKind::Uniform { .. } if dynamic => vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC,
		EntryKind::Uniform { .. } => vk::DescriptorType::UNIFORM_BUFFER,
		EntryKind::Storage if dynamic => vk::DescriptorType::STORAGE_BUFFER_DYNAMIC,
		EntryKind::Storage => vk::DescriptorType::STORAGE_BUFFER,
		EntryKind::Texture { .. } => vk::DescriptorType::SAMPLED_IMAGE,
		EntryKind::Sampler => vk::DescriptorType::SAMPLER,
	}
}

/// The address mode of `address`.
pub const fn address(address: Address) -> vk::SamplerAddressMode {
	match address {
		Address::Clamp => vk::SamplerAddressMode::CLAMP_TO_EDGE,
		Address::Repeat => vk::SamplerAddressMode::REPEAT,
		Address::Mirror => vk::SamplerAddressMode::MIRRORED_REPEAT,
	}
}

/// The texel filter of `filter`.
pub const fn filter(filter: Filter) -> vk::Filter {
	match filter {
		Filter::Nearest => vk::Filter::NEAREST,
		Filter::Linear => vk::Filter::LINEAR,
	}
}

/// The mip filter of `filter`.
pub const fn mip_filter(filter: Filter) -> vk::SamplerMipmapMode {
	match filter {
		Filter::Nearest => vk::SamplerMipmapMode::NEAREST,
		Filter::Linear => vk::SamplerMipmapMode::LINEAR,
	}
}

/// The vertex attribute format of `format`.
pub const fn vertex_format(format: VertexFormat) -> vk::Format {
	match format {
		VertexFormat::F32 => vk::Format::R32_SFLOAT,
		VertexFormat::F32x2 => vk::Format::R32G32_SFLOAT,
		VertexFormat::F32x3 => vk::Format::R32G32B32_SFLOAT,
		VertexFormat::F32x4 => vk::Format::R32G32B32A32_SFLOAT,
		VertexFormat::Unorm8x4 => vk::Format::R8G8B8A8_UNORM,
		VertexFormat::U32 => vk::Format::R32_UINT,
		VertexFormat::I32x2 => vk::Format::R32G32_SINT,
	}
}

/// The input rate of `step`.
pub const fn step(step: Step) -> vk::VertexInputRate {
	match step {
		Step::Vertex => vk::VertexInputRate::VERTEX,
		Step::Instance => vk::VertexInputRate::INSTANCE,
	}
}

/// The primitive topology of `topology`.
pub const fn topology(topology: Topology) -> vk::PrimitiveTopology {
	match topology {
		Topology::Triangles => vk::PrimitiveTopology::TRIANGLE_LIST,
		Topology::TriangleStrip => vk::PrimitiveTopology::TRIANGLE_STRIP,
		Topology::Lines => vk::PrimitiveTopology::LINE_LIST,
	}
}

/// The cull mode of `cull`.
pub const fn cull(cull: Cull) -> vk::CullModeFlags {
	match cull {
		Cull::None => vk::CullModeFlags::NONE,
		Cull::Front => vk::CullModeFlags::FRONT,
		Cull::Back => vk::CullModeFlags::BACK,
	}
}

/// The blend factor of `factor`, for color and alpha alike (`DST_COLOR`
/// reads the destination's alpha in the alpha equation, as WebGPU's `dst`).
pub const fn factor(factor: Factor) -> vk::BlendFactor {
	match factor {
		Factor::Zero => vk::BlendFactor::ZERO,
		Factor::One => vk::BlendFactor::ONE,
		Factor::SrcAlpha => vk::BlendFactor::SRC_ALPHA,
		Factor::OneMinusSrcAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
		Factor::Dst => vk::BlendFactor::DST_COLOR,
		Factor::OneMinusDst => vk::BlendFactor::ONE_MINUS_DST_COLOR,
		Factor::OneMinusSrc => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
		#[cfg(windows)]
		Factor::OneMinusSrc1 => vk::BlendFactor::ONE_MINUS_SRC1_COLOR,
		Factor::OneMinusDstAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
	}
}

/// The depth test of `compare`.
pub const fn compare(compare: Compare) -> vk::CompareOp {
	match compare {
		Compare::Less => vk::CompareOp::LESS,
		Compare::Always => vk::CompareOp::ALWAYS,
	}
}

/// Which aspect of an image of `format` its views show.
pub const fn aspect(format: vk::Format) -> vk::ImageAspectFlags {
	match format {
		vk::Format::D32_SFLOAT | vk::Format::X8_D24_UNORM_PACK32 | vk::Format::D16_UNORM => {
			vk::ImageAspectFlags::DEPTH
		},
		_ => vk::ImageAspectFlags::COLOR,
	}
}
