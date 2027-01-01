//! The children `tern.process.run` and `tern.process.spawn` start, kept for
//! a plugin across its VMs ([`Children`]).
//!
//! A child can outlive the VM that started it: a reload replaces the VM,
//! and a session daemon hands itself over to a new build. Its callback went
//! with that VM, so its end reaches the plugin's newest VM as a
//! [`ProcessExit`] instead ([`crate::vm::Vm::exits`]), which the owner hands
//! to `tern.on("process_exit")`. A handover passes the running children on
//! (`Children::hand_over`), and the new image watches them from there
//! (`Children::adopt`): it reads their output on, reaps them and kills them
//! at their `timeout_ms`.

use std::{
	collections::{HashMap, VecDeque},
	sync::Arc,
};

use mlua::{Lua, Table};
use parking_lot::Mutex;
use stencil_thread::Wake;

use crate::api::{self, Finished};

#[cfg(all(unix, hosts))]
mod handover;

#[cfg(all(unix, hosts))]
pub use handover::Running;

/// Most bytes of each stream a [`ProcessExit`] keeps (64 KiB): the last
/// ones the child wrote.
#[cfg(hosts)]
pub const TAIL: usize = 64 << 10;

/// Most ends a plugin keeps while none of its VMs takes them; the oldest
/// go first.
const KEPT: usize = 64;

/// The end of a child whose VM was gone by then, as
/// `tern.on("process_exit")` hears it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessExit {
	/// The child's process id.
	pub pid:       u32,
	/// Its exit status; -1 when killed or ended by a signal.
	pub status:    i32,
	/// The last 64 KiB it wrote to standard output.
	pub stdout:    Vec<u8>,
	/// The last 64 KiB it wrote to standard error.
	pub stderr:    Vec<u8>,
	/// Whether its `timeout_ms` killed it.
	pub timed_out: bool,
}

impl ProcessExit {
	/// The event's payload: `{pid, status, stdout, stderr, timed_out}`.
	///
	/// # Errors
	/// When Lua cannot allocate it.
	pub fn table(&self, lua: &Lua) -> mlua::Result<Table> {
		let t = lua.create_table()?;
		t.set("pid", self.pid)?;
		t.set("status", self.status)?;
		t.set("stdout", lua.create_string(&self.stdout)?)?;
		t.set("stderr", lua.create_string(&self.stderr)?)?;
		t.set("timed_out", self.timed_out)?;
		Ok(t)
	}
}

/// The children of one plugin in one owner (a host runtime, a window),
/// shared by every VM the owner makes for the plugin
/// ([`crate::vm::Vm::join`]). Clones are the same set.
#[derive(Clone, Default)]
pub struct Children(Arc<Mutex<Brood>>);

/// One plugin's children and the VMs taking their ends.
#[derive(Default)]
struct Brood {
	/// The plugin's VMs, by serial: where their results queue and how their
	/// owners wake.
	vms:    HashMap<u64, Sink>,
	/// The newest VM: it takes the ends of children whose VM is gone.
	newest: Option<u64>,
	/// Ends no VM took yet, oldest first.
	exits:  VecDeque<ProcessExit>,
	/// The last serial given out; 0 names no VM (an adopted child's).
	serial: u64,
	/// The children starting or running, by the serial of the VM that
	/// started each and its id there (0 and its process id once adopted),
	/// each with how a handover stops its watcher.
	#[cfg(all(unix, hosts))]
	live:   HashMap<(u64, u64), handover::Stop>,
}

/// A VM as its children's ends reach it.
struct Sink {
	/// Its ended processes and requests (`State::finished`).
	#[cfg_attr(
		not(hosts),
		expect(dead_code, reason = "only child processes, built on hosts, end into it")
	)]
	finished: Arc<Mutex<Vec<Finished>>>,
	/// Wakes its owner.
	wake:     Wake,
}

impl Brood {
	/// Forgets VM `serial`.
	fn quit(&mut self, serial: u64) {
		self.vms.remove(&serial);
		if self.newest == Some(serial) {
			self.newest = None;
		}
	}

