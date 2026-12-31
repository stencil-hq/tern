//! Shaders, layouts and pipelines: WGSL through naga's HLSL writer
//! ([`hlsl`](super::hlsl)) and FXC ([`fxc`](super::fxc)), or their output
//! from the program ([`shipped`](super::shipped)) or the shader cache
//! ([`cache`](super::cache)), and the fixed function state of a draw. A
//! pipeline's vertex and pixel stages compile at once, and a batch
//! ([`prefetch`]) compiles every stage it needs before building any of its
//! pipelines.

use std::{
	borrow::Cow,
	fmt,
	sync::{Arc, LazyLock},
};

use naga::{Module, ShaderStage, back::hlsl::Options};
use parking_lot::Mutex;
use stencil_hash::HashMap;
use stencil_thread::Qos;
use windows::{
	Win32::Graphics::{
		Direct3D::{
			D3D_PRIMITIVE_TOPOLOGY, D3D11_PRIMITIVE_TOPOLOGY_LINELIST,
			D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
		},
		Direct3D11::{
			D3D11_BLEND, D3D11_BLEND_DESC, D3D11_BLEND_DEST_ALPHA, D3D11_BLEND_DEST_COLOR,
			D3D11_BLEND_INV_DEST_ALPHA, D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_ALPHA,
			D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA,
			D3D11_BLEND_ZERO, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_ALWAYS,
			D3D11_COMPARISON_LESS, D3D11_CULL_BACK, D3D11_CULL_FRONT, D3D11_CULL_MODE,
			D3D11_CULL_NONE, D3D11_DEPTH_STENCIL_DESC, D3D11_DEPTH_STENCILOP_DESC,
			D3D11_DEPTH_WRITE_MASK_ALL, D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_FILL_SOLID,
			D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_INSTANCE_DATA, D3D11_INPUT_PER_VERTEX_DATA,
			D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_STENCIL_OP_KEEP,
			ID3D11BlendState, ID3D11ClassLinkage, ID3D11DepthStencilState, ID3D11InputLayout,
			ID3D11PixelShader, ID3D11RasterizerState, ID3D11VertexShader,
		},
		Dxgi::Common::{
			DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT,
			DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32_SINT, DXGI_FORMAT_R32G32B32_FLOAT,
			DXGI_FORMAT_R32G32B32A32_FLOAT,
		},
	},
	core::s,
};

use super::{
	Direct3D11,
	cache::{self, Compiled},
	device::Shared,
	fxc,
	hlsl::{self, Class, Hlsl, Registers},
	resources::label,
	shipped, translate,
};
use crate::gpu::{
	cache::Key,
	kept::{KeptWgsl, SourceId, effective},
	types::{
		Blend, Compare, Cull, Entry, EntryKind, Error, Factor, LayoutDesc, MAX_VERTEX_BUFFERS,
		PipelineDesc, Step, Topology, VertexFormat,
	},
};

/// The vertex slot of the buffer of 0, 1, 2, … read per vertex
/// (`vertex_index`); the next slot reads it per instance
/// (`instance_index`). Both follow the renderer's own slots.
pub(super) const IOTA_SLOT: u32 = MAX_VERTEX_BUFFERS as u32;

/// A WGSL module, translated as pipelines use it. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Shader(pub(super) Arc<ShaderInner>);

/// Cache key for a translated fragment stage.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FragmentKey {
	layout:    u64,
	entry:     String,
	constants: Vec<(String, u64)>,
}

/// A translated fragment stage, with naga's module of it whose interface
/// the vertex stage's translation reads.
#[derive(Debug)]
struct Fragment {
	module: Module,
	hlsl:   Hlsl,
}

/// Stages by their [`cache::key`], each read or compiled once.
type Stages = Mutex<HashMap<Key, fxc::Flight<Arc<Compiled>>>>;

/// Every stage by its [`cache::key`], shared by every pipeline and device
/// using it.
static COMPILED: LazyLock<Stages> = LazyLock::new(Mutex::default);

