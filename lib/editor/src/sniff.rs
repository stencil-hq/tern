//! What a file's first bytes say it is: [`sniff`] settles the [`Kind`] the
//! extension guessed ([`Kind::guess`]) from the content (magic numbers, 3D
//! model signatures and git's binary heuristic: a NUL in the first 8,000
//! bytes), which wins where they disagree — a `.txt` holding a PNG is an
//! image, a `.rs` full of NULs is hex.

use std::path::Path;

use stencil_code::Kind;
use stencil_filetype::FileType;

/// How many leading bytes the file view reads (also the window for git's NUL
/// heuristic).
pub const SNIFF_LEN: usize = stencil_filetype::BINARY_HEAD_BYTES;

/// A point cloud can put its encoding declaration after an arbitrary
/// number of comments. Keep just the two tokens needed, across disk blocks.
pub struct ModelHeader {
	key:   &'static [u8],
	word:  usize,
	value: Option<usize>,
}

impl ModelHeader {
	/// Whether the payload needs original bytes. Incomplete headers keep
	/// scanning; callers limited to a prefix must not assume ASCII.
	pub fn binary(mut self, bytes: &[u8]) -> std::ops::ControlFlow<bool, Self> {
		use std::ops::ControlFlow::{Break, Continue};
		for part in bytes.split_inclusive(|b| *b == b'\n') {
			for &b in part {
				if let Some(i) = self.value {
					if b.is_ascii_whitespace() {
						if i != 0 || b == b'\n' {
							return Break(i != b"ascii".len());
						}
					} else if b"ascii".get(i).is_some_and(|v| b.eq_ignore_ascii_case(v)) {
						self.value = Some(i + 1);
					} else {
						return Break(true);
					}
				} else if self.word > self.key.len() {
					break;
				} else if b.is_ascii_whitespace() {
					if self.word == self.key.len() {
						self.value = Some(0);
					} else if self.word != 0 {
						self.word = self.key.len() + 1;
					}
				} else if self
					.key
					.get(self.word)
					.is_some_and(|v| b.eq_ignore_ascii_case(v))
				{
					self.word += 1;
				} else {
					self.word = self.key.len() + 1;
					break;
				}
			}
			if part.ends_with(b"\n") {
				self.word = 0;
				self.value = None;
			}
		}
		Continue(self)
	}
}

/// Whether a model needs original bytes despite passing the NUL probe.
/// A partial point-cloud header is not evidence of an ASCII payload.
pub fn binary_model(path: &Path, bytes: &[u8]) -> std::ops::ControlFlow<bool, ModelHeader> {
	use std::ops::ControlFlow::Break;

	use stencil_mesh::Format;
	let head = &bytes[..bytes.len().min(SNIFF_LEN)];
	if head.starts_with(GZIP) || head.starts_with(ZIP) {
		return Break(true);
	}
	let key = match Format::sniff(head) {
		Some(Format::Ply) => b"format".as_slice(),
		Some(Format::Pcd) => b"DATA".as_slice(),
		None if FileType::from_path(path) == Some(FileType::Pcd) => b"DATA".as_slice(),
		_ => return Break(false),
	};
	ModelHeader { key, word: 0, value: None }.binary(bytes)
}

/// The gzip signature.
const GZIP: &[u8] = b"\x1f\x8b";
/// The ZIP local file header signature (USDZ packages, Word documents).
const ZIP: &[u8] = b"PK\x03\x04";

/// Whether `path`'s name says 3D model: a model extension, or one
/// gzip-compressed (`scene.wrl.gz`).
fn model_name(path: &Path) -> bool {
	Kind::guess(path) == Kind::Model
}

/// One row of [`MAGIC_RULES`]: probes a file's path and leading bytes for an
/// unambiguous content signature.
#[derive(Clone, Copy)]
pub struct MagicRule {
	/// Short rule name for diagnostics and tests.
	pub name:  &'static str,
	/// Returns `Some(kind)` when `head` (and optionally `path`) prove `kind`.
	pub probe: fn(&Path, &[u8]) -> Option<Kind>,
}

/// Content-signature rules consulted in order by [`sniff`] before
/// extension-guided verification.
///
/// Raster images come first so text-based image formats (such as Radiance HDR)
/// win over text heuristics. Phase 1 slots add magic rules here.
pub const MAGIC_RULES: &[MagicRule] = &[
	MagicRule { name: "raster-image", probe: probe_raster_image },
	MagicRule { name: "fixed-signature", probe: probe_fixed_signature },
	MagicRule { name: "iso-bmff", probe: probe_iso_bmff },
	MagicRule { name: "model", probe: probe_model },
	MagicRule { name: "gzip-wrapper", probe: probe_gzip },
	MagicRule { name: "doc-import", probe: crate::doc_import::sniff_magic },
	MagicRule { name: "archive-magic", probe: probe_archive_unambiguous },
	MagicRule { name: "executable", probe: crate::facts_exec::sniff_magic },
	MagicRule { name: "ml-data", probe: probe_ml },
	MagicRule { name: "lnk", probe: probe_lnk },
	MagicRule { name: "midi", probe: probe_midi },
	MagicRule { name: "openpgp", probe: probe_openpgp },
	MagicRule { name: "torrent", probe: probe_torrent },
	MagicRule { name: "video-container", probe: crate::facts_video::sniff_magic },
	MagicRule { name: "crypto-plist", probe: crate::facts_crypto_plist::sniff_magic },
	MagicRule { name: "audio", probe: crate::facts_audio::sniff_magic },
	MagicRule { name: "font", probe: probe_font },
];

