//! Where this process's executable is installed, across updates that replace
//! it while it runs.
//!
//! An app's updater renames what it replaces aside, beside the new entry, as
//! `.<name>.old-<stamp>`: the executable, or on macOS the app bundle around
//! it. Linux's [`std::env::current_exe`] follows that rename, so a process of
//! the replaced build sees the backup as its own path. Whatever outlives the
//! process (a launcher entry, a service, the next process, an update's target)
//! must name the installed path instead: [`current`].

use std::{
	io,
	path::{Path, PathBuf},
};

/// The path this process's executable is installed at: its own, or once an
/// update set it aside the one the new build took.
///
/// # Errors
/// The system can't name the executable, or as [`installed`].
pub fn current() -> io::Result<PathBuf> {
	installed(std::env::current_exe()?)
}

/// The path executable `exe` is installed at: `exe` itself unless an update
/// set it aside ([`set_aside`]), else the one it was set aside from.
///
/// # Errors
/// [`io::ErrorKind::NotFound`] when `exe` was set aside and there is no file
/// where it was.
pub fn installed(exe: PathBuf) -> io::Result<PathBuf> {
	let Some(path) = origin(&exe) else {
		return Ok(exe);
	};
	if path.is_file() {
		return Ok(path);
	}
	Err(io::Error::new(
		io::ErrorKind::NotFound,
		stencil_i18n::tr!("exe.not_installed", path = stencil_i18n::Arg::display(&path.display())),
	))
}

/// Whether executable `exe` is one an update set aside: a process running it
/// runs a replaced build.
pub fn set_aside(exe: &Path) -> bool {
	origin(exe).is_some()
}

/// Where `exe` was before an update set it, or the app bundle holding it,
/// aside; `None` when none did. Other folders named that way are the user's.
fn origin(exe: &Path) -> Option<PathBuf> {
	let (aside, name) = exe.ancestors().find_map(|path| {
		// Linux adds ` (deleted)` once the backup is gone; the stamp takes it.
		let (name, _stamp) = path
			.file_name()?
			.to_str()?
			.strip_prefix('.')?
			.rsplit_once(".old-")?;
		let is_bundle = Path::new(name).extension().is_some_and(|e| e == "app");
		(path == exe || is_bundle).then_some((path, name))
	})?;
	let original = aside.with_file_name(name);
	if aside == exe {
		return Some(original);
	}
	Some(original.join(exe.strip_prefix(aside).ok()?))
}

#[cfg(test)]
mod tests {
	use std::fs;

	use super::*;

	#[test]
	fn a_set_aside_executable_is_installed_where_it_was() {
		let tmp = tempfile::tempdir().expect("tmp");
		let tern = tmp.path().join("app");
		let aside = tmp.path().join(".app.old-1798123516");
		let swept = tmp.path().join(".app.old-1798123516 (deleted)");
		assert_eq!(installed(tern.clone()).expect("not set aside"), tern);
		for exe in [&aside, &swept] {
			assert!(set_aside(exe));
			let error = installed(exe.clone()).expect_err("nothing installed there");
			assert_eq!(error.kind(), io::ErrorKind::NotFound);
			assert!(error.to_string().contains(&tern.display().to_string()), "{error}");
		}
		fs::write(&tern, "new build").expect("install");
		for exe in [aside, swept] {
			assert_eq!(installed(exe).expect("installed"), tern);
		}
	}

	#[test]
	fn a_set_aside_bundle_leads_to_the_installed_ones_executable() {
		assert_eq!(
			origin(Path::new("/Applications/.App.app.old-17/Contents/MacOS/app")),
			Some(PathBuf::from("/Applications/App.app/Contents/MacOS/app"))
		);
	}

	#[test]
	fn other_names_are_not_backups() {
		for exe in ["/opt/app/app", "/home/me/.local/app/app", "/home/me/.apps.old-2025/bin/app"] {
			assert!(!set_aside(Path::new(exe)), "{exe}");
		}
	}
}
