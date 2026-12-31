//! Every entry point of every shader module the renderer and its crates
//! build translates to the HLSL the Direct3D 11 backend hands FXC: shader
//! model 5.0, registers from the layout of the module's bindings, samplers
//! out of naga's sampler heap and `vertex_index` / `instance_index` as
//! vertex inputs (`src/gpu/d3d11/hlsl.rs`, included as it is). On Windows
//! every translation is also compiled with the system FXC.

use naga::{
	AddressSpace, Module, ShaderStage, TypeInner,
	back::pipeline_constants,
	front::wgsl,
	valid::{Capabilities, ValidationFlags, Validator},
};

/// The backend's WGSL to HLSL translation.
#[path = "../src/gpu/d3d11/hlsl.rs"]
mod backend;

/// The shared on-disk cache FXC's output is kept in: it depends on std
/// alone, so its tests run on every host.
#[path = "../src/gpu/cache.rs"]
#[allow(dead_code, reason = "only its tests run here; the backends are its users")]
mod cache;

use backend::{Class, Registers};

use crate::limits;

const SHAPES: &str = concat!(
	include_str!("../src/shaders/shape_math.wgsl"),
	"\n",
	include_str!("../src/shaders/shape_data.wgsl"),
	"\n",
);
/// The primitive shader up to its `paint_main`, as `renderer.rs` builds it.
const PRIM: &str = concat!(
	include_str!("../src/shaders/shape_math.wgsl"),
	"\n",
	include_str!("../src/shaders/shape_data.wgsl"),
	"\n",
	include_str!("../src/shaders/common.wgsl"),
	"\n",
	include_str!("../src/shaders/prim.wgsl"),
	"\n",
);
/// A registered filter's source up to its `filter_main`.
const FILTER: &str = include_str!("../src/shaders/filter_common.wgsl");
/// A spatial registered filter's source up to its `filter_main`.
const SPATIAL: &str = concat!(
	include_str!("../src/shaders/shape_math.wgsl"),
	"\n",
	include_str!("../src/shaders/shape_data.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_common.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_spatial.wgsl"),
);
const GRAPH: &str = concat!(
	include_str!("../src/shaders/filter_common.wgsl"),
	"\n",
	include_str!("../src/shaders/blend.wgsl"),
	"\n",
	include_str!("../src/shaders/turbulence_common.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_graph.wgsl"),
	"\n",
	include_str!("../src/shaders/filter_graph_spatial.wgsl"),
);
const TURBULENCE: &str = concat!(
	include_str!("../src/shaders/turbulence.wgsl"),
	"\n",
	include_str!("../src/shaders/turbulence_common.wgsl"),
);
const CUSTOM: &str = include_str!("../src/shaders/filter_custom.wgsl");
/// What ends a module built on common.wgsl, as the renderer picks it for a
/// device: `path_row` reading the path store's binding too, or (where
/// fragment shaders read only three storage buffers) the frame's data alone.
const PATH_ROWS: [(&str, &str); 2] = [
	("stored paths", include_str!("../src/shaders/path_stored.wgsl")),
	("inline paths", include_str!("../src/shaders/path_inline.wgsl")),
];

/// Every module, named, with its source as its crate builds it: the 2D
/// renderer's modules (its own, registered paints and filters) start with
/// its loop caps, and those built on common.wgsl come once per
/// [`PATH_ROWS`]; `SAMPLING` is still to be replaced.
fn modules() -> Vec<(String, String)> {
	let caps = limits::wgsl();
	let filter = |head: &str, body: &str| format!("{caps}{head}\n{body}\n{CUSTOM}");
	let field = format!(
		"const MAX_FIELD_ANCHORS: u32 = 32u;\n{}",
		include_str!("../../effects/src/gpu/field.wgsl")
	);
	let common = [
		(
			"prim",
			format!(
				"enable dual_source_blending;\n{caps}{PRIM}{}{}",
				include_str!("../src/shaders/prim_paint.wgsl"),
				include_str!("../src/shaders/text_lcd.wgsl")
			),
		),
		(
			"composite",
			format!(
				"{caps}{SHAPES}{}\n{}\n{}",
				include_str!("../src/shaders/common.wgsl"),
				include_str!("../src/shaders/blend.wgsl"),
				include_str!("../src/shaders/composite.wgsl")
			),
		),
		("field paint", format!("{caps}{PRIM}{field}")),
		("flux paint", format!("{caps}{PRIM}{}", include_str!("../../effects/src/gpu/flux.wgsl"))),
		(
			"perimeter paint",
			format!("{caps}{PRIM}{}", include_str!("../../effects/src/gpu/perimeter.wgsl")),
		),
	];
	let mut modules = Vec::new();
	for (name, source) in &common {
		for (rows_name, rows) in PATH_ROWS {
			modules.push((format!("{name}, {rows_name}"), format!("{source}\n{rows}")));
		}
	}
	for (name, source) in [
		("filter", format!("{caps}{FILTER}\n{}", include_str!("../src/shaders/filter.wgsl"))),
		("filter graph", format!("{caps}{GRAPH}")),
		("turbulence", format!("{caps}{TURBULENCE}")),
		("model", include_str!("../../model/src/shaders/model.wgsl").to_owned()),
		("model background", include_str!("../../model/src/shaders/background.wgsl").to_owned()),
		(
			"power-off filter",
			filter(FILTER, include_str!("../../../app/tern/src/view/power_off.wgsl")),
		),
		(
			"monochrome filter",
			filter(FILTER, include_str!("../../../app/tern/src/view/monochrome.wgsl")),
		),
		("colors filter", filter(FILTER, include_str!("../../../app/tern/src/view/colors.wgsl"))),
		("retro filter", filter(FILTER, include_str!("../../../app/tern/src/view/retro.wgsl"))),
		("crt filter", filter(FILTER, include_str!("../../../app/tern/src/view/crt.wgsl"))),
		("drain filter", filter(FILTER, include_str!("../../../app/tern/src/view/drain.wgsl"))),
		(
			"outline filter",
			filter(FILTER, include_str!("../../../app/tern-clawdi/src/render/outline.wgsl")),
		),
	] {
		modules.push((name.to_owned(), source));
	}
	for (name, body) in [
		("glass filter", include_str!("../src/shaders/glass.wgsl")),
		("ripple filter", include_str!("../../effects/src/gpu/ripple.wgsl")),
		("blur filter", include_str!("../../effects/src/gpu/blur.wgsl")),
		("warp filter", include_str!("../../effects/src/gpu/warp.wgsl")),
		("dissolve filter", include_str!("../../effects/src/gpu/dissolve.wgsl")),
	] {
		modules.push((name.to_owned(), filter(SPATIAL, body)));
	}
	modules
}

