//! The ways a node can be reached ([`Way`]), and racing them ([`race()`])
//! from the endpoints a process dials from ([`Dialer`]).
//!
//! A peer book lists a node's ways in order of preference; a dial races
//! them, each expecting the node's key, so any way that answers proves the
//! node. The first way starts at once, the others [`STAGGER`] apart in
//! [`order`]: over a private network, any other, then through the relay.

use std::{
	fmt, io, net::SocketAddr, num::ParseIntError, pin::Pin, str::FromStr, task::Poll, time::Duration,
};

use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use stencil_i18n::tr;
use tokio::time::Instant;

use crate::{Network, NodeId, ParseNodeIdError, live};

/// One way to reach a node.
///
/// Text ([`Display`](fmt::Display), [`FromStr`]), which is also its serde
/// form in every format:
/// - `udp:<host>:<port>`: [`Way::Direct`]; an IPv6 host in brackets
///   (`udp:[fd7a:115c:a1e0::5]:8377`);
/// - `relay`: [`Way::Relay`]; the retired `iroh:<node id>[@<relay URL>]` (old
///   tickets and books) reads as it too, the id checked and the URL ignored:
///   the dialer's own relay is the one it links to.
///
/// # Example
/// ```
/// use stencil_net::Way;
///
/// let way: Way = "udp:[::1]:8377".parse()?;
/// assert_eq!(way, Way::Direct { host: "::1".into(), port: 8377 });
/// assert_eq!(way.to_string(), "udp:[::1]:8377");
/// # Ok::<(), stencil_net::ParseWayError>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Way {
	/// QUIC over UDP to a host name or address: a LAN or public address, a
	/// Tailscale or Cloudflare Mesh address. The name is resolved at each
	/// dial.
	Direct {
		/// Host name, or IP address (IPv6 without brackets).
		host: String,
		/// UDP port.
		port: u16,
	},
	/// Through the dialing node's relay, to the node dialed (by its id):
	/// what a dial falls back to when no direct way answers.
	Relay,
}

impl From<SocketAddr> for Way {
	/// A direct way to `addr` (a node's own bound address, a probe's hit).
	fn from(addr: SocketAddr) -> Self {
		Self::Direct { host: addr.ip().to_canonical().to_string(), port: addr.port() }
	}
}

impl fmt::Display for Way {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Direct { host, port } if host.contains(':') => write!(f, "udp:[{host}]:{port}"),
			Self::Direct { host, port } => write!(f, "udp:{host}:{port}"),
			Self::Relay => f.write_str("relay"),
		}
	}
}

impl FromStr for Way {
	type Err = ParseWayError;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		if let Some(rest) = text.strip_prefix("udp:") {
			let (host, port) = rest.rsplit_once(':').ok_or(ParseWayError::NoPort)?;
			let (host, bracketed) = match host.strip_circumfix('[', ']') {
				Some(inner) => (inner, true),
				None => (host, false),
			};
			if host.is_empty() {
				return Err(ParseWayError::NoHost);
			}
			// A colon belongs to an IPv6 address, which must be bracketed so
			// that the port stays unambiguous.
			if host.contains(['[', ']'])
				|| host.contains(':') != bracketed
				|| host.chars().any(|c| c.is_whitespace() || c.is_control())
			{
				return Err(ParseWayError::BadHost);
			}
			let port = match port.parse::<u16>().map_err(ParseWayError::BadPort)? {
				0 => return Err(ParseWayError::PortZero),
				port => port,
			};
			return Ok(Self::Direct { host: host.to_owned(), port });
		}
		if text == "relay" {
			return Ok(Self::Relay);
		}
		if let Some(rest) = text.strip_prefix("iroh:") {
			let id = rest.split_once('@').map_or(rest, |(id, _)| id);
			NodeId::parse(id)?;
			return Ok(Self::Relay);
		}
		Err(ParseWayError::Scheme)
	}
}

impl Serialize for Way {
	fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
		serializer.collect_str(self)
	}
}

impl<'de> Deserialize<'de> for Way {
	fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		deserializer.deserialize_str(WayVisitor)
	}
}