/// What a [`Shader`] holds.
pub(super) struct ShaderInner {
	pub label: String,
	/// Its WGSL, parsed once a stage is missing from the shader cache.
	wgsl:      KeptWgsl,
	/// Single-flight cache of translated fragment stages.
	fragments: Mutex<HashMap<FragmentKey, fxc::Flight<Arc<Fragment>>>>,
}

impl fmt::Debug for ShaderInner {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("ShaderInner")
			.field("label", &self.label)
			.finish_non_exhaustive()
	}
}

impl ShaderInner {
	/// Translates `desc`'s fragment stage, once per layout, entry point and
	/// constants across concurrent pipeline builds.
	fn fragment(&self, desc: &PipelineDesc<'_, Direct3D11>) -> Result<Arc<Fragment>, String> {
		let (layout, entry) = (&desc.layout.0, desc.fragment);
		let key = FragmentKey {
			layout:    layout.hash,
			entry:     entry.to_owned(),
			constants: effective(desc.constants)
				.into_iter()
				.map(|(name, bits)| (name.to_owned(), bits))
				.collect(),
		};
		fxc::single_flight(&self.fragments, key, || {
			let wgsl = self.wgsl.get().map_err(|e| e.to_string())?;
			let (module, hlsl) = translate::fragment(wgsl, entry, desc.constants, &layout.options)?;
			Ok(Arc::new(Fragment { module, hlsl }))
		})
	}

	/// The key of `desc`'s `kind` of stage.
	fn key(&self, desc: &PipelineDesc<'_, Direct3D11>, kind: ShaderStage) -> Key {
		let stage = match kind {
			ShaderStage::Vertex => (kind, desc.vertex, Some(desc.fragment)),
			_ => (kind, desc.fragment, None),
		};
		cache::key(self.wgsl.digest(), stage, desc.constants, desc.layout.0.hash, fxc::FLAGS)
	}

	/// `desc`'s `kind` of stage, whose [`Self::key`] is `key`: shipped, or
	/// from the shader cache, else translated and compiled. Concurrent
	/// requests for the same stage wait for one; a failure is not kept, so a
	/// later request tries again.
	fn stage(
		&self,
		desc: &PipelineDesc<'_, Direct3D11>,
		kind: ShaderStage,
		key: Key,
	) -> Result<Arc<Compiled>, String> {
		fxc::single_flight(&COMPILED, key, || {
			if let Some(compiled) = shipped::stage(key) {
				return Ok(Arc::new(compiled));
			}
			let file = self
				.wgsl
				.dir()
				.map(|dir| (cache::file(key, &fxc::IDENTITY), dir));
			if let Some(compiled) = file.and_then(|(file, dir)| cache::load(file, dir)) {
				return Ok(Arc::new(compiled));
			}
			let ps = self.fragment(desc)?;
			let vs;
			let hlsl = if kind == ShaderStage::Vertex {
				let wgsl = self.wgsl.get().map_err(|e| e.to_string())?;
				let feeds = (&ps.module, desc.fragment);
				vs = translate::vertex(wgsl, desc.vertex, feeds, &desc.layout.0.options)?;
				&vs
			} else {
				&ps.hlsl
			};
			let compiled = Compiled {
				code:           cache::Code::Made(fxc::compile(
					&hlsl.source,
					&hlsl.entry,
					hlsl::profile(kind),
				)?),
				vertex_index:   hlsl.vertex_index,
				instance_index: hlsl.instance_index,
			};
			if let Some((file, dir)) = file {
				cache::store(file, dir, &compiled);
			}
			Ok(Arc::new(compiled))
		})
	}
}

