//! A phone's live surface as its push gateway sees it, with the gateway and
//! the phone that `server/push.rs`'s own tests use too.

use std::{
	io::{BufRead as _, BufReader, Read as _, Write as _},
	net::{Shutdown, SocketAddr, TcpListener, TcpStream},
	ops::Deref,
	panic::AssertUnwindSafe,
	path::Path,
	sync::Arc,
	thread::JoinHandle,
	time::{Duration, Instant},
};

use flume::Receiver;
use parking_lot::{Mutex, MutexGuard};
use stencil_encoding::base64::{Engine as _, URL_SAFE_NO_PAD};

use super::{
	super::{ClientKind, Daemon, Note, Reply, Request, Wakeup, channel},
	Frames, fed_pane, heard, join, written,
};
use crate::{
	daemon::{
		identity::{Hop, Identity, Method},
		push::{End, Event, Outcome, Told},
		state,
		wire::{self, PushGrant},
	},
	settings::agents::TurnAlerts,
};

/// How long another thread gets to do its part.
pub(in crate::daemon::server) const WAIT: Duration = Duration::from_secs(10);

/// A pane's program says it waits, asking `Allow edit?`.
pub(in crate::daemon::server) const BLOCKED: &[u8] =
	b"\x1b]7501;state=blocked:msg=QWxsb3cgZWRpdD8=\x07";

/// A pane's program says it works.
pub(in crate::daemon::server) const WORKING: &[u8] = b"\x1b]7501;state=working\x07";

/// A pane's program says it finished its turn.
pub(in crate::daemon::server) const DONE: &[u8] = b"\x1b]7501;state=done\x07";

/// A pane's program says its turn failed.
const FAILED: &[u8] = b"\x1b]7501;state=error\x07";

/// A pane's program takes back what it said.
const CLEAR: &[u8] = b"\x1b]7501;state=clear\x07";

/// A daemon without panes, clients or a file for its grants, and the
/// loop's end of its notes.
pub(in crate::daemon::server) fn daemon() -> (Wakeup, Daemon) {
	let (wakeup, notes) = channel().expect("channel");
	(wakeup, Daemon::new(Path::new("daemon.sock"), state::Store::new(None), notes))
}

/// A phone: connection `conn` of `daemon` through the network service,
/// which verified it as `who`, welcomed; its frames arrive on the
/// receiver.
pub(in crate::daemon::server) fn phone(daemon: &mut Daemon, conn: u64, who: &str) -> Frames {
	let rx = join(daemon, conn);
	let hop = Hop::new(who, Method::Tailscale, "phone", "desk", "alice");
	daemon.note(Note::Request(conn, Request::Hello {
		version:  wire::VERSION,
		identity: Some(Identity { hops: vec![hop] }),
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
		native:   false,
	}));
	heard(&rx);
	rx
}

/// A well-formed grant at `gateway`.
pub(in crate::daemon::server) fn grant(gateway: &str) -> PushGrant {
	PushGrant {
		gateway:  gateway.to_owned(),
		grant:    URL_SAFE_NO_PAD.encode([1; 16]),
		secret:   URL_SAFE_NO_PAD.encode([2; 32]),
		key:      [3; 32],
		device:   String::from("Zoë’s iPhone"),
		needs:    true,
		turns:    TurnAlerts::All,
		activity: false,
	}
}

/// What `reader`'s client asks: the request line, the `Authorization`
/// header and the body.
pub(in crate::daemon::server) fn request_of(
	reader: &mut BufReader<TcpStream>,
) -> (String, String, String) {
	let (mut request, mut authorization, mut length) = (String::new(), String::new(), 0);
	let mut line = String::new();
	while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
		let lower = line.to_ascii_lowercase();
		if request.is_empty() {
			request = line.trim().to_owned();
		} else if let Some(value) = lower.strip_prefix("content-length:") {
			length = value.trim().parse().unwrap_or(0);
		} else if lower.starts_with("authorization:") {
			authorization = line["authorization:".len()..].trim().to_owned();
		}
		line.clear();
	}
	let mut body = vec![0; length];
	let _ = reader.read_exact(&mut body);
	(request, authorization, String::from_utf8_lossy(&body).into_owned())
}

/// Answers `reader`'s client `status` with `body` and closes; a `429` has
/// room again in `retry_s` seconds.
pub(in crate::daemon::server) fn respond(
	reader: &mut BufReader<TcpStream>,
	status: u16,
	retry_s: u32,
	body: &str,
) {
	let retry = if status == 429 {
		format!("Retry-After: {retry_s}\r\n")
	} else {
		String::new()
	};
	let answer = format!(
		"HTTP/1.1 {status} Answer\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
		body.len()
	);
	let _ = reader.get_mut().write_all(answer.as_bytes());
}

/// What a [`live_gateway`] was posted. Its thread and its port go with it.
pub(in crate::daemon::server) struct Posts {
	/// Brings them as they arrive.
	rx:     Receiver<(String, serde_json::Value)>,
	/// Where it listens.
	at:     SocketAddr,
	/// Taken for each answer to a post.
	turn:   Arc<Mutex<()>>,
	/// The connection it serves.
	line:   Arc<Mutex<Line>>,
	/// Its thread, until it is joined.
	thread: Option<JoinHandle<()>>,
}

/// The connection a [`live_gateway`] serves.
#[derive(Default)]
struct Line {
	/// The connection, while there is one.
	open: Option<TcpStream>,
	/// No other is served.
	over: bool,
}

impl Posts {
	/// Keeps the gateway from answering posts, which still arrive, until
	/// the guard goes.
	fn hold(&self) -> MutexGuard<'_, ()> {
		self.turn.lock()
	}
}

impl Deref for Posts {
	type Target = Receiver<(String, serde_json::Value)>;

