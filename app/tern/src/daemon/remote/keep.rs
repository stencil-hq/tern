//! Keeps this user's Windows service running, as systemd and launchd keep
//! it on Linux and macOS.
//!
//! Windows starts the sign-in entry (`install::RUN_VALUE`) once and never
//! looks again. So a `tern remote serve` run exactly as that entry says (at
//! sign-in, or by `install::start_detached`) serves nothing itself: it runs
//! the service as a child ([`KEPT`]) and waits for it ([`run`]). Once the
//! child exits, however it did, whoever asked it to stop gets [`PAUSE`] to
//! start the service again (an update does); when nobody did, this process
//! starts the entry anew, which runs the build installed by then under a
//! keeper of its own, and leaves. Removing the entry ends it: the service
//! then stays down once it exits.
//!
//! A `tern remote serve` typed with other arguments than the entry's is
//! nobody's to keep and serves in the foreground.

use std::time::Duration;

/// Tells `tern remote serve` that a keeper runs it: it serves, and starts
/// no keeper of its own. Internal: not in the usage text.
#[cfg(windows)]
pub(super) const KEPT: &str = "--kept";

/// How long after the service exited its keeper looks whether it runs
/// again, and starts it if not.
const PAUSE: Duration = Duration::from_secs(10);
/// The longest wait between two starts that failed.
const MAX_PAUSE: Duration = Duration::from_mins(5);

/// What the keeper finds [`PAUSE`] after the service exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
	/// A service runs: another keeper's, or one started by hand.
	Served,
	/// The sign-in entry is gone.
	Uninstalled,
	/// Nothing serves.
	Down,
}

/// Whether `tern remote serve` with `args` is the command line of the
/// sign-in entry `entry` (the program, then its arguments).
fn is_entry(entry: &[String], args: &[String]) -> bool {
	matches!(entry, [_, remote, serve, rest @ ..]
		if remote == "remote" && serve == "serve" && rest == args)
}

/// Starts the service again with `start` until it runs, one does as
/// `look` finds, or it is no longer installed; waits with `sleep` before
/// each look, longer after each start that failed.
fn revive(
	mut look: impl FnMut() -> Look,
	mut start: impl FnMut() -> Result<(), String>,
	mut sleep: impl FnMut(Duration),
) {
	let mut pause = PAUSE;
	loop {
		sleep(pause);
		match look() {
			Look::Served => return,
			Look::Uninstalled => {
				tracing::info!("the remote service is no longer installed; not starting it again");
				return;
			},
			Look::Down => {},
		}
		match start() {
			Ok(()) => {
				tracing::info!("started the remote service again");
				return;
			},
			Err(error) => tracing::warn!(%error, "cannot start the remote service again"),
		}
		pause = (pause * 2).min(MAX_PAUSE);
	}
}

/// Runs the service as a child and keeps it running when `args` (after
/// `tern remote serve`) are the sign-in entry's; `None` when they are not,
/// and this process serves. Blocks until another keeper or nobody has the
/// service.
///
/// A child that fails while whoever started this process still watches it
/// (`install::DETACHED_GRACE`) ends it with the same exit code, so the
/// failure is reported rather than retried unseen.
#[cfg(windows)]
pub(super) fn run(args: &[String]) -> Option<std::process::ExitCode> {
	use std::process::{Command, ExitCode};

	use super::{control, install};

	let entry = install::sign_in_command()?;
	let exe = std::env::current_exe()
		.and_then(|exe| exe.canonicalize())
		.ok()?;
	let installed = std::path::Path::new(entry.first()?).canonicalize().ok()?;
	if installed != exe || !is_entry(&entry, args) {
		return None;
	}
	let child = Command::new(&exe)
		.args(["remote", "serve"])
		.args(args)
		.arg(KEPT)
		.spawn();
	match child.and_then(|mut child| {
		tracing::info!(pid = child.id(), "keeping the remote service running");
		child.wait()
	}) {
		Ok(status) => {
			tracing::info!(%status, "the remote service exited");
			let watched = stencil_os::process::age().is_some_and(|age| age < install::REPORTED);
			if !status.success() && watched {
				let code = status.code().and_then(|code| u8::try_from(code).ok());
				return Some(code.map_or(ExitCode::FAILURE, ExitCode::from));
			}
		},
		Err(error) => tracing::warn!(%error, "cannot run the remote service"),
	}
	revive(
		|| match control::find() {
			control::Found::Nothing if install::sign_in_command().is_none() => Look::Uninstalled,
			control::Found::Nothing => Look::Down,
			control::Found::Serving(_) | control::Found::Elevated => Look::Served,
		},
		install::start_detached,
		std::thread::sleep,
	);
	Some(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn words(line: &str) -> Vec<String> {
		line.split(' ').map(str::to_owned).collect()
	}

	/// Runs [`revive`] over what each look finds and each start returns:
	/// the waits it made and how many starts.
	fn revived(looks: &[Look], starts: &[Result<(), &str>]) -> (Vec<u64>, usize) {
		let (mut looks, mut left) = (looks.iter(), starts.iter());
		let mut waits = Vec::new();
		revive(
			|| *looks.next().expect("no further look"),
			|| {
				left
					.next()
					.expect("no further start")
					.map_err(str::to_owned)
			},
			|pause| waits.push(pause.as_secs()),
		);
		(waits, starts.len() - left.len())
	}

	#[test]
	fn only_the_sign_in_entrys_own_command_line_is_kept() {
		let entry = words(r"C:\Tern\tern.exe remote serve --user --state-dir C:\state");
		assert!(is_entry(&entry, &words(r"--user --state-dir C:\state")));
		for other in ["--user", r"--user --state-dir C:\other", r"--user --state-dir C:\state --kept"]
		{
			assert!(!is_entry(&entry, &words(other)), "{other}");
		}
		assert!(!is_entry(&words("tern.exe remote doctor --user"), &words("--user")));
		assert!(!is_entry(&[], &[]));
	}

	#[test]
	fn a_stopped_service_starts_again_unless_someone_else_started_it() {
		assert_eq!(revived(&[Look::Down], &[Ok(())]), (vec![10], 1));
		assert_eq!(revived(&[Look::Served], &[]), (vec![10], 0));
		assert_eq!(revived(&[Look::Uninstalled], &[]), (vec![10], 0));
	}

	#[test]
	fn failed_starts_are_retried_ever_more_slowly_until_one_works() {
		let mut starts = [Err("no memory"); 8];
		starts[7] = Ok(());
		assert_eq!(revived(&[Look::Down; 8], &starts), (vec![10, 20, 40, 80, 160, 300, 300, 300], 8));
		// Started by hand, or uninstalled, between two tries.
		let failed = [Err("no memory")];
		assert_eq!(revived(&[Look::Down, Look::Served], &failed), (vec![10, 20], 1));
		assert_eq!(revived(&[Look::Down, Look::Uninstalled], &failed), (vec![10, 20], 1));
	}
}
