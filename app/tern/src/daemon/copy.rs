//! `tern copy`: text onto the clipboard of the machine whose window shows
//! this terminal.
//!
//! It writes the text to its terminal as an OSC 52 copy ([`osc52`]): the
//! window showing the pane takes it, wherever that window runs. A pane on a
//! host reached with `tern remote` (or a shell reached with `ssh`) thus
//! copies to the clipboard of the machine the user sits at, where the
//! host's own clipboard tools (`pbcopy`, `xclip`) would fill the host's,
//! which nobody there sees.
//!
//! A pane a remote connection starts on a Unix host has a `pbcopy` of
//! Tern's first on its `PATH` ([`remote_pbcopy`]): a script running
//! `tern copy`, so `… | pbcopy` there lands on the viewing machine's
//! clipboard as it does in a pane on that machine. Panes the host's own
//! windows start keep the host's tools.

#[cfg(all(unix, hosts))]
use std::path::{Path, PathBuf};
use std::{
	fs,
	io::{self, Read as _, Write as _},
};

use stencil_encoding::base64::{Engine as _, STANDARD};

#[cfg(all(unix, hosts))]
use super::identity::{Identity, Method};

/// The OSC 52 escape code setting the clipboard to `text`.
pub fn osc52(text: &[u8]) -> Vec<u8> {
	let mut out = b"\x1b]52;c;".to_vec();
	out.extend_from_slice(STANDARD.encode(text).as_bytes());
	out.push(0x07);
	out
}

/// Copies `text` (`None`: standard input, read to its end) to the
/// clipboard of the machine showing this process's terminal.
///
/// # Errors
/// When standard input can't be read or the process has no terminal to
/// write to.
pub fn copy(text: Option<&str>) -> io::Result<()> {
	let text = if let Some(text) = text {
		text.as_bytes().to_vec()
	} else {
		let mut read = Vec::new();
		io::stdin().lock().read_to_end(&mut read)?;
		read
	};
	let mut terminal = terminal().map_err(|error| {
		io::Error::new(error.kind(), format!("no terminal to copy through: {error}"))
	})?;
	terminal.write_all(&osc52(&text))?;
	terminal.flush()
}

/// This process's controlling terminal, for writing: standard output may
/// be a pipe.
fn terminal() -> io::Result<fs::File> {
	let path = if cfg!(windows) { "CONOUT$" } else { "/dev/tty" };
	fs::OpenOptions::new().write(true).open(path)
}

/// Puts the folder of Tern's `pbcopy` ([`shims`]) first on the `PATH` of a
/// pane `identity` starts, over its environment `env` (on `base`, see
/// [`crate::managed::pane_path`]), when that identity came through a remote
/// connection. Nothing for a window on this machine, or when the folder
/// can't be written.
#[cfg(all(unix, hosts))]
pub(super) fn remote_pbcopy(
	env: &mut Vec<(String, String)>,
	base: Option<&[(String, String)]>,
	identity: &Identity,
) {
	if !remote(identity) {
		return;
	}
	if let Some(dir) = shims() {
		crate::managed::path_first(env, base, std::slice::from_ref(dir));
	}
}

/// Whether `identity` acts here through a remote connection rather than at
/// a window on this machine.
#[cfg(all(unix, hosts))]
fn remote(identity: &Identity) -> bool {
	identity.acting().method != Method::Local
}

/// The folder holding Tern's `pbcopy`, written once a daemon run (the
/// executable may have moved with an update since the last); `None` when
/// it can't be.
#[cfg(all(unix, hosts))]
fn shims() -> Option<&'static PathBuf> {
	static DIR: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| {
		let dir = super::state::state_dir()?.join("remote-bin");
		let exe = stencil_os::exe::current().ok()?;
		match write_shim(&dir, "pbcopy", &shim_script(&exe)) {
			Ok(()) => Some(dir),
			Err(error) => {
				tracing::warn!(dir = %dir.display(), %error, "cannot write the remote pbcopy");
				None
			},
		}
	});
	DIR.as_ref()
}

/// The `pbcopy` script running `exe copy`: it reads standard input as
/// `pbcopy` does, and ignores `pbcopy`'s options (`-pboard`), which name
/// the host's pasteboards.
#[cfg(all(unix, hosts))]
fn shim_script(exe: &Path) -> String {
	let quoted = exe.to_string_lossy().replace('\'', r"'\''");
	format!(
		"#!/bin/sh\n# Tern: in a pane opened from another machine, copies to that machine's \
		 clipboard.\nexec '{quoted}' copy\n"
	)
}

/// Writes executable `name` holding `script` into `dir` (made if missing),
/// replacing it at once; one that already holds it stays.
#[cfg(all(unix, hosts))]
fn write_shim(dir: &Path, name: &str, script: &str) -> io::Result<()> {
	use std::os::unix::fs::PermissionsExt as _;

	let path = dir.join(name);
	if fs::read(&path).is_ok_and(|have| have == script.as_bytes()) {
		return Ok(());
	}
	fs::create_dir_all(dir)?;
	let staged = dir.join(format!(".{name}.{}", std::process::id()));
	fs::write(&staged, script)?;
	fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
	fs::rename(&staged, &path)
}

#[cfg(all(test, unix, hosts))]
mod tests {
	use super::*;

	#[test]
	fn only_panes_a_remote_connection_starts_get_the_remote_pbcopy() {
		use crate::daemon::identity::Hop;

		assert!(!remote(&Identity::local()));
		let key = Hop::new("SHA256:abc me@laptop", Method::SshKey, "10.0.0.2", "box", "me");
		assert!(remote(&Identity::chain(Identity::local().hops, key)));
		let tailnet = Hop::new("me@github", Method::Tailscale, "100.64.0.1", "box", "me");
		assert!(remote(&Identity::chain(Vec::new(), tailnet)));
	}

	#[test]
	fn the_remote_pbcopy_hands_its_input_to_tern_copy() {
		use std::{os::unix::fs::PermissionsExt as _, process::Stdio};

		let dir = tempfile::tempdir().expect("a temporary directory");
		// A Tern installed under a name the script must quote, which says
		// what it was asked and what it read.
		let install = dir.path().join("o'neil tern");
		fs::create_dir_all(&install).unwrap();
		let exe = install.join("tern");
		fs::write(&exe, "#!/bin/sh\necho \"args=$*\"\ncat\n").unwrap();
		fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
		let shims = dir.path().join("remote-bin");
		write_shim(&shims, "pbcopy", &shim_script(&exe)).expect("written");
		let mut child = std::process::Command::new(shims.join("pbcopy"))
			.args(["-pboard", "general"])
			.stdin(Stdio::piped())
			.stdout(Stdio::piped())
			.spawn()
			.expect("the script runs");
		child
			.stdin
			.take()
			.unwrap()
			.write_all(b"copied text")
			.unwrap();
		let out = child.wait_with_output().unwrap();
		assert!(out.status.success());
		// pbcopy's own options name the host's pasteboards: dropped.
		assert_eq!(String::from_utf8_lossy(&out.stdout), "args=copy\ncopied text");
		// Written again unchanged, it stays, with nothing left beside it.
		write_shim(&shims, "pbcopy", &shim_script(&exe)).expect("kept");
		let names: Vec<_> = fs::read_dir(&shims)
			.unwrap()
			.map(|e| e.unwrap().file_name())
			.collect();
		assert_eq!(names, ["pbcopy"]);
	}
}