/// Reads a [`Way`] from its text.
struct WayVisitor;

impl de::Visitor<'_> for WayVisitor {
	type Value = Way;

	fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&tr!("parse_way.expected", udp = "`udp:<host>:<port>`", relay = "`relay`"))
	}

	fn visit_str<E: de::Error>(self, text: &str) -> Result<Way, E> {
		text.parse().map_err(E::custom)
	}
}

/// Why text is not a [`Way`].
#[derive(Debug, thiserror::Error)]
pub enum ParseWayError {
	/// Neither `udp:` nor `relay` (nor the retired `iroh:`).
	#[error("{}", tr!("parse_way.invalid", udp = "`udp:<host>:<port>`", relay = "`relay`"))]
	Scheme,
	/// `udp:` without a host.
	#[error("{}", tr!("parse_way.no_host"))]
	NoHost,
	/// A host with spaces, control characters or stray brackets, or an
	/// IPv6 address without its brackets.
	#[error("{}", tr!("parse_way.invalid_host"))]
	BadHost,
	/// `udp:` without `:<port>`.
	#[error("{}", tr!("parse_way.no_port"))]
	NoPort,
	/// The port is not a number from 0 to 65535.
	#[error("{}", tr!("parse_way.invalid_port"))]
	BadPort(#[source] ParseIntError),
	/// Port 0, which nothing listens on.
	#[error("{}", tr!("parse_way.zero_port"))]
	PortZero,
	/// The id after the retired `iroh:` is no node id.
	#[error("{}", tr!("parse_way.iroh_id", prefix = "`iroh:`"))]
	Node(#[from] ParseNodeIdError),
}

/// How long a race gives each way before the next one starts too (at once
/// when one fails, [`race()`]).
pub const STAGGER: Duration = Duration::from_millis(250);

/// How a way reaches the node this race, which orders the race
/// ([`order`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
	/// Directly, over a private network
	/// ([`Interfaces::toward`](crate::Interfaces::toward)).
	Network,
	/// Directly, any other way (or not at all: its name did not resolve).
	Direct,
	/// Through the relay: the last resort.
	Relay,
}

/// A direct way's address and the private network the system routes it
/// over, or why its name did not resolve ([`ordered`]).
pub type Resolved = io::Result<(SocketAddr, Option<Network>)>;

/// What a process dials from, kept across its dials and races.
///
/// A noq client endpoint per address family for direct ways, each made
/// when a way of its family first needs it. Its owner moves the endpoints
/// to fresh sockets when the network may have changed ([`Self::rebind`]).
pub struct Dialer {
	/// The endpoints direct ways dial from, the IPv4 one and the IPv6 one,
	/// each made when a way of its family first needs it.
	endpoints: [Mutex<Option<noq::Endpoint>>; 2],
}

impl Default for Dialer {
	fn default() -> Self {
		Self::new()
	}
}

impl Dialer {
	/// A dialer that made nothing yet.
	pub const fn new() -> Self {
		Self { endpoints: [Mutex::new(None), Mutex::new(None)] }
	}

	/// The endpoint direct ways of an address family (`v6`) dial from,
	/// made on first use (in a tokio runtime).
	///
	/// # Errors
	/// When its socket cannot be bound.
	pub fn endpoint(&self, v6: bool) -> io::Result<noq::Endpoint> {
		let mut slot = self.endpoints[usize::from(v6)].lock();
		if let Some(endpoint) = &*slot {
			return Ok(endpoint.clone());
		}
		let any = if v6 {
			SocketAddr::from(([0u16; 8], 0))
		} else {
			SocketAddr::from(([0u8; 4], 0))
		};
		let endpoint = live::endpoint(any)?;
		*slot = Some(endpoint.clone());
		Ok(endpoint)
	}

	/// The direct endpoints made so far.
	pub fn made(&self) -> impl Iterator<Item = noq::Endpoint> {
		self.endpoints.iter().filter_map(|slot| slot.lock().clone())
	}

