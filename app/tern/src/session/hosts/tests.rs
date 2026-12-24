#[cfg(desktop)]
use parking_lot::Mutex;

use super::*;
#[cfg(desktop)]
use crate::{
	daemon::{
		client,
		wire::{self, Reply, Request},
	},
	session::tests::{heard_windows, host_welcome, visited_ago},
};

#[test]
#[cfg(native)]
fn restoring_a_host_is_silent_but_an_explicit_connection_always_reports_failure() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let unreachable = || {
		ConnectError::Unreachable(remote::Unreachable {
			ways:    Vec::new(),
			timeout: Some(Duration::from_secs(10)),
			why:     String::from("timed out"),
		})
	};
	// Returns whether a failed attempt on `host` left a notice.
	let fail = |s: &mut Session, host: HostId, reason| {
		s.out.toasts.clear();
		s.daemon
			.attempts
			.tx
			.send(Attempt::Finished { host, reason, result: Err(unreachable()) })
			.expect("sent");
		assert!(s.poll_attempts(), "the attempt landed");
		assert_eq!(
			s.host(host).expect("the host").link.state,
			HostState::Failed(unreachable().to_string())
		);
		!s.out.toasts.is_empty()
	};
	let host = s.stage_host("me@desk").expect("a host");
	assert!(!fail(&mut s, host, ConnectReason::Restore), "silent even with notices on");
	assert!(fail(&mut s, host, ConnectReason::SwitchWindow));

	s.set_host_quiet("me@desk", true);
	assert!(!fail(&mut s, host, ConnectReason::SwitchWindow));
	assert!(fail(&mut s, host, ConnectReason::Explicit));

	s.set_host_quiet("me@desk", false);
	s.settings.host_notices = false;
	assert!(!fail(&mut s, host, ConnectReason::SwitchWindow));
	assert!(fail(&mut s, host, ConnectReason::Explicit));
}

/// The hosts a host's machine shares are offered once each, by the
/// first host sharing them and under the name it gave, but not those
/// saved here or in the window already.
#[test]
#[cfg(native)]
fn shared_hosts_leave_out_those_saved_or_shown_here() {
	let dir = tempfile::tempdir().expect("a config directory");
	// SAFETY: nextest runs each test in a process of its own; nothing
	// else reads the environment here.
	unsafe { std::env::set_var(crate::settings::CONFIG_DIR_ENV, dir.path()) };
	std::fs::write(dir.path().join("hosts"), "me@alpha\n").expect("a hosts file");
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	s.ephemeral = false;
	let desk = s.stage_host("me@desk").expect("a host");
	let laptop = s.stage_host("me@laptop").expect("a host");
	let host = |address: &str, name: Option<&str>| SharedHost {
		address: address.to_owned(),
		name:    name.map(str::to_owned),
	};
	s.hear_shared_hosts(desk, vec![
		host("me@alpha", Some("Alpha")),
		host("me@laptop", None),
		host("root@gamma:9000", Some("Gamma")),
		host("not a host", None),
		host("me@delta:8376", None),
	]);
	s.hear_shared_hosts(laptop, vec![host("me@delta", Some("Delta")), host("me@desk", None)]);
	s.hear_shared_hosts(LOCAL, vec![host("me@local-only", None)]);
	assert_eq!(s.shared_hosts(), [
		Offered {
			from:    desk,
			address: String::from("root@gamma:9000"),
			name:    String::from("Gamma"),
		},
		Offered { from: desk, address: String::from("me@delta"), name: String::from("delta") },
	]);
	// Saved here since: no longer offered.
	remote::add_host(&"me@delta".parse().expect("a spec")).expect("saved");
	let left: Vec<String> = s.shared_hosts().into_iter().map(|o| o.address).collect();
	assert_eq!(left, ["root@gamma:9000"]);
}

/// Retry on a remote pane whose host this window has no connection to
/// is the host's to answer: the pane is not restarted (which would only
/// say again that the host is not connected) and keeps its card until
/// the host's daemon hands its program back.
#[test]
#[cfg(native)]
fn retrying_a_pane_on_an_unconnected_host_leaves_it_to_the_host() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let host = s.stage_host("me@example.com").expect("a host");
	s.new_space_on(host, None);
	let pane = s
		.panes
		.iter()
		.find(|p| host_of(p.id) == host)
		.expect("a pane there")
		.id;
	let lost = String::from("Lost the connection to example.com");
	s.pane_mut(pane).expect("the pane").error = Some(lost.clone());
	// Still connecting: nothing to ask again, and nothing to restart.
	s.retry(pane);
	assert_eq!(s.pane(pane).expect("the pane").error, Some(lost));
	assert_eq!(s.host(host).expect("the host").link.state, HostState::Connecting);
}

/// The welcome over a hostless device's own session says which host is
/// on its way only while one connects without having attached: once it
/// failed, it is how to connect a computer again.
#[test]
#[cfg(native)]
fn a_host_is_arriving_only_while_it_first_connects() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	assert!(s.arriving().is_none(), "no host added");
	let host = s.stage_host("me@example.com").expect("a host");
	assert_eq!(s.arriving().map(|h| h.id), Some(host));
	s.set_host_state(host, HostState::Resuming);
	assert_eq!(s.arriving().map(|h| h.id), Some(host), "a cloud machine waking");
	s.set_host_state(host, HostState::Failed(String::from("timed out")));
	assert!(s.arriving().is_none(), "it gave up");
}

/// A link to a session on a host waits while the host is on its way,
/// waiting for its key to be verified included, and stops waiting once
/// it failed: a host that never attached has nothing to show.
#[test]
#[cfg(native)]
fn a_link_waits_for_a_host_only_while_it_is_on_its_way() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let host = s.stage_host("me@example.com").expect("a host");
	assert!(s.host_arriving(host), "connecting");
	s.set_host_state(host, HostState::Verify(String::from("SHA256:abc")));
	assert!(s.host_arriving(host), "its key waits for the user");
	s.set_host_state(host, HostState::Failed(String::from("timed out")));
	assert!(!s.host_arriving(host), "it gave up");
	assert!(!s.host_arriving(LOCAL), "this machine is no host on its way");
}