	fn deref(&self) -> &Self::Target {
		&self.rx
	}
}

impl Drop for Posts {
	fn drop(&mut self) {
		let open = {
			let mut line = self.line.lock();
			line.over = true;
			line.open.take()
		};
		// It may wait for the rest of a request, or for a connection.
		if let Some(open) = open {
			let _ = open.shutdown(Shutdown::Both);
		}
		let _ = TcpStream::connect(self.at);
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

/// A gateway on this machine that also hands out answers: each post
/// arrives on the receiver as its path's last part (`activity`, `notify`)
/// and its body, and is answered with the next of `statuses` (`202` once
/// they ran out), a `429` having room again in a minute; each poll takes what
/// `answers` holds.
pub(in crate::daemon::server) fn live_gateway(
	statuses: Vec<u16>,
	answers: &Arc<Mutex<Vec<String>>>,
) -> (String, Posts) {
	retrying_gateway(statuses, 60, answers)
}

/// A [`live_gateway`] whose `429` has room again in `retry_s` seconds.
fn retrying_gateway(
	statuses: Vec<u16>,
	retry_s: u32,
	answers: &Arc<Mutex<Vec<String>>>,
) -> (String, Posts) {
	let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
	let at = listener.local_addr().expect("its address");
	let (tx, rx) = flume::unbounded();
	let answers = Arc::clone(answers);
	let (turn, line) = (Arc::<Mutex<()>>::default(), Arc::<Mutex<Line>>::default());
	let (turns, serving) = (Arc::clone(&turn), Arc::clone(&line));
	let thread = stencil_thread::Builder::new("test-push-gateway", stencil_thread::Qos::User)
		.spawn(move || {
			let mut statuses = statuses.into_iter();
			loop {
				let Ok((stream, _)) = listener.accept() else {
					return;
				};
				{
					let mut line = serving.lock();
					if line.over {
						return;
					}
					line.open = Some(stream.try_clone().expect("the connection"));
				}
				let mut reader = BufReader::new(stream);
				let (request, _, body) = request_of(&mut reader);
				let path = request.split(' ').nth(1).unwrap_or_default();
				if request.starts_with("GET ") {
					let queued = std::mem::take(&mut *answers.lock());
					if queued.is_empty() {
						// The real one holds an empty poll open.
						std::thread::sleep(Duration::from_millis(20));
					}
					let queued: Vec<_> = queued
						.iter()
						.map(|sealed| serde_json::json!({ "sealed": sealed }))
						.collect();
					let body = serde_json::json!({ "answers": queued }).to_string();
					respond(&mut reader, 200, 0, &body);
				} else {
					let last = path.rsplit('/').next().unwrap_or_default().to_owned();
					let body = serde_json::from_str(&body).unwrap_or_default();
					let _ = tx.send((last, body));
					drop(turns.lock());
					respond(&mut reader, statuses.next().unwrap_or(202), retry_s, "{}");
				}
				serving.lock().open = None;
			}
		})
		.expect("the gateway's thread");
	(format!("http://{at}"), Posts { rx, at, turn, line, thread: Some(thread) })
}

/// A gateway like [`live_gateway`] without answers to hand out, whose posts
/// arrive on the receiver before they are answered: each waits for a word on
/// the sender, and none any more once that is dropped.
fn held_gateway(
	statuses: Vec<u16>,
) -> (String, Receiver<(String, serde_json::Value)>, flume::Sender<()>) {
	let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
	let url = format!("http://{}", listener.local_addr().expect("its address"));
	let (tx, rx) = flume::unbounded();
	let (go, gone) = flume::unbounded();
	stencil_thread::Builder::new("test-push-gateway", stencil_thread::Qos::User)
		.spawn(move || {
			for status in statuses.into_iter().chain(std::iter::repeat(202)) {
				let Ok((stream, _)) = listener.accept() else {
					return;
				};
				let mut reader = BufReader::new(stream);
				let (request, _, body) = request_of(&mut reader);
				let path = request.split(' ').nth(1).unwrap_or_default();
				let last = path.rsplit('/').next().unwrap_or_default().to_owned();
				let body = serde_json::from_str(&body).unwrap_or_default();
				if tx.send((last, body)).is_err() {
					return;
				}
				let _ = gone.recv();
				respond(&mut reader, status, 60, "{}");
			}
		})
		.expect("the gateway's thread");
	(url, rx, go)
}

/// Applies the notes other threads send `daemon`, up to and with the
/// push sender's next.
pub(in crate::daemon::server) fn outcome(daemon: &mut Daemon, wakeup: &Wakeup) {
	loop {
		let note = wakeup.rx.recv_timeout(WAIT).expect("the sender's note");
		let pushed = matches!(note, Note::Push(_));
		daemon.note(note);
		if pushed {
			return;
		}
	}
}

/// Applies the notes other threads send `daemon`, up to and with the one
/// that the gateway took the end of its phone's live surface.
fn end_taken(daemon: &mut Daemon, wakeup: &Wakeup) {
	surface_answered(daemon, wakeup, Event::End, End::Sent);
}

/// Applies the notes other threads send `daemon`, up to and with the one
/// that an `event` of its phone's live surface ended with `end`.
fn surface_answered(daemon: &mut Daemon, wakeup: &Wakeup, event: Event, end: End) {
	loop {
		let note = wakeup.rx.recv_timeout(WAIT).expect("the sender's note");
		let answered = matches!(
			note,
			Note::Push(Outcome { told: Told::Surface { event: told, .. }, end: ended, .. })
				if told == event && ended == end
		);
		daemon.note(note);
		if answered {
			return;
		}
	}
}

/// A daemon with pane 7 whose phone (connection 2, kept by its
/// receiver, its app away) handed it a grant at `url` that asks for its
/// live surface.
pub(in crate::daemon::server) fn live(url: &str) -> (Wakeup, Daemon, PushGrant, Frames) {
	asking(PushGrant { activity: true, ..grant(url) })
}

/// [`live`] with the grant `given`.
pub(in crate::daemon::server) fn asking(given: PushGrant) -> (Wakeup, Daemon, PushGrant, Frames) {
	let (wakeup, mut daemon) = daemon();
	let phone = phone(&mut daemon, 2, "alice@github");
	daemon.note(Note::Request(2, Request::PushGrant { id: 1, grant: given.clone() }));
	assert_eq!(heard(&phone), [Reply::PushGrant { id: 1, error: None }]);
	daemon.note(Note::Request(2, Request::Presence { active: false }));
	fed_pane(&mut daemon, 7, "");
	(wakeup, daemon, given, phone)
}

/// The next post `posts` brings: where it went and what it said.
pub(in crate::daemon::server) fn next_post(
	posts: &Receiver<(String, serde_json::Value)>,
) -> (String, serde_json::Value) {
	posts.recv_timeout(WAIT).expect("a post")
}

/// The event, alert and priority of the live surface's post `body`.
pub(in crate::daemon::server) fn surface_post(body: &serde_json::Value) -> (&str, bool, &str) {
	(
		body["event"].as_str().expect("an event"),
		body["alert"].as_bool().expect("an alert"),
		body["priority"].as_str().expect("a priority"),
	)
}

/// How the phone hears of the post `path` with `body`: a notification's kind,
/// or whether a live surface's state is an `alert` or `silent`.
pub(in crate::daemon::server) fn heard_as((path, body): &(String, serde_json::Value)) -> &str {
	if path == "notify" {
		body["kind"].as_str().expect("a kind")
	} else if surface_post(body).1 {
		"alert"
	} else {
		"silent"
	}
}

#[test]
fn a_wait_answered_before_its_post_is_confirmed_leaves_the_next_state_silent() {
	let (url, posts) = live_gateway(vec![202, 202], &Arc::default());
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(now);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "high"));
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", false, "normal"));
	outcome(&mut daemon, &wakeup);
	outcome(&mut daemon, &wakeup);
}