/// The kind of the file at `path` whose first bytes are `head` (at most
/// [`SNIFF_LEN`] are read): [`MAGIC_RULES`] first, then extension-guided
/// verification, and hex for anything else binary.
pub fn sniff(path: &Path, head: &[u8]) -> Kind {
	for rule in MAGIC_RULES {
		if let Some(kind) = (rule.probe)(path, head) {
			return kind;
		}
	}
	let identity = FileType::detect(path, None, head);
	let guess = identity.map_or(Kind::Code, Kind::from);
	let binary = stencil_filetype::sniff_binary(head);
	match guess {
		// An SVG, diagram, data or task file is text; one with NULs is not.
		Kind::Code
		| Kind::Markdown
		| Kind::Vector
		| Kind::Diagram
		| Kind::Data
		| Kind::Manifest
		| Kind::Lockfile
		| Kind::Tasks
		| Kind::Rules
			if binary =>
		{
			Kind::Hex
		},
		Kind::Code
		| Kind::Markdown
		| Kind::Vector
		| Kind::Diagram
		| Kind::Data
		| Kind::Manifest
		| Kind::Lockfile
		| Kind::Tasks
		| Kind::Rules => guess,
		// BSON, MessagePack and CBOR have no magic number: their extension
		// says what they are.
		Kind::BinaryData => guess,
		// Extension-only raster formats (TGA without a TGA 2.0 footer) have no
		// magic number: validate their header when named so.
		Kind::Image
			if FileType::from_path(path)
				.and_then(stencil_image::Format::from_file_type)
				.filter(|f| f.extension_only())
				.is_some_and(|f| stencil_image::read_info(f, head).is_ok()) =>
		{
			Kind::Image
		},
		// A known binary extension without its magic: trust the
		// extension for external and unsupported formats (containers
		// with many signatures), but an "image" that is text is text.
		Kind::Image if !binary => Kind::Code,
		Kind::Image => Kind::Hex,
		// An `.obj` with NULs (and no gzip signature, above) is a
		// compiler's object file (COFF); a PLY, VRML, USD … file
		// without its header ([`model_content`]) is not a model. OBJ
		// has no header.
		Kind::Model if binary => Kind::Hex,
		Kind::Model if FileType::from_path(path) != Some(FileType::Obj) => Kind::Code,
		Kind::Model => guess,
		// Document formats verify their content through registered importers
		// (DOCX checks ZIP; ODT, RTF, EPUB, EML, MBOX register their own).
		Kind::Document if crate::doc_import::matches(path, head) => guess,
		Kind::Document if binary => Kind::Hex,
		Kind::Document => Kind::Code,
		// Markup formats verify through registered converters (accepting text
		// or binary when a converter explicitly matches, e.g. gzipped man pages).
		Kind::Markup if crate::markup::matches(path, head) => guess,
		Kind::Markup if binary => Kind::Hex,
		Kind::Markup => Kind::Code,
		// A PDF starts with `%PDF-` (possibly after a short header preamble);
		// a `.pdf` without one is text or bytes.
		Kind::Pdf
			if head[..head.len().min(1024)]
				.windows(5)
				.any(|w| w == b"%PDF-") =>
		{
			Kind::Pdf
		},
		Kind::Pdf if binary => Kind::Hex,
		Kind::Pdf => Kind::Code,
		Kind::Archive if archive_content(path, head, binary) => Kind::Archive,
		Kind::Archive if binary => Kind::Hex,
		Kind::Archive => Kind::Code,
		// A PowerPoint deck (`.pptx`) is a ZIP package (`PK\x03\x04`);
		// a `.pptx` without one is text or bytes.
		Kind::Slides if head.starts_with(ZIP) => Kind::Slides,
		Kind::Slides if binary => Kind::Hex,
		Kind::Slides => Kind::Code,
		// Fonts require a valid SFNT/TTC/WOFF/WOFF2 magic signature (probed
		// above); a `.ttf`/`.woff2` without one is text or bytes.
		Kind::Font if binary => Kind::Hex,
		Kind::Font => Kind::Code,
		Kind::Audio if !binary => Kind::Code,
		Kind::Audio => Kind::Audio,
		Kind::Video if !binary => Kind::Code,
		Kind::Video => Kind::Video,
		// Pkl source shares `.pkl` with Python pickles. The ML probe above
		// already recognized pickle streams, including the text protocols.
		Kind::Unsupported
			if identity == Some(FileType::Pickle)
				&& path
					.extension()
					.and_then(|ext| ext.to_str())
					.is_some_and(|ext| ext.eq_ignore_ascii_case("pkl"))
				&& !binary
				&& crate::facts_ml::valid_utf8_prefix(head) =>
		{
			Kind::Code
		},
		Kind::External | Kind::Unsupported | Kind::Hex => guess,
	}
}

/// Raster image magic numbers (`stencil-image`).
fn probe_raster_image(_path: &Path, head: &[u8]) -> Option<Kind> {
	stencil_image::Format::sniff(head).map(|_| Kind::Image)
}

/// Fixed non-raster signatures; raster signatures are handled by the preceding
/// codec probe.
fn probe_fixed_signature(_path: &Path, head: &[u8]) -> Option<Kind> {
	match FileType::from_signature(head)? {
		FileType::Pdf => Some(Kind::Pdf),
		FileType::Wav => Some(Kind::Audio),
		_ => None,
	}
}

/// Font container signatures: WOFF 1.0 (`wOFF`), WOFF 2.0 (`wOF2`), OpenType
/// CFF (`OTTO`), OpenType/TrueType collection (`ttcf`), and TrueType SFNT
/// (`\x00\x01\x00\x00` / `true` with a valid table directory header, or
/// `\x00\x01\x00\x00` under a font extension).
fn probe_font(path: &Path, head: &[u8]) -> Option<Kind> {
	if FileType::sniff(head).is_some_and(|ty| ty.class() == stencil_filetype::Class::Font) {
		return Some(Kind::Font);
	}
	(head.len() >= 12 && head.starts_with(b"\x00\x01\x00\x00") && Kind::guess(path) == Kind::Font)
		.then_some(Kind::Font)
}

/// ISO BMFF `ftyp` boxes: non-Apple HEIF stills (`Kind::Unsupported`),
/// M4A/M4B audio (`Kind::Audio`), and MP4/MOV/M4V/AV1/3GP video
/// (`Kind::Video`).
fn probe_iso_bmff(path: &Path, head: &[u8]) -> Option<Kind> {
	if head.len() < 12 || &head[4..8] != b"ftyp" {
		return None;
	}
	Some(
		FileType::from_ftyp(head)
			.map(|ty| Kind::from(ty.refine(FileType::from_path(path))))
			.unwrap_or(Kind::External),
	)
}

/// 3D model signatures (`stencil-mesh` and format-specific checks).
fn probe_model(path: &Path, head: &[u8]) -> Option<Kind> {
	model_content(path, head).then_some(Kind::Model)
}

