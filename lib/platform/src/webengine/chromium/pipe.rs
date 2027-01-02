//! Chrome's private `DevTools` pipe. One anonymous, full-duplex Unix socket
//! supplies both of Chrome's descriptors: it reads 3 and writes 4. Neither
//! direction needs a listening address or a file in the profile.

use std::{
	ffi::OsString,
	io::{self, BufRead, BufReader, Read as _, Write as _},
	net::Shutdown,
	os::unix::{io::AsRawFd as _, net::UnixStream, process::CommandExt as _},
	path::Path,
	process::{Child, Command, Stdio},
	thread::{self, JoinHandle},
	time::{Duration, Instant},
};

use serde_json::Value;
use stencil_os::process::{Signal, signal_group};
use stencil_thread::{Builder, Qos};

/// The profile worker owns the process and is its only writer.
pub(super) struct Pipe {
	child:   Child,
	socket:  UnixStream,
	request: Vec<u8>,
	stop:    flume::Sender<()>,
	reader:  Option<JoinHandle<()>>,
}

pub(super) enum Incoming {
	Message(Value),
	Closed(String),
}

impl Pipe {
	pub(super) fn launch(
		exe: &Path,
		dir: &Path,
		proxy: Option<&str>,
	) -> Result<(Self, flume::Receiver<Incoming>), String> {
		let failed = |error: io::Error| format!("Cannot start Chrome: {error}");
		let (socket, chrome) = UnixStream::pair().map_err(failed)?;
		// A wedged browser must not strand the worker in a write, unable to
		// close the profile. The reader can wait indefinitely: Drop wakes it.
		socket
			.set_write_timeout(Some(Duration::from_secs(2)))
			.map_err(failed)?;
		let output = socket.try_clone().map_err(failed)?;
		let (heard, incoming) = flume::bounded(8);
		let (stop, stopped) = flume::bounded(1);
		let child = start(exe, dir, proxy, chrome).map_err(failed)?;
		// Own the process before starting the reader: even a failure to make
		// the thread must close and reap Chrome.
		let mut pipe = Self { child, socket, request: Vec::new(), stop, reader: None };
		pipe.reader = Some(
			Builder::new("chrome-pipe", Qos::User)
				.spawn(move || read(output, &heard, &stopped))
				.map_err(failed)?,
		);
		Ok((pipe, incoming))
	}

	pub(super) fn write(&mut self, value: &Value) -> Result<(), String> {
		self.request.clear();
		serde_json::to_writer(&mut self.request, value).map_err(|error| error.to_string())?;
		self.request.push(0);
		self
			.socket
			.write_all(&self.request)
			.map_err(|error| format!("Cannot write to Chrome: {error}"))
	}
}

fn start(exe: &Path, dir: &Path, proxy: Option<&str>, chrome: UnixStream) -> io::Result<Child> {
	let mut data = OsString::from("--user-data-dir=");
	data.push(dir);
	let mut command = Command::new(exe);
	command
		.arg(data)
		.args([
			"--headless",
			// Screencasts are capped at the host display's scale. The
			// default headless display is 1x even on a Retina Mac.
			"--force-device-scale-factor=2",
			"--remote-debugging-pipe",
			"--no-startup-window",
			"--no-default-browser-check",
			"--no-first-run",
			"--disable-background-networking",
			"--disable-component-update",
			"--disable-sync",
		])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.process_group(0);
	#[cfg(test)]
	command.arg("--use-mock-keychain");
	if let Some(proxy) = proxy {
		command.arg(format!("--proxy-server={proxy}"));
	}
	// Both ends are close-on-exec. Only the child makes inheritable copies.
	// dup2(fd, fd) would leave CLOEXEC set, so copy to the *other* number
	// first when the socket itself occupies one of Chrome's slots.
	// SAFETY: the closure owns the socket through fork and uses only
	// async-signal-safe dup2 and errno in the child, before exec.
	unsafe {
		command.pre_exec(move || {
			let fd = chrome.as_raw_fd();
			let (first, second) = if fd == 3 { (4, 3) } else { (3, 4) };
			if libc::dup2(fd, first) < 0 || libc::dup2(first, second) < 0 {
				return Err(io::Error::last_os_error());
			}
			Ok(())
		});
	}
	command.spawn()
}