#[test]
fn a_failure_and_a_wait_in_one_look_are_both_told_and_the_failure_once() {
	// What the phone hears of the two, then of the work that follows them.
	for (activity, needs, status, both, then) in [
		(true, true, 202, &["alert"][..], &["silent"][..]),
		(true, false, 202, &["alert"], &["silent"]),
		(true, false, 413, &["alert", "failed"], &["silent"]),
		(true, true, 413, &["alert", "failed", "needs-you"], &["clear", "silent"]),
		(false, true, 202, &["failed", "needs-you"], &["clear"]),
		(false, false, 202, &["failed"], &[]),
	] {
		let case = format!("a surface: {activity}, waits: {needs}, {status}");
		let (url, posts) = live_gateway(vec![status], &Arc::default());
		let given = PushGrant { turns: TurnAlerts::Failures, needs, activity, ..grant(&url) };
		let (wakeup, mut daemon, _given, _phone) = asking(given);
		let now = Instant::now();
		written(&mut daemon, 7, &[FAILED, BLOCKED].concat());
		daemon.push_due(now);
		for &expected in both {
			assert_eq!(heard_as(&next_post(&posts)), expected, "{case}");
			outcome(&mut daemon, &wakeup);
		}
		written(&mut daemon, 7, WORKING);
		daemon.push_due(now);
		for &expected in then {
			assert_eq!(heard_as(&next_post(&posts)), expected, "{case}, at work again");
			outcome(&mut daemon, &wakeup);
		}
		assert!(posts.is_empty(), "{case}");
	}
}

#[test]
fn a_failure_is_told_however_many_jobs_its_program_starts_before_the_next_look() {
	for (activity, turns, expected) in [
		(true, TurnAlerts::Failures, &["alert"][..]),
		(false, TurnAlerts::Failures, &["failed"]),
		(false, TurnAlerts::All, &["failed", "finished"]),
	] {
		let case = format!("a surface: {activity}, {turns:?}");
		let (url, posts) = live_gateway(Vec::new(), &Arc::default());
		let given = PushGrant { turns, activity, ..grant(&url) };
		let (wakeup, mut daemon, _given, _phone) = asking(given);
		written(&mut daemon, 7, FAILED);
		written(&mut daemon, 7, DONE);
		// Each job's first report is a change of its own.
		for job in 0..20 {
			let started = format!("\x1b]7501;state=working:id=t{job}\x07");
			written(&mut daemon, 7, started.as_bytes());
		}
		daemon.push_due(Instant::now());
		for &expected in expected {
			assert_eq!(heard_as(&next_post(&posts)), expected, "{case}");
			outcome(&mut daemon, &wakeup);
		}
		assert!(posts.is_empty(), "{case}");
	}
}

#[test]
fn a_phone_asking_for_failures_alone_hears_of_one_and_of_a_wait_but_no_finished_turn() {
	for (activity, expected) in
		[(true, &["alert", "silent", "alert"][..]), (false, &["failed", "needs-you"])]
	{
		let (url, posts) = live_gateway(Vec::new(), &Arc::default());
		let given = PushGrant { turns: TurnAlerts::Failures, activity, ..grant(&url) };
		let (wakeup, mut daemon, _given, _phone) = asking(given);
		fed_pane(&mut daemon, 8, "");
		let now = Instant::now();
		written(&mut daemon, 7, FAILED);
		written(&mut daemon, 7, WORKING);
		daemon.push_due(now);
		outcome(&mut daemon, &wakeup);
		written(&mut daemon, 7, DONE);
		daemon.push_due(now);
		if activity {
			outcome(&mut daemon, &wakeup);
		}
		// Another pane's wait is told last: all the rest came before it.
		written(&mut daemon, 8, BLOCKED);
		daemon.push_due(now);
		for &expected in expected {
			assert_eq!(heard_as(&next_post(&posts)), expected, "a surface: {activity}");
		}
	}
}