/// The layout of `module`'s bindings, as its pipelines declare it: per
/// group, each binding with its register file, in binding order.
fn layout(module: &Module) -> Vec<Vec<(u32, Class)>> {
	let mut groups: Vec<Vec<(u32, Class)>> = Vec::new();
	for (_, global) in module.global_variables.iter() {
		let Some(binding) = global.binding else {
			continue;
		};
		let class = match (global.space, &module.types[global.ty].inner) {
			(AddressSpace::Uniform, _) => Class::Constant,
			(AddressSpace::Handle, TypeInner::Sampler { .. }) => Class::Sampler,
			_ => Class::Resource,
		};
		let group = binding.group as usize;
		if groups.len() <= group {
			groups.resize_with(group + 1, Vec::new);
		}
		groups[group].push((binding.binding, class));
	}
	for group in &mut groups {
		group.sort_unstable_by_key(|&(binding, _)| binding);
	}
	groups
}

#[test]
fn every_entry_point_translates_to_shader_model_5_hlsl() {
	let mut failures = Vec::new();
	let mut written = 0;
	#[cfg(windows)]
	let mut compiles = Vec::new();
	for (name, source) in modules() {
		// Both interpolations the renderer substitutes: single-sample and MSAA.
		let samplings: &[_] = if source.contains("SAMPLING") {
			&["center", "sample"]
		} else {
			&["center"]
		};
		for &sampling in samplings {
			let source = source.replace("SAMPLING", sampling);
			let module = wgsl::parse_str(&source)
				.unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&source)));
			let capabilities = Capabilities::default() | Capabilities::DUAL_SOURCE_BLENDING;
			let info = Validator::new(ValidationFlags::all(), capabilities)
				.validate(&module)
				.unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&source)));
			let registers = Registers::new(&layout(&module)).unwrap_or_else(|e| panic!("{name}: {e}"));
			let options = registers.options();
			for point in &module.entry_points {
				// One stage, its overrides at their defaults, as the backend
				// gets it from `Wgsl::stage`.
				let (stage, stage_info) = pipeline_constants::process_overrides(
					&module,
					&info,
					Some((point.stage, &point.name)),
					&Default::default(),
				)
				.unwrap_or_else(|e| panic!("{name} {}: {e}", point.name));
				let translated =
					backend::translate(&stage, &stage_info, point.stage, &point.name, None, &options);
				match translated {
					Ok(out) => {
						written += 1;
						let leftovers = [", space", "nagaSamplerHeap", "SV_VertexID", "SV_InstanceID"];
						if let Some(left) = leftovers.iter().find(|left| out.source.contains(*left)) {
							failures.push(format!("{name} ({sampling}) {}: `{left}` is left", point.name));
						}
						// FXC (`ps_5_0`/`vs_5_0`) rejects dynamic l-value indexing
						// into a local vector (`error X3500: array reference cannot
						// be used as an l-value`). Naga lowers such writes to
						// `<ident>[min(uint(...), ...)] = ...` on the assignment's
						// left-hand side (reads on the right-hand side are fine).
						if out.source.contains("[min(uint(")
							&& out.source.lines().any(|line| {
								line
									.split_once(" = ")
									.is_some_and(|(lhs, _)| lhs.contains("[min(uint("))
							}) {
							failures.push(format!(
								"{name} ({sampling}) {}: dynamic l-value index triggers FXC X3500",
								point.name
							));
						}
						assert!(!out.entry.is_empty());
						assert!(backend::profile(point.stage).ends_with("_5_0"));
						if point.stage != ShaderStage::Vertex {
							assert_eq!((out.vertex_index, out.instance_index), (None, None));
						}
						#[cfg(windows)]
						compiles.push((
							format!("{name} ({sampling}) {}", point.name),
							point.stage,
							out,
							None,
						));
					},
					Err(e) => failures.push(format!("{name} ({sampling}) {}: {e}", point.name)),
				}
			}
		}
	}
	#[cfg(windows)]
	{
		stencil_thread::fan_out(
			stencil_thread::Qos::User,
			&mut compiles,
			|(_, stage, out, error)| {
				*error = stencil_gfx::gpu::d3d11::compile_hlsl(&out.source, &out.entry, *stage).err();
			},
		);
		failures.extend(
			compiles
				.into_iter()
				.filter_map(|(label, _, _, error)| error.map(|error| format!("{label}: {error}"))),
		);
	}
	assert!(failures.is_empty(), "{failures:#?}");
	assert!(written > 40, "only {written} entry points were written");
}