	/// Keeps `exit` for the newest VM; the wake of that VM's owner.
	fn keep(&mut self, exit: ProcessExit) -> Wake {
		if self.exits.len() >= KEPT
			&& let Some(lost) = self.exits.pop_front()
		{
			tracing::warn!(pid = lost.pid, "no plugin VM took a child's end; dropped");
		}
		self.exits.push_back(exit);
		self
			.newest
			.and_then(|serial| self.vms.get(&serial))
			.map_or(Wake::Noop, |sink| sink.wake.clone())
	}
}

impl Children {
	/// Makes the VM whose results queue in `finished` (its owner woken by
	/// `wake`) the plugin's newest; its serial. Ends already waiting wake
	/// it.
	pub(crate) fn join(&self, finished: &Arc<Mutex<Vec<Finished>>>, wake: &Wake) -> u64 {
		let mut brood = self.0.lock();
		brood.serial += 1;
		let serial = brood.serial;
		brood
			.vms
			.insert(serial, Sink { finished: Arc::clone(finished), wake: wake.clone() });
		brood.newest = Some(serial);
		let waiting = !brood.exits.is_empty();
		drop(brood);
		if waiting {
			wake.wake();
		}
		serial
	}

	/// VM `serial` is gone: the ends of its children go to the newest VM,
	/// those still waiting in its `finished` included.
	pub(crate) fn leave(&self, serial: u64, finished: &Mutex<Vec<Finished>>) {
		let mut brood = self.0.lock();
		brood.quit(serial);
		let mut wake = Wake::Noop;
		let finished = std::mem::take(&mut *finished.lock());
		for exit in api::orphaned(finished) {
			wake = brood.keep(exit);
		}
		drop(brood);
		wake.wake();
	}

	/// VM `serial` joined another set before it started any child
	/// ([`crate::vm::Vm::join`]).
	pub(crate) fn quit(&self, serial: u64) {
		self.0.lock().quit(serial);
	}

	/// The ends of children whose VM is gone, when VM `serial` is the
	/// plugin's newest (none otherwise).
	pub(crate) fn take(&self, serial: u64) -> Vec<ProcessExit> {
		let mut brood = self.0.lock();
		if brood.newest != Some(serial) {
			return Vec::new();
		}
		brood.exits.drain(..).collect()
	}

	/// The child VM `origin` started for the callback, awaitable or spawned
	/// child `id` ended or could not start: its result (`result(id, end)`)
	/// goes to that VM while it is there, its exit to the newest VM
	/// otherwise.
	#[cfg(hosts)]
	pub(crate) fn finish(&self, origin: u64, id: u64, end: End, result: fn(u64, End) -> Finished) {
		let mut brood = self.0.lock();
		#[cfg(unix)]
		brood.live.remove(&(origin, id));
		let wake = if let Some(sink) = brood.vms.get(&origin) {
			sink.finished.lock().push(result(id, end));
			sink.wake.clone()
		} else {
			orphaned(end).map_or(Wake::Noop, |exit| brood.keep(exit))
		};
		drop(brood);
		wake.wake();
	}

	/// Queues `output` of a running child for VM `origin` and wakes its
	/// owner; drops it when that VM is gone.
	#[cfg(hosts)]
	pub(crate) fn deliver(&self, origin: u64, output: Finished) {
		let brood = self.0.lock();
		let Some(sink) = brood.vms.get(&origin) else {
			return;
		};
		sink.finished.lock().push(output);
		let wake = sink.wake.clone();
		drop(brood);
		wake.wake();
	}
}

/// How a child came to its end: its exit, or why it could not start.
#[cfg(hosts)]
pub type End = Result<Exit, String>;

/// The exit of a child whose VM is gone, as `process_exit` tells it; one
/// that could not start has none and is logged.
#[cfg(hosts)]
pub fn orphaned(end: End) -> Option<ProcessExit> {
	end.inspect_err(|error| tracing::warn!(%error, "a plugin child did not start; its VM is gone"))
		.ok()
		.map(|exit| exit.orphaned())
}

