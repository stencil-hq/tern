//! The hosts this machine saved, shown to the windows that connect to its
//! sessions ([`Request::SharedHosts`]): a phone or another computer
//! attached here lists them, to connect to as well, but those the user
//! keeps to this machine ([`Settings::private_hosts`]).
//!
//! Only where each host is and what it is called goes out. A device
//! connecting to one pins its key and logs in there on its own, as for a
//! host it added by hand.

#[cfg(doc)]
use super::Request;
use super::{Daemon, Reply};
use crate::{
	daemon::{remote::SavedHost, wire::SharedHost},
	settings::Settings,
};

impl Daemon {
	/// Answers window `from`'s [`Request::SharedHosts`] with this machine's
	/// saved hosts but its private ones. Scripts and the tray get nothing.
	pub(super) fn shared_hosts(&self, from: u64) {
		if !self
			.clients
			.get(&from)
			.is_some_and(|c| c.conn.ready && c.conn.kind.is_window())
		{
			return;
		}
		let private = Settings::load().private_hosts;
		let hosts = shared(crate::daemon::remote::hosts(), &private);
		tracing::debug!(client = from, hosts = hosts.len(), "shared hosts sent");
		self.send(from, &Reply::SharedHosts(hosts));
	}
}

/// The hosts of `saved` to share, in their order: those whose address is
/// not among `private`.
fn shared(saved: Vec<SavedHost>, private: &[String]) -> Vec<SharedHost> {
	saved
		.into_iter()
		.map(|h| SharedHost { address: h.spec.to_string(), name: h.name })
		.filter(|h| !private.contains(&h.address))
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A host kept private stays off the list; the others go in their
	/// saved order, with the names the user gave them.
	#[test]
	fn private_hosts_are_left_out_and_the_rest_keep_their_order() {
		let saved = |address: &str, name: Option<&str>| SavedHost {
			spec:             address.parse().expect("a host spec"),
			name:             name.map(str::to_owned),
			wsl_distribution: Some("Debian".into()),
		};
		let hosts = vec![
			saved("me@alpha", Some("Alpha")),
			saved("me@secret", None),
			saved("root@beta:9000", None),
		];
		let private = vec![String::from("me@secret")];
		assert_eq!(shared(hosts, &private), [
			SharedHost { address: String::from("me@alpha"), name: Some(String::from("Alpha")) },
			SharedHost { address: String::from("root@beta:9000"), name: None },
		]);
	}
}
