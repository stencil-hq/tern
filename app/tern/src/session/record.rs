//! What a `tern record` recording starts from ([`crate::record::Start`]):
//! the hosts and every pane's mirror, as the session holds them.

use super::{
	Session,
	hosts::{host_of, native},
};
use crate::{
	daemon::{client::Client, wire::SAVE_LEVEL},
	record::{StartHost, StartPane},
};

impl Session {
	/// Every host the window shows (its client's number in the recording,
	/// its daemon's level, the structure last published to it) and every
	/// pane's mirror, with the client of a daemon that saves panes whole
	/// ([`SAVE_LEVEL`]): a recording's start, taken on the window's thread.
	pub fn recording_start(&self) -> (Vec<StartHost>, Vec<StartPane>) {
		let hosts = self
			.hosts()
			.iter()
			.map(|h| StartHost {
				host:      h.id,
				name:      h.name.clone(),
				address:   h.address().to_owned(),
				client:    h.link.client.as_ref().map(Client::recording_number),
				level:     h.link.client.as_ref().map(Client::level),
				now_ms:    h.link.client.as_ref().map(Client::host_now_ms),
				next:      h.ids.next,
				structure: h.ids.published.clone(),
			})
			.collect();
		let panes = self
			.panes
			.iter()
			.filter_map(|p| {
				let screen = p.term.as_ref()?.screen();
				let host = host_of(p.id);
				let daemon = self
					.host(host)
					.and_then(|h| h.link.client.clone())
					.filter(|c| c.level() >= SAVE_LEVEL);
				Some(StartPane {
					id: p.id,
					host,
					native: native(p.id),
					title: p.label(),
					cwd: p.dir.path.clone(),
					cols: usize::from(screen.cols()),
					rows: usize::from(screen.rows()),
					exited: p.exited,
					screen: screen.save(),
					history: screen.save_history(),
					daemon,
				})
			})
			.collect();
		(hosts, panes)
	}
}
