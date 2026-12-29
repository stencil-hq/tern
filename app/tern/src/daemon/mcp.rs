//! The stdio endpoint for one plugin in one Tern pane. The client speaks
//! newline-delimited MCP on stdio. Only tool operations cross the existing
//! local daemon socket, as length-prefixed JSON. Neither the plugin id nor
//! the calling pane is taken from an MCP request.

use std::{
	io::{self, BufRead, Read as _, Write},
	net::Shutdown,
	path::Path,
	time::{Duration, Instant},
};

use flume::{Receiver, Selector, Sender};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stencil_thread::{Builder, Qos};
use tern_plugins::{
	catalog::valid_id,
	host::mcp::{Reply, Request},
};

use super::{identity::PANE_SOCKET_ENV, script, transport, wire};

mod rpc;

#[cfg(test)]
mod tests;

/// Maximum number of outstanding requests from one process.
pub(super) const MAX_PENDING: usize = 16;
/// Largest request on stdin, including its delimiter.
const MAX_LINE: usize = 256 << 10;
/// Bound the daemon handshake and writes to an unresponsive daemon.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// The local script protocol's mcp operation. The enclosing id is unique
/// on this connection. Cancellation repeats the id of an outstanding call.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum Op {
	Request { plugin: String, block: u64, request: Request },
	Cancel,
}

