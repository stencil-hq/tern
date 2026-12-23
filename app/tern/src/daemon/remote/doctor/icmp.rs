//! The ICMP errors a firewall answers the doctor's UDP with.
//!
//! QUIC's own socket reports none of them, so a firewall that rejects UDP
//! looks like one that drops it. [`prohibited`] sends to the same address
//! from a connected socket of its own and reads that socket's error queue
//! (`IP_RECVERR`), where Linux keeps each error's type, code and sender; an
//! errno such as `EHOSTUNREACH` alone does not say a firewall is behind it.
//! [`or_rejected`] puts the finding in place of a timeout.

use std::{
	fmt,
	future::{Future, pending},
	io,
	net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
	os::fd::{AsFd, AsRawFd as _},
	pin::pin,
	time::Duration,
};

use tokio::{io::Interest, net::UdpSocket};

use super::UdpFailure;

/// How often the datagram goes out again: it or the error may get lost, and
/// hosts limit how many errors they send.
const RESEND: Duration = Duration::from_secs(1);
/// What is sent: too short for a QUIC packet, so a host that gets it drops it.
const DATAGRAM: &[u8] = &[0];

/// An ICMP error about a datagram this machine sent (`ICMPv6` when `from`
/// is an IPv6 address).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Icmp {
	/// Who sent it: the host, or a firewall on the way.
	pub(super) from: IpAddr,
	/// Its type.
	pub(super) kind: u8,
	/// Its code.
	pub(super) code: u8,
}

impl Icmp {
	/// Whether it says policy forbids the traffic. Port unreachable does not
	/// count: a port nothing listens on answers with it too.
	const fn is_prohibited(&self) -> bool {
		match self.from {
			// The network, the host, or the communication (RFC 1812 §5.2.7.1).
			IpAddr::V4(_) => self.kind == 3 && matches!(self.code, 9 | 10 | 13),
			// The communication, and its two subsets: the source address's
			// policy, and a reject route (RFC 4443 §3.1).
			IpAddr::V6(_) => self.kind == 1 && matches!(self.code, 1 | 5 | 6),
		}
	}
}

impl fmt::Display for Icmp {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let protocol = if self.from.is_ipv6() {
			"ICMPv6"
		} else {
			"ICMP"
		};
		write!(f, "{protocol} type {}, code {}", self.kind, self.code)
	}
}

/// `quic`'s answer, with `rejection` in place of a timeout when it came
/// before `quic` finished. An answer from the host always wins.
pub(super) async fn or_rejected<T>(
	quic: impl Future<Output = Result<T, UdpFailure>>,
	rejection: impl Future<Output = Icmp>,
) -> Result<T, UdpFailure> {
	let mut quic = pin!(quic);
	let icmp = tokio::select! {
		biased;
		answer = &mut quic => return answer,
		icmp = rejection => icmp,
	};
	match quic.await {
		Err(UdpFailure::Timeout) => Err(UdpFailure::Prohibited(icmp)),
		answer => answer,
	}
}

/// The first ICMP error saying policy forbids UDP to `addr`. Never finishes
/// when none comes back.
pub(super) async fn prohibited(addr: SocketAddr) -> Icmp {
	match first_error(addr, Icmp::is_prohibited).await {
		Ok(icmp) => icmp,
		Err(error) => {
			tracing::debug!(%error, %addr, "cannot watch for ICMP errors");
			pending().await
		},
	}
}

/// Sends to `addr` until an ICMP error that is `wanted` comes back.
async fn first_error(addr: SocketAddr, wanted: impl Fn(&Icmp) -> bool) -> io::Result<Icmp> {
	let local: IpAddr = if addr.is_ipv6() {
		Ipv6Addr::UNSPECIFIED.into()
	} else {
		Ipv4Addr::UNSPECIFIED.into()
	};
	let socket = UdpSocket::bind((local, 0)).await?;
	queue_errors(&socket, addr.is_ipv6())?;
	socket.connect(addr).await?;
	let mut resend = tokio::time::interval(RESEND);
	loop {
		tokio::select! {
			_ = resend.tick() => {
				// Fails with an earlier datagram's error, which the queue
				// holds in full.
				let _ = socket.send(DATAGRAM).await;
			},
			icmp = socket.async_io(Interest::ERROR, || next_error(&socket)) => {
				if let Some(icmp) = icmp?.filter(&wanted) {
					return Ok(icmp);
				}
			},
		}
	}
}

/// Has the kernel queue the ICMP errors about what `socket` sends.
fn queue_errors(socket: impl AsFd, v6: bool) -> io::Result<()> {
	let (level, option) = if v6 {
		(libc::IPPROTO_IPV6, libc::IPV6_RECVERR)
	} else {
		(libc::IPPROTO_IP, libc::IP_RECVERR)
	};
	let on: libc::c_int = 1;
	// SAFETY: the socket is borrowed, so open; `on` is a c_int of the length
	// given and outlives the call.
	let set = unsafe {
		libc::setsockopt(
			socket.as_fd().as_raw_fd(),
			level,
			option,
			(&raw const on).cast(),
			size_of::<libc::c_int>() as libc::socklen_t,
		)
	};
	if set == 0 {
		Ok(())
	} else {
		Err(io::Error::last_os_error())
	}
}