#[test]
fn a_failure_whose_program_takes_it_back_at_once_is_pushed_though_no_surface_shows_it() {
	for running in [true, false] {
		let (url, posts) = live_gateway(Vec::new(), &Arc::default());
		let given = PushGrant { turns: TurnAlerts::Failures, activity: true, ..grant(&url) };
		let (wakeup, mut daemon, _given, _phone) = asking(given);
		let now = Instant::now();
		if running {
			written(&mut daemon, 7, WORKING);
			daemon.push_due(now);
			assert_eq!(heard_as(&next_post(&posts)), "silent");
			outcome(&mut daemon, &wakeup);
		}
		written(&mut daemon, 7, FAILED);
		written(&mut daemon, 7, CLEAR);
		daemon.push_due(now);
		if running {
			// Nothing is left to show: the surface ends.
			assert_eq!(surface_post(&next_post(&posts).1), ("end", false, "high"));
			end_taken(&mut daemon, &wakeup);
		}
		// Told once, before the wait that comes next.
		written(&mut daemon, 7, BLOCKED);
		daemon.push_due(now);
		assert_eq!(heard_as(&next_post(&posts)), "failed", "a surface: {running}");
		assert_eq!(heard_as(&next_post(&posts)), "alert");
	}
}

#[test]
fn a_failure_whose_surface_ends_before_its_answer_is_pushed_only_when_the_gateway_did_not_take_it()
{
	for (status, expected) in [(202, &["silent"][..]), (500, &["failed", "silent"])] {
		let (url, posts, go) = held_gateway(vec![status]);
		let (wakeup, mut daemon, _given, _phone) = live(&url);
		let now = Instant::now();
		written(&mut daemon, 7, FAILED);
		daemon.push_due(now);
		assert_eq!(heard_as(&next_post(&posts)), "alert");
		written(&mut daemon, 7, CLEAR);
		daemon.push_due(now);
		drop(go);
		end_taken(&mut daemon, &wakeup);
		written(&mut daemon, 7, BLOCKED);
		daemon.push_due(now);
		let mut told = Vec::new();
		loop {
			let post = next_post(&posts);
			let heard = heard_as(&post);
			if heard == "alert" {
				break;
			}
			told.push(heard.to_owned());
		}
		told.sort_unstable();
		assert_eq!(told, expected, "{status}");
	}
}

#[test]
fn a_failure_is_pushed_at_once_though_the_end_after_it_waits_for_room_at_the_gateway() {
	let (url, posts, go) = held_gateway(vec![429]);
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, FAILED);
	daemon.push_due(now);
	assert_eq!(heard_as(&next_post(&posts)), "alert");
	written(&mut daemon, 7, CLEAR);
	daemon.push_due(now);
	drop(go);
	// The failure's state was not taken in time, and the end that waits a
	// minute now carries none.
	outcome(&mut daemon, &wakeup);
	outcome(&mut daemon, &wakeup);
	assert_eq!(heard_as(&next_post(&posts)), "failed");
}

#[test]
fn a_failure_is_pushed_though_its_phone_hands_the_grant_over_again_as_the_surface_ends() {
	let (url, posts, go) = held_gateway(vec![413]);
	let (wakeup, mut daemon, given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, FAILED);
	daemon.push_due(now);
	assert_eq!(heard_as(&next_post(&posts)), "alert");
	written(&mut daemon, 7, CLEAR);
	daemon.push_due(now);
	daemon.note(Note::Request(2, Request::PushGrant { id: 2, grant: given }));
	daemon.push_due(now);
	drop(go);
	end_taken(&mut daemon, &wakeup);
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(now);
	let told = [(); 3].map(|()| heard_as(&next_post(&posts)).to_owned());
	assert!(told.iter().any(|heard| heard == "failed"), "{told:?}");
}

#[test]
fn a_failure_the_gateway_did_not_take_alerts_with_the_work_after_the_surfaces_end() {
	let (url, posts, go) = held_gateway(vec![500]);
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, FAILED);
	daemon.push_due(now);
	assert_eq!(heard_as(&next_post(&posts)), "alert");
	written(&mut daemon, 7, CLEAR);
	daemon.push_due(now);
	go.send(()).expect("the gateway");
	assert_eq!(surface_post(&next_post(&posts).1), ("end", false, "high"));
	// Work begins anew before the loop hears what became of either.
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	drop(go);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "normal"));
	for _ in 0..3 {
		outcome(&mut daemon, &wakeup);
	}
	written(&mut daemon, 7, DONE);
	daemon.push_due(now);
	assert_eq!(heard_as(&next_post(&posts)), "silent", "no notification beside it");
}

#[test]
fn a_failure_the_gateway_has_room_for_a_second_later_alerts_then_and_is_pushed_no_notification() {
	let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
	let url = format!("http://{}", listener.local_addr().expect("its address"));
	let (tx, posts) = flume::unbounded();
	stencil_thread::Builder::new("test-push-gateway", stencil_thread::Qos::User)
		.spawn(move || {
			// Its budget is spent for a second, then it takes everything.
			let refused = "429 Answer\r\nRetry-After: 1";
			for status in std::iter::once(refused).chain(std::iter::repeat("202 Answer")) {
				let Ok((stream, _)) = listener.accept() else {
					return;
				};
				let mut reader = BufReader::new(stream);
				let (request, _, body) = request_of(&mut reader);
				let answer =
					format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
				let _ = reader.get_mut().write_all(answer.as_bytes());
				let body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
				if tx.send((request.contains("/activity "), body)).is_err() {
					return;
				}
			}
		})
		.expect("the gateway's thread");
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, FAILED);
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	for _ in 0..2 {
		let (activity, body) = posts.recv_timeout(WAIT).expect("a post");
		assert!(activity);
		assert_eq!(surface_post(&body), ("update", true, "normal"));
	}
	outcome(&mut daemon, &wakeup);
	// Told once: the next the phone hears of is the finished turn, which the
	// surface has no room for within half a minute of `now`.
	written(&mut daemon, 7, DONE);
	daemon.push_due(now);
	outcome(&mut daemon, &wakeup);
	let (activity, body) = posts.recv_timeout(WAIT).expect("a post");
	assert_eq!((activity, body["kind"].as_str()), (false, Some("finished")));
}

