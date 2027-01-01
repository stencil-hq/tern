//! `file://` URI ↔ filesystem path conversions compliant with RFC 8089 and LSP.

use std::path::{Path, PathBuf};

use crate::LspError;

/// Converts an absolute filesystem path into a `file://` URI string.
#[must_use]
pub fn path_to_uri(path: &Path) -> String {
	let raw = path.to_string_lossy();
	let normalized = raw.replace('\\', "/");
	let mut out = String::with_capacity(normalized.len() + 16);
	out.push_str("file://");
	if !normalized.starts_with('/') {
		// Windows drive letter path like `C:/foo` → `file:///C:/foo`.
		out.push('/');
	}
	for byte in normalized.bytes() {
		let keep = matches!(
			byte,
			b'A'..=b'Z'
				| b'a'..=b'z'
				| b'0'..=b'9'
				| b'-'
				| b'.'
				| b'_'
				| b'~'
				| b'/'
				| b':'
		);
		if keep {
			out.push(byte as char);
		} else {
			use std::fmt::Write as _;
			let _ = write!(out, "%{byte:02X}");
		}
	}
	out
}

/// Converts a `file://` URI back into a filesystem [`PathBuf`].
pub fn uri_to_path(uri: &str) -> Result<PathBuf, LspError> {
	let invalid = || LspError::InvalidUri(uri.to_owned());
	let rest = uri.strip_prefix("file://").ok_or_else(invalid)?;
	let without_fragment = rest.split('#').next().unwrap_or(rest);
	let without_query = without_fragment
		.split('?')
		.next()
		.unwrap_or(without_fragment);
	// RFC 8089: only an empty authority or `localhost` maps to a local path.
	let (authority, path_tail) = without_query.split_once('/').ok_or_else(invalid)?;
	if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
		return Err(invalid());
	}
	let path_part = format!("/{path_tail}");
	let decoded = percent_decode(&path_part).map_err(|_| invalid())?;
	if decoded.contains('\0') {
		return Err(invalid());
	}
	// Reject Windows UNC / device network-share paths (e.g. `//server/share` or
	// `\\server\share`) even when the URI authority is empty or `localhost`.
	let is_unc = decoded.starts_with("//")
		|| decoded.starts_with("\\\\")
		|| decoded.starts_with("/\\\\")
		|| decoded.to_ascii_lowercase().starts_with("/\\?\\unc\\")
		|| decoded.to_ascii_lowercase().starts_with("\\\\?\\unc\\");
	if is_unc {
		return Err(invalid());
	}
	// On Windows, `file:///C:/foo` decodes to `/C:/foo`; strip leading slash
	// before a drive letter.
	let bytes = decoded.as_bytes();
	let has_windows_drive =
		bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':';
	let normalized = if has_windows_drive && cfg!(windows) {
		&decoded[1..]
	} else {
		decoded.as_str()
	};
	// Accept absolute paths for either POSIX (`/foo`) or Windows drive
	// (`C:/foo`) hosts regardless of the viewer OS.
	let is_valid_abs = has_windows_drive || normalized.starts_with('/');
	if !is_valid_abs || normalized.split(['/', '\\']).any(|segment| segment == "..") {
		return Err(invalid());
	}
	Ok(PathBuf::from(normalized))
}

/// Percent-decodes a UTF-8 URI path component.
fn percent_decode(input: &str) -> Result<String, LspError> {
	let bytes = input.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'%' {
			if i + 2 >= bytes.len() {
				return Err(LspError::InvalidUri(input.to_owned()));
			}
			let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) else {
				return Err(LspError::InvalidUri(input.to_owned()));
			};
			out.push((h << 4) | l);
			i += 3;
			continue;
		}
		out.push(bytes[i]);
		i += 1;
	}
	String::from_utf8(out).map_err(|_| LspError::InvalidUri(input.to_owned()))
}

const fn hex_val(b: u8) -> Option<u8> {
	match b {
		b'0'..=b'9' => Some(b - b'0'),
		b'a'..=b'f' => Some(b - b'a' + 10),
		b'A'..=b'F' => Some(b - b'A' + 10),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn unix_path_roundtrip_with_spaces_and_unicode() {
		let path = Path::new("/tmp/my project/café/main.rs");
		let uri = path_to_uri(path);
		assert!(uri.starts_with("file:///tmp/my%20project/"));
		assert_eq!(uri_to_path(&uri).unwrap(), path);
	}

	#[test]
	fn localhost_authority_is_accepted() {
		let p = uri_to_path("file://localhost/usr/local/src/lib.rs").unwrap();
		assert_eq!(p, Path::new("/usr/local/src/lib.rs"));
	}

	#[test]
	fn non_file_uri_errors() {
		assert!(
			uri_to_path(concat!("https", "://[example.com/a.rs](https://example.com/a.rs)")).is_err()
		);
	}

	#[test]
	fn rejects_remote_authorities_traversal_nul_and_malformed_escapes() {
		for bad in [
			"file://../../etc/passwd",
			"file:///tmp/../etc/passwd",
			"file:///tmp/%2e%2e/etc/passwd",
			"file:///tmp\\..\\etc\\passwd",
			"file://attacker.invalid/share/evil.rs",
			"file:////server/share/evil.rs",
			"file:///%5C%5Cserver%5Cshare%5Cevil.rs",
			"file:///tmp/a%00b.rs",
			"file:///tmp/bad%2",
			"file:///tmp/bad%ZZ.rs",
			"file://localhost",
		] {
			assert!(uri_to_path(bad).is_err(), "{bad:?}");
		}
		assert_eq!(
			uri_to_path("file://LOCALHOST/tmp/lib.rs?v=1#L42").unwrap(),
			Path::new("/tmp/lib.rs")
		);
		assert_eq!(uri_to_path("file:///tmp/lib.rs?v=1#L42").unwrap(), Path::new("/tmp/lib.rs"));
		assert!(uri_to_path("file:///C:/src/lib.rs").is_ok());
	}
}