impl Drop for Pipe {
	fn drop(&mut self) {
		// EOF asks Chrome's debugging pipe handler to quit, even if it has
		// not started reading yet. Wake our reader on either socket or queue.
		let _ = self.stop.try_send(());
		let _ = self.socket.shutdown(Shutdown::Both);
		let deadline = Instant::now() + Duration::from_secs(2);
		loop {
			match self.child.try_wait() {
				Ok(Some(_)) => break,
				Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
				Ok(None) => {
					// Only signal the private group while its leader is unreaped.
					if signal_group(self.child.id(), Signal::Kill).is_err() {
						let _ = self.child.kill();
					}
					let _ = self.child.wait();
					break;
				},
				Err(error) => {
					tracing::warn!(%error, "cannot wait for Chrome");
					break;
				},
			}
		}
		if let Some(reader) = self.reader.take() {
			let _ = reader.join();
		}
	}
}

fn read(socket: UnixStream, heard: &flume::Sender<Incoming>, stopped: &flume::Receiver<()>) {
	let mut input = BufReader::with_capacity(64 * 1024, socket);
	let mut bytes = Vec::new();
	loop {
		let next = message(&mut input, &mut bytes, 100 * 1024 * 1024)
			.map_or_else(Incoming::Closed, Incoming::Message);
		let closed = matches!(next, Incoming::Closed(_));
		// Backpressure rather than discarding events or queuing unbounded
		// screenshots. The receiver may outlive the pipe during shutdown.
		match heard.try_send(next) {
			Ok(()) => {},
			Err(flume::TrySendError::Disconnected(_)) => return,
			Err(flume::TrySendError::Full(next)) => {
				let sent = flume::Selector::new()
					.recv(stopped, |_| false)
					.send(heard, next, |result| result.is_ok())
					.wait();
				if !sent {
					return;
				}
			},
		}
		if closed {
			return;
		}
	}
}

/// Reuse the buffer across frames, bounding even an unterminated message
/// at the same 100 MiB limit Chrome uses on the other end of the pipe.
fn message(input: &mut impl BufRead, bytes: &mut Vec<u8>, limit: u64) -> Result<Value, String> {
	bytes.clear();
	let size = input
		.take(limit)
		.read_until(0, bytes)
		.map_err(|error| format!("Cannot read from Chrome: {error}"))?;
	match bytes.pop() {
		Some(0) => {
			serde_json::from_slice(bytes).map_err(|error| format!("Invalid Chrome message: {error}"))
		},
		None => Err(String::from("Chrome closed its debugging pipe")),
		Some(_) if size as u64 == limit => {
			// Chrome prefixes replies with {"id":N,...}. Drain a large PDF or
			// capture through its delimiter, failing only that pending request.
			input
				.skip_until(0)
				.map_err(|error| format!("Cannot read from Chrome: {error}"))?;
			let id = bytes
				.strip_prefix(b"{\"id\":")
				.and_then(|rest| rest.split(|&b| b == b',').next())
				.and_then(|digits| serde_json::from_slice::<u64>(digits).ok());
			Ok(serde_json::json!({"id":id,"error":{"message":"Chrome message exceeds 100 MiB"}}))
		},
		Some(_) => Err(String::from("Chrome closed its debugging pipe mid-message")),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn split_and_adjacent_messages_need_their_terminators() {
		let wire = b"{\"text\":\"a\\u0000b\"}\0{\"id\":1}\0{\"id\":2}";
		let mut input = BufReader::with_capacity(7, &wire[..]);
		let mut bytes = Vec::new();
		assert_eq!(message(&mut input, &mut bytes, 64).unwrap()["text"], "a\0b");
		assert_eq!(message(&mut input, &mut bytes, 64).unwrap()["id"], 1);
		assert!(message(&mut input, &mut bytes, 64).is_err());
	}

	#[test]
	fn oversized_capture_fails_its_call_and_preserves_the_next_reply() {
		let wire =
			b"{\"id\":123,\"result\":{\"data\":\"abcdabcdabcdabcd\"}}\0{\"id\":124,\"result\":{}}\0";
		let mut input = BufReader::with_capacity(7, &wire[..]);
		let mut bytes = Vec::new();
		let reply = message(&mut input, &mut bytes, 32).unwrap();
		assert_eq!(reply["id"], 123);
		assert!(reply["error"]["message"].is_string());
		assert_eq!(message(&mut input, &mut bytes, 32).unwrap()["id"], 124);
	}
}