#[test]
fn a_failure_the_gateway_had_no_room_for_is_pushed_once_though_its_program_went_on() {
	let (url, posts) = live_gateway(vec![202, 429, 202], &Arc::default());
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	next_post(&posts);
	outcome(&mut daemon, &wakeup);
	written(&mut daemon, 7, FAILED);
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "normal"));
	outcome(&mut daemon, &wakeup);
	let (path, body) = next_post(&posts);
	assert_eq!((path.as_str(), body["kind"].as_str()), ("notify", Some("failed")));
	outcome(&mut daemon, &wakeup);
	// Told once: the next the phone hears of is the finished turn, which the
	// surface has no room for either.
	written(&mut daemon, 7, DONE);
	daemon.push_due(now);
	outcome(&mut daemon, &wakeup);
	assert_eq!(heard_as(&next_post(&posts)), "finished");
}

#[test]
fn a_newer_state_alerts_for_an_untold_failure_only_when_the_gateway_took_no_earlier_one() {
	for (status, again) in [(202, false), (500, true)] {
		let (url, posts, go) = held_gateway(vec![status]);
		let (wakeup, mut daemon, _given, _phone) = live(&url);
		let now = Instant::now();
		written(&mut daemon, 7, FAILED);
		daemon.push_due(now);
		assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "normal"));
		// Its program goes on before the loop hears what became of that.
		written(&mut daemon, 7, WORKING);
		daemon.push_due(now);
		drop(go);
		assert_eq!(surface_post(&next_post(&posts).1), ("update", again, "normal"), "{status}");
		// The newer state takes the place of one waiting to be posted again.
		for _ in 0..if again { 1 } else { 2 } {
			outcome(&mut daemon, &wakeup);
		}
		written(&mut daemon, 7, DONE);
		daemon.push_due(now);
		assert_eq!(heard_as(&next_post(&posts)), "silent", "no notification beside it");
	}
}

#[test]
fn a_finished_turn_its_surface_cannot_show_within_half_a_minute_is_pushed_at_once() {
	let (url, posts) = live_gateway(vec![202, 429, 202], &Arc::default());
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", false, "normal"));
	outcome(&mut daemon, &wakeup);

	// Told in silence, but the gateway has no room for it for a minute.
	written(&mut daemon, 7, DONE);
	daemon.push_due(now);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", false, "normal"));
	outcome(&mut daemon, &wakeup);
	let (path, body) = next_post(&posts);
	assert_eq!((path.as_str(), body["kind"].as_str()), ("notify", Some("finished")));
	outcome(&mut daemon, &wakeup);
}

/// What the phone hears up to pane 8's next wait, but for silent states: as
/// [`heard_as`] says, an alert whose state says a turn finished apart.
fn heard_before_a_wait(
	daemon: &mut Daemon,
	posts: &Receiver<(String, serde_json::Value)>,
) -> Vec<String> {
	fed_pane(daemon, 8, "");
	written(daemon, 8, BLOCKED);
	daemon.push_due(Instant::now());
	let mut told = Vec::new();
	loop {
		let post = next_post(posts);
		if post.0 == "activity" && post.1["priority"] == "high" && surface_post(&post.1).1 {
			return told;
		}
		match heard_as(&post) {
			"silent" => {},
			"alert" if post.1["state"]["state"] == "finished" => {
				told.push(String::from("an alert that says finished"));
			},
			heard => told.push(heard.to_owned()),
		}
	}
}

#[test]
fn a_failure_waiting_for_room_is_pushed_before_the_finished_turn_that_ends_its_surface() {
	let (url, posts) = live_gateway(Vec::new(), &Arc::default());
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	// The gateway's burst of twenty states.
	for state in [WORKING, DONE].into_iter().cycle().take(20) {
		written(&mut daemon, 7, state);
		daemon.push_due(now);
		assert_eq!(heard_as(&next_post(&posts)), "silent");
		outcome(&mut daemon, &wakeup);
	}
	// The next has room just before this one's half a minute is over.
	let now = Instant::now();
	written(&mut daemon, 7, FAILED);
	daemon.push_due(now);
	written(&mut daemon, 7, &[WORKING, DONE, CLEAR].concat());
	daemon.push_due(now);
	outcome(&mut daemon, &wakeup);
	assert_eq!(heard_as(&next_post(&posts)), "failed");
	assert_eq!(heard_as(&next_post(&posts)), "finished");
}

#[test]
fn a_finished_turn_no_surface_shows_is_pushed_after_the_failure_still_to_be_answered() {
	for (status, expected) in
		[(202, &["finished"][..]), (413, &["failed", "finished"]), (500, &["failed", "finished"])]
	{
		// The look with the finished turn ends the surface, or posts nothing
		// as an earlier one ended it.
		for ended in [false, true] {
			let (url, posts, go) = held_gateway(vec![status]);
			let (wakeup, mut daemon, _given, _phone) = live(&url);
			let now = Instant::now();
			written(&mut daemon, 7, FAILED);
			daemon.push_due(now);
			assert_eq!(heard_as(&next_post(&posts)), "alert");
			if ended {
				written(&mut daemon, 7, CLEAR);
				daemon.push_due(now);
			}
			written(&mut daemon, 7, &[WORKING, DONE, CLEAR].concat());
			daemon.push_due(now);
			drop(go);
			end_taken(&mut daemon, &wakeup);
			let told = heard_before_a_wait(&mut daemon, &posts);
			assert_eq!(told, expected, "{status}, ended before: {ended}");
		}
	}
}