impl Op {
	pub(super) fn decode(raw: &str) -> Option<Self> {
		// Apply a limit here too. A local script need not be our stdio client.
		if raw.len() > MAX_LINE + 1024 {
			return None;
		}
		let op = serde_json::from_str(raw).ok()?;
		if let Self::Request { plugin, .. } = &op
			&& !valid_id(plugin)
		{
			return None;
		}
		Some(op)
	}
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Response {
	pub(super) id:  u64,
	pub(super) mcp: Answer,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Answer {
	Ok(Reply),
	Error { kind: String, message: String },
}

impl Answer {
	pub(super) fn invalid(message: &str) -> Self {
		Self::Error { kind: "invalid".into(), message: message.into() }
	}

	pub(super) fn unavailable(message: &str) -> Self {
		Self::Error { kind: "unavailable".into(), message: message.into() }
	}
}

enum Event {
	Line(Vec<u8>),
	Oversize,
	Eof,
	Answer(Response),
	Disconnected,
}

/// Each reader has its own queue. A late reply or EOF from a retired
/// socket cannot affect the next connection.
struct Connection {
	stream:  transport::Stream,
	replies: Receiver<io::Result<Event>>,
}

impl Drop for Connection {
	fn drop(&mut self) {
		// Wake the reader on a write failure or a response timeout.
		let _ = self.stream.shutdown(Shutdown::Both);
	}
}

/// A client may cancel or send another request while a tool is waiting
/// for a timer or a process. Keep both reads independent of writes.
pub(super) fn serve(plugin: &str) -> io::Result<()> {
	if !valid_id(plugin) {
		return Err(io::Error::other("Invalid plugin id"));
	}
	let socket = std::env::var_os(PANE_SOCKET_ENV).filter(|s| !s.is_empty());
	let Some((socket, block)) = socket
		.as_deref()
		.map(Path::new)
		.and_then(|path| script::pane_here(path).map(|id| (path, id)))
	else {
		return Err(io::Error::other("Run tern plugin mcp inside a Tern pane"));
	};
	let mut daemon = Some(connect(socket)?);
	let (input, lines) = flume::bounded(4);
	Builder::new("mcp-stdin", Qos::User).spawn(move || {
		let mut stdin = io::stdin().lock();
		pump(&input, || line(&mut stdin));
	})?;
	let mut server = rpc::Server::new(plugin, block);
	let mut stdout = io::stdout().lock();
	let mut lines = Some(lines);
	while lines.is_some() || server.deadline().is_some() {
		let event = next(lines.as_ref(), daemon.as_ref(), server.deadline())?;
		let mut actions = match event {
			Event::Line(bytes) => server.input(&bytes),
			Event::Oversize => vec![rpc::error(&Value::Null, -32600, "MCP request exceeds 256 KiB")],
			Event::Eof => {
				lines = None;
				continue;
			},
			Event::Answer(response) => server.answer(response),
			Event::Disconnected => {
				daemon = None;
				server.disconnected()
			},
		};
		// Flush local answers even if the daemon write for this line fails.
		// A write may have reached the plugin. Never repeat it on a new link.
		for action in &actions {
			if let rpc::Action::Send(id, op) = action
				&& let Err(error) = send(&mut daemon, socket, *id, op)
			{
				tracing::debug!(%error, "lost MCP daemon connection");
				daemon = None;
				actions.extend(server.disconnected());
				break;
			}
		}
		for action in actions {
			if let rpc::Action::Print(response) = action {
				serde_json::to_writer(&mut stdout, &response)?;
				stdout.write_all(b"\n")?;
				stdout.flush()?;
			}
		}
	}
	Ok(())
}

fn next(
	input: Option<&Receiver<io::Result<Event>>>,
	daemon: Option<&Connection>,
	deadline: Option<Instant>,
) -> io::Result<Event> {
	// A stream of ready input must not keep a stalled call alive forever.
	if deadline.is_some_and(|at| Instant::now() >= at) {
		return Ok(Event::Disconnected);
	}
	let mut reads = Selector::new();
	if let Some(daemon) = daemon {
		reads = reads.recv(&daemon.replies, |reply| {
			Ok(match reply.or_else(|_| daemon.replies.try_recv()) {
				Ok(Ok(event)) => event,
				_ => Event::Disconnected,
			})
		});
	}
	if let Some(input) = input {
		// The sender can enqueue a final line and close between the
		// selector's empty-queue and disconnected checks.
		reads =
			reads.recv(input, |line| line.or_else(|_| input.try_recv()).unwrap_or(Ok(Event::Eof)));
	}
	if let Some(deadline) = deadline {
		reads
			.wait_deadline(deadline)
			.unwrap_or(Ok(Event::Disconnected))
	} else {
		reads.wait()
	}
}

fn send(daemon: &mut Option<Connection>, socket: &Path, id: u64, op: &Op) -> io::Result<()> {
	// The listening socket survives an upgrade. Reconnect on demand so a
	// stopped daemon cannot strand a client trying to ping or close stdin.
	let connection = match daemon {
		Some(connection) => connection,
		None => daemon.insert(connect(socket)?),
	};
	let request = serde_json::to_vec(&json!({"id": id, "mcp": op}))?;
	wire::write_frame(&mut connection.stream, &wire::frame(&request)?)
}

fn connect(socket: &Path) -> io::Result<Connection> {
	let mut daemon = transport::connect(socket)?;
	daemon.set_read_timeout(Some(IO_TIMEOUT))?;
	daemon.set_write_timeout(Some(IO_TIMEOUT))?;
	wire::write_frame(&mut daemon, &wire::frame(br#"{"hello":{}}"#)?)?;
	let welcome: Value = serde_json::from_slice(&wire::read_frame(&mut daemon)?)?;
	if !welcome["welcome"]["ops"]
		.as_array()
		.is_some_and(|ops| ops.iter().any(|op| op == "mcp"))
	{
		return Err(io::Error::other("This Tern daemon does not support plugin MCP tools"));
	}
	daemon.set_read_timeout(None)?;
	let mut reader = daemon.try_clone()?;
	let (events, replies) = flume::bounded(4);
	Builder::new("mcp-replies", Qos::User).spawn(move || {
		pump(&events, || {
			let bytes = wire::read_frame(&mut reader)?;
			Ok(Event::Answer(serde_json::from_slice(&bytes)?))
		});
	})?;
	Ok(Connection { stream: daemon, replies })
}

fn pump(events: &Sender<io::Result<Event>>, mut read: impl FnMut() -> io::Result<Event>) {
	loop {
		let next = read();
		let end = matches!(next, Err(_) | Ok(Event::Eof));
		if events.send(next).is_err() || end {
			break;
		}
	}
}

/// Discard the rest of an oversized line without ever allocating it. The
/// next request starts after the newline, even if the first filled a pipe.
fn line(reader: &mut impl BufRead) -> io::Result<Event> {
	let mut bytes = Vec::new();
	match reader
		.take((MAX_LINE + 1) as u64)
		.read_until(b'\n', &mut bytes)?
	{
		0 => Ok(Event::Eof),
		n if n > MAX_LINE => {
			if !bytes.ends_with(b"\n") {
				reader.skip_until(b'\n')?;
			}
			Ok(Event::Oversize)
		},
		_ => Ok(Event::Line(bytes)),
	}
}