/// The bytecode of `entry` of the backend's own HLSL `source` for
/// `profile`, shipped, else compiled now. It has no index inputs.
pub(super) fn hlsl_stage(
	source: &str,
	entry: &str,
	profile: &str,
) -> Result<Arc<Compiled>, String> {
	let key = cache::hlsl_key(source, entry, profile, fxc::FLAGS);
	fxc::single_flight(&COMPILED, key, || {
		if let Some(compiled) = shipped::stage(key) {
			return Ok(Arc::new(compiled));
		}
		let code = cache::Code::Made(fxc::compile(source, entry, profile)?);
		Ok(Arc::new(Compiled { code, vertex_index: None, instance_index: None }))
	})
}

/// The sources of every shader since launch ([`made`]).
#[cfg(test)]
static SOURCES: Mutex<Vec<SourceId>> = Mutex::new(Vec::new());

/// The sources of every shader and every stage since launch, in the order of
/// their digests.
#[cfg(test)]
pub(super) fn made() -> (Vec<SourceId>, Vec<(Key, Arc<Compiled>)>) {
	let mut sources = SOURCES.lock().clone();
	sources.sort_unstable();
	sources.dedup();
	let mut stages: Vec<_> = COMPILED
		.lock()
		.iter()
		.filter_map(|(key, flight)| Some((*key, Arc::clone(flight.get()?.as_ref().ok()?))))
		.collect();
	stages.sort_unstable_by_key(|(key, _)| key.id());
	(sources, stages)
}

/// A module of `source`, parsed and validated, unless it is a shipped one or
/// the shader cache knows it valid.
pub(super) fn shader(label: &str, source: &str) -> Result<Shader, Error> {
	let dir = crate::gpu::cache::dir().map(Cow::Borrowed);
	let digest = SourceId::of(source);
	#[cfg(test)]
	SOURCES.lock().push(digest);
	let wgsl = if shipped::validated(digest) {
		KeptWgsl::valid(label, source, dir)
	} else {
		KeptWgsl::new(label, source, dir)?
	};
	Ok(Shader(Arc::new(ShaderInner { label: label.to_owned(), wgsl, fragments: Mutex::default() })))
}

/// The bindings of pipelines: their registers. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Layout(pub(super) Arc<LayoutInner>);

/// What a [`Layout`] holds.
#[derive(Debug)]
pub(super) struct LayoutInner {
	pub registers: Registers,
	/// A digest of `options`, all of them, as their `Debug` form tells them:
	/// part of its stages' cache keys.
	pub hash:      u64,
	/// naga's options for its pipelines' stages.
	pub options:   Options,
	/// Each group's entries.
	pub groups:    Vec<Vec<Entry>>,
}

/// The register file `kind` binds in.
const fn class(kind: EntryKind) -> Class {
	match kind {
		EntryKind::Uniform { .. } => Class::Constant,
		EntryKind::Storage | EntryKind::Texture { .. } => Class::Resource,
		EntryKind::Sampler => Class::Sampler,
	}
}

/// A layout of `desc`.
pub(super) fn layout(desc: &LayoutDesc<'_>) -> Result<Layout, Error> {
	let groups: Vec<Vec<Entry>> = desc.groups.iter().map(|group| group.to_vec()).collect();
	let classes: Vec<Vec<(u32, Class)>> = groups
		.iter()
		.map(|group| {
			group
				.iter()
				.map(|entry| (entry.binding, class(entry.kind)))
				.collect()
		})
		.collect();
	let registers = Registers::new(&classes)
		.map_err(|e| Error::Gpu(stencil_i18n::tr!("error.layout_2", detail = desc.label, e = e)))?;
	let options = registers.options();
	let hash = stencil_hash::stable_hash(format!("{options:?}").as_bytes());
	Ok(Layout(Arc::new(LayoutInner { registers, hash, options, groups })))
}

/// A render pipeline. Cloning shares it.
#[derive(Clone, Debug)]
pub struct Pipeline(pub(super) Arc<PipelineInner>);