/// Gzip-wrapped formats whose viewers inflate them: compressed 3D models
/// (`scene.wrl.gz`, `.wrz`), `.svgz`, and gzipped markup (e.g. `.1.gz`).
fn probe_gzip(path: &Path, head: &[u8]) -> Option<Kind> {
	if !head.starts_with(GZIP) {
		return None;
	}
	if model_name(path) {
		return Some(Kind::Model);
	}
	if FileType::from_path(path) == Some(FileType::Svgz) {
		return Some(Kind::Image);
	}
	if crate::markup::matches(path, head) {
		return Some(Kind::Markup);
	}
	None
}

/// Unambiguous standalone archive signatures that never wrap Office, EPUB, 3D,
/// SVGZ, or man-page formats (intentionally excludes generic ZIP and gzip so
/// specific formats always take precedence).
fn probe_archive_unambiguous(_path: &Path, head: &[u8]) -> Option<Kind> {
	matches!(
		FileType::sniff(head),
		Some(
			FileType::SevenZ
				| FileType::Rar
				| FileType::Xz
				| FileType::Zstd
				| FileType::Rpm
				| FileType::Cab
				| FileType::UnixAr
				| FileType::Deb
				| FileType::Xar
				| FileType::Car
				| FileType::Bzip2
				| FileType::CompressZ
		)
	)
	.then_some(Kind::Archive)
}

/// Machine-learning & scientific binary/tensor containers.
fn probe_ml(path: &Path, head: &[u8]) -> Option<Kind> {
	crate::facts_ml::sniff_magic(path, head).then_some(Kind::Unsupported)
}

/// Windows Shell Link (`.lnk`) signature.
fn probe_lnk(_path: &Path, head: &[u8]) -> Option<Kind> {
	crate::facts_lnk::sniff_magic(head).then_some(Kind::Unsupported)
}

/// Standard MIDI File (`MThd`) signature.
fn probe_midi(_path: &Path, head: &[u8]) -> Option<Kind> {
	crate::facts_midi::sniff_magic(head).then_some(Kind::Unsupported)
}

/// `OpenPGP` ASCII-armored blocks and binary packets (`.gpg`, `.pgp`).
fn probe_openpgp(path: &Path, head: &[u8]) -> Option<Kind> {
	crate::facts_openpgp::sniff_magic(path, head).then_some(Kind::Unsupported)
}

/// `BitTorrent` metainfo (`.torrent`).
fn probe_torrent(path: &Path, head: &[u8]) -> Option<Kind> {
	crate::facts_torrent::sniff_magic(path, head).then_some(Kind::Unsupported)
}

/// Verifies content for paths whose extension guessed [`Kind::Archive`].
fn archive_content(path: &Path, head: &[u8], binary: bool) -> bool {
	if stencil_archive::Format::sniff(head).is_some()
		|| FileType::sniff(head)
			.and_then(stencil_archive::Format::from_file_type)
			.is_some()
	{
		return true;
	}
	// Formats whose signature lies past SNIFF_LEN (ISO-9660 `CD001` at 32 KiB)
	// or has no fixed magic (V7 tar, raw LZMA).
	binary
		&& matches!(FileType::from_path(path), Some(FileType::Iso | FileType::Tar | FileType::Lzma))
}

/// Whether the file at `path` starting with `head` is a model by its content.
///
/// Signatures that prove a model whatever the name: PLY, VRML and X3D
/// headers, GLB, binary and ASCII FBX, USD (`#usda`, `PXR-USDC`) and USDZ
/// packages. Weaker ones count only under a model's name: a JSON object
/// naming `"asset"` (glTF), `solid … facet` (ASCII STL) and a 3DS main
/// chunk. Then formats whose signature may not be in the head: binary STL
/// has none, a glTF's `"asset"` may follow kilobytes of other members, a
/// USDZ's first entry may not be its layer, an ASCII FBX may lack its
/// comment line. OBJ has no signature.
fn model_content(path: &Path, head: &[u8]) -> bool {
	use stencil_mesh::Format;
	let named = model_name(path);
	let signed = match Format::sniff(head) {
		Some(Format::Gltf) => head.starts_with(b"glTF") || named,
		Some(Format::Stl | Format::ThreeDs) => named,
		Some(_) => true,
		None => false,
	};
	if signed {
		return true;
	}
	let binary = memchr_nul(&head[..head.len().min(SNIFF_LEN)]);
	let text = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
	match FileType::from_path(path) {
		Some(FileType::Stl) => binary,
		Some(FileType::Gltf) => !binary && text.trim_ascii_start().starts_with(b"{"),
		Some(FileType::Usdz | FileType::ThreeMf) => head.starts_with(ZIP),
		Some(FileType::ThreeDs) => head.starts_with(b"MM"),
		Some(FileType::Fbx) => !binary && text.array_windows().any(|w| w == b"FBXHeaderExtension"),
		Some(FileType::Amf) => {
			head.starts_with(ZIP)
				|| (!binary
					&& text.trim_ascii_start().starts_with(b"<")
					&& text.windows(4).any(|w| w.eq_ignore_ascii_case(b"<amf")))
		},
		Some(FileType::X3d | FileType::X3dGz) => {
			head.starts_with(GZIP)
				|| (!binary
					&& text.trim_ascii_start().starts_with(b"<")
					&& text.windows(4).any(|w| w == b"<X3D"))
		},
		Some(FileType::Xyz | FileType::Pts) => !binary && looks_like_xyz(text),
		_ => false,
	}
}

/// Whether `text` starts with ASCII point-cloud coordinates (`x y z ...`,
/// optionally preceded by `#`/`//` comments and a `.pts` point-count line).
fn looks_like_xyz(text: &[u8]) -> bool {
	let s = match std::str::from_utf8(text) {
		Ok(s) => s,
		Err(e) if e.error_len().is_none() => {
			std::str::from_utf8(&text[..e.valid_up_to()]).unwrap_or("")
		},
		Err(_) => return false,
	};
	let mut seen_count = false;
	for raw in s.lines().take(32) {
		let line = raw.split_once('#').map_or(raw, |(b, _)| b);
		let line = line.split_once("//").map_or(line, |(b, _)| b).trim();
		if line.is_empty() {
			continue;
		}
		let mut toks = line
			.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';')
			.filter(|t| !t.is_empty());
		let Some(first) = toks.next() else {
			continue;
		};
		let second = toks.next();
		let third = toks.next();
		if second.is_none() && !seen_count && first.parse::<u64>().is_ok() {
			seen_count = true;
			continue;
		}
		return second.is_some()
			&& third.is_some()
			&& [first, second.unwrap_or(""), third.unwrap_or("")]
				.iter()
				.all(|t| t.parse::<f64>().is_ok_and(f64::is_finite));
	}
	false
}

