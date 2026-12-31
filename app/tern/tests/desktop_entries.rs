//! The desktop entries the `.rpm` and `.deb` install (`assets/linux`), which
//! `tools/build/package-tern-linux.sh` ships without running Tern, against
//! what `tern register` writes for one user.
#![cfg(target_os = "linux")]

use std::{
	collections::BTreeMap,
	fs,
	path::{Path, PathBuf},
	process::Command,
};

use crate::checkout::{crate_dir, tern};

/// The files under `folders` of `dir` by relative path.
fn entries(dir: &Path, folders: &[&str]) -> BTreeMap<PathBuf, String> {
	let mut found = BTreeMap::new();
	let mut pending: Vec<PathBuf> = folders.iter().map(|folder| dir.join(folder)).collect();
	while let Some(parent) = pending.pop() {
		for entry in fs::read_dir(&parent).expect("a data folder") {
			let path = entry.expect("a data entry").path();
			if path.is_dir() {
				pending.push(path);
			} else {
				let text = fs::read_to_string(&path).expect("a desktop entry");
				let name = path
					.strip_prefix(dir)
					.expect("a path in the folder")
					.to_owned();
				found.insert(name, text);
			}
		}
	}
	found
}

#[test]
fn the_packages_desktop_entries_are_what_tern_register_writes() {
	let temp = tempfile::tempdir().expect("a temporary folder");
	let home = temp.path();
	let exe = tern().canonicalize().expect("the tern binary");
	// No desktop's tools or defaults: only what Tern writes itself.
	let output = Command::new(&exe)
		.arg("register")
		.env_clear()
		.env("HOME", home)
		.env("XDG_DATA_HOME", home.join("data"))
		.env("XDG_CONFIG_HOME", home.join("config"))
		.env("XDG_DATA_DIRS", home)
		.env("XDG_CONFIG_DIRS", home)
		.env("PATH", "/nonexistent")
		.env("LC_ALL", "C")
		.output()
		.expect("running tern register");
	assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

	let folders = ["applications", "xfce4"];
	let mut written = entries(&home.join("data"), &folders);
	let exe = exe.to_str().expect("a UTF-8 path");
	for text in written.values_mut() {
		*text = text.replace(exe, "/usr/bin/tern");
	}
	let shipped = entries(&crate_dir().join("assets/linux"), &folders);
	assert_eq!(shipped, written, "run `just tern-desktop-entries` and commit app/tern/assets/linux");
}