/// Moving a host reorders the window's hosts and the hosts file alike;
/// the ends and this machine stay put, and disconnecting keeps it saved.
#[test]
#[cfg(native)]
fn moving_a_host_reorders_hosts_and_the_saved_list() {
	let dir = tempfile::tempdir().expect("a config directory");
	// SAFETY: nextest runs each test in a process of its own; nothing
	// else reads the environment here.
	unsafe { std::env::set_var(crate::settings::CONFIG_DIR_ENV, dir.path()) };
	std::fs::write(dir.path().join("hosts"), "me@alpha\nme@beta\n").expect("a hosts file");
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	s.ephemeral = false;
	let alpha = s.stage_host("me@alpha").expect("a host");
	let beta = s.stage_host("me@beta").expect("a host");
	let order = |s: &Session| s.hosts().iter().map(|h| h.id).collect::<Vec<_>>();
	let saved = || {
		remote::hosts()
			.into_iter()
			.map(|h| h.spec.to_string())
			.collect::<Vec<_>>()
	};
	assert_eq!(order(&s), [LOCAL, alpha, beta]);
	assert!(!s.can_move_host(alpha, true), "this machine stays first");
	assert!(!s.can_move_host(beta, false), "the last host stays last");
	assert!(!s.can_move_host(LOCAL, false), "this machine does not move");

	s.move_host(beta, true);
	assert_eq!(order(&s), [LOCAL, beta, alpha]);
	assert_eq!(saved(), ["me@beta", "me@alpha"]);
	s.move_host(beta, false);
	assert_eq!(order(&s), [LOCAL, alpha, beta]);
	assert_eq!(saved(), ["me@alpha", "me@beta"]);

	s.detach_host(alpha);
	assert_eq!(order(&s), [LOCAL, beta]);
	assert_eq!(saved(), ["me@alpha", "me@beta"], "a disconnected host stays saved");
}

#[test]
fn a_reconnecting_link_tries_again_after_its_backoff() {
	let now = Instant::now();
	let attempt = |attempt| LinkState::Reconnecting { attempt, error: String::new() };
	assert_eq!(retry_at(&attempt(1), now), Some(now), "the first attempt follows at once");
	let third = retry_at(&attempt(3), now).expect("a reconnecting link tries again");
	let wait = third.duration_since(now);
	assert!(wait >= Duration::from_millis(400) && wait <= Duration::from_millis(500), "{wait:?}");
	assert_eq!(retry_at(&LinkState::Connected, now), None);
	assert_eq!(retry_at(&LinkState::Failed(String::from("refused")), now), None);
}

#[test]
#[cfg(desktop)]
fn reconnect_resume_requires_cloud_idle_worker_and_cooldown() {
	let now = Instant::now();
	let link = LinkState::Reconnecting { attempt: 1, error: String::from("paused") };
	assert!(cloud_resume_due(Some(true), false, None, &link, now));
	assert!(!cloud_resume_due(Some(false), false, None, &link, now));
	assert!(cloud_resume_due(None, false, None, &link, now), "look up unknown records off-thread");
	assert!(!cloud_resume_due(Some(true), true, None, &link, now));

	let last = Some(now);
	let before = now + Duration::from_millis(29_999);
	let due = now + Duration::from_secs(30);
	assert!(!cloud_resume_due(Some(true), false, last, &link, before));
	assert!(cloud_resume_due(Some(true), false, last, &link, due));
	assert!(!cloud_resume_due(Some(true), true, last, &link, due));
	for link in
		[LinkState::Connected, LinkState::Stalled, LinkState::Failed(String::from("refused"))]
	{
		assert!(!cloud_resume_due(Some(true), false, None, &link, due));
	}
}

#[test]
#[cfg(desktop)]
fn reconnecting_displays_resuming_until_link_returns() {
	let started = Instant::now();
	let mut resume = CloudResume {
		in_flight: Some(started),
		last_attempt: Some(started),
		..CloudResume::default()
	};
	let mut state =
		resume.link_changed(LinkState::Reconnecting { attempt: 1, error: String::from("paused") });
	assert!(matches!(state, HostState::Reconnecting { attempt: 1, .. }));
	resume.resuming(started, &mut state);
	assert_eq!(state, HostState::Resuming);
	for attempt in 2..=12 {
		state = resume
			.link_changed(LinkState::Reconnecting { attempt, error: String::from("still waking") });
		assert_eq!(state, HostState::Resuming);
	}

	state = resume.link_changed(LinkState::Connected);
	assert_eq!(state, HostState::Connected);
	assert!(!resume.resuming);
	assert!(resume.in_flight.is_some(), "a live worker still owns the single-flight slot");
	// A delayed lifecycle notification must not hide the connected link.
	resume.resuming(started, &mut state);
	assert_eq!(state, HostState::Connected);
	assert!(resume.finish(started, &mut state));
	assert_eq!(state, HostState::Connected);
	assert!(resume.in_flight.is_none());

	state = resume.link_changed(LinkState::Reconnecting {
		attempt: 1,
		error:   String::from("another outage"),
	});
	assert!(matches!(state, HostState::Reconnecting { attempt: 1, .. }));
	resume.resuming(started, &mut state);
	assert!(matches!(state, HostState::Reconnecting { attempt: 1, .. }));
}

#[test]
#[cfg(desktop)]
fn finished_resume_restores_latest_attempt_and_ignores_stale_workers() {
	let started = Instant::now();
	let mut resume = CloudResume {
		in_flight: Some(started),
		last_attempt: Some(started),
		..CloudResume::default()
	};
	let mut state =
		resume.link_changed(LinkState::Reconnecting { attempt: 1, error: String::from("paused") });
	let stale = started + Duration::from_secs(1);
	resume.resuming(stale, &mut state);
	assert!(matches!(state, HostState::Reconnecting { .. }));
	assert!(!resume.finish(stale, &mut state));
	assert_eq!(resume.in_flight, Some(started));

	resume.resuming(started, &mut state);
	state =
		resume.link_changed(LinkState::Reconnecting { attempt: 3, error: String::from("latest") });
	assert_eq!(state, HostState::Resuming);
	assert!(resume.finish(started, &mut state));
	assert_eq!(state, HostState::Reconnecting { attempt: 3, error: String::from("latest") });
	assert!(!cloud_resume_due(
		Some(true),
		resume.in_flight.is_some(),
		resume.last_attempt,
		&LinkState::Reconnecting { attempt: 4, error: String::new() },
		started + Duration::from_secs(29),
	));
}