/// Whether `bytes` holds a NUL.
fn memchr_nul(bytes: &[u8]) -> bool {
	bytes.contains(&0)
}

#[cfg(test)]
mod tests {
	use stencil_code::Mode;

	use super::*;

	#[test]
	fn point_cloud_comments_and_encoding_can_cross_blocks() {
		use std::ops::ControlFlow::{Break, Continue};
		let path = Path::new("cloud.pcd");
		for (value, binary) in [("ascii", false), ("binary", true), ("binary_compressed", true)] {
			let bytes = format!("# .PCD v0.7\n# DATA binary\nFIELDS x y z\nDATA   {value}\r\n");
			for split in 1..bytes.len() {
				let (a, b) = bytes.as_bytes().split_at(split);
				let result = match binary_model(path, a) {
					Break(done) => Some(done),
					Continue(header) => header.binary(b).break_value(),
				};
				assert_eq!(result, Some(binary), "split at {split} in {value}");
			}
		}
	}

	#[test]
	fn pkl_source_and_python_pickles_share_an_extension() {
		let path = Path::new("config.pkl");
		assert_eq!(sniff(path, b"name = \"demo\"\n"), Kind::Code);
		assert_eq!(sniff(path, b"name = \"\xe2\x82"), Kind::Code);
		assert_eq!(sniff(path, b"\x80\x04N."), Kind::Unsupported);
		assert_eq!(sniff(path, b"N."), Kind::Unsupported);
		assert_eq!(sniff(path, b"\xff\x01"), Kind::Unsupported);
	}

	#[test]
	fn data_files_are_text_unless_nul_and_binary_data_by_name() {
		let toml = b"[package]\nname = \"x\"\n";
		assert_eq!(sniff(Path::new("Cargo.toml"), toml), Kind::Manifest);
		assert_eq!(sniff(Path::new("conf.toml"), toml), Kind::Data);
		assert_eq!(sniff(Path::new("Cargo.lock"), b"version = 4\n"), Kind::Lockfile);
		assert_eq!(sniff(Path::new(".env.local"), b"KEY=1\n"), Kind::Data);
		assert_eq!(sniff(Path::new("justfile"), b"build:\n\tcargo build\n"), Kind::Tasks);
		// NULs make any text kind bytes.
		assert_eq!(sniff(Path::new("a.json"), b"{\"a\":\0}"), Kind::Hex);
		assert_eq!(sniff(Path::new("package.json"), b"{\0"), Kind::Hex);
		assert_eq!(sniff(Path::new("yarn.lock"), b"\0\0"), Kind::Hex);
		assert_eq!(sniff(Path::new("Justfile"), b"\0\0"), Kind::Hex);
		assert_eq!(sniff(Path::new(".gitignore"), b"/target/\n"), Kind::Rules);
		assert_eq!(sniff(Path::new(".gitattributes"), b"*.png\0"), Kind::Hex);
		// BSON (a length-prefixed document) and MessagePack have no magic:
		// their names say what they are.
		let bson = b"\x16\0\0\0\x02hello\0\x06\0\0\0world\0\0";
		assert_eq!(sniff(Path::new("doc.bson"), bson), Kind::BinaryData);
		assert_eq!(sniff(Path::new("doc.msgpack"), b"\x81\xa3key\x01"), Kind::BinaryData);
		assert_eq!(sniff(Path::new("doc.bin"), bson), Kind::Hex);
	}

	#[test]
	fn content_beats_extension() {
		let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
		assert_eq!(sniff(Path::new("notes.txt"), png), Kind::Image);
		assert_eq!(sniff(Path::new("lib.rs"), b"fn main() {}\n"), Kind::Code);
		assert_eq!(sniff(Path::new("lib.rs"), b"fn\0main"), Kind::Hex);
		assert_eq!(sniff(Path::new("a.png"), b"not really a png\n"), Kind::Code);
		assert_eq!(sniff(Path::new("README"), b"# Title\n"), Kind::Code);
		assert_eq!(sniff(Path::new("README.md"), b"# Title\n"), Kind::Markdown);
		assert_eq!(sniff(Path::new("x.svg"), b"<svg/>"), Kind::Vector);
		assert_eq!(sniff(Path::new("clip"), b"\0\0\0\x18ftypmp42"), Kind::Video);
		let heic_kind = if cfg!(target_vendor = "apple") {
			Kind::Image
		} else {
			Kind::Unsupported
		};
		assert_eq!(sniff(Path::new("p.heic"), b"\0\0\0\x18ftypheic"), heic_kind);
		assert_eq!(sniff(Path::new("doc.pdf"), b"%PDF-1.7\n"), Kind::Pdf);
		assert_eq!(sniff(Path::new("notes.txt"), b"%PDF-1.4\n"), Kind::Pdf);
		assert_eq!(sniff(Path::new("fake.pdf"), b"plain text\n"), Kind::Code);
		assert_eq!(sniff(Path::new("bad.pdf"), b"\0\x01\x02"), Kind::Hex);
	}

	#[test]
	fn models_by_content() {
		let ply = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\n\0\0";
		assert_eq!(sniff(Path::new("cloud.txt"), ply), Kind::Model);
		assert_eq!(sniff(Path::new("scan.ply"), ply), Kind::Model);
		assert_eq!(sniff(Path::new("house.obj"), b"v 0 0 0\nv 1 0 0\n"), Kind::Model);
		let coff = b"\x64\x86\x03\0\0\0\0\0.text\0\0\0";
		assert_eq!(sniff(Path::new("main.obj"), coff), Kind::Unsupported);
		assert_eq!(sniff(Path::new("notes.ply"), b"not a model\n"), Kind::Code);
		assert_eq!(sniff(Path::new("blob.ply"), b"\0\x01\x02"), Kind::Hex);
		assert_eq!(Kind::guess(Path::new("HOUSE.OBJ")), Kind::Model);
		let wrl = b"#VRML V2.0 utf8\nShape { geometry Box {} }\n";
		assert_eq!(sniff(Path::new("scene.wrl"), wrl), Kind::Model);
		assert_eq!(sniff(Path::new("scene.txt"), wrl), Kind::Model);
		assert_eq!(Kind::guess(Path::new("world.vrml")), Kind::Model);
		assert_eq!(sniff(Path::new("scene.wrl"), b"Shape {}\n"), Kind::Code);
		assert_eq!(Kind::modes(Kind::Model, false), &[Mode::Model, Mode::Text, Mode::Hex]);
		assert_eq!(Mode::parse(Mode::Model.name()), Some(Mode::Model));
	}

