//! The bytecode of the renderer's own stages, compiled ahead and carried in
//! the program ([`stage`]).
//!
//! FXC compiles nothing else at launch, and it is slow on the renderer's
//! large shaders: the first launch of an app, with nothing in the shader
//! [`cache`](super::cache) yet, kept its window hidden for most of a minute
//! on a small machine. A stage whose WGSL, naga or options changed since
//! `stages.zst` was made has another key and compiles as an app's own
//! shaders do, so a stale file costs time and nothing else.
//!
//! `stages.zst` is written on Windows, by the test that fails while it is
//! stale, to the path it is given (from the crate's folder):
//!
//! ```sh
//! STENCIL_SHIP_STAGES=src/gpu/d3d11/stages.zst \
//!   cargo nextest run -p stencil-gfx every_stage_of_the_renderer_is_shipped
//! ```

use std::{io::Read as _, sync::LazyLock};

use stencil_hash::HashMap;

use super::cache::{Code, Compiled};
use crate::gpu::{cache::Key, kept::SourceId};

/// The stages, compressed ([`encode`]).
static PACKED: &[u8] = include_bytes!("stages.zst");

/// A stage's index inputs' locations and its DXBC's range in
/// [`Shipped::bytes`].
type Place = ([Option<u32>; 2], std::ops::Range<usize>);

/// Every shipped stage's place in [`Shipped::bytes`].
struct Shipped {
	/// The decompressed file.
	bytes:   Vec<u8>,
	/// By [`Key::id`].
	stages:  HashMap<[u64; 2], Place>,
	/// The sources the stages came from, which naga accepted.
	sources: Vec<[u64; 2]>,
}

static SHIPPED: LazyLock<Shipped> = LazyLock::new(|| {
	let _span = tracing::debug_span!("shipped_stages").entered();
	let mut bytes = Vec::new();
	let read = ruzstd::decoding::StreamingDecoder::new(PACKED)
		.map_err(|error| error.to_string())
		.and_then(|mut stream| {
			stream
				.read_to_end(&mut bytes)
				.map_err(|error| error.to_string())
		});
	if let Err(error) = read {
		tracing::error!(error, "the shipped shader stages do not decompress");
		bytes.clear();
	}
	decode(bytes)
});

/// The shipped stage of `key`, if there is one.
pub(super) fn stage(key: Key) -> Option<Compiled> {
	let shipped = &*SHIPPED;
	let ([vertex_index, instance_index], range) = shipped.stages.get(&key.id())?;
	Some(Compiled {
		code:           Code::Shipped(&shipped.bytes[range.clone()]),
		vertex_index:   *vertex_index,
		instance_index: *instance_index,
	})
}

/// Whether `source` is one the shipped stages came from, so valid WGSL.
pub(super) fn validated(source: SourceId) -> bool {
	SHIPPED.sources.contains(&source.id())
}

/// The file before its compression, all little-endian: how many stages and
/// how many sources there are (`u32` each), the sources' ids, each stage's
/// key id, index locations ([`u32::MAX`] for none) and DXBC length (`u32`
/// each), then every DXBC in the same order.
#[cfg(test)]
fn encode(sources: &[[u64; 2]], stages: &[([u64; 2], &Compiled)]) -> Vec<u8> {
	let mut bytes = Vec::new();
	for count in [stages.len(), sources.len()] {
		bytes.extend((count as u32).to_le_bytes());
	}
	bytes.extend(sources.iter().flatten().flat_map(|half| half.to_le_bytes()));
	for (id, stage) in stages {
		bytes.extend(id.iter().flat_map(|half| half.to_le_bytes()));
		for location in [stage.vertex_index, stage.instance_index] {
			bytes.extend(location.unwrap_or(u32::MAX).to_le_bytes());
		}
		bytes.extend((stage.code.len() as u32).to_le_bytes());
	}
	for (_, stage) in stages {
		bytes.extend_from_slice(&stage.code);
	}
	bytes
}