/// What a [`Pipeline`] holds.
#[derive(Debug)]
pub(super) struct PipelineInner {
	pub vertex:         ID3D11VertexShader,
	pub pixel:          ID3D11PixelShader,
	/// `None` when the vertex stage has no inputs.
	pub input:          Option<ID3D11InputLayout>,
	pub topology:       D3D_PRIMITIVE_TOPOLOGY,
	pub rasterizer:     ID3D11RasterizerState,
	pub blend:          ID3D11BlendState,
	pub depth:          ID3D11DepthStencilState,
	pub layout:         Layout,
	/// Bytes per element of each vertex slot.
	pub strides:        [u32; MAX_VERTEX_BUFFERS],
	/// The vertex stage reads `vertex_index`.
	pub vertex_index:   bool,
	/// The vertex stage reads `instance_index`.
	pub instance_index: bool,
}

/// A stage, or what failed, while both stages of a pipeline compile.
type Slot = Option<Result<Arc<Compiled>, String>>;

/// The vertex and pixel stage of `desc`, shared by the pipelines of equal
/// shaders, layouts, entry points and override constants. When neither is
/// known yet they are made at once: the vertex stage on the caller, the
/// pixel stage on an idle Interactive thread.
fn stages(desc: &PipelineDesc<'_, Direct3D11>) -> Result<[(Key, Arc<Compiled>); 2], Error> {
	let shader = &desc.shader.0;
	let keys = [ShaderStage::Vertex, ShaderStage::Fragment].map(|kind| shader.key(desc, kind));
	let both_cold = {
		let compiled = COMPILED.lock();
		keys.iter().all(|key| {
			compiled
				.get(key)
				.is_none_or(|flight| flight.get().is_none())
		})
	};
	let (mut vs, mut ps): (Slot, Slot) = (None, None);
	let jobs = [(ShaderStage::Vertex, keys[0], &mut vs), (ShaderStage::Fragment, keys[1], &mut ps)];
	let compile = |(kind, key, slot): (ShaderStage, Key, &mut Slot)| {
		*slot = Some(shader.stage(desc, kind, key));
	};
	if both_cold {
		stencil_thread::fan_out(Qos::Interactive, jobs, compile);
	} else {
		jobs.into_iter().for_each(compile);
	}
	let made = |slot: Slot, entry: &str| {
		slot
			.expect("both stages compiled")
			.map_err(|e| Error::Gpu(format!("shader {} `{entry}`: {e}", shader.label)))
	};
	// The pixel stage's error comes first, as it did when it compiled first.
	let ps = made(ps, desc.fragment)?;
	Ok([(keys[0], made(vs, desc.vertex)?), (keys[1], ps)])
}

/// A device's shader objects of one kind, by the [`cache::key`] of their
/// stage. Pipelines that differ only in fixed-function state share them: WARP
/// compiles a shader's bytecode again for each object made of it.
pub(super) type Objects<T> = Mutex<HashMap<Key, Arc<Mutex<Option<T>>>>>;

/// The object of `key` in `objects`, which `make` makes once; concurrent
/// requests for it wait for one. A failure is not kept.
fn object<T: Clone>(
	objects: &Objects<T>,
	key: Key,
	make: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
	let slot = Arc::clone(objects.lock().entry(key).or_default());
	let mut slot = slot.lock();
	if let Some(object) = &*slot {
		return Ok(object.clone());
	}
	Ok(slot.insert(make()?).clone())
}

/// Compiles both stages of `desc` at once ahead of its build, so a batch's
/// compiles all run before any of its pipelines waits on one. Errors are
/// left for [`pipeline`] to report: a failed compile is not kept, so it
/// compiles again there.
pub(super) fn prefetch(desc: &PipelineDesc<'_, Direct3D11>) {
	let _ = stages(desc);
}