	/// Moves every direct endpoint to a fresh socket ([`live::rebind`]).
	pub fn rebind(&self) {
		self.made().for_each(|endpoint| live::rebind(&endpoint));
	}

	/// Waits until every direct endpoint's connections have closed (their
	/// closes sent before the process exits).
	pub async fn wait_idle(&self) {
		for endpoint in self.made() {
			endpoint.wait_idle().await;
		}
	}
}

/// The first address the system resolves `host` (a name, or an IP address,
/// IPv6 without brackets) to, with `port`.
///
/// # Errors
/// The lookup's, or "no address" ([`io::ErrorKind::NotFound`]) when it
/// found none.
pub async fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
	stencil_os::lookup(host, port)
		.await?
		.into_iter()
		.next()
		.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, tr!("way.no_address").into_owned()))
}

/// The ways after the first, in the order a race tries them ([`order`]):
/// every direct one's name resolved (all at once), with the network the
/// system routes its address over (`toward`, asked for each address).
pub async fn ordered(
	ways: &[Way],
	toward: impl Fn(SocketAddr) -> Option<Network> + Send,
) -> Vec<(usize, Option<Resolved>)> {
	let mut lookups: Vec<_> = ways
		.iter()
		.enumerate()
		.skip(1)
		.filter_map(|(at, way)| match way {
			Way::Direct { host, port } => {
				Some(Box::pin(async move { (at, resolve(host, *port).await) }))
			},
			Way::Relay => None,
		})
		.collect();
	let mut resolved: Vec<Option<Resolved>> =
		std::iter::repeat_with(|| None).take(ways.len()).collect();
	while !lookups.is_empty() {
		let (at, addr) = first(&mut lookups).await;
		resolved[at] = Some(addr.map(|addr| (addr, toward(addr))));
	}
	let classes: Vec<Class> = ways
		.iter()
		.zip(&resolved)
		.map(|(way, resolved)| match (way, resolved) {
			(Way::Relay, _) => Class::Relay,
			(Way::Direct { .. }, Some(Ok((_, Some(_))))) => Class::Network,
			(Way::Direct { .. }, _) => Class::Direct,
		})
		.collect();
	order(&classes)
		.into_iter()
		.skip(1)
		.map(|at| (at, resolved[at].take()))
		.collect()
}

/// The order a race tries ways of `classes` in: the first (the caller's
/// own pick) first, then those over a private network, any other, and
/// through the relay, each kind in the order given.
pub fn order(classes: &[Class]) -> Vec<usize> {
	let mut order: Vec<usize> = (0..classes.len()).collect();
	if let Some(rest) = order.get_mut(1..) {
		rest.sort_by_key(|&at| classes[at]);
	}
	order
}

