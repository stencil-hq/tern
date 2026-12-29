//! Resolves Linux paths through a named local WSL distribution. `wslpath`
//! reads that distribution's mounts, so a Linux directory named `/mnt/c`
//! isn't mistaken for a Windows drive and custom mount roots work.

use std::path::Path;
#[cfg(windows)]
use std::{
	io,
	os::windows::ffi::OsStringExt as _,
	path::PathBuf,
	process::Command,
	time::{Duration, Instant},
};

/// Resolve `path` without consulting the default distribution or executing a
/// shell.
#[cfg(windows)]
pub(super) fn resolve(distribution: &str, path: &Path) -> Result<PathBuf, crate::HostError> {
	use stencil_os::bounded::{self, Bounded};

	let failed = |error: &str| {
		crate::HostError::Failed(stencil_i18n::tr!(
			"shell.wsl_distribution_unavailable",
			distribution = distribution,
			error = error,
		))
	};
	let invalid = || {
		crate::HostError::Failed(stencil_i18n::tr!(
			"shell.invalid_path",
			path = path.to_string_lossy(),
		))
	};
	let path = linux_path(path).ok_or_else(invalid)?;
	let executable = wsl_exe().map_err(|error| failed(&error.to_string()))?;
	let mut command = Command::new(executable);
	stencil_os::console::windowless(&mut command);
	command.args([
		"--distribution",
		distribution,
		"--cd",
		"/",
		"--exec",
		"wslpath",
		"-a",
		"-w",
		path,
	]);
	let stdout = bounded::output(command, None, Instant::now() + Duration::from_secs(10), 128 << 10)
		.map_err(|error| match error {
			Bounded::NotFound => failed("wsl.exe not found"),
			Bounded::Failed(error) => failed(&error),
		})?;
	windows_path(&stdout, distribution)
		.map(PathBuf::from)
		.ok_or_else(invalid)
}

/// The system copy, not a command found in the working directory or PATH.
#[cfg(windows)]
fn wsl_exe() -> io::Result<PathBuf> {
	use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

	let mut path = [0; 260];
	// SAFETY: the buffer is writable for the supplied number of UTF-16 units.
	let len = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
	if len == 0 {
		return Err(io::Error::last_os_error());
	}
	let dir = path
		.get(..len)
		.ok_or_else(|| io::Error::other("Windows system directory is too long"))?;
	Ok(PathBuf::from(std::ffi::OsString::from_wide(dir)).join("wsl.exe"))
}

fn linux_path(path: &Path) -> Option<&str> {
	let path = path.to_str()?;
	let rest = path.strip_prefix('/')?;
	(!rest.starts_with('/') && rest.split('/').filter(|s| !s.is_empty()).all(windows_name))
		.then_some(path)
}

/// Accept only a drive path or the chosen distribution's share, not shell
/// namespaces, drive-relative paths, or shares elsewhere on the network.
fn windows_path<'a>(output: &'a [u8], distribution: &str) -> Option<&'a str> {
	let text = str::from_utf8(output).ok()?;
	let path = text
		.strip_suffix("\r\n")
		.or_else(|| text.strip_suffix('\n'))?;
	let tail = if let Some(unc) = path.strip_prefix(r"\\") {
		let mut parts = unc.splitn(3, '\\');
		let server = parts.next()?;
		if !(server.eq_ignore_ascii_case("wsl.localhost") || server.eq_ignore_ascii_case("wsl$"))
			|| !parts.next()?.eq_ignore_ascii_case(distribution)
		{
			return None;
		}
		parts.next().unwrap_or_default()
	} else {
		let ([drive, b':', b'\\'], _) = path.as_bytes().split_first_chunk::<3>()? else {
			return None;
		};
		if !drive.is_ascii_alphabetic() {
			return None;
		}
		&path[3..]
	};
	(tail.is_empty() || tail.trim_end_matches('\\').split('\\').all(windows_name)).then_some(path)
}

/// These names would be rejected or normalized to a different file by Win32.
fn windows_name(name: &str) -> bool {
	!name.is_empty()
		&& !name.ends_with(['.', ' '])
		&& !name
			.chars()
			.any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wsl_paths_preserve_filenames_and_accept_drive_mounts_or_the_named_share() {
		for input in ["/", "/home/me/a # b.pdf", "/mnt/c/Users/me/report.pdf"] {
			assert_eq!(linux_path(Path::new(input)), Some(input));
		}
		for mapped in [
			r"\\wsl.localhost\Debian\home\me\a # b.pdf",
			r"\\wsl$\Debian\",
			r"C:\Users\me\report.pdf",
			r"C:\",
		] {
			assert_eq!(windows_path(format!("{mapped}\n").as_bytes(), "Debian"), Some(mapped));
		}
	}

	#[test]
	fn wsl_paths_do_not_fall_back_to_another_distro_or_alias_a_windows_path() {
		for input in ["relative", "//host/share", "/x/../y", "/x ", "/a\\b", "/foo:bar"] {
			assert_eq!(linux_path(Path::new(input)), None, "{input}");
		}
		for mapped in [
			r"\\wsl.localhost\Ubuntu\home\me\report.pdf",
			r"\\another-pc\Debian\home\me\report.pdf",
			r"\\?\C:\Windows",
			r"C:report.pdf",
			r"C:\temp\..\report.pdf",
			r"C:\temp\report.pdf:stream",
			"",
		] {
			assert_eq!(windows_path(format!("{mapped}\n").as_bytes(), "Debian"), None, "{mapped}");
		}
	}
}
