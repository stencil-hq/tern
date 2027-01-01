//! Profile sessions' payloads ([`super::wire::Request::Profile`],
//! [`super::wire::Reply::Profile`]): JSON, as process sessions' are.
//!
//! A window profiling a process on another host (a browser tab's serving
//! machine, a remote host) asks that host's daemon to record it
//! ([`ProfileRequest::Record`]). The recording belongs to the daemon, under
//! its [`Key`], not to the session: it outlives link drops and the window
//! that started it, and any window follows it ([`ProfileRequest::Watch`]).
//! The daemon writes the profile into its own cache and says where
//! ([`Recorded`]); windows read the file through the host's file hub. Built
//! on every target: the window side runs everywhere.

#[cfg(native)]
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A recording's identity: its block and when it started (Unix ms, the
/// starting window's clock); unique within the host's session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Key {
	/// The profile block.
	pub block: u64,
	/// When it started (Unix ms).
	pub since: u64,
}

/// What a window asks a profile session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileRequest {
	/// Record `pid` for up to `secs` (clamped to 1..=3600) under `key`.
	///
	/// The host names the file in its cache and removes `forget` (the
	/// block's previous file, only when it is in that cache). A key the
	/// host already has is followed instead (a replay after a reconnect).
	Record {
		/// The recording.
		key:     Key,
		/// The process.
		pid:     u32,
		/// Its name (for the file's).
		process: String,
		/// The longest it samples (s).
		secs:    u32,
		/// The block's previous file, on the host.
		forget:  Option<String>,
	},
	/// Follow the recording under `key` (another window's, or this one's
	/// after the host answered once).
	Watch {
		/// The recording.
		key: Key,
	},
	/// End sampling now; keep what was sampled.
	Stop,
	/// Drop the recording and its file.
	Cancel,
	/// Stop following; the recording goes on.
	Close,
}

/// What a profile session reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileReply {
	/// The recording runs, writing `path` (the host's).
	Started {
		/// The profile's file on the host.
		path: String,
	},
	/// Sampling so far (stopping once asked), or reading.
	Progress(Progress),
	/// It ended: the file and how long it sampled, or why there is none.
	Done(Result<Recorded, Failure>),
	/// The host has no recording under the key (its Tern restarted, or it
	/// ended over a minute ago).
	Unknown,
	/// The host records nothing for this session (too many), and why.
	Refused(String),
}

/// How far a recording on the host is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Progress {
	/// Sampling for `elapsed_ms` so far.
	Sampling {
		/// Time since it started (ms).
		elapsed_ms: u64,
		/// Stop was asked.
		stopping:   bool,
	},
	/// Sampling is over; the profiler names frames and the file is read.
	Reading,
}

/// A recording that ended with a profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
	/// The profile's file on the host.
	pub path: String,
	/// How long it sampled (ms).
	pub ms:   u64,
}

/// Why a recording ended without a profile, as the block shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
	/// One sentence.
	pub title:  String,
	/// The tool's message or what to do.
	pub detail: String,
}

impl Failure {
	/// A recording someone canceled.
	pub fn canceled() -> Self {
		Self {
			title:  String::from("The recording was canceled"),
			detail: String::from("Someone canceled it before it finished."),
		}
	}
}

impl From<&crate::profiling::Error> for Failure {
	fn from(error: &crate::profiling::Error) -> Self {
		Self { title: error.title().to_owned(), detail: error.detail().to_owned() }
	}
}

/// Where a profile of `process` (`pid`) recorded at `since` goes on this
/// machine: `<cache>/profiles/<process>-<pid>-<since>.<ext>`.
#[cfg(native)]
pub fn profile_path(process: &str, pid: u32, since: u64) -> Option<PathBuf> {
	let dir = stencil_os::user::Env::current()
		.cache_dir("Tern")?
		.join("profiles");
	let name: String = process
		.chars()
		.map(|c| {
			if c.is_alphanumeric() || c == '-' || c == '_' {
				c
			} else {
				'_'
			}
		})
		.take(48)
		.collect();
	Some(dir.join(format!("{name}-{pid}-{since}.{}", crate::profiling::EXTENSION)))
}

/// Removes `path` when it is a profile Tern recorded (in this machine's
/// cache's `profiles` folder).
#[cfg(native)]
pub fn forget(path: &Path) {
	if let Some(cache) = stencil_os::user::Env::current().cache_dir("Tern") {
		forget_in(&cache.join("profiles"), path);
	}
}

/// Removes `path` only when it resolves to a regular file directly inside
/// `profiles_dir`, rejecting symlink escapes and traversal outside it.
#[cfg(native)]
fn forget_in(profiles_dir: &Path, path: &Path) {
	let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
		return;
	};
	let (Ok(root), Ok(canonical_parent)) =
		(std::fs::canonicalize(profiles_dir), std::fs::canonicalize(parent))
	else {
		return;
	};
	if canonical_parent != root {
		return;
	}
	let target = root.join(file_name);
	let Ok(meta) = std::fs::symlink_metadata(&target) else {
		return;
	};
	if !meta.file_type().is_file() {
		return;
	}
	if let Err(err) = std::fs::remove_file(&target)
		&& err.kind() != std::io::ErrorKind::NotFound
	{
		tracing::debug!(error = %err, "cannot remove an old profile");
	}
}

#[cfg(all(test, native))]
mod tests {
	use super::*;

	#[test]
	fn forget_in_removes_direct_profile_and_blocks_traversal() {
		let tmp = tempfile::tempdir().expect("tempdir");
		let profiles = tmp.path().join("profiles");
		std::fs::create_dir_all(&profiles).expect("profiles dir");

		let inside = profiles.join("app-1-2.json");
		let outside = tmp.path().join("keep.txt");
		std::fs::write(&inside, b"ok").expect("write inside");
		std::fs::write(&outside, b"keep").expect("write outside");

		// Lexical `..` traversal must not delete `outside`.
		forget_in(&profiles, &profiles.join("../keep.txt"));
		assert!(outside.exists(), "traversal must not delete outside file");

		// Symlinked subdirectory must not delete `outside`.
		#[cfg(unix)]
		{
			let link_dir = profiles.join("sub");
			std::os::unix::fs::symlink(tmp.path(), &link_dir).expect("symlink dir");
			forget_in(&profiles, &link_dir.join("keep.txt"));
			assert!(outside.exists(), "symlink dir must not delete outside file");
		}

		// Direct regular profile inside `profiles` is removed (including when
		// the cache root path itself contains `..`).
		std::fs::create_dir_all(tmp.path().join("a")).expect("subdir");
		forget_in(&profiles, &tmp.path().join("a/../profiles/app-1-2.json"));
		assert!(!inside.exists(), "direct profile should be removed");
	}
}