/// Takes the next error off `socket`'s queue: `None` for one that did not
/// come by ICMP.
///
/// # Errors
/// [`io::ErrorKind::WouldBlock`] when the queue is empty.
fn next_error(socket: impl AsFd) -> io::Result<Option<Icmp>> {
	let room = (size_of::<libc::sock_extended_err>() + size_of::<libc::sockaddr_in6>()) as u32;
	// SAFETY: CMSG_SPACE only computes a size.
	let space = unsafe { libc::CMSG_SPACE(room) } as usize;
	// `u64`s: a control buffer aligned for `cmsghdr`.
	let mut control = vec![0u64; space.div_ceil(size_of::<u64>())];
	// SAFETY: zero is a valid `msghdr`: no name, no buffers.
	let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
	msg.msg_control = control.as_mut_ptr().cast();
	msg.msg_controllen = space as _;
	// SAFETY: `msg` points at `control`, which outlives the call; the socket
	// is borrowed, so open.
	let got = unsafe {
		libc::recvmsg(
			socket.as_fd().as_raw_fd(),
			&raw mut msg,
			libc::MSG_ERRQUEUE | libc::MSG_DONTWAIT,
		)
	};
	if got < 0 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: `msg` names `control` and how much of it the kernel filled.
	let header = unsafe { libc::CMSG_FIRSTHDR(&raw const msg) };
	if header.is_null() {
		return Ok(None);
	}
	// SAFETY: a non-null header is `control`'s first, with room for a
	// `sock_extended_err` and the larger socket address after it, all of it
	// initialized; the reads may be unaligned.
	let (level, option, error, v4, v6) = unsafe {
		let data = libc::CMSG_DATA(header).cast::<libc::sock_extended_err>();
		let offender = libc::SO_EE_OFFENDER(data);
		(
			(*header).cmsg_level,
			(*header).cmsg_type,
			data.read_unaligned(),
			offender.cast::<libc::sockaddr_in>().read_unaligned(),
			offender.cast::<libc::sockaddr_in6>().read_unaligned(),
		)
	};
	let from: IpAddr = match (level, option, error.ee_origin) {
		(libc::IPPROTO_IP, libc::IP_RECVERR, libc::SO_EE_ORIGIN_ICMP) => {
			Ipv4Addr::from(v4.sin_addr.s_addr.to_ne_bytes()).into()
		},
		(libc::IPPROTO_IPV6, libc::IPV6_RECVERR, libc::SO_EE_ORIGIN_ICMP6) => {
			Ipv6Addr::from(v6.sin6_addr.s6_addr).into()
		},
		_ => return Ok(None),
	};
	Ok(Some(Icmp { from, kind: error.ee_type, code: error.ee_code }))
}

#[cfg(test)]
mod tests {
	use std::future::ready;

	use super::*;

	const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
	const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);

	/// The kernel's own answer for a closed loopback port, on both families.
	#[tokio::test]
	async fn a_closed_port_answers_port_unreachable_which_is_no_rejection() {
		for (ip, kind, code) in [(V4, 3, 3), (V6, 1, 4)] {
			let Ok(taken) = std::net::UdpSocket::bind((ip, 0)) else {
				assert!(ip.is_ipv6(), "IPv4 loopback is always there");
				continue;
			};
			let addr = taken.local_addr().expect("address");
			drop(taken);
			let icmp = tokio::time::timeout(Duration::from_secs(5), first_error(addr, |_| true))
				.await
				.expect("the kernel answers")
				.expect("the error queue reads");
			assert_eq!(icmp, Icmp { from: ip, kind, code });
			assert!(!icmp.is_prohibited(), "{icmp}");
		}
	}

	#[test]
	fn only_policy_codes_of_the_senders_own_protocol_are_rejections() {
		let codes = |from, kind| {
			(0..=u8::MAX)
				.filter(|&code| Icmp { from, kind, code }.is_prohibited())
				.collect::<Vec<_>>()
		};
		assert_eq!(codes(V4, 3), [9, 10, 13]);
		assert_eq!(codes(V6, 1), [1, 5, 6]);
		assert!(codes(V4, 1).is_empty());
		assert!(codes(V6, 3).is_empty());
	}

	#[tokio::test]
	async fn a_rejection_replaces_a_timeout_and_nothing_else() {
		let icmp = Icmp { from: V4, kind: 3, code: 13 };
		// Finishes after the rejection is in.
		let later = |answer: Result<&'static str, UdpFailure>| async {
			tokio::task::yield_now().await;
			answer
		};
		let rejected = or_rejected(later(Err(UdpFailure::Timeout)), ready(icmp)).await;
		assert_eq!(rejected, Err(UdpFailure::Prohibited(icmp)));
		assert_eq!(or_rejected(later(Ok("key")), ready(icmp)).await, Ok("key"));
		let refused = UdpFailure::Other(String::from("refused"));
		assert_eq!(or_rejected(later(Err(refused.clone())), ready(icmp)).await, Err(refused));
		let silent = or_rejected(later(Err(UdpFailure::Timeout)), pending()).await;
		assert_eq!(silent, Err(UdpFailure::Timeout));
	}
}