#[test]
fn a_finished_turn_waiting_for_a_failure_is_pushed_though_work_begins_anew() {
	for (status, expected) in [(202, &["finished"][..]), (413, &["alert", "finished"])] {
		let (url, posts, go) = held_gateway(vec![status]);
		let (wakeup, mut daemon, _given, _phone) = live(&url);
		let now = Instant::now();
		written(&mut daemon, 7, FAILED);
		daemon.push_due(now);
		assert_eq!(heard_as(&next_post(&posts)), "alert");
		written(&mut daemon, 7, &[WORKING, DONE, CLEAR].concat());
		daemon.push_due(now);
		// The loop has yet to hear what became of the failure and the end.
		written(&mut daemon, 7, WORKING);
		daemon.push_due(now);
		drop(go);
		surface_answered(&mut daemon, &wakeup, Event::Update, End::Sent);
		assert_eq!(heard_before_a_wait(&mut daemon, &posts), expected, "{status}");
	}
}

/// Pane 7's turn fails, its state's post still unanswered, and the next one
/// finishes and is cleared: the finished turn waits for that answer.
fn finished_behind_a_failure(daemon: &mut Daemon, posts: &Receiver<(String, serde_json::Value)>) {
	written(daemon, 7, FAILED);
	daemon.push_due(Instant::now());
	assert_eq!(heard_as(&next_post(posts)), "alert");
	written(daemon, 7, &[WORKING, DONE, CLEAR].concat());
	daemon.push_due(Instant::now());
}

/// The next post `posts` brings that the phone hears, as [`heard_as`] says.
fn next_heard(posts: &Receiver<(String, serde_json::Value)>) -> String {
	loop {
		let post = next_post(posts);
		if heard_as(&post) != "silent" {
			return heard_as(&post).to_owned();
		}
	}
}

#[test]
fn a_finished_turn_waiting_for_a_failure_gives_way_to_its_panes_next_wait_or_failure() {
	let mut heard = Vec::new();
	for (case, next) in [("wait", BLOCKED), ("failure", FAILED)] {
		for status in [202, 413] {
			let (url, posts, go) = held_gateway(vec![status]);
			let (wakeup, mut daemon, _given, _phone) = live(&url);
			finished_behind_a_failure(&mut daemon, &posts);
			written(&mut daemon, 7, next);
			daemon.push_due(Instant::now());
			drop(go);
			surface_answered(&mut daemon, &wakeup, Event::Update, End::Sent);
			assert_eq!(next_heard(&posts), "alert", "{case}, {status}");
			heard.push((case, status, heard_before_a_wait(&mut daemon, &posts)));
		}
	}
	// Nothing after the alert for what the pane does now.
	heard.retain(|(.., after)| !after.is_empty());
	assert_eq!(heard, []);
}

#[test]
fn a_failure_no_state_told_is_pushed_before_the_wait_that_took_a_finished_turns_place() {
	let (url, posts, go) = held_gateway(vec![413; 2]);
	let (wakeup, mut daemon, _given, _phone) = live(&url);
	finished_behind_a_failure(&mut daemon, &posts);
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(Instant::now());
	drop(go);
	assert_eq!(next_heard(&posts), "alert");
	for _ in 0..2 {
		surface_answered(&mut daemon, &wakeup, Event::Update, End::Refused(413));
	}
	assert_eq!([(); 2].map(|()| next_heard(&posts)), ["failed", "needs-you"]);
}

#[test]
fn a_finished_turn_waiting_for_a_failure_gives_way_to_its_panes_next_finished_turn() {
	// A state shows the next one in silence, or it waits for the failure too.
	let mut wrong = Vec::new();
	for (next, status, expected) in [
		(&[WORKING, DONE][..], 202, &[][..]),
		(&[WORKING, DONE], 413, &["failed"]),
		(&[WORKING, DONE, CLEAR], 202, &["finished"]),
		(&[WORKING, DONE, CLEAR], 413, &["failed", "finished"]),
	] {
		let (url, posts, go) = held_gateway(vec![status]);
		let (wakeup, mut daemon, _given, _phone) = live(&url);
		finished_behind_a_failure(&mut daemon, &posts);
		written(&mut daemon, 7, &next.concat());
		daemon.push_due(Instant::now());
		drop(go);
		let event = if next.contains(&CLEAR) {
			Event::End
		} else {
			Event::Update
		};
		surface_answered(&mut daemon, &wakeup, event, End::Sent);
		let told = heard_before_a_wait(&mut daemon, &posts);
		if told != expected {
			wrong.push((status, next.len(), told));
		}
	}
	assert_eq!(wrong, []);
}

#[test]
fn a_finished_turn_waiting_for_a_failure_is_pushed_when_its_phone_gives_up_its_surface() {
	let (url, posts, go) = held_gateway(vec![202]);
	let (_wakeup, mut daemon, given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, FAILED);
	daemon.push_due(now);
	assert_eq!(heard_as(&next_post(&posts)), "alert");
	written(&mut daemon, 7, &[WORKING, DONE, CLEAR].concat());
	daemon.push_due(now);
	let given = PushGrant { activity: false, ..given };
	daemon.note(Note::Request(2, Request::PushGrant { id: 2, grant: given }));
	drop(go);
	let mut told = [(); 2].map(|()| heard_as(&next_post(&posts)).to_owned());
	told.sort_unstable();
	assert_eq!(told, ["finished", "silent"]);
}

