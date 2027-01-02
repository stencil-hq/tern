//! Names and host paths for file transfers.

use std::{io, path::PathBuf};

/// Joins a slash-separated name to a directory using the host's separators.
pub(super) fn remote_path(root: &str, rel: &str) -> PathBuf {
	let sep = if root.contains('/') || !root.contains('\\') {
		'/'
	} else {
		'\\'
	};
	let dir = root.trim_end_matches(sep);
	if sep == '/' {
		PathBuf::from(format!("{dir}/{rel}"))
	} else {
		PathBuf::from(format!("{dir}\\{}", rel.replace('/', "\\")))
	}
}

/// Rejects leaves the destination might interpret as a path or a stream.
pub(super) fn validate_leaf(name: &str, root: &str) -> io::Result<()> {
	stencil_files::ops::validate_name(name).map_err(io::Error::other)?;
	if crate::pathlink::windows_absolute(root).is_some()
		&& (name.contains(['\\', ':']) || name.ends_with(['.', ' ']))
	{
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			format!("{name} is not a plain name"),
		));
	}
	Ok(())
}

/// Chooses distinct download names without claiming anything already present.
#[cfg(native)]
pub(super) fn free_names(wanted: &[(String, bool)], taken: impl Fn(&str) -> bool) -> Vec<String> {
	choose(wanted, |name, reserved| {
		taken(name)
			|| reserved
				.iter()
				.any(|other| other.eq_ignore_ascii_case(name))
	})
}

/// Reserves both each upload name and the daemon's temporary `.part` sibling.
pub(super) fn upload_names(wanted: &[(String, bool)], taken: impl Fn(&str) -> bool) -> Vec<String> {
	choose(wanted, |name, reserved| {
		let part = format!("{name}.part");
		taken(name)
			|| taken(&part)
			|| reserved.iter().any(|other| {
				other.eq_ignore_ascii_case(name)
					|| other.eq_ignore_ascii_case(&part)
					|| name
						.split_at_checked(other.len())
						.is_some_and(|(stem, ext)| {
							stem.eq_ignore_ascii_case(other) && ext.eq_ignore_ascii_case(".part")
						})
			})
	})
}

fn choose(wanted: &[(String, bool)], taken: impl Fn(&str, &[String]) -> bool) -> Vec<String> {
	let mut names = Vec::with_capacity(wanted.len());
	for (name, dir) in wanted {
		let busy = |n: &str| taken(n, &names);
		let free = if busy(name) {
			let (stem, ext) = match name.rsplit_once('.') {
				Some((stem, _)) if !dir && !stem.is_empty() => name.split_at(stem.len()),
				_ => (name.as_str(), ""),
			};
			(1..u32::MAX)
				.map(|n| format!("{stem} ({n}){ext}"))
				.find(|n| !busy(n))
				.unwrap_or_else(|| name.clone())
		} else {
			name.clone()
		};
		names.push(free);
	}
	names
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn upload_names_do_not_replace_a_real_file_that_looks_like_a_partial_upload() {
		let wanted =
			["a.txt", "b.txt.part", "b.txt", "A (1).txt.part"].map(|n| (n.to_owned(), false));
		let assigned = upload_names(&wanted, |n| n.eq_ignore_ascii_case("a.txt.part"));
		assert_eq!(assigned, ["a (1).txt", "b.txt.part", "b (1).txt", "A (1).txt (1).part"]);
	}

	#[test]
	fn a_windows_destination_keeps_the_name_in_its_directory() {
		let root = r"C:\Users\me";
		assert!(validate_leaf(r"..\elsewhere", root).is_err());
		assert!(validate_leaf("report.txt:stream", root).is_err());
		assert!(validate_leaf("report.txt.", root).is_err());
		assert!(validate_leaf("résumé 1.txt", root).is_ok());
		assert_eq!(remote_path(root, "résumé 1.txt"), PathBuf::from(r"C:\Users\me\résumé 1.txt"));
	}
}
