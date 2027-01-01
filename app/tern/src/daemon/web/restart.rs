//! Linux web service handoffs. Only the listening socket crosses `exec`:
//! the accept loop handles every accepted request to completion first, and
//! connections queued by the kernel keep the same listener and port.

use std::{
	fs::{self, File, Metadata, OpenOptions},
	future::{Future, pending},
	io,
	net::{SocketAddr, TcpListener},
	os::{
		fd::{AsFd as _, AsRawFd as _, FromRawFd as _, RawFd},
		unix::{
			fs::{MetadataExt as _, OpenOptionsExt as _},
			process::CommandExt as _,
		},
	},
	path::{Path, PathBuf},
	pin::Pin,
	process::Command,
	sync::Arc,
	time::{Duration, Instant},
};

use stencil_os::{
	fd::{OnExec, set_on_exec},
	watch::{self, FileWatch},
};
use stencil_thread::Qos;

/// The internal preflight command and its acknowledgement. The suffix versions
/// both commands' contract so an older or incompatible build cannot take over.
pub(super) const CHECK: &str = "--check-listener-handoff-v1";
/// The internal command that takes the listener's descriptor, then serve flags.
pub(super) const RESUME: &str = "--resume-listener-handoff-v1";
/// Installation path for the resumed watch, even if another update moved the
/// binary meanwhile.
pub(super) const INSTALL_PATH: &str = "TERN_WEB_HANDOFF_INSTALL";
/// A browser refreshing or reconnecting gets this long before a handoff.
const GRACE: Duration = Duration::from_secs(3);
/// Limits the preflight of a broken or incompatible installation.
const CHECK_LIMIT: Duration = Duration::from_secs(3);

/// An executable's identity while its inode is still open or mapped.
type Identity = (u64, u64);
/// The asynchronous preflight, retained when a connection pauses the wait for
/// idle.
type Probe = Pin<Box<dyn Future<Output = io::Result<Option<File>>> + Send>>;

/// Watches a release installation and prepares its replacement while the server
/// is idle.
pub(super) struct Install {
	/// The watched path and original serve flags, also used to check a
	/// candidate.
	config:  Arc<Config>,
	/// Coalesced changes to the installation.
	changed: flume::Receiver<()>,
	/// What is in the preflight, if anything.
	probe:   Option<Probe>,
	/// The exact executable that passed preflight, pinned against further
	/// renames.
	ready:   Option<File>,
	/// Keeps the executable watch alive.
	_watch:  FileWatch,
}

/// The running image and how the server was started.
struct Config {
	path:    PathBuf,
	running: Identity,
	flags:   Vec<String>,
	version: &'static str,
}

impl Install {
	/// Watches the installed executable, including the rename that puts a
	/// successor in place.
	pub(super) fn watch(
		path: Option<&Path>,
		flags: &[String],
		version: &'static str,
	) -> io::Result<Self> {
		let path = match path {
			Some(path) => path.to_path_buf(),
			None => std::env::current_exe()?,
		};
		let running = identity(&fs::metadata("/proc/self/exe")?);
		let (notify, changed) = flume::bounded(1);
		let wake = notify.clone();
		let watch = watch::files(Duration::from_millis(100), move |_| {
			let _ = wake.try_send(());
		})?;
		watch.add(&path);
		// Check after arming the watch: the binary could already have been
		// replaced.
		if fs::metadata(&path).is_ok_and(|file| identity(&file) != running) {
			let _ = notify.try_send(());
		}
		let config = Arc::new(Config { path, running, flags: flags.to_vec(), version });
		Ok(Self { config, changed, probe: None, ready: None, _watch: watch })
	}

	/// Waits for both a compatible build and a full grace period with no
	/// connections.
	pub(super) async fn ready(&mut self, idle_since: tokio::time::Instant) {
		while self.ready.is_none() {
			if self.probe.is_none() {
				if self.changed.recv_async().await.is_err() {
					return pending().await;
				}
				let config = Arc::clone(&self.config);
				self.probe =
					Some(Box::pin(stencil_os::unblock(Qos::Utility, move || config.prepare())));
			}
			match self.probe.as_mut().expect("preflight started").await {
				Ok(ready) => self.ready = ready,
				Err(error) => self.config.warn(&error),
			}
			self.probe = None;
		}
		tokio::time::sleep_until(idle_since + GRACE).await;
	}

	/// Replaces this image if the probed executable is still installed. Returns
	/// only if it cannot.
	pub(super) fn handoff(&mut self, listener: &tokio::net::TcpListener) {
		if let Some(file) = self.ready.take()
			&& let Err(error) = self.config.exec(&file, listener)
		{
			self.config.warn(&error);
		}
	}
}

impl Config {
	/// Opens a replacement and asks that exact file to check the original start
	/// flags.
	fn prepare(&self) -> Option<File> {
		let replacement = open_replacement(&self.path, self.running).and_then(|file| {
			if let Some(file) = &file {
				let mut command = Command::new(proc_path(file));
				command.args(["web", CHECK]).args(&self.flags);
				match stencil_os::bounded::output(
					command,
					None,
					Instant::now() + CHECK_LIMIT,
					CHECK.len() + 1,
				) {
					Ok(output) if output.trim_ascii() == CHECK.as_bytes() => {},
					Ok(_) => {
						return Err(io::Error::other(
							"replacement does not support a web listener handoff",
						));
					},
					Err(error) => {
						return Err(io::Error::other(format!("replacement failed preflight: {error:?}")));
					},
				}
			}
			Ok(file)
		});
		match replacement {
			Ok(file) => file,
			Err(error) => {
				self.warn(&error);
				None
			},
		}
	}