/// The format of a vertex attribute.
const fn vertex_format(format: VertexFormat) -> DXGI_FORMAT {
	match format {
		VertexFormat::F32 => DXGI_FORMAT_R32_FLOAT,
		VertexFormat::F32x2 => DXGI_FORMAT_R32G32_FLOAT,
		VertexFormat::F32x3 => DXGI_FORMAT_R32G32B32_FLOAT,
		VertexFormat::F32x4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
		VertexFormat::Unorm8x4 => DXGI_FORMAT_R8G8B8A8_UNORM,
		VertexFormat::U32 => DXGI_FORMAT_R32_UINT,
		VertexFormat::I32x2 => DXGI_FORMAT_R32G32_SINT,
	}
}

/// The input elements of `desc`'s vertex slots, then the index inputs
/// `vs` reads from the buffer of 0, 1, 2, … ([`IOTA_SLOT`]).
fn input_elements(
	desc: &PipelineDesc<'_, Direct3D11>,
	vs: &Compiled,
) -> Vec<D3D11_INPUT_ELEMENT_DESC> {
	let element = |location, format, slot, instance: bool, offset| D3D11_INPUT_ELEMENT_DESC {
		// naga's semantic for `@location(n)` vertex inputs: `LOC<n>`.
		SemanticName:         s!("LOC"),
		SemanticIndex:        location,
		Format:               format,
		InputSlot:            slot,
		AlignedByteOffset:    offset,
		InputSlotClass:       if instance {
			D3D11_INPUT_PER_INSTANCE_DATA
		} else {
			D3D11_INPUT_PER_VERTEX_DATA
		},
		InstanceDataStepRate: u32::from(instance),
	};
	let mut elements = Vec::new();
	for (slot, buffer) in desc.buffers.iter().enumerate() {
		for attribute in buffer.attributes {
			elements.push(element(
				attribute.location,
				vertex_format(attribute.format),
				slot as u32,
				buffer.step == Step::Instance,
				attribute.offset,
			));
		}
	}
	if let Some(location) = vs.vertex_index {
		elements.push(element(location, DXGI_FORMAT_R32_UINT, IOTA_SLOT, false, 0));
	}
	if let Some(location) = vs.instance_index {
		elements.push(element(location, DXGI_FORMAT_R32_UINT, IOTA_SLOT + 1, true, 0));
	}
	elements
}

/// The factor of `factor` for the color channels, or for alpha, which
/// Direct3D reads `*_ALPHA` factors for.
const fn factor(factor: Factor, alpha: bool) -> D3D11_BLEND {
	match factor {
		Factor::Zero => D3D11_BLEND_ZERO,
		Factor::One => D3D11_BLEND_ONE,
		Factor::SrcAlpha => D3D11_BLEND_SRC_ALPHA,
		Factor::OneMinusSrcAlpha => D3D11_BLEND_INV_SRC_ALPHA,
		Factor::OneMinusSrc if alpha => D3D11_BLEND_INV_SRC_ALPHA,
		Factor::OneMinusSrc => D3D11_BLEND_INV_SRC_COLOR,
		Factor::Dst if alpha => D3D11_BLEND_DEST_ALPHA,
		Factor::Dst => D3D11_BLEND_DEST_COLOR,
		Factor::OneMinusDst if alpha => D3D11_BLEND_INV_DEST_ALPHA,
		Factor::OneMinusDst => D3D11_BLEND_INV_DEST_COLOR,
		Factor::OneMinusDstAlpha => D3D11_BLEND_INV_DEST_ALPHA,
	}
}

/// The blend state of `blend` (`None`: replace) for the one color target.
fn blend_desc(blend: Option<Blend>, alpha_to_coverage: bool) -> D3D11_BLEND_DESC {
	let mut desc = D3D11_BLEND_DESC {
		AlphaToCoverageEnable:  alpha_to_coverage.into(),
		IndependentBlendEnable: false.into(),
		RenderTarget:           [D3D11_RENDER_TARGET_BLEND_DESC::default(); 8],
	};
	let enable = blend.is_some();
	let blend = blend.unwrap_or(Blend::both([Factor::One, Factor::Zero]));
	desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
		BlendEnable:           enable.into(),
		SrcBlend:              factor(blend.color[0], false),
		DestBlend:             factor(blend.color[1], false),
		BlendOp:               D3D11_BLEND_OP_ADD,
		SrcBlendAlpha:         factor(blend.alpha[0], true),
		DestBlendAlpha:        factor(blend.alpha[1], true),
		BlendOpAlpha:          D3D11_BLEND_OP_ADD,
		RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
	};
	desc
}