#[test]
#[cfg(desktop)]
fn running_cloud_needs_no_lifecycle_change() {
	assert_eq!(
		recover_cloud(
			Ok(stencil_e2b::State::Running),
			|| panic!("running machines do not show Resuming"),
			|| panic!("running machines do not need waking"),
			|| panic!("running machines are not forgotten"),
		)
		.unwrap(),
		ResumeAction::Retry,
	);
}

#[test]
#[cfg(desktop)]
fn resume_state_table() {
	use stencil_e2b::{Error, State};
	assert_eq!(resume_decision(Ok(State::Paused)).unwrap(), ResumeAction::Resume);
	assert_eq!(resume_decision(Ok(State::Running)).unwrap(), ResumeAction::Retry);
	assert_eq!(resume_decision(Err(Error::NotFound)).unwrap(), ResumeAction::Gone);
	assert!(matches!(resume_decision(Err(Error::Unauthorized)), Err(Error::Unauthorized)));
}

#[test]
#[cfg(desktop)]
fn resume_failure_does_not_forget() {
	assert!(
		recover_cloud(
			Ok(stencil_e2b::State::Paused),
			|| {},
			|| Err(stencil_e2b::Error::Unauthorized),
			|| panic!("authorization failures do not forget machines"),
		)
		.is_err()
	);
}

#[test]
#[cfg(desktop)]
fn paused_cloud_wakes_once_and_gone_cloud_forgets_record() {
	use std::{
		cell::Cell,
		sync::atomic::{AtomicU64, Ordering},
	};

	use stencil_e2b::{Error, State};

	use crate::cloud::{
		machines::{Machine, ProviderId, Sent, SentCheckout, SentTab, Store},
		tab::Layout,
	};
	static NEXT: AtomicU64 = AtomicU64::new(0);
	let path = std::env::temp_dir().join(format!(
		"tern-resume-{}-{}.json",
		std::process::id(),
		NEXT.fetch_add(1, Ordering::Relaxed),
	));
	let mut store = Store::at(path.clone()).unwrap();
	let machine = Machine {
		provider:  ProviderId::Stencil,
		sandbox:   "sandbox".into(),
		host:      "host".into(),
		name:      "checkout".into(),
		checkouts: vec![SentCheckout {
			root: "/checkout".into(),
			dir:  "~/checkout".into(),
			sent: Sent {
				branch:   None,
				head:     "a".into(),
				index:    "b".into(),
				worktree: "c".into(),
			},
		}],
		tab:       SentTab {
			name:   None,
			color:  None,
			layout: Layout::Pane(0),
			focus:  0,
			panes:  Vec::new(),
		},
	};
	store.upsert(machine.clone()).unwrap();
	let connects = Cell::new(0);
	let resuming = Cell::new(false);
	let action = recover_cloud(
		Ok(State::Paused),
		|| resuming.set(true),
		|| {
			connects.update(|n| n + 1);
			Ok(())
		},
		|| {
			store
				.remove(&machine.provider, &machine.sandbox)
				.map_err(|e| e.to_string())
		},
	)
	.unwrap();
	assert_eq!(action, ResumeAction::Resume);
	assert!(resuming.get());
	assert_eq!(connects.get(), 1);
	assert_eq!(store.records().len(), 1);
	let action = recover_cloud(
		Err(Error::NotFound),
		|| panic!("gone machines do not resume"),
		|| panic!("gone machines do not connect"),
		|| {
			store
				.remove(&machine.provider, &machine.sandbox)
				.map_err(|e| e.to_string())
		},
	)
	.unwrap();
	assert_eq!(action, ResumeAction::Gone);
	assert!(Store::at(path.clone()).unwrap().records().is_empty());
	std::fs::remove_file(path).unwrap();
}

#[test]
fn a_shells_directory_is_on_the_machine_its_daemon_connection_reached() {
	use crate::daemon::identity::{Hop, Identity, Method};
	let mut devbox = Host::local(1, Registry::default());
	devbox.id = 3;
	devbox.link.identity = Some(Identity {
		hops: vec![
			Hop::new("me", Method::Local, "", "laptop", "me"),
			Hop::new("SHA256:k me@laptop", Method::SshKey, "10.0.0.2", "devbox", "me"),
		],
	});
	let hosts = [devbox];
	// A remote host's (or a browser tab's) shell on that machine: the
	// Files root follows it.
	assert!(names_machine_of(&hosts, 3, "devbox.lan"));
	// An ssh hop inside it: another machine, whose paths are not there.
	assert!(!names_machine_of(&hosts, 3, "other"));
	assert!(!names_machine_of(&hosts, 3, "laptop"), "not the chain's origin");
	assert!(!names_machine_of(&hosts, 4, "devbox"), "only that host's machine");
}

/// A pairing refused before any key was challenged blames the code;
/// one refused after it (the code was taken, the login failed) or a
/// computer that never answered says what happened instead.
#[test]
#[cfg(native)]
fn a_pairing_failure_blames_the_code_only_when_the_host_took_no_key() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let denied = |stage| {
		ConnectError::Denied(Box::new(remote::Denial {
			user: Some(String::from("you")),
			keys: Vec::new(),
			tailscale: false,
			stage,
			reason: String::from("permission denied"),
		}))
	};
	let cases = [
		("you@one.example", denied(remote::DenialStage::Hello), "Your computer refused this code"),
		(
			"you@two.example",
			denied(remote::DenialStage::Session { user: Some(String::from("you")), why: None }),
			"Could not connect to ",
		),
		(
			"you@three.example",
			ConnectError::Unreachable(remote::Unreachable {
				ways:    Vec::new(),
				timeout: Some(Duration::from_secs(10)),
				why:     String::from("timed out"),
			}),
			"Could not connect to ",
		),
	];
	for (address, error, says) in cases {
		let host = s.stage_host(address).expect("a host");
		let name = String::from("studio");
		s.daemon
			.attempts
			.tx
			.send(Attempt::Paired { host, result: Err(error), name })
			.expect("sent");
		s.out.toasts.clear();
		assert!(s.poll_attempts(), "{address}: the attempt landed");
		let toast = s.out.toasts.last().expect("a toast");
		assert!(toast.text.starts_with(says), "{address}: {:?}", toast.text);
		assert!(
			matches!(s.host(host).expect("the host").link.state, HostState::Failed(_)),
			"{address}"
		);
	}
}