/// Races `ways` to one node.
///
/// Way 0 (the caller's own pick) at once, the
/// others in [`ordered`] order once their names resolved, each `stagger`
/// ([`STAGGER`]) after the one before, or at once when a running one
/// fails. `start(i, resolved)` dials way `i` as far as the node's key;
/// `resolved` is `None` for way 0, which resolves its own name so that it
/// waits for no other lookup, and for the relay way, else the address of a
/// direct way and the network `toward` says the system routes it over, or
/// why its name did not resolve. `toward` is asked only once a later direct
/// way resolved, so what it consults (the interfaces) can be listed only
/// then.
///
/// The first dial to succeed wins: its way's index and output. The other
/// dials are dropped, which ends them (a dropped handshake closes its
/// connection). Each dial is boxed, an allocation per way per race: a cold
/// path.
///
/// The race is `Send` (a caller may spawn it) when `toward`, `start` and
/// the dials are.
///
/// # Errors
/// When every way failed: their errors, in the order the ways started
/// (none for no ways).
pub async fn race<T, E, W, F, Fut>(
	ways: &[Way],
	toward: W,
	stagger: Duration,
	start: F,
) -> Result<(usize, T), Vec<E>>
where
	T: Send,
	E: Send,
	W: Fn(SocketAddr) -> Option<Network> + Send,
	F: Fn(usize, Option<Resolved>) -> Fut + Send,
	Fut: Future<Output = Result<T, E>> + Send,
{
	if ways.is_empty() {
		return Err(Vec::new());
	}
	let mut running = vec![tagged(0, 0, start(0, None))];
	let mut started = 1;
	let mut ordering = std::pin::pin!(ordered(ways, toward));
	let mut queue: Option<std::vec::IntoIter<(usize, Option<Resolved>)>> = None;
	let mut next = std::pin::pin!(tokio::time::sleep(stagger));
	let mut failures = Vec::new();
	loop {
		tokio::select! {
			(seq, at, outcome) = first(&mut running), if !running.is_empty() => match outcome {
				Ok(won) => return Ok((at, won)),
				Err(error) => {
					failures.push((seq, error));
					next.as_mut().reset(Instant::now());
				},
			},
			rest = &mut ordering, if queue.is_none() => queue = Some(rest.into_iter()),
			() = &mut next, if queue.as_ref().is_some_and(|rest| !rest.as_slice().is_empty()) => {
				if let Some((at, resolved)) = queue.as_mut().and_then(Iterator::next) {
					running.push(tagged(started, at, start(at, resolved)));
					started += 1;
				}
				next.as_mut().reset(Instant::now() + stagger);
			},
			else => break,
		}
	}
	failures.sort_by_key(|&(seq, _)| seq);
	Err(failures.into_iter().map(|(_, error)| error).collect())
}

/// `dial`, boxed to run beside a race's other dials, its output tagged with
/// its place in the start order (`seq`) and its way's index (`at`).
fn tagged<Fut: Future>(
	seq: usize,
	at: usize,
	dial: Fut,
) -> Pin<Box<impl Future<Output = (usize, usize, Fut::Output)>>> {
	Box::pin(async move { (seq, at, dial.await) })
}