/// The culling of `cull`.
const fn cull_mode(cull: Cull) -> D3D11_CULL_MODE {
	match cull {
		Cull::None => D3D11_CULL_NONE,
		Cull::Front => D3D11_CULL_FRONT,
		Cull::Back => D3D11_CULL_BACK,
	}
}

/// The topology of `topology`.
const fn topology(topology: Topology) -> D3D_PRIMITIVE_TOPOLOGY {
	match topology {
		Topology::Triangles => D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
		Topology::TriangleStrip => D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
		Topology::Lines => D3D11_PRIMITIVE_TOPOLOGY_LINELIST,
	}
}

/// The fixed-function states of `desc`: rasterizer (counterclockwise front
/// faces, scissored, depth clipped), blend and depth.
fn states(
	shared: &Shared,
	desc: &PipelineDesc<'_, Direct3D11>,
) -> Result<(ID3D11RasterizerState, ID3D11BlendState, ID3D11DepthStencilState), Error> {
	let what = format!("pipeline {}", desc.label);
	let rasterizer_desc = D3D11_RASTERIZER_DESC {
		FillMode:              D3D11_FILL_SOLID,
		CullMode:              cull_mode(desc.cull),
		FrontCounterClockwise: true.into(),
		DepthBias:             0,
		DepthBiasClamp:        0.0,
		SlopeScaledDepthBias:  0.0,
		DepthClipEnable:       true.into(),
		ScissorEnable:         true.into(),
		MultisampleEnable:     (desc.samples > 1).into(),
		AntialiasedLineEnable: false.into(),
	};
	let keep = D3D11_DEPTH_STENCILOP_DESC {
		StencilFailOp:      D3D11_STENCIL_OP_KEEP,
		StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
		StencilPassOp:      D3D11_STENCIL_OP_KEEP,
		StencilFunc:        D3D11_COMPARISON_ALWAYS,
	};
	let depth_desc = D3D11_DEPTH_STENCIL_DESC {
		DepthEnable:      desc.depth.is_some().into(),
		DepthWriteMask:   if desc.depth.is_some_and(|depth| depth.write) {
			D3D11_DEPTH_WRITE_MASK_ALL
		} else {
			D3D11_DEPTH_WRITE_MASK_ZERO
		},
		DepthFunc:        match desc.depth {
			Some(depth) if depth.compare == Compare::Less => D3D11_COMPARISON_LESS,
			_ => D3D11_COMPARISON_ALWAYS,
		},
		StencilEnable:    false.into(),
		StencilReadMask:  0xff,
		StencilWriteMask: 0xff,
		FrontFace:        keep,
		BackFace:         keep,
	};
	let blend_desc = blend_desc(desc.blend, desc.alpha_to_coverage);
	let (mut rasterizer, mut blend, mut depth) = (None, None, None);
	// SAFETY: complete descriptions and valid out slots; the runtime hands
	// out one object per distinct description.
	let made = unsafe {
		shared
			.device
			.CreateRasterizerState(&rasterizer_desc, Some(&mut rasterizer))
			.and_then(|()| {
				shared
					.device
					.CreateBlendState(&blend_desc, Some(&mut blend))
			})
			.and_then(|()| {
				shared
					.device
					.CreateDepthStencilState(&depth_desc, Some(&mut depth))
			})
	};
	made.map_err(|e| shared.error(&what, &e))?;
	match (rasterizer, blend, depth) {
		(Some(rasterizer), Some(blend), Some(depth)) => Ok((rasterizer, blend, depth)),
		_ => Err(Error::Gpu(stencil_i18n::tr!("error.the_driver_made_no_state", what = what))),
	}
}

