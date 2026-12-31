//! Each stage's bytecode kept between launches in the shared store
//! ([`crate::gpu::cache`]), by the WGSL it was made from ([`key`]): FXC
//! takes seconds for large shaders, and naga's translation of the WGSL a
//! good part of a launch, so a stage kept here needs neither.

use std::{hash::Hasher as _, ops::Deref, path::Path, sync::Arc};

use naga::ShaderStage;
use stencil_hash::StableHasher;

use super::translate::TRANSLATOR;
use crate::gpu::{
	cache::Key,
	kept::{SourceId, effective, stage_number},
	shader::NAGA,
};

/// Bumped whenever the entries' layout changes: the translation of the WGSL
/// ([`TRANSLATOR`]), naga's version ([`NAGA`]), the writer's options and FXC
/// are key inputs of their own.
const FORMAT: u32 = 1;

/// A DXBC container.
#[derive(Clone, Debug)]
pub enum Code {
	/// Part of the program ([`super::shipped`]).
	Shipped(&'static [u8]),
	/// FXC's, from this launch or an earlier one.
	Made(Arc<[u8]>),
}

impl Deref for Code {
	type Target = [u8];

	fn deref(&self) -> &[u8] {
		match self {
			Self::Shipped(code) => code,
			Self::Made(code) => code,
		}
	}
}

impl From<Vec<u8>> for Code {
	fn from(code: Vec<u8>) -> Self {
		Self::Made(code.into())
	}
}

impl PartialEq for Code {
	fn eq(&self, other: &Self) -> bool {
		**self == **other
	}
}

/// A stage as Direct3D takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Compiled {
	/// FXC's output.
	pub code:           Code,
	/// The vertex input location carrying `vertex_index`, if the stage
	/// reads it.
	pub vertex_index:   Option<u32>,
	/// The vertex input location carrying `instance_index`, if the stage
	/// reads it.
	pub instance_index: Option<u32>,
}

/// The key of `source`'s `entry` for `stage`, its overrides at `constants`
/// (a later value of a name wins), written with the options digested in
/// `options` and compiled with `flags`. A vertex stage also names the
/// `fragment` entry it feeds, whose inputs decide its outputs.
pub fn key(
	source: SourceId,
	(stage, entry, fragment): (ShaderStage, &str, Option<&str>),
	constants: &[(&str, f64)],
	options: u64,
	flags: u32,
) -> Key {
	key_of(TRANSLATOR, source, (stage, entry, fragment), constants, options, flags)
}

/// [`key`] as the translation `translator` digests makes the stage.
pub fn key_of(
	translator: u64,
	source: SourceId,
	(stage, entry, fragment): (ShaderStage, &str, Option<&str>),
	constants: &[(&str, f64)],
	options: u64,
	flags: u32,
) -> Key {
	Key::new(
		"dxbc",
		&(
			(FORMAT, NAGA, translator, source, stage_number(stage), entry, fragment),
			(effective(constants), options, flags),
		),
	)
}

/// The key of `entry` of the backend's own HLSL `source`, compiled for
/// `profile` with `flags`.
pub fn hlsl_key(source: &str, entry: &str, profile: &str, flags: u32) -> Key {
	Key::new("dxbc", &(FORMAT, "hlsl", source, entry, profile, flags))
}

/// The key of the file of stage `key` as `compiler` (what tells one FXC from
/// another) compiles it.
pub fn file(key: Key, compiler: &str) -> Key {
	Key::new("dxbc", &(key, compiler))
}

/// The stage kept in `dir` for `key`; `None` without an entry or with a
/// damaged one ([`decode`]), which the caller compiles anew.
pub fn load(key: Key, dir: &Path) -> Option<Compiled> {
	let bytes = key.load(dir)?;
	let compiled = decode(&bytes);
	if compiled.is_none() {
		tracing::warn!(path = %key.path(dir).display(), "FXC cache entry is damaged");
	}
	compiled
}