#[test]
fn tagged_ids_round_trip_and_name_their_host() {
	let id = tagged(3, 1 << 32 | 7);
	assert_eq!(host_of(id), 3);
	assert_eq!(native(id), 1 << 32 | 7);
	assert_eq!(tagged(LOCAL, 42), 42, "local ids are the daemon's own");
	assert_eq!(host_of(42), LOCAL);
}

#[test]
fn host_names_match_ignoring_case_and_domain() {
	assert!(same_host("Box.lan", "box.lan"));
	assert!(same_host("box", "box.lan"));
	assert!(same_host("box.lan", "BOX"));
	assert!(!same_host("box.lan", "box.home"));
	assert!(!same_host("boxer", "box"));
}

/// A window whose shells run on a recorded daemon of this machine.
#[cfg(desktop)]
fn window() -> Session {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	let (client, _) = client::recording(wire::VERSION, None);
	s.attach(client, Welcome {
		ids: 1,
		window: Some(String::new()),
		..host_welcome(wire::VERSION, None)
	});
	s.set_wake(Wake::Noop);
	s
}

/// Finishes dialing `host` over a recorded client, its daemon at protocol
/// `level` keeping `layout` for this window: the client, and what it sends.
#[cfg(desktop)]
fn dialed(
	s: &mut Session,
	host: HostId,
	level: u32,
	layout: Option<String>,
) -> (Client, Arc<Mutex<Vec<Request>>>) {
	attempted(s, host, ConnectReason::Explicit, level, layout)
}

/// [`dialed`] for an attempt made for `reason`.
#[cfg(desktop)]
fn attempted(
	s: &mut Session,
	host: HostId,
	reason: ConnectReason,
	level: u32,
	layout: Option<String>,
) -> (Client, Arc<Mutex<Vec<Request>>>) {
	let recorded = answered(s, host, reason, level, layout);
	assert!(s.poll_attempts(), "the attempt landed");
	recorded
}

/// [`attempted`], for the next poll to hear of.
#[cfg(desktop)]
fn answered(
	s: &Session,
	host: HostId,
	reason: ConnectReason,
	level: u32,
	layout: Option<String>,
) -> (Client, Arc<Mutex<Vec<Request>>>) {
	let (client, sent) = client::recording(level, None);
	let result = Ok((client.clone(), host_welcome(level, layout)));
	s.daemon
		.attempts
		.tx
		.send(Attempt::Finished { host, reason, result })
		.expect("sent");
	(client, sent)
}

/// Whether `request` starts a program on the host or keeps a structure there.
#[cfg(desktop)]
fn starts(request: &Request) -> bool {
	matches!(request, Request::Spawn(_) | Request::Layout(_) | Request::SwapLayout { .. })
}

/// A host dialed while another of its windows runs panes gets no session
/// until one is wanted: nothing starts there, and nothing is published.
#[test]
#[cfg(desktop)]
fn a_dialed_host_with_running_windows_asks_before_starting_a_session() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	let (client, sent) = dialed(&mut s, host, wire::VERSION, None);
	s.publish();
	client.hear(heard_windows(&["3"]));
	s.poll();
	s.publish();
	assert!(s.host_spaces(host).is_empty());
	assert_eq!(s.out.take_window_choice().map(|c| c.host), Some(host));
	assert!(!sent.lock().iter().any(starts), "{:?}", sent.lock());

	s.new_space_on(host, None);
	assert_eq!(s.host_spaces(host).len(), 1);
	s.publish();
	assert!(
		sent
			.lock()
			.iter()
			.any(|r| matches!(r, Request::Layout(_) | Request::SwapLayout { .. }))
	);
}

/// The names of `host`'s sessions in the window.
#[cfg(desktop)]
fn names(s: &Session, host: HostId) -> Vec<String> {
	s.host_spaces(host)
		.iter()
		.map(|space| space.name.clone())
		.collect()
}

/// With no other window running panes there is nothing to choose: the
/// host's default session opens and shows.
#[test]
#[cfg(desktop)]
fn a_dialed_host_with_nothing_running_opens_its_session() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	let (client, _) = dialed(&mut s, host, wire::VERSION, None);
	client.hear(heard_windows(&[]));
	s.poll();
	assert_eq!(names(&s, host), [DEFAULT_SPACE]);
	assert_eq!(s.current_host(), host);
	assert!(!s.out.window_choice_waits());
}

/// A daemon too old to list its windows is not waited for.
#[test]
#[cfg(desktop)]
fn a_host_that_cannot_list_its_windows_opens_a_session_at_once() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	let (_, sent) = dialed(&mut s, host, wire::ATTENTION_LEVEL - 1, None);
	assert_eq!(names(&s, host), [DEFAULT_SPACE]);
	assert!(
		!sent
			.lock()
			.iter()
			.any(|r| matches!(r, Request::Attention { .. }))
	);
}

/// What the daemon kept for a window left on the start page: one session
/// `work` with a chooser block, or with a terminal in its place, `locked` or
/// noted.
#[cfg(desktop)]
fn start_page(chooser: bool, locked: bool, note: Option<&str>) -> String {
	serde_json::json!({
		"spaces": [{ "id": 1, "name": "work", "locked": locked, "note": note }],
		"space": 1,
		"tabs": [{
			"id": 2, "space": 1, "name": null,
			"root": { "Leaf": 3 }, "focus": 3, "zoomed": false,
		}],
		"active": 2,
		"panes": [{ "id": 3, "cwd": "~", "command": null, "chooser": chooser }],
	})
	.to_string()
}

