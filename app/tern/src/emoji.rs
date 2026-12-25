//! Custom emoji: the pictures in the `emoji` folder beside `settings.json`
//! (`~/Library/Application Support/Tern/emoji/froge.png`), which rendered
//! Markdown draws for their shortcodes (`:froge:`).
//!
//! A picture is a PNG, GIF, WebP, JPEG or SVG file named for its emoji: its
//! file stem in lowercase is the name, and a shortcode can only write names
//! of lowercase ASCII letters, digits, `_`, `+` and `-`. Of two pictures
//! with one name the first by file name is drawn. An animated one shows its
//! first frame, as Markdown's images do.
//!
//! Nothing is read until Markdown holds a shortcode: the folder is listed the
//! first time one asks ([`known`]) and again once its modification time has
//! moved (a picture added, removed or renamed), so asking costs one `stat`.
//! A picture replaced in place is read again by the image cache, which keys
//! files by their modification time.

use std::{
	path::{Path, PathBuf},
	time::SystemTime,
};

use parking_lot::Mutex;
use stencil_hash::HashMap;

/// The file extensions of the pictures read, in lowercase.
const EXTENSIONS: [&str; 6] = ["png", "gif", "webp", "jpg", "jpeg", "svg"];

/// The folder as last listed.
static INDEX: Mutex<Option<Index>> = Mutex::new(None);

/// A listing of an emoji folder.
struct Index {
	/// The folder.
	dir:   PathBuf,
	/// Its modification time then; `None` when it could not be read.
	stamp: Option<SystemTime>,
	/// Its pictures by emoji name.
	files: HashMap<Box<str>, PathBuf>,
}

/// The emoji folder: `emoji/` beside `settings.json`; `None` without a
/// configuration directory.
pub fn folder() -> Option<PathBuf> {
	crate::settings::config_dir().map(|dir| dir.join("emoji"))
}

/// Whether the folder holds an emoji named `name`.
pub fn known(name: &str) -> bool {
	listed(|files| files.contains_key(name)).unwrap_or(false)
}

/// The picture of the emoji named `name`.
pub fn picture(name: &str) -> Option<PathBuf> {
	listed(|files| files.get(name).cloned()).flatten()
}

/// Calls `f` with the folder's pictures by emoji name, listing it first when
/// it changed; `None` without a folder.
fn listed<R>(f: impl FnOnce(&HashMap<Box<str>, PathBuf>) -> R) -> Option<R> {
	let dir = folder()?;
	let stamp = std::fs::metadata(&dir)
		.and_then(|meta| meta.modified())
		.ok();
	let mut last = INDEX.lock();
	let index = match &mut *last {
		Some(index) if index.dir == dir && index.stamp == stamp => index,
		stale => {
			// A folder that is not there has no pictures to list.
			let files = stamp.map_or_default(|_| pictures(&dir));
			stale.insert(Index { dir, stamp, files })
		},
	};
	Some(f(&index.files))
}

/// The picture files in `dir` by emoji name ([`name_of`]); of several with
/// one name, the first by file name.
fn pictures(dir: &Path) -> HashMap<Box<str>, PathBuf> {
	let _span = tracing::debug_span!("emoji_list").entered();
	let mut paths: Vec<PathBuf> = match std::fs::read_dir(dir) {
		Ok(entries) => entries
			.flatten()
			.filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_dir()))
			.map(|entry| entry.path())
			.collect(),
		Err(e) => {
			tracing::debug!(error = %e, "emoji folder unreadable");
			return HashMap::default();
		},
	};
	paths.sort_unstable();
	let mut files = HashMap::default();
	for path in paths {
		if let Some(name) = name_of(&path) {
			files.entry(name).or_insert(path);
		}
	}
	files
}

/// The emoji a picture file is named for: its stem in lowercase, when its
/// extension is a picture's ([`EXTENSIONS`], in any case).
fn name_of(path: &Path) -> Option<Box<str>> {
	let extension = path.extension()?.to_str()?;
	if !EXTENSIONS
		.iter()
		.any(|known| extension.eq_ignore_ascii_case(known))
	{
		return None;
	}
	Some(path.file_stem()?.to_str()?.to_lowercase().into())
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Stems are names whatever their case, only picture files are listed,
	/// and two pictures of one name draw the first by file name.
	#[test]
	fn pictures_are_listed_by_lowercase_stem() {
		let dir = tempfile::tempdir().unwrap();
		for file in ["Froge.PNG", "froge-rude.gif", "froge.webp", "notes.txt", "+1.svg", "bare"] {
			std::fs::write(dir.path().join(file), b"").unwrap();
		}
		std::fs::create_dir(dir.path().join("pack.png")).unwrap();
		let files = pictures(dir.path());
		let mut names: Vec<&str> = files.keys().map(|name| &**name).collect();
		names.sort_unstable();
		assert_eq!(names, ["+1", "froge", "froge-rude"]);
		assert_eq!(files["froge"], dir.path().join("Froge.PNG"));
	}

	/// Nothing is known without a folder, and the folder is listed again
	/// when it appears and when it goes.
	#[test]
	fn the_folder_is_read_again_when_it_changes() {
		let dir = tempfile::tempdir().unwrap();
		// SAFETY: nextest runs each test in its own process, so no other
		// thread reads the environment while this one writes it.
		unsafe { std::env::set_var(crate::settings::CONFIG_DIR_ENV, dir.path()) };
		assert!(!known("froge"));
		let emoji = dir.path().join("emoji");
		std::fs::create_dir(&emoji).unwrap();
		std::fs::write(emoji.join("froge.png"), b"").unwrap();
		assert!(known("froge") && !known("frog"));
		assert_eq!(picture("froge"), Some(emoji.join("froge.png")));
		std::fs::remove_dir_all(&emoji).unwrap();
		assert!(!known("froge"));
	}
}