/// Writes `compiled` to `key`'s entry in `dir`.
pub fn store(key: Key, dir: &Path, compiled: &Compiled) {
	key.store(dir, &encode(compiled));
}

/// A digest of an entry's bytes, which it starts with.
fn checksum(bytes: &[u8]) -> u64 {
	let mut hasher = StableHasher::with_seed(0x4458_4243);
	hasher.write(bytes);
	hasher.finish()
}

/// An entry: the [`checksum`] of the rest, the two index locations
/// (little-endian, [`u32::MAX`] for none) and the DXBC.
fn encode(compiled: &Compiled) -> Vec<u8> {
	let mut bytes = Vec::with_capacity(16 + compiled.code.len());
	bytes.extend([0; 8]);
	for location in [compiled.vertex_index, compiled.instance_index] {
		bytes.extend(location.unwrap_or(u32::MAX).to_le_bytes());
	}
	bytes.extend_from_slice(&compiled.code);
	let sum = checksum(&bytes[8..]);
	bytes[..8].copy_from_slice(&sum.to_le_bytes());
	bytes
}

/// What [`encode`] wrote; `None` when the bytes do not match their checksum.
fn decode(bytes: &[u8]) -> Option<Compiled> {
	let (sum, body) = bytes.split_first_chunk::<8>()?;
	if checksum(body) != u64::from_le_bytes(*sum) {
		return None;
	}
	let (vertex, body) = body.split_first_chunk::<4>()?;
	let (instance, code) = body.split_first_chunk::<4>()?;
	let location = |bytes: &[u8; 4]| Some(u32::from_le_bytes(*bytes)).filter(|&at| at != u32::MAX);
	Some(Compiled {
		code:           code.to_vec().into(),
		vertex_index:   location(vertex),
		instance_index: location(instance),
	})
}

#[cfg(test)]
mod tests {
	use naga::ShaderStage::{Fragment, Vertex};

	use super::{Compiled, decode, encode, file, key};
	use crate::gpu::kept::SourceId;

	#[test]
	fn every_input_of_a_stage_changes_the_key() {
		let source = SourceId::of("one");
		let vs = (Vertex, "vs", Some("fs"));
		let one = key(source, vs, &[("A", 1.0)], 7, 0);
		assert_eq!(one, key(source, vs, &[("A", 0.0), ("A", 1.0)], 7, 0));
		for other in [
			key(SourceId::of("two"), vs, &[("A", 1.0)], 7, 0),
			key(source, (Fragment, "vs", Some("fs")), &[("A", 1.0)], 7, 0),
			key(source, (Vertex, "vs_2", Some("fs")), &[("A", 1.0)], 7, 0),
			key(source, (Vertex, "vs", Some("fs_2")), &[("A", 1.0)], 7, 0),
			key(source, (Vertex, "vs", None), &[("A", 1.0)], 7, 0),
			key(source, vs, &[("A", 2.0)], 7, 0),
			key(source, vs, &[("A", 1.0)], 8, 0),
			key(source, vs, &[("A", 1.0)], 7, 1),
		] {
			assert_ne!(one, other);
			assert_ne!(file(one, "fxc"), file(other, "fxc"));
		}
		assert_ne!(file(one, "fxc"), file(one, "fxc 2"));
	}

	#[test]
	fn only_whole_undamaged_entries_decode() {
		for (vertex_index, instance_index) in [(Some(0), Some(5)), (None, Some(1)), (None, None)] {
			let code = b"DXBC and more".to_vec().into();
			let stage = Compiled { code, vertex_index, instance_index };
			let entry = encode(&stage);
			assert_eq!(decode(&entry), Some(stage));
			for len in 0..entry.len() {
				assert!(decode(&entry[..len]).is_none(), "cut to {len} bytes");
			}
			for at in 0..entry.len() {
				let mut flipped = entry.clone();
				flipped[at] ^= 1;
				assert!(decode(&flipped).is_none(), "a bit flipped in byte {at}");
			}
		}
	}
}
