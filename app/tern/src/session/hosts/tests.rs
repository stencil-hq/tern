use super::*;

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

/// The key a host gave a torn-off window, remembered over a relaunch, stays
/// the window's own: closing it ends its programs there, which a window the
/// user picked would keep.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn a_torn_off_window_still_ends_its_programs_when_closed_after_a_relaunch() {
	let dir = tempfile::tempdir().expect("tmp");
	// SAFETY: nextest runs each test in a process of its own; nothing else
	// reads the environment yet.
	unsafe {
		std::env::set_var(crate::settings::CONFIG_DIR_ENV, dir.path().join("config"));
		// The login shell the host's panes run, whatever the account's is.
		#[cfg(unix)]
		std::env::set_var("SHELL", "/bin/sh");
	}
	let socket = crate::daemon::private_socket(dir.path());
	let served = socket.clone();
	stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
		.spawn(move || crate::daemon::serve(&served))
		.expect("daemon thread");
	let deadline = Instant::now() + Duration::from_secs(20);
	let dial = |key: &str| loop {
		match Client::connect_as(&socket, crate::daemon::wire::ClientKind::Window, key) {
			Ok(attached) => break attached,
			Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
		}
		std::thread::sleep(Duration::from_millis(5));
	};
	let launch = || {
		let mut s = Session::new(crate::settings::Settings::default(), std::env::temp_dir(), false);
		s.set_wake(Wake::Noop);
		s.set_window_key(String::from("3"));
		s
	};
	// Nothing listens there: the relaunched window's own dial fails.
	let spec = parse("127.0.0.1:1").expect("an address");
	let remembered = || remote::remembered_window(&spec, "3");

	let mut torn = launch();
	let (client, welcome) = dial("7");
	let route = Route { spec: spec.clone(), name: None };
	torn
		.attach_route(route, client, welcome)
		.expect("the host attaches");
	assert_eq!(remembered(), Some(remote::HostWindow::Own(String::from("7"))));
	let (watcher, _) = dial("9");
	let pane = native(torn.focus_id().expect("the host's shell"));
	let running = || {
		watcher
			.process(pane)
			.is_ok_and(|process| process.child.is_some())
	};
	while !running() {
		assert!(Instant::now() < deadline, "its shell never started");
		torn.poll();
		std::thread::sleep(Duration::from_millis(20));
	}
	// Its structure is there once the daemon answers after it.
	torn.publish();
	let kept = torn
		.hosts
		.iter()
		.find_map(|h| h.link.client()?.inspect().ok()?.layout);
	assert!(kept.is_some(), "the host keeps its sessions");
	// Tern quits: the connection ends with its process.
	for host in &mut torn.hosts {
		if let Some(client) = host.link.client.take() {
			client.detach();
		}
	}
	drop(torn);

	let mut again = launch();
	let host = again.add_host("127.0.0.1:1").expect("a host");
	assert_eq!(again.host_window(host), "7", "it asks for its sessions there");
	let (client, welcome) = dial("7");
	assert!(welcome.layout.is_some(), "the host kept them");
	again.attach_host(host, client, welcome);
	// Once the daemon saw the first connection go, no window holds them.
	while !again.close_fate().ends.contains(&host) {
		assert!(Instant::now() < deadline, "{:?}", again.close_fate());
		std::thread::sleep(Duration::from_millis(20));
	}
	again.close_window();
	assert_eq!(remembered(), None, "the next window of this key starts anew");
	while running() {
		assert!(Instant::now() < deadline, "its programs run on");
		std::thread::sleep(Duration::from_millis(20));
	}
}