/// A pipeline of `desc`, compiled before it returns.
pub(super) fn pipeline(
	shared: &Shared,
	desc: &PipelineDesc<'_, Direct3D11>,
) -> Result<Pipeline, Error> {
	shared.live()?;
	let what = format!("pipeline {}", desc.label);
	let [(vs_key, vs), (ps_key, ps)] = stages(desc)?;
	let no_shader =
		|| Error::Gpu(stencil_i18n::tr!("error.the_driver_made_no_shader", what = &what));
	let vertex = object(&shared.vertex_shaders, vs_key, || {
		let mut vertex = None;
		// SAFETY: FXC's bytecode for the vertex stage; no class linkage.
		let made = unsafe {
			shared
				.device
				.CreateVertexShader(&vs.code, None::<&ID3D11ClassLinkage>, Some(&mut vertex))
		};
		made.map_err(|e| shared.error(&what, &e))?;
		let vertex = vertex.ok_or_else(no_shader)?;
		label(&vertex, desc.label);
		Ok(vertex)
	})?;
	let pixel = object(&shared.pixel_shaders, ps_key, || {
		let mut pixel = None;
		// SAFETY: FXC's bytecode for the pixel stage; no class linkage.
		let made = unsafe {
			shared
				.device
				.CreatePixelShader(&ps.code, None::<&ID3D11ClassLinkage>, Some(&mut pixel))
		};
		made.map_err(|e| shared.error(&what, &e))?;
		let pixel = pixel.ok_or_else(no_shader)?;
		label(&pixel, desc.label);
		Ok(pixel)
	})?;
	let mut input = None;
	let elements = input_elements(desc, &vs);
	let input = if elements.is_empty() {
		None
	} else {
		// SAFETY: the elements' semantic names are static strings; the
		// bytecode is the vertex stage's, whose signature they match.
		let result = unsafe {
			shared
				.device
				.CreateInputLayout(&elements, &vs.code, Some(&mut input))
		};
		Some(shared.made(&what, result, input)?)
	};
	let (rasterizer, blend, depth) = states(shared, desc)?;
	let mut strides = [0; MAX_VERTEX_BUFFERS];
	for (stride, buffer) in strides.iter_mut().zip(desc.buffers) {
		*stride = buffer.stride;
	}
	Ok(Pipeline(Arc::new(PipelineInner {
		vertex,
		pixel,
		input,
		topology: topology(desc.topology),
		rasterizer,
		blend,
		depth,
		layout: desc.layout.clone(),
		strides,
		vertex_index: vs.vertex_index.is_some(),
		instance_index: vs.instance_index.is_some(),
	})))
}

#[cfg(test)]
mod tests {
	use std::sync::{Arc, OnceLock};

	use naga::ShaderStage;
	use windows::core::Interface as _;

	use super::{COMPILED, Compiled, blend_desc, cache, factor};
	use crate::gpu::{
		Adapter, Device, InstanceDesc, Layout, Pipeline, Shader,
		d3d11::Direct3D11,
		types::{Blend, Cull, Factor, Format, LayoutDesc, PipelineDesc, Topology},
	};

	fn device() -> Device<Direct3D11> {
		pollster::block_on(async {
			for adapter in Adapter::<Direct3D11>::list(InstanceDesc::default()).await {
				if let Ok(device) = adapter.open().await {
					return device;
				}
			}
			panic!("no Direct3D 11 device");
		})
	}