#[test]
fn a_finished_turn_that_ends_its_surface_waits_for_no_answer_without_a_failure_before_it() {
	let (url, posts, go) = held_gateway(vec![202]);
	let (_wakeup, mut daemon, _given, _phone) = live(&url);
	let now = Instant::now();
	written(&mut daemon, 7, WORKING);
	daemon.push_due(now);
	assert_eq!(heard_as(&next_post(&posts)), "silent");
	written(&mut daemon, 7, &[DONE, CLEAR].concat());
	daemon.push_due(now);
	// The loop hears no answer: the end and the notification go by themselves.
	drop(go);
	let mut told = [(); 2].map(|()| heard_as(&next_post(&posts)).to_owned());
	told.sort_unstable();
	assert_eq!(told, ["finished", "silent"]);
}

/// The time `before` now.
pub(in crate::daemon::server) fn ago(before: Duration) -> Instant {
	Instant::now()
		.checked_sub(before)
		.expect("a time before now")
}

/// Applies the notes other threads send `daemon` until `posts` brings a
/// notification: its id, and what was posted before it.
pub(in crate::daemon::server) fn notified(
	daemon: &mut Daemon,
	wakeup: &Wakeup,
	posts: &Receiver<(String, serde_json::Value)>,
) -> (String, Vec<serde_json::Value>) {
	let until = Instant::now() + 4 * WAIT;
	let mut before = Vec::new();
	while Instant::now() < until {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(20)) {
			daemon.note(note);
		}
		for (path, body) in posts.try_iter() {
			if path == "notify" {
				return (body["id"].as_str().expect("an id").to_owned(), before);
			}
			before.push(body);
		}
	}
	panic!("no notification after {before:?}");
}

#[test]
fn a_wait_whose_start_fails_too_is_notified_thirty_seconds_after_it_began() {
	// The update finds no surface, and the gateway fails from then on.
	let statuses = std::iter::once(409).chain([503; 20]).collect();
	let (url, posts) = live_gateway(statuses, &Arc::default());
	let (wakeup, mut daemon, given, _phone) = live(&url);
	daemon.note(Note::Gone(2));
	// Four of the thirty seconds are left.
	let began = ago(Duration::from_secs(26));
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(began);

	let (id, before) = notified(&mut daemon, &wakeup, &posts);
	let took = began.elapsed();
	assert_eq!(id, format!("{}.pane-7", given.grant));
	assert_eq!(surface_post(&before[0]), ("update", true, "high"));
	assert_eq!(surface_post(&before[1]), ("start", true, "high"));
	assert!(took < Duration::from_secs(32), "{took:?} after the wait began");
}

#[test]
fn a_start_the_gateway_puts_off_past_the_waits_time_is_a_notification() {
	// It asks for a longer wait than the three seconds left.
	let (url, posts) = retrying_gateway(vec![409, 429], 4, &Arc::default());
	let (wakeup, mut daemon, _, _phone) = live(&url);
	daemon.note(Note::Gone(2));
	let began = ago(Duration::from_secs(27));
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(began);
	let (_, before) = notified(&mut daemon, &wakeup, &posts);
	let took = began.elapsed();
	assert_eq!(before.len(), 2, "the update and one try of the start: {before:?}");
	assert!(took < Duration::from_secs(32), "{took:?} after the wait began");
}

#[test]
fn a_wait_the_spent_budget_holds_back_is_a_notification_when_its_time_is_over() {
	let (url, posts) = live_gateway(Vec::new(), &Arc::default());
	let (wakeup, mut daemon, _, _phone) = live(&url);
	daemon.note(Note::Gone(2));
	for turn in 0..20 {
		written(&mut daemon, 7, if turn % 2 == 0 { BLOCKED } else { WORKING });
		daemon.push_due(Instant::now());
		outcome(&mut daemon, &wakeup);
	}
	// The budget has room again in half a minute, the wait less than a
	// second left.
	let began = ago(Duration::from_millis(29_700));
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(began);
	let (_, before) = notified(&mut daemon, &wakeup, &posts);
	let took = began.elapsed();
	assert_eq!(before.len(), 20, "its state never had its turn");
	assert!(took < Duration::from_secs(32), "{took:?} after the wait began");
}

#[test]
fn a_start_goes_to_the_gateway_in_the_last_second_of_the_waits_time() {
	let (url, posts) = live_gateway(vec![409, 202], &Arc::default());
	let (wakeup, mut daemon, _, _phone) = live(&url);
	daemon.note(Note::Gone(2));
	let began = ago(Duration::from_secs(28));
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(began);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "high"));
	// The loop hears of the refusal with less than a second left.
	std::thread::sleep(Duration::from_millis(29_050).saturating_sub(began.elapsed()));
	outcome(&mut daemon, &wakeup);
	outcome(&mut daemon, &wakeup);
	let (path, body) = next_post(&posts);
	assert_eq!(path, "activity", "the start never reached the gateway: {body}");
	assert_eq!(surface_post(&body), ("start", true, "high"));
	// A notification would have been on its way before the next state.
	written(&mut daemon, 7, WORKING);
	daemon.push_due(Instant::now());
	let (path, body) = next_post(&posts);
	assert_eq!(path, "activity", "a notification came: {body}");
}