	#[test]
	fn compressed_models_by_name_and_signature() {
		let gz = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
		for name in ["scene.wrl.gz", "scene.wrz", "SCAN.PLY.GZ", "house.obj.gz", "world.x3dvz"] {
			assert_eq!(Kind::guess(Path::new(name)), Kind::Model, "{name}");
			assert_eq!(sniff(Path::new(name), gz), Kind::Model, "{name}");
		}
		// A gzipped `.wrl` is a compressed model too.
		assert_eq!(sniff(Path::new("scene.wrl"), gz), Kind::Model);
		assert_eq!(Kind::guess(Path::new("world.x3dv")), Kind::Model);
		// Unrelated gzip routes to Archive; a bare `.gz` names no model.
		assert_eq!(sniff(Path::new("logs.tar.gz"), gz), Kind::Archive);
		assert_eq!(sniff(Path::new("notes.gz"), gz), Kind::Archive);
		assert_eq!(Kind::guess(Path::new("archive.gz")), Kind::Archive);
		// A `.wrz` holding plain VRML is still one.
		let wrl = b"#VRML V2.0 utf8\nGroup {}\n";
		assert_eq!(sniff(Path::new("scene.wrz"), wrl), Kind::Model);
	}

	#[test]
	fn every_new_model_format_routes_by_name_and_content() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);
		for name in [
			"part.stl",
			"PART.STL",
			"duck.gltf",
			"duck.glb",
			"rig.fbx",
			"Rig.FBX",
			"stage.usd",
			"stage.usda",
			"stage.usdc",
			"toy.usdz",
			"ship.3ds",
			"part.stl.gz",
			"duck.GLTF.GZ",
			"stage.usdc.gz",
			"ship.3ds.gz",
			"rig.dae",
			"RIG.DAE",
			"rig.dae.gz",
		] {
			assert_eq!(Kind::guess(Path::new(name)), Kind::Model, "{name}");
		}
		// Binary encodings, with and without a signature.
		let mut stl = vec![b' '; 80];
		stl.extend(1u32.to_le_bytes());
		stl.extend([0; 50]);
		assert_eq!(sniff("part.stl", &stl), Kind::Model, "binary STL has no signature");
		assert_eq!(sniff("part.bin", &stl), Kind::Hex);
		let glb = b"glTF\x02\0\0\0\x40\0\0\0";
		assert_eq!(sniff("duck.glb", glb), Kind::Model);
		assert_eq!(sniff("duck.bin", glb), Kind::Model, "GLB proves itself");
		let fbx = b"Kaydara FBX Binary  \0\x1a\0\xe8\x1c\0\0";
		assert_eq!(sniff("rig.fbx", fbx), Kind::Model);
		assert_eq!(sniff("rig.dat", fbx), Kind::Model);
		let usdc = b"PXR-USDC\0\x08\0\0\0\0\0\0";
		assert_eq!(sniff("stage.usd", usdc), Kind::Model);
		assert_eq!(sniff("stage.usdc", usdc), Kind::Model);
		// A local file header: signature, 22 bytes of version … sizes
		// (stored, so NULs), then the name's length.
		let mut usdz = b"PK\x03\x04".to_vec();
		usdz.extend([0; 22]);
		usdz.extend(8u16.to_le_bytes());
		usdz.extend([0, 0]);
		usdz.extend(b"toy.usdc");
		assert_eq!(sniff("toy.usdz", &usdz), Kind::Model);
		let mut zip = usdz[..26].to_vec();
		zip.extend(9u16.to_le_bytes());
		zip.extend([0, 0]);
		zip.extend(b"image.png");
		assert_eq!(sniff("toy.usdz", &zip), Kind::Model, "a USDZ named so");
		assert_eq!(sniff("photos.zip", &zip), Kind::Archive);
		assert_eq!(sniff("Report.DOCX", &zip), Kind::Document, "a Word package");
		assert_eq!(sniff("notes.docx", b"plain words"), Kind::Code, "a .docx that is text");
		let tds = b"MM\x20\0\0\0\x02\0\x0a\0\0\0\x03\0\0\0";
		assert_eq!(sniff("ship.3ds", tds), Kind::Model);
		assert_eq!(sniff("ship.bin", tds), Kind::Hex, "a 3DS chunk is too weak alone");
		// Text encodings.
		let ascii = b"solid cube\n facet normal 0 0 1\n  outer loop\n";
		assert_eq!(sniff("part.stl", ascii), Kind::Model);
		assert_eq!(sniff("notes.txt", ascii), Kind::Code, "too weak alone");
		let gltf = b"{\"asset\":{\"version\":\"2.0\"},\"meshes\":[]}";
		assert_eq!(sniff("duck.gltf", gltf), Kind::Model);
		assert_eq!(sniff("config.json", gltf), Kind::Data, "JSON naming an asset is not glTF");
		let late = b"{\n  \"accessors\": [\n";
		assert_eq!(sniff("duck.gltf", late), Kind::Model, "the asset may come later");
		let usda = b"#usda 1.0\n(\n    upAxis = \"Y\"\n)\n";
		assert_eq!(sniff("stage.usda", usda), Kind::Model);
		assert_eq!(sniff("stage.usd", usda), Kind::Model);
		assert_eq!(sniff("stage.txt", usda), Kind::Model);
		let fbx = b"; FBX 7.4.0 project file\nFBXHeaderExtension:  {\n";
		assert_eq!(sniff("rig.fbx", fbx), Kind::Model);
		assert_eq!(sniff("rig.fbx", b"FBXHeaderExtension:  {\n"), Kind::Model);
		let dae = b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<COLLADA xmlns=\"http://www.collada.org/2005/11/COLLADASchema\" version=\"1.4.1\">";
		assert_eq!(sniff("rig.dae", dae), Kind::Model);
		assert_eq!(sniff("scene.xml", dae), Kind::Model);
		assert_eq!(sniff("fake.dae", b"not collada\n"), Kind::Code);
		assert_eq!(sniff("bad.dae", b"\x01\x02\0garbage"), Kind::Hex);
		// Named so, holding something else.
		assert_eq!(sniff("stage.usd", b"not a stage at all\n"), Kind::Code);
		assert_eq!(sniff("stage.usd", b"\x01\x02\0garbage"), Kind::Hex);
		assert_eq!(sniff("duck.glb", b"\x01\x02\0garbage"), Kind::Hex);
		assert_eq!(sniff("part.stl", b"hello\n"), Kind::Code);
		assert_eq!(sniff("duck.gltf", b"# not json\n"), Kind::Code);
		assert_eq!(sniff("rig.fbx", b"just text\n"), Kind::Code);
		// Compressed.
		let gz = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
		assert_eq!(sniff("part.stl.gz", gz), Kind::Model);
		assert_eq!(sniff("stage.usda.gz", gz), Kind::Model);
		assert_eq!(sniff("rig.dae.gz", gz), Kind::Model);
	}

	#[test]
	fn every_image_format_sniffs_or_falls_back_to_extension() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);
		// BMP: 14-byte file header + 40-byte BITMAPINFOHEADER marker.
		let mut bmp = [0u8; 26];
		bmp[..2].copy_from_slice(b"BM");
		bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
		assert_eq!(sniff("pic.bmp", &bmp), Kind::Image);
		assert_eq!(sniff("notes.txt", &bmp), Kind::Image);
		// Plain text starting with "BM" is still text.
		assert_eq!(sniff("notes.txt", b"BM is a benchmark note.\n"), Kind::Code);
		// TIFF (both byte orders), ICO, AVIF, PSD.
		assert_eq!(sniff("scan.tif", b"II*\0\x08\0\0\0"), Kind::Image);
		assert_eq!(sniff("scan.tiff", b"MM\0*\0\0\0\x08"), Kind::Image);
		let mut ico = [0u8; 22];
		ico[..6].copy_from_slice(&[0, 0, 1, 0, 1, 0]);
		assert_eq!(sniff("app.ico", &ico), Kind::Image);
		assert_eq!(sniff("photo.avif", b"\0\0\0\x18ftypavif\0\0\0\0mif1"), Kind::Image);
		let psd = b"8BPS\0\x01\0\0\0\0\0\0\0\x03\0\0\0\x01\0\0\0\x01\0\x08\0\x03";
		assert_eq!(sniff("art.psd", psd), Kind::Image);
		// Text-based Radiance HDR wins over the text heuristic even under `.txt`.
		let hdr = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 1\n";
		assert_eq!(sniff("env.hdr", hdr), Kind::Image);
		assert_eq!(sniff("env.txt", hdr), Kind::Image);
		// TGA without a TGA 2.0 footer: extension fallback validates the header.
		let tga = [0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1, 0, 24, 0x20, 0, 0, 255, 255, 0, 0];
		assert_eq!(sniff("tex.tga", &tga), Kind::Image);
		assert_eq!(sniff("tex.targa", &tga), Kind::Image);
		assert_eq!(sniff("tex.bin", &tga), Kind::Hex);
		assert_eq!(sniff("fake.tga", b"not really a tga\n"), Kind::Code);
		assert_eq!(sniff("bad.tga", b"\0\x09\xff\0garbage"), Kind::Hex);
		// Compressed SVG (`.svgz`): gzip + svgz extension.
		let gz = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
		assert_eq!(sniff("icon.svgz", gz), Kind::Image);
		assert_eq!(sniff("fake.svgz", b"not gzipped\n"), Kind::Code);
	}

	#[test]
	fn nul_past_the_sniff_window_is_text() {
		let mut text = vec![b'a'; SNIFF_LEN];
		text.push(0);
		assert_eq!(sniff(Path::new("log.txt"), &text), Kind::Code);
	}

	#[test]
	fn magic_rules_table_is_ordered_and_delegates_to_doc_import() {
		assert_eq!(MAGIC_RULES.first().map(|r| r.name), Some("raster-image"));
		assert!(MAGIC_RULES.iter().any(|r| r.name == "gzip-wrapper"));
		assert!(MAGIC_RULES.iter().any(|r| r.name == "doc-import"));
		// DOCX verifies through `doc_import::matches`.
		assert_eq!(sniff(Path::new("memo.docx"), b"PK\x03\x04\0\0"), Kind::Document);
		assert_eq!(sniff(Path::new("memo.docx"), b"plain text\n"), Kind::Code);
		assert_eq!(sniff(Path::new("memo.docx"), b"\0\x01\x02\x03"), Kind::Hex);
		// Unsupported extension keeps Kind::Unsupported even for text content.
		assert_eq!(sniff(Path::new("app.exe"), b"plain text\n"), Kind::Unsupported);
	}

	#[test]
	fn archive_formats_sniff_without_hijacking_specific_kinds() {
		let zip = b"PK\x03\x04\x14\0\0\0\0\0";
		let gz = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
		let bz2 = b"BZh9\x31\x41\x59\x26\x53\x59";
		let xz = b"\xfd7zXZ\x00\x00\x04";
		let zst = b"\x28\xb5\x2f\xfd\x00\x58";
		let sevenz = b"7z\xbc\xaf\x27\x1c\x00\x04";
		let rar = b"Rar!\x1a\x07\x01\x00";
		let cab = b"MSCF\0\0\0\0\x20\0\0\0";
		let rpm = b"\xed\xab\xee\xdb\x03\x00";
		let ar = b"!<arch>\ndebian-binary   0           0     0     644     4         `\n2.0\n";
		let asar = b"\x04\x00\x00\x00\x10\x00\x00\x00\x0c\x00\x00\x00\x08\x00\x00\x00{}";
		let mut tar = vec![0u8; 512];
		tar[..9].copy_from_slice(b"hello.txt");
		tar[257..262].copy_from_slice(b"ustar");
		let iso = vec![0u8; 64];

		for (name, head) in [
			("bundle.zip", zip.as_slice()),
			("app.jar", zip.as_slice()),
			("site.war", zip.as_slice()),
			("pkg.whl", zip.as_slice()),
			("app.apk", zip.as_slice()),
			("app.ipa", zip.as_slice()),
			("pkg.nupkg", zip.as_slice()),
			("ext.vsix", zip.as_slice()),
			("foo.crate", gz.as_slice()),
			("backup.tar", tar.as_slice()),
			("backup.tar.gz", gz.as_slice()),
			("backup.tgz", gz.as_slice()),
			("backup.tar.zst", zst.as_slice()),
			("backup.tar.bz2", bz2.as_slice()),
			("backup.tar.xz", xz.as_slice()),
			("files.rar", rar.as_slice()),
			("files.7z", sevenz.as_slice()),
			("disk.iso", iso.as_slice()),
			("driver.cab", cab.as_slice()),
			("pkg.deb", ar.as_slice()),
			("pkg.rpm", rpm.as_slice()),
			("app.asar", asar.as_slice()),
			("log.gz", gz.as_slice()),
			("log.bz2", bz2.as_slice()),
			("log.xz", xz.as_slice()),
			("log.zst", zst.as_slice()),
		] {
			assert_eq!(sniff(Path::new(name), head), Kind::Archive, "{name}");
		}

		// Plain text masquerading as an archive falls back to Code; random binary
		// to Hex.
		assert_eq!(sniff(Path::new("fake.zip"), b"plain text\n"), Kind::Code);
		assert_eq!(sniff(Path::new("bad.zip"), b"\0\x01\x02\x03"), Kind::Hex);

		// Specific ZIP/gzip formats must NEVER be hijacked by Archive.
		assert_eq!(sniff(Path::new("report.docx"), zip), Kind::Document);
		assert_eq!(sniff(Path::new("scene.usdz"), zip), Kind::Model);
		assert_eq!(sniff(Path::new("logo.svgz"), gz), Kind::Image);
		assert_eq!(sniff(Path::new("scan.ply.gz"), gz), Kind::Model);
		assert_eq!(sniff(Path::new("ls.1.gz"), gz), Kind::Markup);
		for name in ["budget.xlsx", "deck.pptx", "book.epub", "doc.odt", "sheet.ods", "part.3mf"] {
			assert_ne!(sniff(Path::new(name), zip), Kind::Archive, "{name}");
		}
	}

	#[test]
	fn diagram_formats_sniff_as_diagram_when_text_and_hex_when_binary() {
		for (name, head) in [
			("flow.mmd", b"flowchart LR\n  A --> B\n".as_slice()),
			("arch.mermaid", b"sequenceDiagram\n  A->>B: hi\n".as_slice()),
			("deps.dot", b"digraph G { a -> b; }\n".as_slice()),
			("graph.gv", b"graph U { x -- y; }\n".as_slice()),
		] {
			assert_eq!(sniff(Path::new(name), head), Kind::Diagram, "{name}");
			assert_eq!(sniff(Path::new(name), b"\0\x01\x02\x03"), Kind::Hex, "{name}");
		}
	}

	#[test]
	fn executables_sniff_as_unsupported_without_hijacking_wavefront_or_java() {
		// ELF, Mach-O, Fat Mach-O, PE, WebAssembly -> Kind::Unsupported
		assert_eq!(
			sniff(Path::new("bin"), b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0"),
			Kind::Unsupported
		);
		assert_eq!(sniff(Path::new("bin"), b"\xcf\xfa\xed\xfe\x0c\0\0\x01"), Kind::Unsupported);
		assert_eq!(sniff(Path::new("fat"), b"\xca\xfe\xba\xbe\0\0\0\x02"), Kind::Unsupported);
		assert_eq!(sniff(Path::new("fat64"), b"\xca\xfe\xba\xbf\0\0\0\x02"), Kind::Unsupported);
		assert_eq!(
			sniff(Path::new("mod.wasm"), b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0"),
			Kind::Unsupported
		);

		let mut pe = vec![0u8; 72];
		pe[..2].copy_from_slice(b"MZ");
		pe[60..64].copy_from_slice(&64u32.to_le_bytes());
		pe[64..68].copy_from_slice(b"PE\0\0");
		assert_eq!(sniff(Path::new("app.bin"), &pe), Kind::Unsupported);

		// COFF `.obj` / `.o` -> Kind::Unsupported; Wavefront text `.obj` stays
		// Kind::Model.
		let coff = b"\x64\x86\x03\0\0\0\0\0.text\0\0\0";
		assert_eq!(sniff(Path::new("main.obj"), coff), Kind::Unsupported);
		assert_eq!(sniff(Path::new("main.o"), coff), Kind::Unsupported);
		assert_eq!(sniff(Path::new("house.obj"), b"v 0 0 0\nv 1 0 0\n"), Kind::Model);

		// Java `.class` (0xcafe_babe + major >= 45) must NOT match Fat Mach-O.
		let java17 = b"\xca\xfe\xba\xbe\x00\x00\x00\x3d\x00\x10\x0a\x00\x02\x00\x03";
		assert_eq!(crate::facts_exec::sniff_magic(Path::new("Main.class"), java17), None);
		assert_eq!(sniff(Path::new("java17.bin"), java17), Kind::Hex);
	}

	#[test]
	fn threemf_and_amf_route_by_name_and_content() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);
		let zip = b"PK\x03\x04\x14\0\0\0\0\0";
		let gz = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
		let amf_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<amf unit=\"millimeter\"><object id=\"0\"/></amf>";

		assert_eq!(sniff("part.3mf", zip), Kind::Model);
		assert_eq!(sniff("PART.3MF", zip), Kind::Model);
		assert_eq!(sniff("fake.3mf", b"plain text\n"), Kind::Code);
		assert_eq!(sniff("bad.3mf", b"\0\x01\x02garbage"), Kind::Hex);

		assert_eq!(sniff("part.amf", amf_xml), Kind::Model);
		assert_eq!(sniff("part.amf", zip), Kind::Model);
		assert_eq!(sniff("notes.txt", amf_xml), Kind::Model);
		assert_eq!(sniff("fake.amf", b"plain text\n"), Kind::Code);
		assert_eq!(sniff("bad.amf", b"\0\x01\x02garbage"), Kind::Hex);
		assert_eq!(sniff("part.amf.gz", gz), Kind::Model);
	}

	#[test]
	fn x3d_off_and_pointclouds_route_by_name_and_content() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);
		let gz = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
		let x3d = b"<?xml version=\"1.0\"?><X3D version=\"3.3\"><Scene/></X3D>";
		let off = b"OFF\n4 1 0\n0 0 0\n";
		let pcd = b"# .PCD v0.7\nVERSION 0.7\nFIELDS x y z\nSIZE 4 4 4\nTYPE F F F\n";
		let las = b"LASF\0\0\0\0\0\0\0\0";

		assert_eq!(sniff("scene.x3d", x3d), Kind::Model);
		assert_eq!(sniff("scene.xml", x3d), Kind::Model);
		assert_eq!(sniff("scene.x3dz", gz), Kind::Model);
		assert_eq!(sniff("scene.x3dz", x3d), Kind::Model);
		assert_eq!(sniff("fake.x3d", b"not xml\n"), Kind::Code);

		assert_eq!(sniff("mesh.off", off), Kind::Model);
		assert_eq!(sniff("mesh.txt", off), Kind::Model);
		assert_eq!(sniff("fake.off", b"OFF duty today\n"), Kind::Code);

		assert_eq!(sniff("cloud.pcd", pcd), Kind::Model);
		assert_eq!(sniff("cloud.txt", pcd), Kind::Model);
		assert_eq!(sniff("lidar.las", las), Kind::Model);
		assert_eq!(sniff("lidar.bin", las), Kind::Model);

		assert_eq!(sniff("scan.xyz", b"1.0 2.0 3.0\n4.0 5.0 6.0\n"), Kind::Model);
		assert_eq!(sniff("scan.pts", b"2\n1.0 2.0 3.0 100 255 0 0\n"), Kind::Model);
		assert_eq!(sniff("fake.xyz", b"hello world\n"), Kind::Code);
		assert_eq!(sniff("bad.xyz", b"\0\x01\x02garbage"), Kind::Hex);
		assert_eq!(sniff("scan.xyz.gz", gz), Kind::Model);
		assert_eq!(sniff("lidar.las.gz", gz), Kind::Model);
	}

	#[test]
	fn slides_pptx_verifies_zip_magic() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);
		assert_eq!(sniff("deck.pptx", b"PK\x03\x04\x14\0\0\0"), Kind::Slides);
		assert_eq!(sniff("DECK.PPTX", b"PK\x03\x04\x14\0\0\0"), Kind::Slides);
		assert_eq!(sniff("fake.pptx", b"plain text\n"), Kind::Code);
		assert_eq!(sniff("bad.pptx", b"\0\x01\x02\x03"), Kind::Hex);
	}

	#[test]
	fn font_formats_sniff_by_magic_and_reject_spoofed_files() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);
		// Valid TrueType SFNT header (numTables=1, searchRange=16,
		// entrySelector=0, rangeShift=0, tag="head").
		let ttf = b"\x00\x01\x00\x00\x00\x01\x00\x10\x00\x00\x00\x00head";
		let otf = b"OTTO\x00\x01\x00\x10\x00\x00\x00\x00CFF ";
		let ttc = b"ttcf\x00\x01\x00\x00\x00\x00\x00\x02";
		let woff = b"wOFF\x00\x01\x00\x00\x00\x00\x01\x00";
		let woff2 = b"wOF2\x00\x01\x00\x00\x00\x00\x01\x00";

		assert_eq!(sniff("Geist.ttf", ttf), Kind::Font);
		assert_eq!(sniff("mystery.bin", ttf), Kind::Font);
		assert_eq!(sniff("Inter.otf", otf), Kind::Font);
		assert_eq!(sniff("mystery.bin", otf), Kind::Font);
		assert_eq!(sniff("PingFang.ttc", ttc), Kind::Font);
		assert_eq!(sniff("Noto.otc", ttc), Kind::Font);
		assert_eq!(sniff("mystery.bin", ttc), Kind::Font);
		assert_eq!(sniff("web.woff", woff), Kind::Font);
		assert_eq!(sniff("mystery.bin", woff), Kind::Font);
		assert_eq!(sniff("web.woff2", woff2), Kind::Font);
		assert_eq!(sniff("mystery.bin", woff2), Kind::Font);

		// Plain text starting with "OTTO" is still text; fake font files fall
		// back cleanly.
		assert_eq!(sniff("notes.txt", b"OTTO is a German name.\n"), Kind::Code);
		assert_eq!(sniff("fake.ttf", b"not a font\n"), Kind::Code);
		assert_eq!(sniff("bad.woff2", b"\0\x02\x03\x04garbage"), Kind::Hex);
	}

	#[test]
	fn audio_and_video_formats_sniff_by_magic() {
		let sniff = |name: &str, head: &[u8]| super::sniff(Path::new(name), head);

		// Audio magic headers -> Kind::Audio.
		assert_eq!(sniff("blob.bin", b"RIFF\x24\0\0\0WAVEfmt "), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"fLaC\0\0\0\x22"), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"OggS\0\x02\0\0"), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"ID3\x03\0\0\0\0\0\x10"), Kind::Audio);
		assert_eq!(sniff("blob.bin", &[0xff, 0xfb, 0x90, 0x00]), Kind::Audio);
		assert_eq!(sniff("blob.bin", &[0xff, 0xf3, 0x48, 0x00]), Kind::Audio);
		assert_eq!(sniff("blob.bin", &[0xff, 0xf2, 0x48, 0x00]), Kind::Audio);
		assert_eq!(sniff("blob.bin", &[0xff, 0xfa, 0x90, 0x00]), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypM4A \0\0\0\0"), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypM4B \0\0\0\0"), Kind::Audio);
		assert_eq!(sniff("song.m4a", b"\0\0\0\x18ftypisom\0\0\0\0"), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"FORM\0\0\0\x20AIFFCOMM"), Kind::Audio);
		assert_eq!(sniff("blob.bin", b"caff\0\x01\0\0desc"), Kind::Audio);

		// Video magic headers -> Kind::Video.
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypmp42\0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypisom\0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypiso2\0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypqt  \0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypM4V \0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftypav01\0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\0\0\0\x18ftyp3gp5\0\0\0\0"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\x1a\x45\xdf\xa3\x93\x42\x82\x84webm"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska"), Kind::Video);
		assert_eq!(sniff("blob.bin", b"RIFF\x24\0\0\0AVI LIST"), Kind::Video);

		// Plain text must not false-positive as audio or video.
		assert_eq!(sniff("notes.txt", b"caffeine log\n"), Kind::Code);
		assert_eq!(sniff("notes.txt", b"ID3 is a tag format.\n"), Kind::Code);
		assert_eq!(sniff("fake.mp3", b"not an mp3\n"), Kind::Code);
		assert_eq!(sniff("fake.mp4", b"not an mp4\n"), Kind::Code);
	}
}