/// An unused start page the host kept for this window is no reason to show
/// it over windows that run panes; it is the session a choice of a new one
/// opens.
#[test]
#[cfg(desktop)]
fn an_unused_start_page_waits_for_the_choice_and_is_the_new_session() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	let kept = start_page(true, false, None);
	let (client, sent) = dialed(&mut s, host, wire::VERSION, Some(kept.clone()));
	client.hear(heard_windows(&["3"]));
	s.poll();
	// Another client changed it meanwhile: still the user's choice.
	client.hear(Reply::Layout { json: kept.replace("work", "renamed"), revision: 5 });
	s.poll();
	s.publish();
	assert!(s.host_spaces(host).is_empty());
	assert!(s.out.window_choice_waits());

	s.choose_new_session(host);
	assert_eq!(names(&s, host), ["renamed"]);
	assert_eq!(s.current_host(), host);
	assert!(!sent.lock().iter().any(|r| matches!(r, Request::Spawn(_))));

	// The daemon refuses an edit made over an older revision than its own.
	s.new_space_on(host, None);
	s.publish();
	let bases: Vec<u64> = sent
		.lock()
		.iter()
		.filter_map(|r| match r {
			Request::SwapLayout { base, .. } => Some(*base),
			_ => None,
		})
		.collect();
	assert_eq!(bases, [5]);
}

#[test]
#[cfg(desktop)]
fn an_unused_start_page_shows_when_no_other_window_runs_panes() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	let (client, _) = dialed(&mut s, host, wire::VERSION, Some(start_page(true, false, None)));
	client.hear(heard_windows(&[]));
	s.poll();
	assert_eq!(names(&s, host), ["work"]);
}

#[test]
#[cfg(desktop)]
fn a_kept_session_with_anything_in_it_shows_at_once() {
	let second = r#""spaces":[{"id":9,"name":"work","locked":false,"note":null},"#;
	for kept in [
		start_page(true, true, None),
		start_page(true, false, Some("note:1")),
		start_page(false, false, None),
		start_page(true, false, None).replace(r#""spaces":["#, second),
	] {
		let mut s = window();
		let host = s.stage_host("me@desk").expect("a host");
		let (client, _) = dialed(&mut s, host, wire::VERSION, Some(kept.clone()));
		client.hear(heard_windows(&["3"]));
		s.poll();
		assert!(names(&s, host).iter().all(|name| name == "work"), "{kept}");
		assert_eq!(s.current_host(), host, "{kept}");
		assert!(!s.out.window_choice_waits(), "{kept}");
	}
}

/// A host reconnecting behind a launch does not interrupt it; going to the
/// host asks, whether it has listed its windows yet or not.
#[test]
#[cfg(desktop)]
fn a_host_reconnecting_behind_a_launch_asks_only_once_the_user_goes_to_it() {
	for visit_first in [false, true] {
		let mut s = window();
		let host = s
			.register_host(parse("me@desk").expect("an address"), None, None)
			.expect("a host");
		let (client, _) = dialed(&mut s, host, wire::VERSION, None);
		if !visit_first {
			client.hear(heard_windows(&["3"]));
			s.poll();
			assert!(!s.out.window_choice_waits(), "it must not interrupt");
		}
		s.visit_host(host);
		assert!(s.host_spaces(host).is_empty(), "{visit_first}");
		client.hear(heard_windows(&["3"]));
		s.poll();
		assert!(s.host_spaces(host).is_empty(), "{visit_first}");
		assert_eq!(s.out.take_window_choice().map(|c| c.host), Some(host), "{visit_first}");
	}
}

/// A plugin works on the host it adds as soon as the call returns: that
/// host's session opens without asking.
#[test]
#[cfg(desktop)]
fn a_host_started_at_once_gets_its_session_without_asking() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	s.start_at_once(host);
	let (client, _) = dialed(&mut s, host, wire::VERSION, None);
	assert_eq!(names(&s, host), [DEFAULT_SPACE]);
	client.hear(heard_windows(&["3"]));
	s.poll();
	assert!(!s.out.window_choice_waits());

	// So does an attached one, with no session here, whose link is down.
	let mut s = window();
	let (host, _client) = down_host(&mut s);
	s.start_at_once(host);
	assert_eq!(s.host_spaces(host).len(), 1);
}

/// A window the user just named shows whatever it runs: they have chosen,
/// so nothing is asked.
#[test]
#[cfg(desktop)]
fn a_window_the_user_just_picked_shows_without_asking() {
	for reason in [ConnectReason::SwitchWindow, ConnectReason::AttachWindow] {
		for kept in [None, Some(start_page(true, false, None))] {
			let mut s = window();
			let host = s.stage_host("me@desk").expect("a host");
			let (client, _) = attempted(&mut s, host, reason, wire::VERSION, kept.clone());
			client.hear(heard_windows(&["3"]));
			s.poll();
			assert_eq!(s.host_spaces(host).len(), 1, "{kept:?}");
			assert_eq!(s.current_host(), host, "{kept:?}");
		}
	}
}

/// What a host was to open as it attached ends with the attach: a plugin's
/// host that kept a session asks like any other once the user comes back.
#[test]
#[cfg(desktop)]
fn a_host_started_at_once_asks_when_the_user_comes_back() {
	let mut s = window();
	let host = s.stage_host("me@desk").expect("a host");
	s.start_at_once(host);
	let (client, _) = dialed(&mut s, host, wire::VERSION, Some(start_page(false, false, None)));
	s.switch_host(LOCAL);
	let here = s.host_spaces(host)[0].id;
	s.close_space(here);
	s.visit_host(host);
	client.hear(heard_windows(&["3"]));
	s.poll();
	assert!(s.host_spaces(host).is_empty());
	assert!(s.out.window_choice_waits());
}