/// How a child of `tern.process.run` or `tern.process.spawn` ended, with
/// what it wrote.
#[cfg(hosts)]
pub struct Exit {
	/// Its process id.
	pub pid:       u32,
	/// Its exit status; -1 when killed or ended by a signal.
	pub status:    i32,
	/// What it wrote to standard output.
	pub stdout:    Capture,
	/// What it wrote to standard error.
	pub stderr:    Capture,
	/// Whether its `timeout_ms` killed it.
	pub timed_out: bool,
}

#[cfg(hosts)]
impl Exit {
	/// The end as `process_exit` tells it, with the tails of its output.
	pub fn orphaned(&self) -> ProcessExit {
		ProcessExit {
			pid:       self.pid,
			status:    self.status,
			stdout:    self.stdout.tail(),
			stderr:    self.stderr.tail(),
			timed_out: self.timed_out,
		}
	}
}

/// What a child wrote on one stream: its first bytes, up to a cap (its
/// callback's), and the last [`TAIL`] after them.
#[cfg(hosts)]
#[derive(Debug, Default)]
pub struct Capture {
	/// Most bytes `head` keeps.
	cap:  usize,
	/// The first `cap` bytes.
	head: Vec<u8>,
	/// The bytes after `head`, at most twice [`TAIL`]: the last [`TAIL`]
	/// count.
	rest: Vec<u8>,
}

#[cfg(hosts)]
impl Capture {
	/// Keeps the first `cap` bytes and the last [`TAIL`].
	pub const fn new(cap: usize) -> Self {
		Self { cap, head: Vec::new(), rest: Vec::new() }
	}

	/// Adds `bytes`, the next the child wrote.
	pub fn push(&mut self, bytes: &[u8]) {
		let room = self.cap.saturating_sub(self.head.len()).min(bytes.len());
		let (head, rest) = bytes.split_at(room);
		self.head.extend_from_slice(head);
		self.rest.extend_from_slice(rest);
		if self.rest.len() > 2 * TAIL {
			self.rest.drain(..self.rest.len() - TAIL);
		}
	}

	/// The first `cap` bytes.
	pub fn head(&self) -> &[u8] {
		&self.head
	}

	/// The last [`TAIL`] bytes.
	pub fn tail(&self) -> Vec<u8> {
		let rest = &self.rest[self.rest.len().saturating_sub(TAIL)..];
		let head = &self.head[self.head.len().saturating_sub(TAIL - rest.len())..];
		[head, rest].concat()
	}
}

/// Reads `pipe` to its end into `seen`.
#[cfg(hosts)]
pub async fn read(
	pipe: Option<&mut (impl tokio::io::AsyncRead + Unpin + Send)>,
	seen: &mut Capture,
) {
	use tokio::io::AsyncReadExt as _;

	let Some(pipe) = pipe else {
		return;
	};
	let mut buf = vec![0; 16 << 10];
	while let Ok(n @ 1..) = pipe.read(&mut buf).await {
		seen.push(&buf[..n]);
	}
}

#[cfg(all(test, hosts))]
mod tests {
	use super::*;

	#[test]
	fn a_capture_keeps_its_head_and_the_last_bytes_after_it() {
		let mut seen = Capture::new(4);
		seen.push(b"ab");
		assert_eq!((seen.head(), seen.tail()), (&b"ab"[..], b"ab".to_vec()));
		seen.push(b"cdef");
		assert_eq!((seen.head(), seen.tail()), (&b"abcd"[..], b"abcdef".to_vec()));
		let long = vec![7; 3 * TAIL];
		seen.push(&long);
		seen.push(b"end");
		assert_eq!(seen.head(), b"abcd");
		let tail = seen.tail();
		assert_eq!(tail.len(), TAIL);
		assert!(tail.ends_with(b"\x07end"), "the tail is what came last");
	}
}