/// What [`encode`] wrote; nothing of a file cut short.
fn decode(bytes: Vec<u8>) -> Shipped {
	/// Takes a `u32` off the front of `bytes`.
	fn word(bytes: &mut &[u8]) -> Option<u32> {
		let (word, rest) = bytes.split_first_chunk::<4>()?;
		*bytes = rest;
		Some(u32::from_le_bytes(*word))
	}
	/// Takes an id off the front of `bytes`.
	fn id(bytes: &mut &[u8]) -> Option<[u64; 2]> {
		let mut half = || {
			let (half, rest) = bytes.split_first_chunk::<8>()?;
			*bytes = rest;
			Some(u64::from_le_bytes(*half))
		};
		Some([half()?, half()?])
	}
	let read = || {
		let mut rest = &*bytes;
		let (stages, sources) = (word(&mut rest)?, word(&mut rest)?);
		let sources = (0..sources)
			.map(|_| id(&mut rest))
			.collect::<Option<Vec<_>>>()?;
		let heads = (0..stages)
			.map(|_| {
				let id = id(&mut rest)?;
				let location = |at: u32| (at != u32::MAX).then_some(at);
				let inputs = [location(word(&mut rest)?), location(word(&mut rest)?)];
				Some((id, inputs, word(&mut rest)? as usize))
			})
			.collect::<Option<Vec<_>>>()?;
		let mut at = bytes.len() - rest.len();
		let mut stages = HashMap::default();
		for (id, inputs, len) in heads {
			let range = at..at + len;
			bytes.get(range.clone())?;
			at = range.end;
			stages.insert(id, (inputs, range));
		}
		Some((stages, sources))
	};
	let (stages, sources) = read().unwrap_or_default();
	Shipped { bytes, stages, sources }
}

#[cfg(test)]
mod tests {
	use super::{Compiled, decode, encode, stage, validated};
	use crate::gpu::{
		Caps,
		d3d11::{pipeline, seal},
	};

	#[test]
	fn a_file_cut_short_ships_nothing() {
		let made = |code: &[u8], vertex_index| Compiled {
			code: code.to_vec().into(),
			vertex_index,
			instance_index: None,
		};
		let (one, two) = (made(b"first", Some(2)), made(b"second", None));
		let file = encode(&[[7, 8]], &[([1, 2], &one), ([3, 4], &two)]);
		let whole = decode(file.clone());
		assert_eq!(whole.sources, [[7, 8]]);
		let (inputs, range) = &whole.stages[&[3, 4]];
		assert_eq!((*inputs, &whole.bytes[range.clone()]), ([None, None], &b"second"[..]));
		let (inputs, range) = &whole.stages[&[1, 2]];
		assert_eq!((*inputs, &whole.bytes[range.clone()]), ([Some(2), None], &b"first"[..]));
		for len in 0..file.len() {
			assert!(decode(file[..len].to_vec()).stages.is_empty(), "cut to {len} bytes");
		}
	}

	/// Every stage a warmed-up device made is in `stages.zst`, with those of
	/// MSAA, which only windows that turn it on build. With
	/// `STENCIL_SHIP_STAGES` naming a path, writes the file there instead.
	#[test]
	fn every_stage_of_the_renderer_is_shipped() {
		let gpu = crate::Gpu::new().unwrap();
		if gpu.api() != crate::gpu::Api::Direct3D11 {
			return;
		}
		gpu.warm().unwrap();
		gpu.warm_background();
		let samples = Caps::samples_up_to(gpu.device.caps().samples, u32::MAX);
		if samples > 1 {
			gpu.pipelines().multisampled(&gpu.device, samples);
		}
		// A window's surface makes these.
		seal::stages().unwrap();
		let (sources, stages) = pipeline::made();
		assert!(!stages.is_empty());
		if let Some(path) = std::env::var_os("STENCIL_SHIP_STAGES") {
			let sources: Vec<_> = sources.iter().map(|source| source.id()).collect();
			let stages: Vec<_> = stages
				.iter()
				.map(|(key, stage)| (key.id(), &**stage))
				.collect();
			let file = zstd::encode_all(&encode(&sources, &stages)[..], 19).unwrap();
			std::fs::write(path, file).unwrap();
			return;
		}
		let stale = stages
			.iter()
			.filter(|(key, _)| stage(*key).is_none())
			.count();
		assert!(
			stale == 0 && sources.iter().all(|&source| validated(source)),
			"{stale} of {} stages changed since `stages.zst` was written: see the module's docs",
			stages.len()
		);
	}
}