/// Going to a host still to list its windows, then hearing nothing runs
/// elsewhere, shows the session it opens.
#[test]
#[cfg(desktop)]
fn going_to_a_host_before_it_lists_its_windows_shows_its_session() {
	for kept in [None, Some(start_page(true, false, None))] {
		let mut s = window();
		let host = s
			.register_host(parse("me@desk").expect("an address"), None, None)
			.expect("a host");
		let (client, _) = dialed(&mut s, host, wire::VERSION, kept.clone());
		s.visit_host(host);
		client.hear(heard_windows(&[]));
		s.poll();
		assert_eq!(s.current_host(), host, "{kept:?}");
	}
}

/// Going to a host Tern still connects to starts nothing there: it asks, or
/// opens its session, once the host is attached.
#[test]
#[cfg(desktop)]
fn going_to_a_host_before_it_connects_starts_nothing_there() {
	for elsewhere in [true, false] {
		let mut s = window();
		let host = s
			.register_host(parse("me@desk").expect("an address"), None, None)
			.expect("a host");
		s.visit_host(host);
		assert!(s.host_spaces(host).is_empty(), "{elsewhere}");
		let (client, sent) = dialed(&mut s, host, wire::VERSION, None);
		client.hear(heard_windows(if elsewhere { &["3"] } else { &[] }));
		s.poll();
		s.publish();
		if elsewhere {
			assert!(s.host_spaces(host).is_empty());
			assert!(s.out.window_choice_waits());
			assert!(!sent.lock().iter().any(starts), "{:?}", sent.lock());
		} else {
			assert_eq!(names(&s, host), [DEFAULT_SPACE]);
			assert_eq!(s.current_host(), host);
		}
	}
}

/// An attached host with no session here, the question it asked already
/// taken, whose link then went down.
#[cfg(desktop)]
fn down_host(s: &mut Session) -> (HostId, Client) {
	let host = s.stage_host("me@desk").expect("a host");
	let (client, _) = dialed(s, host, wire::VERSION, None);
	client.hear(heard_windows(&["3"]));
	s.poll();
	assert!(s.out.take_window_choice().is_some());
	s.set_host_state(host, HostState::Reconnecting { attempt: 1, error: String::new() });
	(host, client)
}

/// Longer than the window waits for a host.
#[cfg(desktop)]
const TOO_LONG: Duration = VISIT_WAIT.saturating_add(Duration::from_secs(1));

/// Going to a host whose link is down starts nothing there either: it asks
/// once the list comes with the link.
#[test]
#[cfg(desktop)]
fn going_to_a_host_whose_link_is_down_asks_once_it_is_back() {
	let mut s = window();
	let (host, client) = down_host(&mut s);
	s.visit_host(host);
	assert!(s.host_spaces(host).is_empty());
	client.hear(heard_windows(&["3"]));
	s.poll();
	assert_eq!(s.out.take_window_choice().map(|c| c.host), Some(host));
}

/// A list that comes more than a minute after the user went to the host
/// takes them nowhere, and they hear that the wait is over, though the list
/// is there by then; going there again does.
#[test]
#[cfg(desktop)]
fn a_host_that_answers_late_interrupts_nobody() {
	for elsewhere in [true, false] {
		let mut s = window();
		let (host, client) = down_host(&mut s);
		s.visit_host(host);
		visited_ago(&mut s, TOO_LONG);
		let windows: &[&str] = if elsewhere { &["3"] } else { &[] };
		client.hear(heard_windows(windows));
		s.poll();
		assert_eq!(s.out.toasts.len(), 1, "{elsewhere}");
		assert!(!s.out.window_choice_waits(), "{elsewhere}");
		assert!(s.host_spaces(host).is_empty(), "{elsewhere}");

		s.visit_host(host);
		client.hear(heard_windows(windows));
		s.poll();
		assert_eq!(s.out.window_choice_waits(), elsewhere);
		assert_eq!(s.host_spaces(host).len(), usize::from(!elsewhere), "{elsewhere}");
	}
}

/// The window says so when it stops waiting for a host that did not answer
/// within the minute.
#[test]
#[cfg(desktop)]
fn a_host_that_does_not_answer_in_time_is_given_up_with_a_word() {
	let mut s = window();
	let (host, _client) = down_host(&mut s);
	s.visit_host(host);
	s.poll();
	assert_eq!(s.out.toasts.len(), 0, "still waiting");
	visited_ago(&mut s, TOO_LONG);
	s.poll();
	s.poll();
	let said: Vec<_> = s.out.toasts.iter().map(|t| t.level).collect();
	assert_eq!(said, [stencil_kit::ToastLevel::Warning]);
}

/// The time the user took to compare a host's key is not held against the
/// connection that follows.
#[test]
#[cfg(desktop)]
fn a_new_attempt_has_a_minute_of_its_own() {
	let mut s = window();
	// The attempt really dials, so to a name that never resolves.
	let host = s.stage_host("me@desk.invalid").expect("a host");
	s.visit_host(host);
	s.set_host_state(host, HostState::Verify(String::from("SHA256:key")));
	visited_ago(&mut s, TOO_LONG);
	s.connect_host(host, ConnectReason::Explicit);
	assert!(!s.end_visit());
	assert_eq!(s.out.toasts.len(), 0);
}

/// A launch's connection that fails is silent, unless the user went to the
/// host meanwhile.
#[test]
#[cfg(desktop)]
fn a_host_the_user_went_to_says_when_its_launch_connection_fails() {
	let mut s = window();
	let host = s
		.register_host(parse("me@desk").expect("an address"), None, None)
		.expect("a host");
	s.visit_host(host);
	s.out.toasts.clear();
	let result = Err(ConnectError::Unreachable(remote::Unreachable {
		ways:    Vec::new(),
		timeout: Some(Duration::from_secs(10)),
		why:     String::from("timed out"),
	}));
	s.daemon
		.attempts
		.tx
		.send(Attempt::Finished { host, reason: ConnectReason::Restore, result })
		.expect("sent");
	assert!(s.poll_attempts(), "the attempt landed");
	assert!(!s.out.toasts.is_empty());
}

