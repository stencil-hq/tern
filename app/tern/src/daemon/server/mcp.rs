//! A local JSON script reaches only tools the named service registered.
//! Look up the pane and the worker on each request, as either can move or
//! disappear between listing a tool and calling it. No Lua runs on the loop.

use std::{sync::Arc, time::Duration};

use stencil_thread::Qos;

use super::{Daemon, Note, Outbox, wire};
use crate::daemon::mcp::{Answer, MAX_PENDING, Op, Response};

impl Daemon {
	pub(super) fn mcp(&mut self, from: u64, id: u64, op: Option<Op>) {
		let Some(client) = self.clients.get_mut(&from) else {
			return;
		};
		if !client.conn.ready || !client.conn.json {
			self.note(Note::Gone(from));
			return;
		}
		let tx = client.conn.tx.clone();
		let pending = &mut client.sessions.mcp;
		pending.retain(|_, stop| !stop.is_disconnected());
		let (plugin, block, request) = match op {
			Some(Op::Cancel) => {
				pending.remove(&id);
				return;
			},
			Some(Op::Request { plugin, block, request }) => (plugin, block, request),
			None => return send(&tx, id, Answer::invalid("Invalid plugin tool request")),
		};
		if pending.contains_key(&id) {
			return send(&tx, id, Answer::invalid("Duplicate request id"));
		}
		let Some(pane) = self
			.panes
			.get(&block)
			.filter(|p| p.open && p.live_child_pid().is_some())
		else {
			return send(&tx, id, Answer::unavailable("The calling pane is no longer running"));
		};
		let Some(slot) = (pending.len() < MAX_PENDING)
			.then(|| Arc::clone(&self.mcp_slots).try_acquire_owned().ok())
			.flatten()
		else {
			return send(&tx, id, Answer::unavailable("Too many pending plugin requests"));
		};
		let Some(result) = self
			.hubs
			.plugins
			.as_ref()
			.and_then(|plugins| plugins.mcp(&plugin, block, pane.window.clone(), request))
		else {
			return send(&tx, id, Answer::unavailable("Plugin service is not running"));
		};
		let (stop, stopped) = flume::bounded(0);
		pending.insert(id, stop);
		stencil_os::io(Qos::User).spawn(async move {
			let answer = tokio::select! {
				biased;
				_ = stopped.recv_async() => return,
				reply = result.recv_async() => match reply {
					Ok(reply) => Answer::Ok(reply),
					Err(_) => Answer::unavailable("Plugin service stopped before replying"),
				},
				() = tokio::time::sleep(Duration::from_secs(30)) => Answer::unavailable("Plugin tool timed out"),
			};
			drop(result);
			// Encoding a large answer must not stall the shared IO driver.
			stencil_thread::pool(Qos::User).spawn(move || {
				let _slot = slot;
				if !stopped.is_disconnected() {
					send(&tx, id, answer);
				}
			});
		});
	}
}

fn send(tx: &Outbox, id: u64, mcp: Answer) {
	match serde_json::to_vec(&Response { id, mcp })
		.map_err(std::io::Error::other)
		.and_then(|payload| wire::frame(&payload))
	{
		Ok(bytes) => {
			let _ = tx.send(bytes);
		},
		Err(error) => tracing::warn!(%error, "cannot frame MCP response"),
	}
}
