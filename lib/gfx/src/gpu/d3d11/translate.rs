//! A pipeline stage's WGSL as the HLSL FXC is given: naga's module of the
//! stage ([`Wgsl::stage`]), written by [`hlsl::translate`].
//!
//! Compiled stages are kept by their WGSL, so that finding one needs no
//! translation, which makes the translation itself part of their keys
//! ([`TRANSLATOR`]).

use naga::{Module, ShaderStage, back::hlsl::Options};

use super::hlsl::{self, Hlsl};
use crate::gpu::shader::Wgsl;

/// A digest of the sources that decide what a stage's WGSL becomes: this
/// module, the writer's options and rewrites ([`hlsl`]) and how a stage is
/// taken out of its module (`gpu::shader`). Changing any of them, a comment
/// included, leaves no kept stage found, shipped or on disk.
pub const TRANSLATOR: u64 = digest(&[
	include_bytes!("translate.rs"),
	include_bytes!("hlsl.rs"),
	include_bytes!("../shader.rs"),
]);

/// FNV-1a of `sources` without their carriage returns, which a checkout may
/// put at the ends of lines. Being `const`, it leaves the sources out of the
/// program.
const fn digest(sources: &[&[u8]]) -> u64 {
	let mut hash = 0xcbf2_9ce4_8422_2325_u64;
	let mut source = 0;
	while source < sources.len() {
		let mut at = 0;
		while at < sources[source].len() {
			let byte = sources[source][at];
			if byte != b'\r' {
				hash = (hash ^ byte as u64).wrapping_mul(0x100_0000_01b3);
			}
			at += 1;
		}
		source += 1;
	}
	hash
}

/// The fragment stage `entry` of `wgsl` with `constants`, and naga's module
/// of it, whose inputs decide the outputs of the vertex stage feeding it.
pub fn fragment(
	wgsl: &Wgsl,
	entry: &str,
	constants: &[(&str, f64)],
	options: &Options,
) -> Result<(Module, Hlsl), String> {
	let stage = ShaderStage::Fragment;
	let (module, info) = wgsl
		.stage(stage, entry, constants)
		.map_err(|e| e.to_string())?;
	let hlsl = hlsl::translate(&module, &info, stage, entry, None, options)?;
	Ok((module.into_owned(), hlsl))
}

/// The vertex stage `entry` of `wgsl`, feeding the `fragment` module's entry.
pub fn vertex(
	wgsl: &Wgsl,
	entry: &str,
	fragment: (&Module, &str),
	options: &Options,
) -> Result<Hlsl, String> {
	let stage = ShaderStage::Vertex;
	let (module, info) = wgsl.stage(stage, entry, &[]).map_err(|e| e.to_string())?;
	hlsl::translate(&module, &info, stage, entry, Some(fragment), options)
}

#[cfg(test)]
mod tests {
	use super::digest;

	#[test]
	fn a_checkouts_line_ends_do_not_change_the_digest() {
		assert_eq!(digest(&[b"a\r\nb\r\n", b"c\r\n"]), digest(&[b"a\nb\n", b"c\n"]));
		assert_ne!(digest(&[b"a\nb\n", b"c\n"]), digest(&[b"a\nb\n", b"d\n"]));
	}
}
