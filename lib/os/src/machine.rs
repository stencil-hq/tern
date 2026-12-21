//! This machine among the ones that may share a home folder.
//!
//! A home on a network volume (a cluster's NFS home) reaches several
//! machines at once, yet an app's caches, state and logs belong to one
//! machine each ([`Env`]'s local directories). On Linux and macOS, where a
//! home may be shared, [`own`] gives each machine `machines/<name>` in such
//! a directory, whether or not another machine reaches it: no volume says
//! reliably that it is shared. On Windows, iOS, Android and the web the
//! directory is the machine's own already and stays as it is.
//!
//! What was kept in the directory itself before stays there, unused.
//!
//! A machine is [`name`]d by its machine id, which outlives a new host name:
//! the first 16 digits of `/etc/machine-id` on Linux and of the hardware
//! UUID on macOS. A machine without one, or with one made anew at every boot
//! (a stateless node), goes by its host name. `$STENCIL_MACHINE` names the
//! machine itself: for machines cloned with one id, and tests.

use std::{
	path::{Path, PathBuf},
	sync::OnceLock,
};

use crate::user::Env;

/// The variable naming this machine.
pub const NAME_ENV: &str = "STENCIL_MACHINE";
/// How many digits of a machine id name a machine.
#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
const ID_DIGITS: usize = 16;
/// The longest name: a socket's path, which holds it, is short.
const NAME_MAX: usize = 32;

/// This machine's name among the ones sharing a home: `$STENCIL_MACHINE`,
/// else its machine id, else its host name ([module docs](self)).
pub fn name(env: Env<'_>) -> String {
	static SYSTEM: OnceLock<String> = OnceLock::new();
	if let Some(name) = env.var(NAME_ENV) {
		return safe(&name.to_string_lossy());
	}
	SYSTEM
		.get_or_init(|| id().unwrap_or_else(|| safe(&crate::user::host_name().unwrap_or_default())))
		.clone()
}

/// This machine's part of `dir`: `machines/<name>` in it on Linux and
/// macOS, `dir` itself elsewhere ([module docs](self)).
pub fn own(env: Env<'_>, dir: &Path) -> PathBuf {
	if cfg!(any(target_os = "linux", target_os = "macos")) {
		dir.join("machines").join(name(env))
	} else {
		dir.to_path_buf()
	}
}

/// `name` as one short folder name: its first DNS label in lowercase, other
/// characters than letters, digits, `-` and `_` replaced, cut to its last
/// [`NAME_MAX`] characters (where numbered hosts differ).
fn safe(name: &str) -> String {
	let label = name
		.split('.')
		.find(|label| !label.is_empty())
		.unwrap_or_default();
	let kept: String = label
		.chars()
		.map(|ch| {
			if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
				ch.to_ascii_lowercase()
			} else {
				'_'
			}
		})
		.collect();
	if kept.is_empty() {
		return "machine".to_owned();
	}
	kept[kept.len().saturating_sub(NAME_MAX)..].to_owned()
}

/// This machine's id as `systemd` keeps it, else as D-Bus does.
#[cfg(target_os = "linux")]
fn id() -> Option<String> {
	let transient = Path::new("/run/machine-id");
	id_in(Path::new("/etc/machine-id"), transient)
		.or_else(|| id_in(Path::new("/var/lib/dbus/machine-id"), transient))
}

/// The first digits of the hardware UUID.
#[cfg(target_os = "macos")]
fn id() -> Option<String> {
	use std::fmt::Write as _;

	let mut uuid = [0_u8; 16];
	// Zero waits for the answer however long it takes.
	let wait = libc::timespec { tv_sec: 0, tv_nsec: 0 };
	// SAFETY: `uuid` holds the 16 bytes of a `uuid_t`, and `wait` is a valid
	// timespec.
	if unsafe { libc::gethostuuid(uuid.as_mut_ptr(), &raw const wait) } != 0 {
		return None;
	}
	let mut id = String::with_capacity(ID_DIGITS);
	for byte in &uuid[..ID_DIGITS / 2] {
		let _ = write!(id, "{byte:02x}");
	}
	Some(id)
}

/// No machine id: these systems share no directory between machines.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const fn id() -> Option<String> {
	None
}

/// The first digits of the machine id in `file` (32 hexadecimal digits).
///
/// `None` when `file` holds none (`uninitialized` before the first boot
/// ends), or is `transient` itself: a system that cannot keep an id makes
/// one at every boot in `/run/machine-id` and mounts that file over
/// `/etc/machine-id`.
#[cfg(any(target_os = "linux", test))]
#[cfg(unix)]
fn id_in(file: &Path, transient: &Path) -> Option<String> {
	use std::os::unix::fs::MetadataExt as _;

	let text = std::fs::read_to_string(file).ok()?;
	let id = text.trim();
	let digits = id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit());
	if !digits || id.bytes().all(|b| b == b'0') {
		return None;
	}
	if let (Ok(kept), Ok(made)) = (std::fs::metadata(file), std::fs::metadata(transient))
		&& kept.dev() == made.dev()
		&& kept.ino() == made.ino()
	{
		return None;
	}
	Some(id[..ID_DIGITS].to_ascii_lowercase())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
	use std::ffi::OsString;

	use super::*;

	/// The environment of the machine `name`.
	fn machine(name: &'static str) -> impl Fn(&str) -> Option<OsString> {
		move |key| (key == NAME_ENV).then(|| OsString::from(name))
	}

	#[test]
	fn every_machine_works_apart_in_a_folder() {
		let dir = Path::new("/home/u/.local/state/example");
		let (a, b) = (machine("a"), machine("b"));
		assert_eq!(own(Env::new(&a), dir), dir.join("machines/a"));
		assert_eq!(own(Env::new(&b), dir), dir.join("machines/b"));
	}

	#[test]
	fn names_are_short_safe_folder_names() {
		let named = |name: &'static str| {
			let var = machine(name);
			super::name(Env::new(&var))
		};
		assert_eq!(named("Node017.cluster.example.com"), "node017");
		assert_eq!(named("../etc"), "_etc");
		assert_eq!(named("my box"), "my_box");
		assert_eq!(named("..."), "machine");
		// A long name keeps its end, where numbered hosts differ.
		assert_eq!(
			named("compute-cluster-east-rack12-row7-node017"),
			"cluster-east-rack12-row7-node017"
		);
	}

	#[test]
	fn a_machine_id_names_a_machine_unless_it_is_made_at_every_boot() {
		let dir = tempfile::tempdir().expect("a folder");
		let (etc, run) = (dir.path().join("etc-id"), dir.path().join("run-id"));
		std::fs::write(&etc, "0123456789ABCDEF0123456789abcdef\n").expect("an id");
		assert_eq!(id_in(&etc, &run).as_deref(), Some("0123456789abcdef"));

		// The transient id is one file under both names.
		std::fs::hard_link(&etc, &run).expect("a second name");
		assert_eq!(id_in(&etc, &run), None);

		for none in ["uninitialized\n", "", "00000000000000000000000000000000\n"] {
			std::fs::write(&etc, none).expect("no id");
			assert_eq!(id_in(&etc, &dir.path().join("missing")), None, "{none:?}");
		}
		assert_eq!(id_in(&dir.path().join("missing"), &run), None);
	}
}