/// Pane 7 of a daemon waits, with three of its thirty seconds left, and pane
/// 8 too while the gateway has yet to answer the first wait's post: it
/// answers that one `first` and the one with both waits `429`. The gateway's
/// posts, the first taken, and when the first wait began.
fn second_wait(first: u16) -> (Posts, Wakeup, Daemon, PushGrant, Instant) {
	let (url, posts) = retrying_gateway(vec![first, 429], 4, &Arc::default());
	let (wakeup, mut daemon, given, _phone) = live(&url);
	fed_pane(&mut daemon, 8, "");
	daemon.note(Note::Gone(2));
	let held = posts.hold();
	let began = ago(Duration::from_secs(27));
	written(&mut daemon, 7, BLOCKED);
	daemon.push_due(began);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "high"));
	written(&mut daemon, 8, BLOCKED);
	daemon.push_due(Instant::now());
	drop(held);
	(posts, wakeup, daemon, given, began)
}

#[test]
fn a_wait_keeps_its_own_time_once_the_gateway_took_the_one_before() {
	let (posts, wakeup, mut daemon, given, began) = second_wait(202);
	outcome(&mut daemon, &wakeup);
	assert_eq!(surface_post(&next_post(&posts).1), ("update", true, "high"));
	// Put off for four seconds, it goes again after the first wait's time.
	while posts.is_empty() && began.elapsed() < Duration::from_secs(40) {
		if let Ok(note) = wakeup.rx.recv_timeout(Duration::from_millis(20)) {
			daemon.note(note);
		}
	}
	let (path, body) = next_post(&posts);
	assert_eq!(path, "activity", "the second wait was not tried again: {body}");
	let took = began.elapsed();
	assert!(took > Duration::from_secs(30), "{took:?} after the first wait began");
	// The spent budget leaves a third wait to a notification: one for the
	// others would have come before it.
	fed_pane(&mut daemon, 9, "");
	written(&mut daemon, 9, BLOCKED);
	daemon.push_due(ago(Duration::from_millis(29_700)));
	let (id, _) = notified(&mut daemon, &wakeup, &posts);
	assert_eq!(id, format!("{}.pane-9", given.grant));
}

#[test]
fn a_wait_ends_with_the_one_before_that_the_gateway_refused() {
	let (posts, wakeup, mut daemon, given, began) = second_wait(400);
	let (first, before) = notified(&mut daemon, &wakeup, &posts);
	let took = began.elapsed();
	assert_eq!(before.len(), 1, "one try of the state with both: {before:?}");
	let (second, _) = notified(&mut daemon, &wakeup, &posts);
	assert_eq!([first, second], [7, 8].map(|pane| format!("{}.pane-{pane}", given.grant)));
	assert!(took < Duration::from_secs(32), "{took:?} after the first wait began");
}

#[test]
fn a_gateway_goes_with_a_test_that_panics_though_a_connection_is_open() {
	let (_, posts) = live_gateway(Vec::new(), &Arc::default());
	let mut open = TcpStream::connect(posts.at).expect("a connection");
	open.write_all(b"POST ").expect("half a request");
	while posts.line.lock().open.is_none() {
		std::thread::yield_now();
	}
	let thread = posts.rx.clone();
	let test = std::panic::catch_unwind(AssertUnwindSafe(move || {
		let _posts = posts;
		std::panic::resume_unwind(Box::new(()));
	}));
	assert!(test.is_err());
	assert!(thread.is_disconnected(), "its thread is over");
}

#[test]
fn a_turn_that_finished_alerts_no_phone_that_asks_for_none() {
	let mut wrong = Vec::new();
	for turns in [TurnAlerts::Off, TurnAlerts::Failures] {
		let (url, posts, go) = held_gateway(vec![409; 2]);
		let given = PushGrant { turns, activity: true, ..grant(&url) };
		let (wakeup, mut daemon, _given, _phone) = asking(given);
		daemon.note(Note::Gone(2));
		let now = Instant::now();
		written(&mut daemon, 7, WORKING);
		daemon.push_due(now);
		assert_eq!(heard_as(&next_post(&posts)), "silent");
		// It finishes before the gateway says that the phone runs no surface.
		written(&mut daemon, 7, DONE);
		daemon.push_due(now);
		drop(go);
		for _ in 0..2 {
			outcome(&mut daemon, &wakeup);
		}
		assert_eq!(heard_as(&next_post(&posts)), "silent");
		if let Ok(post) = posts.recv_timeout(Duration::from_millis(200)) {
			wrong.push((turns, heard_as(&post).to_owned(), post.1["state"]["state"].clone()));
		}
	}
	assert_eq!(wrong, []);
}

#[test]
fn a_failure_before_a_finished_turn_is_told_by_no_state_that_says_finished() {
	let mut wrong = Vec::new();
	// What the gateway answers a state posted with the failure alone, if one
	// was, and what the phone hears.
	for (first, expected) in [
		(None, &["failed"][..]),
		(Some(202), &["alert"]),
		(Some(413), &["alert", "failed"]),
		(Some(500), &["alert", "failed"]),
	] {
		let (url, posts, go) = held_gateway(first.into_iter().collect());
		let given = PushGrant { turns: TurnAlerts::Failures, activity: true, ..grant(&url) };
		let (wakeup, mut daemon, _given, _phone) = asking(given);
		let now = Instant::now();
		written(&mut daemon, 7, FAILED);
		let mut told = Vec::new();
		if first.is_some() {
			daemon.push_due(now);
			// On its way, or the next state would take its place.
			told.push(heard_as(&next_post(&posts)).to_owned());
		}
		written(&mut daemon, 7, WORKING);
		written(&mut daemon, 7, DONE);
		daemon.push_due(now);
		drop(go);
		// The gateway takes the finished state last, after the failure's if it
		// takes that one.
		for _ in 0..if first == Some(202) { 2 } else { 1 } {
			surface_answered(&mut daemon, &wakeup, Event::Update, End::Sent);
		}
		told.extend(heard_before_a_wait(&mut daemon, &posts));
		if told != expected {
			wrong.push((first, told));
		}
	}
	assert_eq!(wrong, []);
}