	/// Keeps the same listener and PID while starting the build that passed
	/// preflight.
	fn exec(&self, file: &File, listener: &tokio::net::TcpListener) -> io::Result<()> {
		let installed = match fs::metadata(&self.path) {
			Ok(installed) => installed,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
			Err(error) => return Err(error),
		};
		if identity(&file.metadata()?) != identity(&installed) {
			// The watch will report a different installation; don't start a
			// superseded build.
			return Ok(());
		}
		let inherited = listener.as_fd().try_clone_to_owned()?;
		let mut command = Command::new(proc_path(file));
		command
			.arg0(&self.path)
			.args(["web", RESUME, &inherited.as_raw_fd().to_string()])
			.args(&self.flags)
			.env(INSTALL_PATH, &self.path);
		// SAFETY: both operations use async-signal-safe syscalls. Only this
		// duplicate is inherited, and the command drops it if exec fails.
		unsafe {
			command.pre_exec(move || {
				stencil_os::open_files::restore()?;
				set_on_exec(&inherited, OnExec::Inherit)
			});
		}
		tracing::info!(version = self.version, "web server idle; switching to the installed build");
		stencil_trace::flush();
		let error = command.exec();
		drop(command);
		stencil_os::open_files::raise();
		Err(error)
	}

	/// Tells the operator which running build still needs a manual restart.
	fn warn(&self, error: &io::Error) {
		tracing::warn!(
			%error, version = self.version, executable = %self.path.display(),
			"still serving the old built-in web client; restart `tern web serve` to use the installed build"
		);
	}
}

fn identity(file: &Metadata) -> Identity {
	(file.dev(), file.ino())
}

/// A missing path is the install's rename gap, not a replacement. `O_PATH`
/// pins a file without reading its contents or opening a special file for I/O.
fn open_replacement(path: &Path, running: Identity) -> io::Result<Option<File>> {
	let file = match OpenOptions::new()
		.read(true)
		.custom_flags(libc::O_PATH)
		.open(path)
	{
		Ok(file) => file,
		Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
		Err(error) => return Err(error),
	};
	let metadata = file.metadata()?;
	if identity(&metadata) == running {
		return Ok(None);
	}
	if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
		return Err(io::Error::other("replacement is not an executable file"));
	}
	Ok(Some(file))
}

/// Resolves to the pinned file until the successful `exec` closes its
/// descriptor.
fn proc_path(file: &File) -> PathBuf {
	PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Takes the inherited listener; the port chosen for `--listen …:0` stays
/// bound.
pub(super) fn adopt(fd: RawFd, mut expected: SocketAddr) -> io::Result<TcpListener> {
	let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid inherited web listener");
	// SAFETY: F_GETFD without a third argument reads flags or reports a closed
	// fd.
	if fd <= 2 || unsafe { libc::fcntl(fd, libc::F_GETFD) } != 0 {
		return Err(invalid());
	}
	let mut accepting = 0i32;
	let mut len = size_of::<i32>() as libc::socklen_t;
	// SAFETY: the kernel writes at most `len` bytes to `accepting`.
	if unsafe {
		libc::getsockopt(
			fd,
			libc::SOL_SOCKET,
			libc::SO_ACCEPTCONN,
			(&raw mut accepting).cast(),
			&raw mut len,
		)
	} != 0
		|| accepting == 0
	{
		return Err(invalid());
	}
	// SAFETY: this is a listening socket inherited across exec, not one opened
	// with CLOEXEC by the new image or owned by its standard streams.
	let listener = unsafe { TcpListener::from_raw_fd(fd) };
	set_on_exec(&listener, OnExec::Close)?;
	let addr = listener.local_addr()?;
	if expected.port() == 0 {
		expected.set_port(addr.port());
	}
	if addr != expected {
		return Err(invalid());
	}
	Ok(listener)
}

#[cfg(test)]
mod tests {
	use std::os::{fd::IntoRawFd as _, unix::fs::PermissionsExt as _};

	use super::*;

	#[test]
	fn only_a_new_executable_at_the_install_path_is_a_candidate() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("tern");
		let old = dir.path().join(".tern.old-1");
		fs::write(&path, "old").unwrap();
		fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
		let running = identity(&fs::metadata(&path).unwrap());
		assert!(open_replacement(&path, running).unwrap().is_none());
		fs::rename(&path, old).unwrap();
		assert!(open_replacement(&path, running).unwrap().is_none());
		fs::write(&path, "new").unwrap();
		assert!(open_replacement(&path, running).is_err());
		fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
		let pinned = open_replacement(&path, running).unwrap().unwrap();
		fs::rename(&path, dir.path().join(".tern.old-2")).unwrap();
		fs::write(&path, "newer").unwrap();
		assert_ne!(identity(&pinned.metadata().unwrap()), identity(&fs::metadata(path).unwrap()));
	}

	#[test]
	fn an_inherited_ephemeral_listener_preserves_its_address_and_queued_connection() {
		let requested = "127.0.0.1:0".parse().unwrap();
		let listener = TcpListener::bind(requested).unwrap();
		let actual = listener.local_addr().unwrap();
		let peer = std::net::TcpStream::connect(actual).unwrap();
		set_on_exec(&listener, OnExec::Inherit).unwrap();
		let listener = adopt(listener.into_raw_fd(), requested).unwrap();
		listener.set_nonblocking(true).unwrap();
		assert_eq!(listener.local_addr().unwrap(), actual);
		assert_eq!(listener.accept().unwrap().1, peer.local_addr().unwrap());
	}
}
