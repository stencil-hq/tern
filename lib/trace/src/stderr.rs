//! The desktop window's stderr mirror can lag behind its file and ring logs.

use std::{
	io::{self, Write},
	sync::Arc,
	thread::{Thread, park},
};

use stencil_thread::{Builder, PriorityMutex, Qos};
use tracing_subscriber::fmt::MakeWriter;

/// The bytes that may queue while the writer waits on a pipe or terminal.
const CAP: usize = 256 << 10;

/// The formatter's stderr destination: direct for commands, buffered for
/// windows.
#[derive(Default)]
pub struct Output(Option<Buffered>);

struct Buffered {
	pending: Arc<PriorityMutex<Pending>>,
	worker:  Thread,
}

#[derive(Default)]
struct Pending {
	bytes:   Vec<u8>,
	dropped: u64,
	closed:  bool,
}

impl Output {
	/// Starts a separate writer so stderr backpressure cannot stall a window.
	///
	/// # Errors
	/// The operating system could not start the writer thread.
	pub fn buffered() -> io::Result<Self> {
		let pending = Arc::new(PriorityMutex::new(Pending::default()));
		let queue = Arc::clone(&pending);
		let worker = Builder::new("stencil-stderr", Qos::Utility).spawn(move || drain(&queue))?;
		Ok(Self(Some(Buffered { pending, worker: worker.thread().clone() })))
	}
}

impl Buffered {
	fn push(&self, bytes: &[u8]) {
		let mut pending = self.pending.lock();
		let wake = pending.bytes.is_empty() && pending.dropped == 0;
		if bytes.len() <= CAP - pending.bytes.len() {
			pending.bytes.extend_from_slice(bytes);
		} else {
			pending.dropped += 1;
		}
		drop(pending);
		if wake {
			self.worker.unpark();
		}
	}
}

impl Drop for Buffered {
	fn drop(&mut self) {
		self.pending.lock().closed = true;
		self.worker.unpark();
	}
}

fn drain(queue: &PriorityMutex<Pending>) {
	let stderr = io::stderr();
	let mut bytes = Vec::new();
	loop {
		let dropped = {
			let mut pending = queue.lock();
			if pending.bytes.is_empty() && pending.dropped == 0 {
				if pending.closed {
					return;
				}
				drop(pending);
				park();
				continue;
			}
			// Swap before writing: an unread pipe can keep write_all blocked
			// indefinitely.
			std::mem::swap(&mut bytes, &mut pending.bytes);
			std::mem::take(&mut pending.dropped)
		};
		{
			let mut stderr = stderr.lock();
			// Like errln!, a reader may close its end and discard the mirror.
			if stderr.write_all(&bytes).is_ok() && dropped != 0 {
				let _ =
					writeln!(stderr, "({dropped} stderr log lines dropped: the reader fell behind)");
			}
		}
		bytes.clear();
	}
}

/// One formatted event bound for the stderr mirror.
pub struct Line<'a>(Option<&'a Buffered>);

impl<'a> MakeWriter<'a> for Output {
	type Writer = Line<'a>;

	fn make_writer(&'a self) -> Self::Writer {
		Line(self.0.as_ref())
	}
}

impl Write for Line<'_> {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		match self.0 {
			Some(buffer) => {
				buffer.push(buf);
				Ok(buf.len())
			},
			None => io::stderr().write(buf),
		}
	}

	fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
		match self.0 {
			Some(buffer) => {
				buffer.push(buf);
				Ok(())
			},
			None => io::stderr().write_all(buf),
		}
	}

	fn flush(&mut self) -> io::Result<()> {
		match self.0 {
			Some(_) => Ok(()),
			None => io::stderr().flush(),
		}
	}
}