/// A session that came to this window's own there while the link was down
/// is what the user went there for: it shows, and the host's list, which
/// may come with it, asks nothing.
#[test]
#[cfg(desktop)]
fn going_to_a_host_whose_window_gained_a_session_shows_it() {
	for listed in [false, true] {
		let mut s = window();
		let (host, client) = down_host(&mut s);
		s.visit_host(host);
		// The link is back: the window's structure there, then what runs.
		client.hear(Reply::Layout { json: start_page(false, false, None), revision: 1 });
		if listed {
			client.hear(heard_windows(&["3"]));
		}
		s.poll();
		s.publish();
		assert_eq!(names(&s, host), ["work"], "{listed}");
		assert_eq!(s.current_host(), host, "{listed}");
		assert!(!s.out.window_choice_waits(), "{listed}");
	}
}

/// A link that starts Tern goes to its host, and the one the window showed
/// last joins behind it, whichever connects first.
#[test]
#[cfg(desktop)]
fn a_link_that_starts_tern_goes_before_the_host_shown_last() {
	for link_first in [false, true] {
		let mut s = window();
		let mut add = |address, show| {
			s.register_host(parse(address).expect("an address"), None, Some(show))
				.expect("a host")
		};
		let linked = add("me@box", Show::Saved);
		let mut order = [add("me@desk", Show::At(1, None)), linked];
		if link_first {
			order.reverse();
		}
		let kept = Some(start_page(false, false, None));
		let _connected = order.map(|host| {
			let client = answered(&s, host, ConnectReason::Restore, wire::VERSION, kept.clone());
			s.poll();
			client
		});
		s.poll();
		assert_eq!(s.current_host(), linked, "{link_first}");
	}
}

/// The window waits for the last host the user went to: once they go
/// anywhere else, the one before takes them nowhere and asks nothing. Nor
/// does one they had just added, or one a launch shows again.
#[test]
#[cfg(desktop)]
fn going_elsewhere_ends_the_wait_for_a_host() {
	type Goes = fn(&mut Session, HostId);
	let goes: [(&str, Goes); 9] = [
		("to this machine", |s, _| s.visit_host(LOCAL)),
		("to another host", |s, other| s.visit_host(other)),
		("to a window of it", |s, other| s.show_host_window(other, String::from("3"))),
		("to one they add", |s, _| {
			s.stage_host("me@new.invalid").expect("a host");
		}),
		("to another session", |s, _| s.switch_space(s.spaces[1].id)),
		("to a tab of it", |s, _| s.select_tab(s.space_tabs(s.spaces[1].id)[0])),
		("to a block of it", |s, _| {
			let tab = s.space_tabs(s.spaces[1].id)[0];
			s.focus(s.tabs[tab].focus);
		}),
		("to a new session", |s, _| {
			s.new_space(None);
		}),
		("to one after theirs ended", |s, _| {
			s.close_space(s.space);
			s.poll();
			s.new_space(None);
		}),
	];
	// What the host has to show: a session of this window's own, other
	// windows, nothing.
	let shows: [(Option<String>, &[&str]); 3] =
		[(Some(start_page(false, false, None)), &[]), (None, &["3"]), (None, &[])];
	for show in [None, Some(Show::Saved), Some(Show::At(1, None))] {
		for (went, go) in goes {
			for (kept, windows) in &shows {
				let mut s = window();
				let first = s.space;
				s.new_space(None);
				s.switch_space(first);
				let mut add = |address, show| {
					s.register_host(parse(address).expect("an address"), None, show)
						.expect("a host")
				};
				// A window of it is dialed, so at a name that never resolves.
				let (host, other) = (add("me@desk", show), add("me@box.invalid", None));
				if show.is_none() {
					s.visit_host(host);
				}
				s.poll();
				go(&mut s, other);
				let (client, _) =
					answered(&s, host, ConnectReason::Explicit, wire::VERSION, kept.clone());
				s.poll();
				client.hear(heard_windows(windows));
				s.poll();
				let case = format!("{show:?} {went} {windows:?}");
				assert_ne!(s.current_host(), host, "{case}");
				assert!(!s.out.window_choice_waits(), "{case}");
			}
		}
	}
}

/// They went nowhere when a script worked in another session and came right
/// back, or when the session they wait in ended: the host still takes them
/// along.
#[test]
#[cfg(desktop)]
fn the_wait_outlives_a_quick_trip_and_its_session() {
	type Moves = fn(&mut Session, u64, u64);
	let moves: [(&str, Moves); 2] = [
		("a quick trip", |s, here, there| {
			s.switch_space(there);
			s.switch_space(here);
		}),
		("its session ended", |s, here, _| s.close_space(here)),
	];
	for show in [None, Some(Show::Saved), Some(Show::At(1, None))] {
		for (what, moves) in moves {
			let mut s = window();
			let here = s.space;
			let there = s.new_space(None);
			s.switch_space(here);
			let host = s
				.register_host(parse("me@desk").expect("an address"), None, show)
				.expect("a host");
			if show.is_none() {
				s.visit_host(host);
			}
			s.poll();
			moves(&mut s, here, there);
			let (client, _) = answered(&s, host, ConnectReason::Explicit, wire::VERSION, None);
			s.poll();
			client.hear(heard_windows(&["3"]));
			s.poll();
			assert!(s.out.window_choice_waits(), "{show:?} {what}");
		}
	}
}