	/// A shader of its own for each test (`name` is in its entry points), so
	/// no other pipeline has its stages, and an empty layout.
	fn module(device: &Device<Direct3D11>, name: &str) -> (Shader<Direct3D11>, Layout<Direct3D11>) {
		let shader = device.shader(
			name,
			&format!(
				"@vertex fn {name}_vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{
					return vec4f(f32(i), 0.0, 0.0, 1.0);
				}}
				@fragment fn {name}_fs() -> @location(0) vec4f {{ return vec4f(0.25); }}"
			),
		);
		(shader, device.layout(&LayoutDesc { label: name, groups: &[] }))
	}

	/// The pipeline of [`module`]'s entry points that blends with `blend`.
	fn build(
		device: &Device<Direct3D11>,
		name: &str,
		(shader, layout): &(Shader<Direct3D11>, Layout<Direct3D11>),
		blend: Option<Blend>,
	) -> Pipeline<Direct3D11> {
		device.pipeline(&crate::gpu::PipelineDesc {
			label: name,
			layout,
			shader,
			vertex: &format!("{name}_vs"),
			fragment: &format!("{name}_fs"),
			constants: &[],
			buffers: &[],
			topology: Topology::Triangles,
			cull: Cull::None,
			format: Format::Rgba8,
			blend,
			depth: None,
			samples: 1,
			alpha_to_coverage: false,
		})
	}

	#[test]
	fn pipelines_differing_in_blending_share_their_shader_objects() {
		let device = device();
		let module = module(&device, "shared");
		let replace = build(&device, "shared", &module, None);
		let over = build(&device, "shared", &module, Some(Blend::OVER));
		let (replace, over) = (replace.raw.expect("built"), over.raw.expect("built"));
		assert_eq!(replace.0.vertex.as_raw(), over.0.vertex.as_raw());
		assert_eq!(replace.0.pixel.as_raw(), over.0.pixel.as_raw());
	}

	/// Stages come from files as well as from FXC; whatever the driver does
	/// not take makes the pipeline void as it is built, on WARP too, and is
	/// not kept among the device's shader objects.
	#[test]
	fn a_pipeline_of_a_shader_the_driver_rejects_is_void() {
		let device = device();
		let module = module(&device, "rejected");
		// The key of the stage whose bytecode is replaced, without building it.
		let pixel = {
			let (shader, layout) = &module;
			let desc = PipelineDesc::<Direct3D11> {
				label:             "rejected",
				layout:            layout.raw.as_ref().expect("a layout"),
				shader:            shader.raw.as_ref().expect("a shader"),
				vertex:            "rejected_vs",
				fragment:          "rejected_fs",
				constants:         &[],
				buffers:           &[],
				topology:          Topology::Triangles,
				cull:              Cull::None,
				format:            Format::Rgba8,
				blend:             None,
				depth:             None,
				samples:           1,
				alpha_to_coverage: false,
			};
			desc.shader.0.key(&desc, ShaderStage::Fragment)
		};
		let garbage = Compiled {
			code:           cache::Code::from(b"not DXBC".to_vec()),
			vertex_index:   None,
			instance_index: None,
		};
		COMPILED
			.lock()
			.insert(pixel, Arc::new(OnceLock::from(Ok(Arc::new(garbage)))));
		assert!(build(&device, "rejected", &module, None).is_void());
		COMPILED.lock().remove(&pixel);
		assert!(!build(&device, "rejected", &module, None).is_void());
	}

	#[test]
	fn destination_factors_read_alpha_for_the_alpha_channel() {
		assert_eq!(factor(Factor::Dst, false).0, 9); // D3D11_BLEND_DEST_COLOR
		assert_eq!(factor(Factor::Dst, true).0, 7); // D3D11_BLEND_DEST_ALPHA
		assert_eq!(factor(Factor::OneMinusDst, true).0, 8); // D3D11_BLEND_INV_DEST_ALPHA
		let over = blend_desc(Some(Blend::OVER), false).RenderTarget[0];
		assert_eq!((over.SrcBlend.0, over.DestBlend.0), (2, 6)); // ONE, INV_SRC_ALPHA
		// No blending replaces: one times the source, zero times the target.
		let replace = blend_desc(None, false).RenderTarget[0];
		assert_eq!((replace.SrcBlend.0, replace.DestBlend.0), (2, 1));
	}
}
