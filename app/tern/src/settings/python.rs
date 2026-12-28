//! Python interpreter preferences for local files: the chosen interpreter per
//! workspace.
//!
//! An absent choice means automatic: the nearest virtual environment up from
//! the file, else the login `PATH`. Lookup walks up from the file through its
//! parents, so a choice made for a project applies to files below it unless a
//! nested directory records an explicit automatic override.

use std::{
	collections::{BTreeMap, BTreeSet},
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use stencil_settings::settings;

/// Python interpreter preferences.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PythonSettings {
	/// Chosen interpreter for a workspace, keyed by the canonical workspace
	/// root path string. An absent key means automatic selection.
	pub interpreters: BTreeMap<String, PathBuf>,
	/// Workspaces whose explicit **Use automatic** overrides an ancestor's
	/// choice. Checked before [`Self::interpreters`] while walking up.
	#[serde(skip_serializing_if = "BTreeSet::is_empty")]
	pub automatic:    BTreeSet<String>,
}

impl PythonSettings {
	/// Drops empty paths or workspace keys left by hand edits.
	pub fn clamp(&mut self) {
		self
			.interpreters
			.retain(|key, path| !key.trim().is_empty() && !path.as_os_str().is_empty());
		self.automatic.retain(|key| !key.trim().is_empty());
	}

	/// The chosen interpreter for exact `root` (canonical workspace root),
	/// unless `root` holds an explicit Use automatic override.
	pub fn chosen(&self, root: &Path) -> Option<&Path> {
		let key = root.to_string_lossy();
		if self.automatic.contains(key.as_ref()) {
			return None;
		}
		self.interpreters.get(key.as_ref()).map(PathBuf::as_path)
	}

	/// The chosen interpreter for `start` or its nearest ancestor with one.
	/// An explicit Use automatic override stops the walk.
	pub fn chosen_in(&self, start: &Path) -> Option<&Path> {
		if self.interpreters.is_empty() && self.automatic.is_empty() {
			return None;
		}
		for dir in start.ancestors() {
			let key = dir.to_string_lossy();
			if self.automatic.contains(key.as_ref()) {
				return None;
			}
			if let Some(path) = self.interpreters.get(key.as_ref()) {
				return Some(path.as_path());
			}
		}
		None
	}

	/// The chosen interpreter for `file` or the nearest parent directory with
	/// one. Symlinks are resolved when possible; a symlink loop (where
	/// canonicalization fails) falls back to the lexical path's ancestors,
	/// which always terminate.
	pub fn chosen_for(&self, file: &Path) -> Option<&Path> {
		if self.interpreters.is_empty() && self.automatic.is_empty() {
			return None;
		}
		let start = if file.is_dir() {
			file.to_path_buf()
		} else {
			file.parent().unwrap_or(file).to_path_buf()
		};
		let canonical = dunce::canonicalize(&start).unwrap_or(start);
		self.chosen_in(&canonical)
	}

	/// Chooses `interpreter` for `root`, or automatic when `None` (recording
	/// an override when an ancestor may have a choice).
	pub fn set(&mut self, root: &Path, interpreter: Option<&Path>) {
		let key = root.to_string_lossy().into_owned();
		if key.trim().is_empty() {
			return;
		}
		match interpreter {
			Some(path) if !path.as_os_str().is_empty() => {
				self.automatic.remove(&key);
				self.interpreters.insert(key, path.to_path_buf());
			},
			_ => {
				self.interpreters.remove(&key);
				self.automatic.insert(key);
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_workspace_choice_round_trips_and_empty_values_are_dropped() {
		let mut settings = PythonSettings::default();
		let root = Path::new("/src/app");
		settings.set(root, Some(Path::new("/src/app/.venv/bin/python")));
		assert_eq!(settings.chosen(root), Some(Path::new("/src/app/.venv/bin/python")));
		settings.set(root, None);
		assert_eq!(settings.chosen(root), None);
		assert!(
			settings
				.automatic
				.contains(&root.to_string_lossy().into_owned())
		);

		settings
			.interpreters
			.insert(String::new(), PathBuf::from("/usr/bin/python3"));
		settings
			.interpreters
			.insert(String::from("/src/app"), PathBuf::new());
		settings.automatic.insert(String::from("  "));
		settings.clamp();
		assert!(settings.interpreters.is_empty());
		assert_eq!(settings.automatic.len(), 1, "empty keys are dropped");
	}

	#[test]
	fn upward_lookup_uses_the_nearest_choice_and_an_automatic_override_stops() {
		let mut settings = PythonSettings::default();
		let repo = Path::new("/src/app");
		let child = repo.join("pkg");
		let file = child.join("main.py");
		let outer = Path::new("/src/app/.venv/bin/python");
		let inner = Path::new("/src/app/pkg/.venv/bin/python");
		settings.set(repo, Some(outer));
		assert_eq!(settings.chosen_for(&file), Some(outer));
		settings.set(&child, Some(inner));
		assert_eq!(settings.chosen_for(&file), Some(inner));
		settings.set(&child, None);
		assert_eq!(settings.chosen_for(&file), None);
		settings.set(&child, Some(inner));
		assert_eq!(settings.chosen_for(&file), Some(inner));
	}

	#[cfg(unix)]
	#[test]
	fn upward_lookup_resolves_symlinks_and_survives_loops() {
		let tmp = tempfile::tempdir().expect("temp");
		let repo = tmp.path().join("repo");
		std::fs::create_dir_all(repo.join("pkg")).expect("dirs");
		let mut settings = PythonSettings::default();
		let chosen = Path::new("/chosen/python");
		let root = dunce::canonicalize(&repo).expect("canonical repo");
		settings.set(&root, Some(chosen));
		let alias = tmp.path().join("alias");
		std::os::unix::fs::symlink(&repo, &alias).expect("symlink");
		let file = alias.join("pkg/main.py");
		std::fs::write(&file, "pass\n").expect("file");
		assert_eq!(settings.chosen_for(&file), Some(chosen));

		let cycle = tmp.path().join("cycle");
		std::os::unix::fs::symlink(&cycle, &cycle).expect("cycle");
		assert_eq!(settings.chosen_for(&cycle.join("main.py")), None);
	}
}