/// Nor did they go anywhere when a launch showed the sessions kept here: the
/// host the window showed last still shows again.
#[test]
#[cfg(desktop)]
fn the_sessions_a_launch_brings_back_are_no_way_elsewhere() {
	let mut s =
		Session::new(crate::settings::Settings::default(), std::path::PathBuf::from("/tmp"), true);
	s.set_wake(Wake::Noop);
	s.poll();
	// Kept under the launch's own number, and another shown last.
	let (first, shown) = (s.space, s.space + 100);
	let kept = serde_json::json!({
		"spaces": [{ "id": first, "name": "work" }, { "id": shown, "name": "notes" }],
		"space": shown,
		"tabs": [
			{
				"id": 201, "space": first, "name": null,
				"root": { "Leaf": 202 }, "focus": 202, "zoomed": false,
			},
			{
				"id": 203, "space": shown, "name": null,
				"root": { "Leaf": 204 }, "focus": 204, "zoomed": false,
			},
		],
		"active": 203,
		"panes": [
			{ "id": 202, "cwd": "~", "command": null },
			{ "id": 204, "cwd": "~", "command": null },
		],
	});
	let (client, _) = client::recording(wire::VERSION, None);
	s.attach(client, Welcome {
		ids: 300,
		window: Some(String::new()),
		..host_welcome(wire::VERSION, Some(kept.to_string()))
	});
	s.settle_daemon();
	assert_eq!(s.space, shown);
	let host = s
		.register_host(parse("me@desk").expect("an address"), None, Some(Show::At(1, None)))
		.expect("a host");
	s.poll();
	let kept = start_page(false, false, None);
	let _connected = answered(&s, host, ConnectReason::Restore, wire::VERSION, Some(kept));
	s.poll();
	assert_eq!(s.current_host(), host);
}

/// The host a launch shows again, as the window showed it last, asks there
/// like any other.
#[test]
#[cfg(desktop)]
fn a_host_a_launch_shows_again_asks() {
	let mut s = window();
	let host = s
		.register_host(parse("me@desk").expect("an address"), None, Some(Show::At(1, None)))
		.expect("a host");
	let (client, _) = attempted(&mut s, host, ConnectReason::Restore, wire::VERSION, None);
	client.hear(heard_windows(&["3"]));
	s.poll();
	assert!(s.out.window_choice_waits());
}

/// A script that goes to a host waits for that one alone, not for one
/// that reconnected meanwhile and has yet to say what its windows run.
#[test]
#[cfg(desktop)]
fn only_the_host_gone_to_is_waited_for() {
	let mut s = window();
	let silent = s
		.register_host(parse("me@desk").expect("an address"), None, None)
		.expect("a host");
	let _connected = dialed(&mut s, silent, wire::VERSION, None);
	s.visit_host(LOCAL);
	assert!(!s.awaits_host_windows());
	s.visit_host(silent);
	assert!(s.awaits_host_windows());
}

/// Once a session of the host is here, nobody waits for it: a link that
/// stalls later is no host that could not be reached.
#[test]
#[cfg(desktop)]
fn a_session_there_ends_the_wait() {
	let mut s = window();
	let (host, _client) = down_host(&mut s);
	s.set_host_state(host, HostState::Connected);
	// As a plugin does that adds a host the window has.
	s.visit_host(host);
	visited_ago(&mut s, TOO_LONG);
	s.start_at_once(host);
	s.publish();
	s.set_host_state(host, HostState::Stalled);
	s.poll();
	assert_eq!(s.out.toasts.len(), 0);
}

/// A host shows nothing until its key is verified: going there says so,
/// whether that is known by then or turns out as it connects.
#[test]
#[cfg(desktop)]
fn going_to_a_host_says_that_its_key_waits_for_the_user() {
	for known in [true, false] {
		let mut s = window();
		let host = s
			.register_host(parse("me@desk").expect("an address"), None, None)
			.expect("a host");
		let answers = |s: &mut Session| {
			let result = Err(ConnectError::UnknownHost { fingerprint: String::from("SHA256:key") });
			s.daemon
				.attempts
				.tx
				.send(Attempt::Finished { host, reason: ConnectReason::Restore, result })
				.expect("sent");
			assert!(s.poll_attempts(), "the attempt landed");
		};
		if known {
			answers(&mut s);
			assert_eq!(s.out.toasts.len(), 0, "a launch says nothing");
		}
		s.visit_host(host);
		if !known {
			answers(&mut s);
		}
		let said: Vec<_> = s.out.toasts.iter().map(|t| t.level).collect();
		assert_eq!(said, [stencil_kit::ToastLevel::Info], "{known}");
		assert!(s.host_spaces(host).is_empty(), "{known}");
	}
}

/// The minute holds for a host that was not attached when the user went to
/// it too: what comes later joins behind, and nothing is asked.
#[test]
#[cfg(desktop)]
fn a_host_that_attaches_late_interrupts_nobody() {
	for kept in [Some(start_page(false, false, None)), None] {
		let mut s = window();
		let host = s
			.register_host(parse("me@desk").expect("an address"), None, None)
			.expect("a host");
		s.visit_host(host);
		visited_ago(&mut s, TOO_LONG);
		let reason = ConnectReason::Explicit;
		let (client, _) = answered(&s, host, reason, wire::VERSION, kept.clone());
		client.hear(heard_windows(&["3"]));
		s.poll();
		s.poll();
		assert_eq!(s.out.toasts.len(), 1, "{kept:?}");
		assert_ne!(s.current_host(), host, "{kept:?}");
		assert!(!s.out.window_choice_waits(), "{kept:?}");
		assert_eq!(s.host_spaces(host).len(), usize::from(kept.is_some()), "{kept:?}");
	}
}

/// A visit whose connection failed leaves nothing behind: a later Retry
/// connects without going there.
#[test]
#[cfg(desktop)]
fn a_failed_visit_leaves_nothing_behind() {
	for kept in [Some(start_page(false, false, None)), None] {
		let mut s = window();
		let host = s
			.register_host(parse("me@desk").expect("an address"), None, None)
			.expect("a host");
		s.visit_host(host);
		let result = Err(ConnectError::Unreachable(remote::Unreachable {
			ways:    Vec::new(),
			timeout: Some(Duration::from_secs(10)),
			why:     String::from("timed out"),
		}));
		s.daemon
			.attempts
			.tx
			.send(Attempt::Finished { host, reason: ConnectReason::Explicit, result })
			.expect("sent");
		assert!(s.poll_attempts(), "the attempt landed");
		let (client, _) = dialed(&mut s, host, wire::VERSION, kept.clone());
		client.hear(heard_windows(&["3"]));
		s.poll();
		assert_ne!(s.current_host(), host, "{kept:?}");
		assert!(!s.out.window_choice_waits(), "{kept:?}");
	}
}