/// The output of whichever of `futures` is ready first, taken out of them
/// (pending while there are none).
fn first<F: Future + Send>(futures: &mut Vec<Pin<Box<F>>>) -> impl Future<Output = F::Output> {
	std::future::poll_fn(move |cx| {
		let ready =
			futures
				.iter_mut()
				.enumerate()
				.find_map(|(at, future)| match future.as_mut().poll(cx) {
					Poll::Ready(output) => Some((at, output)),
					Poll::Pending => None,
				});
		ready.map_or(Poll::Pending, |(at, output)| {
			futures.remove(at);
			Poll::Ready(output)
		})
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A race of `Send` dials is a `Send` future, so a caller can spawn it
	/// (checked at compile time; the race is never polled).
	#[test]
	fn a_race_of_sendable_dials_can_be_spawned() {
		fn sendable<T: Send>(_: &T) {}
		let ways = [Way::from(SocketAddr::from(([127, 0, 0, 1], 1)))];
		let racing = race(&ways, |_| None, STAGGER, |_, _| async { Ok::<(), io::Error>(()) });
		sendable(&racing);
	}

	fn node() -> NodeId {
		let mut bytes = [0x66; 32];
		bytes[0] = 0x58;
		NodeId::Ed25519(bytes)
	}

	#[test]
	fn ways_read_back_what_they_write() {
		let id = node();
		for (text, way) in [
			("udp:server.lan:8377", Way::Direct { host: "server.lan".into(), port: 8377 }),
			("udp:100.64.0.2:1", Way::Direct { host: "100.64.0.2".into(), port: 1 }),
			("udp:[fd7a:115c:a1e0::5]:65535", Way::Direct {
				host: "fd7a:115c:a1e0::5".into(),
				port: 65535,
			}),
			("relay", Way::Relay),
		] {
			assert_eq!(text.parse::<Way>().expect(text), way, "{text}");
			assert_eq!(way.to_string(), text);
			let json = serde_json::to_string(&way).expect("json");
			assert_eq!(json, format!("\"{text}\""), "serde is the text");
			assert_eq!(serde_json::from_str::<Way>(&json).expect("back"), way);
			let binary = postcard::to_allocvec(&way).expect("postcard");
			assert_eq!(postcard::from_bytes::<Way>(&binary).expect("back"), way);
		}
		// Old tickets and books name iroh ways: they read as the relay.
		for old in [format!("iroh:{id}"), format!("iroh:{id}@https://relay.example/")] {
			assert_eq!(old.parse::<Way>().expect(&old), Way::Relay, "{old}");
		}
	}

	#[test]
	fn socket_addresses_become_direct_ways_unmapped() {
		let mapped: SocketAddr = "[::ffff:192.168.1.2]:8377".parse().expect("addr");
		assert_eq!(Way::from(mapped).to_string(), "udp:192.168.1.2:8377");
		let v6: SocketAddr = "[fe80::1]:9".parse().expect("addr");
		assert_eq!(Way::from(v6).to_string(), "udp:[fe80::1]:9");
	}

	#[test]
	fn malformed_ways_say_why() {
		let parse = |text: &str| text.parse::<Way>().expect_err(text);
		assert!(matches!(parse("tcp:host:1"), ParseWayError::Scheme));
		assert!(matches!(parse("host:1"), ParseWayError::Scheme));
		assert!(matches!(parse("udp:host"), ParseWayError::NoPort));
		assert!(matches!(parse("udp::1"), ParseWayError::NoHost));
		assert!(matches!(parse("udp:[]:1"), ParseWayError::NoHost));
		assert!(matches!(parse("udp:::1:8377"), ParseWayError::BadHost), "unbracketed IPv6");
		assert!(matches!(parse("udp:[host]:1"), ParseWayError::BadHost), "brackets, no IPv6");
		assert!(matches!(parse("udp:a b:1"), ParseWayError::BadHost));
		assert!(matches!(parse("udp:host:0"), ParseWayError::PortZero));
		assert!(matches!(parse("udp:host:65536"), ParseWayError::BadPort(_)));
		assert!(matches!(parse("udp:host:"), ParseWayError::BadPort(_)));
		assert!(matches!(parse("iroh:server"), ParseWayError::Node(_)));
		assert!(matches!(parse("iroh:server@https://relay.example"), ParseWayError::Node(_)));
		assert!(matches!(parse("relays"), ParseWayError::Scheme));
	}

	/// A race tries the spec's own way first whatever it is, then the ways
	/// over a private network, the rest, and the relay last, each kind in
	/// `known_hosts` order.
	#[test]
	fn a_race_tries_the_spec_then_private_networks_then_the_rest_then_the_relay() {
		use Class::{Direct, Network, Relay};
		assert_eq!(order(&[Direct, Direct, Relay, Network, Direct, Network]), [0, 3, 5, 1, 4, 2]);
		assert_eq!(order(&[Relay, Direct, Network]), [0, 2, 1]);
		assert_eq!(order(&[Direct]), [0]);
	}

	/// Each way starts at once when the one before failed, in race order,
	/// a direct way after the first with its address and network; lost on
	/// every way, a race says why in that order, and won, which way won.
	#[tokio::test]
	async fn a_race_hands_each_way_its_address_and_reports_losses_in_start_order() {
		let direct =
			|last: u8| Way::Direct { host: format!("127.0.0.{last}"), port: u16::from(last) };
		let ways = [direct(1), Way::Relay, direct(2), direct(3)];
		let tailnet = |addr: SocketAddr| (addr.port() == 3).then_some(Network::Tailscale);
		let given = Mutex::new(Vec::new());
		let start = |at: usize, resolved: Option<Resolved>| {
			given
				.lock()
				.push((at, resolved.map(|r| r.expect("an address"))));
			async move { Err::<(), usize>(at) }
		};
		let began = Instant::now();
		let lost = race(&ways, tailnet, STAGGER, start)
			.await
			.expect_err("every way fails");
		assert!(began.elapsed() < STAGGER, "each way started as the one before failed");
		assert_eq!(lost, [0, 3, 2, 1]);
		let addr = |last: u8| SocketAddr::from(([127, 0, 0, last], u16::from(last)));
		assert_eq!(*given.lock(), [
			(0, None),
			(3, Some((addr(3), Some(Network::Tailscale)))),
			(2, Some((addr(2), None))),
			(1, None),
		]);
		let relay_wins = |at: usize, _: Option<Resolved>| async move {
			if at == 1 { Ok("relay") } else { Err(at) }
		};
		assert_eq!(race(&ways, tailnet, STAGGER, relay_wins).await, Ok((1, "relay")));
		assert_eq!(race(&[], tailnet, STAGGER, relay_wins).await, Err(Vec::new()), "no ways");
	}
}

/// Races over QUIC on loopback: a node, a [`Shim`] in front of it, and the
/// hand-over from a way that does not answer to the next. The measured
/// times are printed as `MEASURE race.<name>=<value>` (`--nocapture`).
#[cfg(all(test, feature = "server"))]
mod handover {
	use std::{net::Ipv4Addr, sync::Arc};

	use super::*;
	use crate::{
		NodeKey,
		testing::shim::{Fault, Shim},
		tls::{self, TlsOpts},
	};

	/// The protocol the test node speaks.
	const ALPN: &[u8] = b"test";

	/// The QUIC settings of the test node and its dialers.
	fn opts() -> TlsOpts {
		TlsOpts {
			alpns:           vec![ALPN],
			idle:            Duration::from_secs(10),
			bidi:            1,
			uni:             0,
			early_data:      false,
			client_auth:     tls::ClientAuth::Off,
			max_udp_payload: tls::DEFAULT_UDP_PAYLOAD,
			congestion:      tls::Congestion::Cubic,
			legacy_until:    u64::MAX,
		}
	}

	/// A node with `key` on loopback: it completes every handshake, or
	/// refuses each at once (`refuse`).
	fn serve(key: &NodeKey, refuse: bool) -> noq::Endpoint {
		let config = tls::server_config(key, &opts()).expect("server config");
		let endpoint =
			noq::Endpoint::server(config, SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("bind");
		let accepting = endpoint.clone();
		tokio::spawn(async move {
			while let Some(incoming) = accepting.accept().await {
				if refuse {
					incoming.refuse();
					continue;
				}
				tokio::spawn(async move {
					if let Ok(conn) = incoming.await {
						conn.closed().await;
					}
				});
			}
		});
		endpoint
	}

	/// Where `way` goes: `resolved`, or for the first way its name looked
	/// up.
	async fn address(way: &Way, resolved: Option<Resolved>) -> io::Result<SocketAddr> {
		match (resolved, way) {
			(Some(resolved), _) => resolved.map(|(addr, _)| addr),
			(None, Way::Direct { host, port }) => resolve(host, *port).await,
			(None, Way::Relay) => unreachable!("these races go direct"),
		}
	}

	/// The handshake to `addr` from `dialer`'s endpoint with `config`.
	async fn dial(
		dialer: &Dialer,
		config: noq::ClientConfig,
		addr: SocketAddr,
	) -> Result<noq::Connection, String> {
		let endpoint = dialer.endpoint(addr.is_ipv6()).map_err(|e| e.to_string())?;
		let connecting = endpoint
			.connect_with(config, addr, "node")
			.map_err(|e| e.to_string())?;
		connecting.await.map_err(|e| e.to_string())
	}

	/// The client settings that expect `key`.
	fn expecting(key: &NodeKey) -> noq::ClientConfig {
		tls::client_config(vec![key.fingerprint().to_owned()], Arc::default(), &opts())
			.expect("client config")
	}

	/// Both a probe and a pinned dial receive the host's multi-datagram
	/// handshake over loopback, without a relay.
	#[tokio::test]
	async fn a_direct_probe_and_dial_receive_the_loopback_hosts_key() {
		let key = NodeKey::generate_ephemeral().expect("key");
		let node = serve(&key, false);
		let addr = node.local_addr().expect("node address");
		let probed = crate::probe::probe(addr, ALPN, Duration::from_secs(5)).await;
		assert_eq!(probed, Some(key.id()));
		let conn = dial(&Dialer::new(), expecting(&key), addr)
			.await
			.expect("pinned dial");
		assert_eq!(crate::Conn::from(conn).peer_node(), probed);
	}

	/// A first way that swallows every packet (a path that died) holds the
	/// race for the stagger and no longer: the second way starts 250 ms
	/// after it, and wins.
	#[tokio::test]
	async fn a_blackholed_first_way_hands_over_at_the_stagger() {
		let key = NodeKey::generate_ephemeral().expect("key");
		let node = serve(&key, false);
		let target = node.local_addr().expect("node address");
		let shim = Shim::start(target).await.expect("shim");
		shim.set(Fault::Blackhole);
		let ways = [Way::from(shim.addr()), Way::from(target)];
		let dialer = Dialer::new();
		let config = expecting(&key);
		let started = Mutex::new([None::<Instant>; 2]);
		let start = |at: usize, resolved: Option<Resolved>| {
			started.lock()[at] = Some(Instant::now());
			let (way, dialer, config) = (&ways[at], &dialer, config.clone());
			async move {
				let addr = address(way, resolved).await.map_err(|e| e.to_string())?;
				dial(dialer, config, addr).await
			}
		};
		let (won, _conn) = race(&ways, |_| None, STAGGER, start)
			.await
			.expect("the second way answers");
		let [Some(first), Some(second)] = *started.lock() else {
			panic!("both ways started");
		};
		let handover = second - first;
		println!("MEASURE race.blackhole_handover_ms={:.1}", handover.as_secs_f64() * 1e3);
		assert_eq!(won, 1, "the second way won");
		assert!(
			handover.abs_diff(STAGGER) <= Duration::from_millis(15),
			"the second way started {handover:?} after the first"
		);
	}

	/// A first way whose node refuses the handshake fails within a round
	/// trip, and the second way starts at once rather than at the stagger.
	///
	/// noq reports no ICMP port-unreachable (it ignores send errors and
	/// `ECONNRESET` on receive, and sets no `IP_RECVERR`), so a dial to a
	/// closed port runs to its idle timeout like a blackhole; a QUIC refusal
	/// (`CONNECTION_REFUSED`) is the dial that fails at once.
	#[tokio::test]
	async fn a_refused_first_way_hands_over_at_once() {
		let key = NodeKey::generate_ephemeral().expect("key");
		let refusing = serve(&key, true);
		let answering = serve(&key, false);
		let ways = [
			Way::from(refusing.local_addr().expect("refusing node address")),
			Way::from(answering.local_addr().expect("answering node address")),
		];
		let dialer = Dialer::new();
		let config = expecting(&key);
		let started = Mutex::new([None::<Instant>; 2]);
		let refused = Mutex::new(None::<Instant>);
		let start = |at: usize, resolved: Option<Resolved>| {
			started.lock()[at] = Some(Instant::now());
			let (way, dialer, config, refused) = (&ways[at], &dialer, config.clone(), &refused);
			async move {
				let addr = address(way, resolved).await.map_err(|e| e.to_string())?;
				let dialed = dial(dialer, config, addr).await;
				if dialed.is_err() {
					*refused.lock() = Some(Instant::now());
				}
				dialed
			}
		};
		let (won, _conn) = race(&ways, |_| None, STAGGER, start)
			.await
			.expect("the second way answers");
		let [Some(first), Some(second)] = *started.lock() else {
			panic!("both ways started");
		};
		let refused = refused.lock().expect("the first way was refused");
		let refusal = refused - first;
		let handover = second.saturating_duration_since(refused);
		println!("MEASURE race.refusal_ms={:.1}", refusal.as_secs_f64() * 1e3);
		println!("MEASURE race.refused_handover_ms={:.1}", handover.as_secs_f64() * 1e3);
		assert_eq!(won, 1, "the second way won");
		assert!(refusal < STAGGER, "the refusal took {refusal:?}, past the stagger");
		// Well clear of the stagger, with room for a loaded runner's scheduling.
		assert!(
			second >= refused && handover < STAGGER / 5,
			"the second way started {handover:?} after the refusal"
		);
	}
}
