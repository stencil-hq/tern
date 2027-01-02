//! Emits the registry used by Android file pickers and shares before the native
//! activity starts.

use std::io::{self, Write as _};

use stencil_filetype::{FileType, mime};

fn main() -> io::Result<()> {
	let mut out = io::BufWriter::new(io::stdout().lock());
	writeln!(out, "package so.stencil.platform;\nfinal class FileMediaCatalog {{")?;
	for (key, value) in [
		("IMAGE", mime::IMAGE_ANY),
		("VIDEO", mime::VIDEO_ANY),
		("JPEG", mime::IMAGE_JPEG),
		("TEXT", mime::TEXT_PLAIN),
		("BINARY", mime::APPLICATION_OCTET_STREAM),
	] {
		writeln!(out, "    static final String {key} = {value:?};")?;
	}
	writeln!(out, "    static String forExtension(String key) {{\n        switch (key) {{")?;
	for &kind in FileType::ALL {
		if kind.extensions().is_empty() || kind.mimes().is_empty() {
			continue;
		}
		for ext in kind.extensions() {
			writeln!(out, "        case {ext:?}:")?;
		}
		writeln!(out, "            return {:?};", kind.mime())?;
	}
	writeln!(out, "        default: return null;\n        }}\n    }}")?;
	writeln!(out, "    static String forType(String key) {{\n        switch (key) {{")?;
	for &kind in FileType::ALL {
		let mut added = false;
		for &mime in kind.mimes() {
			if FileType::from_mime(mime) == Some(kind) {
				writeln!(out, "        case {:?}:", mime.to_ascii_lowercase())?;
				added = true;
			}
		}
		if added {
			if let Some(ext) = kind.extension() {
				writeln!(out, "            return {ext:?};")?;
			} else {
				writeln!(out, "            return null;")?;
			}
		}
	}
	writeln!(out, "        default: return null;\n        }}\n    }}\n}}")
}
