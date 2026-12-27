use stencil_term::Mods;

use super::{
	super::tests::{Frames, fed_pane, heard, join, written},
	*,
};
use crate::daemon::identity::{Hop, Method};

/// A link handing what a pane's program is written to the receiver, the
/// screen's TSP answers included (as a pane's pseudoterminal gets them).
struct Program(flume::Sender<Vec<u8>>);

impl stencil_term::Link for Program {
	fn write(&mut self, bytes: &[u8]) {
		let _ = self.0.send(bytes.to_vec());
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}

	fn answers_surfaces(&self) -> bool {
		true
	}
}

/// A daemon with pane `7` routing its program's live audio (its note
/// channel's loop side kept with it); what the program is written arrives
/// on the receiver.
fn daemon() -> ((Daemon, Wakeup), flume::Receiver<Vec<u8>>) {
	let (wakeup, notes) = channel().expect("channel");
	let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
	fed_pane(&mut daemon, 7, "");
	let (tx, typed) = flume::unbounded();
	let p = daemon.panes.get_mut(&7).expect("the pane");
	let inbox = p.inbox.clone().expect("its inbox");
	let mut screen = stencil_term::Screen::new(80, 24);
	screen.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	screen.set_live_audio(true);
	p.term = Terminal::remote(screen, Program(tx), &inbox);
	((daemon, wakeup), typed)
}

/// Pane `7`'s program says hello, listing `features`.
fn hello(daemon: &mut Daemon, features: &[&str]) {
	let hello = json!({"q": "hello", "v": [1], "features": features});
	ask(daemon, &hello);
}

/// Pane `7`'s program sends query `q`.
fn ask(daemon: &mut Daemon, q: &Value) {
	written(daemon, 7, format!("\x1b_tsp;q;{q}\x1b\\").as_bytes());
}

/// The TSP messages written to the program since the last call, as
/// (verb, body).
fn told(typed: &flume::Receiver<Vec<u8>>) -> Vec<(String, Value)> {
	let written: Vec<u8> = typed.try_iter().flatten().collect();
	String::from_utf8_lossy(&written)
		.split("\x1b_tsp;")
		.skip(1)
		.filter_map(|message| {
			let message = message.split("\x1b\\").next()?;
			let (verb, body) = message.split_once(';')?;
			Some((verb.to_owned(), serde_json::from_str(body).ok()?))
		})
		.collect()
}

/// The bodies of the `e` events named `ev` among `told`.
fn events(told: &[(String, Value)], ev: &str) -> Vec<Value> {
	told
		.iter()
		.filter(|(verb, body)| verb == "e" && body["ev"] == ev)
		.map(|(_, body)| body.clone())
		.collect()
}

/// The bodies of the `r` answers among `told`.
fn answers(told: &[(String, Value)]) -> Vec<Value> {
	told
		.iter()
		.filter(|(verb, _)| verb == "r")
		.map(|(_, body)| body.clone())
		.collect()
}

/// Client `id` on another machine, started in a Tern pane of `can` on
/// `macbook`, at `version`, showing `shows` and hosting live audio if
/// `hosts`.
fn viewer(daemon: &mut Daemon, id: u64, version: u32, shows: &[u64], hosts: bool) -> Frames {
	let rx = join(daemon, id);
	let identity = Identity::chain(
		vec![Hop::new("can", Method::Local, "", "macbook", "can")],
		Hop::new("SHA256:k", Method::SshKey, "100.64.0.2", "server", "me"),
	);
	daemon.note(Note::Request(id, Request::Hello {
		version,
		identity: Some(identity),
		kind: ClientKind::Window,
		window: String::new(),
		fresh: false,
		every: false,
		native: false,
	}));
	if hosts {
		daemon.note(Note::Request(id, Request::LiveAudio));
	}
	daemon.note(Note::Request(id, Request::Shown { panes: shows.to_vec() }));
	heard(&rx);
	rx
}

/// The live audio calls client `rx` was asked to act on.
fn asked(rx: &Frames) -> Vec<(u64, String, LiveAsk)> {
	heard(rx)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::LiveCall { pane, call, ask } => Some((pane, call, ask)),
			_ => None,
		})
		.collect()
}

/// An `audio-endpoints` event's `(id, label)` pairs and `active`.
fn endpoints(event: &Value) -> (Vec<(String, String)>, Option<String>) {
	let list = event["endpoints"]
		.as_array()
		.expect("endpoints")
		.iter()
		.map(|e| {
			(e["id"].as_str().expect("id").to_owned(), e["label"].as_str().expect("label").to_owned())
		})
		.collect();
	(
		list,
		event
			.get("active")
			.and_then(Value::as_str)
			.map(str::to_owned),
	)
}

#[test]
fn the_hello_offers_live_audio_only_to_a_program_asking_for_it() {
	let ((mut daemon, _wakeup), typed) = daemon();
	let _viewer = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	hello(&mut daemon, &["edit"]);
	let said = told(&typed);
	let reply = &answers(&said)[0];
	assert!(
		!reply["features"]
			.as_array()
			.expect("features")
			.iter()
			.any(|f| f == "live-audio")
	);
	assert!(events(&said, "audio-endpoints").is_empty());
	// Its queries are no queries: nothing reaches a viewer, nothing answers.
	ask(&mut daemon, &json!({"q": "live-offer", "call": "c", "endpoint": "2"}));
	assert!(told(&typed).is_empty());
	hello(&mut daemon, &["live-audio"]);
	let said = told(&typed);
	assert!(
		answers(&said)[0]["features"]
			.as_array()
			.expect("features")
			.iter()
			.any(|f| f == "live-audio")
	);
	assert_eq!(events(&said, "audio-endpoints").len(), 1, "told its endpoints after the hello");
}

#[test]
fn audio_endpoints_list_remote_hosts_showing_the_pane_with_the_last_typist_active() {
	let ((mut daemon, _wakeup), typed) = daemon();
	let can = (String::from("2"), String::from("can@macbook"));
	// A local window shares the host's devices; another machine's needs
	// to host audio, at the level, and to show the pane.
	let local = join(&mut daemon, 1);
	daemon.note(Note::Request(1, Request::Hello {
		version:  wire::VERSION,
		identity: None,
		kind:     ClientKind::Window,
		window:   String::new(),
		fresh:    false,
		every:    false,
		native:   false,
	}));
	daemon.note(Note::Request(1, Request::LiveAudio));
	daemon.note(Note::Request(1, Request::Shown { panes: vec![7] }));
	heard(&local);
	let _host = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	let _silent = viewer(&mut daemon, 3, wire::VERSION, &[7], false);
	let _old = viewer(&mut daemon, 4, wire::LIVE_AUDIO_LEVEL - 1, &[7], true);
	let _away = viewer(&mut daemon, 5, wire::VERSION, &[], true);
	hello(&mut daemon, &["live-audio"]);
	let said = events(&told(&typed), "audio-endpoints");
	assert_eq!(said.iter().map(endpoints).collect::<Vec<_>>(), [(vec![can.clone()], None)]);
	// Its user types: it is active.
	daemon
		.note(Note::Request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b"/live\r") }));
	let said = events(&told(&typed), "audio-endpoints");
	assert_eq!(said.iter().map(endpoints).collect::<Vec<_>>(), [(
		vec![can.clone()],
		Some(String::from("2"))
	)]);
	// The local window's user types: no endpoint is active.
	daemon.note(Note::Request(1, Request::Paste {
		pane:    7,
		text:    String::from("hi"),
		flavors: Vec::new(),
	}));
	let said = events(&told(&typed), "audio-endpoints");
	assert_eq!(said.iter().map(endpoints).collect::<Vec<_>>(), [(vec![can.clone()], None)]);
	// What a view sends on its own (a TSP event, a focus report) is
	// nobody's typing.
	for bytes in [&b"\x1b_tsp;e;{\"ev\":\"ack\",\"sf\":\"s\",\"s\":1}\x1b\\"[..], b"\x1b[I"] {
		daemon
			.note(Note::Request(2, Request::Input { pane: 7, bytes: Bytes::copy_from_slice(bytes) }));
	}
	assert!(events(&told(&typed), "audio-endpoints").is_empty());
	daemon.note(Note::Request(2, Request::Key {
		pane: 7,
		key:  String::from("a"),
		mods: Mods::default(),
	}));
	let said = events(&told(&typed), "audio-endpoints");
	assert_eq!(said.iter().map(endpoints).collect::<Vec<_>>(), [(
		vec![can.clone()],
		Some(String::from("2"))
	)]);
	// Another comes to show the pane, then the active one leaves.
	daemon.note(Note::Request(5, Request::Shown { panes: vec![7] }));
	daemon.note(Note::Gone(2));
	let said = events(&told(&typed), "audio-endpoints");
	let five = (String::from("5"), String::from("can@macbook"));
	assert_eq!(said.iter().map(endpoints).collect::<Vec<_>>(), [
		(vec![can, five.clone()], Some(String::from("2"))),
		(vec![five], None),
	]);
}

#[test]
fn a_call_goes_to_the_viewer_its_offer_named_and_ends_when_it_leaves() {
	let ((mut daemon, _wakeup), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	let other = viewer(&mut daemon, 3, wire::VERSION, &[7], true);
	hello(&mut daemon, &["live-audio"]);
	told(&typed);
	ask(&mut daemon, &json!({"q": "live-offer", "call": "c1", "endpoint": "2"}));
	assert_eq!(asked(&owner), [(7, String::from("c1"), LiveAsk::Offer)]);
	assert!(asked(&other).is_empty());
	// Another viewer's answer and levels are dropped.
	let reply = |op, sdp: Option<&str>, error: Option<&str>| Request::LiveReply {
		pane: 7,
		call: String::from("c1"),
		op,
		sdp: sdp.map(str::to_owned),
		error: error.map(str::to_owned),
	};
	let levels = Request::LiveEvent {
		pane:  7,
		call:  String::from("c1"),
		event: LiveEvent::Levels { input: 0.5, output: 0.25 },
	};
	daemon.note(Note::Request(3, reply(LiveOp::Offer, Some("forged"), None)));
	daemon.note(Note::Request(3, levels.clone()));
	assert!(told(&typed).is_empty());
	// The owner's offer and levels reach the program.
	daemon.note(Note::Request(2, reply(LiveOp::Offer, Some("v=0"), None)));
	daemon.note(Note::Request(2, levels));
	let said = told(&typed);
	assert_eq!(answers(&said), [json!({"r": "live-offer", "call": "c1", "sdp": "v=0"})]);
	assert_eq!(events(&said, "live-levels"), [
		json!({"ev": "live-levels", "call": "c1", "input": 0.5, "output": 0.25})
	]);
	// Later queries go to the same owner, though another typed last.
	daemon.note(Note::Request(3, Request::Input { pane: 7, bytes: Bytes::from_static(b"x") }));
	ask(&mut daemon, &json!({"q": "live-answer", "call": "c1", "sdp": "answer"}));
	ask(&mut daemon, &json!({"q": "live-mute", "call": "c1", "muted": true}));
	assert_eq!(asked(&owner), [
		(7, String::from("c1"), LiveAsk::Answer { sdp: String::from("answer") }),
		(7, String::from("c1"), LiveAsk::Mute { muted: true }),
	]);
	assert!(asked(&other).is_empty());
	daemon.note(Note::Request(2, reply(LiveOp::Answer, None, None)));
	assert_eq!(answers(&told(&typed)), [json!({"r": "live-answer", "call": "c1"})]);
	// The owner leaves with the mute unanswered: it fails, the call ends.
	daemon.note(Note::Gone(2));
	let said = told(&typed);
	assert_eq!(answers(&said), [json!({"r": "live-mute", "call": "c1", "error": OWNER_LEFT})]);
	assert_eq!(events(&said, "live-ended"), [
		json!({"ev": "live-ended", "call": "c1", "error": OWNER_LEFT})
	]);
	// Its queries are never routed again; a close still answers.
	ask(&mut daemon, &json!({"q": "live-mute", "call": "c1", "muted": false}));
	ask(&mut daemon, &json!({"q": "live-close", "call": "c1"}));
	ask(&mut daemon, &json!({"q": "live-offer", "call": "c2", "endpoint": "2"}));
	assert_eq!(answers(&told(&typed)), [
		json!({"r": "live-mute", "call": "c1", "error": NO_CALL}),
		json!({"r": "live-close", "call": "c1"}),
		json!({"r": "live-offer", "call": "c2", "error": NO_ENDPOINT}),
	]);
	assert!(asked(&other).is_empty());
}

#[test]
fn a_call_outlives_its_viewer_leaving_the_pane_until_the_program_closes_it() {
	let ((mut daemon, _wakeup), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	hello(&mut daemon, &["live-audio"]);
	ask(&mut daemon, &json!({"q": "live-offer", "call": "c1", "endpoint": "2"}));
	daemon.note(Note::Request(2, Request::LiveReply {
		pane:  7,
		call:  String::from("c1"),
		op:    LiveOp::Offer,
		sdp:   Some(String::from("v=0")),
		error: None,
	}));
	told(&typed);
	asked(&owner);
	// Its user switches to another tab: the viewer is no endpoint for a
	// new call, but the call goes on there.
	daemon.note(Note::Request(2, Request::Shown { panes: vec![8] }));
	assert!(asked(&owner).is_empty(), "its media keeps running");
	let said = told(&typed);
	assert!(events(&said, "live-ended").is_empty());
	assert_eq!(
		events(&said, "audio-endpoints")
			.iter()
			.map(endpoints)
			.collect::<Vec<_>>(),
		[(Vec::new(), None)]
	);
	ask(&mut daemon, &json!({"q": "live-mute", "call": "c1", "muted": true}));
	ask(&mut daemon, &json!({"q": "live-offer", "call": "c3", "endpoint": "2"}));
	assert_eq!(asked(&owner), [(7, String::from("c1"), LiveAsk::Mute { muted: true })]);
	assert_eq!(answers(&told(&typed)), [
		json!({"r": "live-offer", "call": "c3", "error": NO_ENDPOINT})
	]);
	// The program closes it.
	ask(&mut daemon, &json!({"q": "live-close", "call": "c1"}));
	assert_eq!(asked(&owner), [(7, String::from("c1"), LiveAsk::Close)]);
	daemon.note(Note::Request(2, Request::LiveReply {
		pane:  7,
		call:  String::from("c1"),
		op:    LiveOp::Close,
		sdp:   None,
		error: None,
	}));
	let said = told(&typed);
	assert_eq!(answers(&said), [
		json!({"r": "live-close", "call": "c1"}),
		json!({"r": "live-mute", "call": "c1", "error": ENDED}),
	]);
	assert!(events(&said, "live-ended").is_empty(), "the program closed it");
	// Back, it hosts a new call, which its program closes.
	daemon.note(Note::Request(2, Request::Shown { panes: vec![7] }));
	ask(&mut daemon, &json!({"q": "live-offer", "call": "c2", "endpoint": "2"}));
	ask(&mut daemon, &json!({"q": "live-close", "call": "c2"}));
	assert_eq!(asked(&owner), [
		(7, String::from("c2"), LiveAsk::Offer),
		(7, String::from("c2"), LiveAsk::Close),
	]);
	told(&typed);
	daemon.note(Note::Request(2, Request::LiveReply {
		pane:  7,
		call:  String::from("c2"),
		op:    LiveOp::Close,
		sdp:   None,
		error: None,
	}));
	let said = told(&typed);
	assert_eq!(answers(&said), [
		json!({"r": "live-close", "call": "c2"}),
		json!({"r": "live-offer", "call": "c2", "error": ENDED}),
	]);
	assert!(events(&said, "live-ended").is_empty(), "the program closed it");
}

fn mic_asks(rx: &Frames) -> Vec<wire::MicAsk> {
	heard(rx)
		.into_iter()
		.filter_map(|reply| match reply {
			Reply::MicCall { pane: 7, ask, .. } => Some(ask),
			_ => None,
		})
		.collect()
}

#[test]
fn microphone_follows_the_typist_but_a_recording_never_moves() {
	let ((mut daemon, _wake), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	let other = viewer(&mut daemon, 3, wire::VERSION, &[7], true);
	let old = viewer(&mut daemon, 4, wire::MIC_STREAM_LEVEL - 1, &[7], true);
	let gesture = Request::Input {
		pane:  7,
		bytes: Bytes::from_static(b"\x1b_tsp;e;{\"ev\":\"hold\",\"on\":true}\x1b\\"),
	};
	let open = json!({"q":"mic-open","stream":"one","endpoint":"2"});
	hello(&mut daemon, &["live-audio", "mic-stream"]);
	daemon.note(Note::Request(2, gesture.clone()));
	let endpoints = events(&told(&typed), "audio-endpoints");
	let latest = endpoints.last().unwrap();
	assert_eq!(latest["active"], "2");
	assert_eq!(latest["endpoints"][0]["mic"], true);
	assert!(latest["endpoints"][2].get("mic").is_none());
	ask(&mut daemon, &json!({"q":"mic-open","stream":"bad","endpoint":"3"}));
	assert!(answers(&told(&typed))[0]["error"].is_string());
	ask(&mut daemon, &open);
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Open { rate: 16_000 }]);
	let reply = Request::MicReply {
		pane:   7,
		stream: "one".into(),
		op:     wire::MicOp::Open,
		rate:   16_000,
		error:  None,
	};
	let chunk = Request::MicEvent {
		pane:   7,
		stream: "one".into(),
		event:  wire::MicEvent::Audio { pcm: Bytes::from_static(b"\x00\x40"), level: 0.5 },
	};
	daemon.note(Note::Request(3, reply.clone()));
	daemon.note(Note::Request(2, chunk.clone()));
	assert!(told(&typed).is_empty(), "only the owner may open; no audio before it answers");
	daemon.note(Note::Request(2, reply));
	daemon.note(Note::Request(3, chunk.clone()));
	assert_eq!(told(&typed), [("r".into(), json!({"r":"mic-open","stream":"one","rate":16000}))]);
	daemon.note(Note::Request(3, gesture));
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Close]);
	assert!(mic_asks(&other).is_empty() && mic_asks(&old).is_empty());
	assert_eq!(events(&told(&typed), "mic-ended")[0]["stream"], "one");
	daemon.note(Note::Request(2, chunk));
	assert!(told(&typed).is_empty(), "old audio must not reach the new typist");
}

/// Tern 1.0.3 (level 96), 1.0.4 (level 98) and the builds between them host
/// live audio and read no microphone query.
#[test]
fn a_viewer_released_before_microphone_streams_is_never_asked_to_record() {
	for level in 96..=98 {
		let ((mut daemon, _wake), typed) = daemon();
		let released = viewer(&mut daemon, 2, level, &[7], true);
		hello(&mut daemon, &["live-audio", "mic-stream"]);
		daemon.note(Note::Request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b" ") }));
		let endpoints = events(&told(&typed), "audio-endpoints");
		let latest = endpoints.last().unwrap();
		assert_eq!(latest["active"], "2", "level {level} still hosts calls");
		assert!(latest["endpoints"][0].get("mic").is_none(), "level {level} is no microphone");
		ask(&mut daemon, &json!({"q":"mic-open","stream":"one","endpoint":"2"}));
		assert!(
			answers(&told(&typed))[0]["error"].is_string(),
			"level {level}: refused, not left waiting"
		);
		assert!(mic_asks(&released).is_empty(), "level {level} is not asked");
	}
}

/// Hiding a pane ends its recording for the program too, which has heard no
/// release. The recorder may close the moment it is stopped, so what the
/// daemon hears first decides whether the program is told.
#[cfg(desktop)]
#[test]
fn hiding_a_pane_tells_its_program_that_the_recording_ended() {
	use std::{
		sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		},
		time::Duration,
	};

	use crate::daemon::client::{Client, Shared, Transport};

	fn reply(op: wire::MicOp, rate: u32) -> Request {
		Request::MicReply { pane: 7, stream: "one".into(), op, rate, error: None }
	}
	/// A link whose recorder closes as soon as it is stopped.
	struct Link {
		stop: Arc<AtomicBool>,
		tx:   flume::Sender<Request>,
	}
	impl Transport for Link {
		fn send(&self, request: &Request) {
			if self.stop.swap(false, Ordering::AcqRel) {
				self.tx.send(reply(wire::MicOp::Close, 0)).unwrap();
			}
			self.tx.send(request.clone()).unwrap();
		}

		fn close(&self) {}

		fn rtt(&self) -> Option<Duration> {
			None
		}
	}
	type Hide = fn(&Client);
	let hides: [(&str, Hide); 2] = [
		("prioritize", |c| c.prioritize(&[8, 7], 1)),
		("prioritize_layout", |c| c.prioritize_layout(&[8, 7], 1)),
	];
	for (why, hide) in hides {
		let ((mut daemon, _wake), typed) = daemon();
		let _owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
		hello(&mut daemon, &["mic-stream"]);
		daemon.note(Note::Request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b" ") }));
		ask(&mut daemon, &json!({"q":"mic-open","stream":"one","endpoint":"2"}));
		daemon.note(Note::Request(2, reply(wire::MicOp::Open, 16_000)));
		told(&typed);

		let stop = Arc::new(AtomicBool::new(false));
		let (tx, rx) = flume::unbounded();
		let shared = Arc::new(Shared::new(Link { stop: Arc::clone(&stop), tx }));
		shared.welcomed(2, wire::VERSION, None);
		let client = Client::from_shared(shared);
		client.prioritize(&[7, 8], 1);
		client.bind_mic(7, &stop);
		rx.try_iter().for_each(drop);
		hide(&client);
		for request in rx.try_iter() {
			daemon.note(Note::Request(2, request));
		}
		assert!(stop.load(Ordering::Acquire), "{why}: the recorder stops, once that is told");
		let ended = told(&typed);
		assert_eq!(events(&ended, "mic-ended").len(), 1, "{why}: {ended:?}");
		daemon.note(Note::Request(2, reply(wire::MicOp::Close, 0)));
		assert!(told(&typed).is_empty(), "{why}: its close adds nothing");
	}
}

/// Pane `7`'s program shows a push-to-talk field, and the viewer that
/// holds its key records for it as stream `one`, or still opens
/// (`opening`).
fn held_recording(opening: bool) -> ((Daemon, Wakeup), flume::Receiver<Vec<u8>>, Frames) {
	let ((mut daemon, wake), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	hello(&mut daemon, &["mic-stream"]);
	draws(&mut daemon, "o", &json!({"id": "s"}));
	let field = json!({"id": "f", "k": "input", "p": {"text": "", "hold": ["space"]}});
	let field = json!(["add", "main", "s", null, {"id": "main", "k": "col", "c": [field]}]);
	draws(&mut daemon, "f", &json!({"sf": "s", "s": 1, "ops": [field]}));
	let p = &daemon.panes[&7];
	let live = p.term.screen().surfaces().live().expect("the surface");
	assert!(live.doc().get("f").is_some(), "the field");
	holds(&mut daemon, true);
	ask(&mut daemon, &json!({"q":"mic-open","stream":"one","endpoint":"2"}));
	if !opening {
		answers_mic(&mut daemon, wire::MicOp::Open);
	}
	mic_asks(&owner);
	told(&typed);
	((daemon, wake), typed, owner)
}

/// [`held_recording`] with a second viewer, once the program asked to close
/// it: its last samples are still on their way.
fn draining_recording() -> ((Daemon, Wakeup), flume::Receiver<Vec<u8>>, Frames, Frames) {
	let ((mut daemon, wake), typed, owner) = held_recording(false);
	let other = viewer(&mut daemon, 3, wire::VERSION, &[7], true);
	ask(&mut daemon, &json!({"q":"mic-close","stream":"one"}));
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Close]);
	told(&typed);
	((daemon, wake), typed, owner, other)
}

/// Client `from` types into pane `7`.
fn types(daemon: &mut Daemon, from: u64) {
	daemon.note(Note::Request(from, Request::Input { pane: 7, bytes: Bytes::from_static(b"x") }));
}

/// The viewer sends a packet of stream `one`.
fn sends_audio(daemon: &mut Daemon) {
	daemon.note(Note::Request(2, Request::MicEvent {
		pane:   7,
		stream: "one".into(),
		event:  wire::MicEvent::Audio { pcm: Bytes::from_static(b"\x00\x40"), level: 0.5 },
	}));
}

#[test]
fn typing_in_another_viewer_leaves_a_closing_recording_its_last_samples() {
	let ((mut daemon, _wake), typed, owner, other) = draining_recording();
	types(&mut daemon, 3);
	sends_audio(&mut daemon);
	let heard = told(&typed);
	assert!(events(&heard, "mic-ended").is_empty(), "{heard:?}");
	assert_eq!(events(&heard, "mic-audio").len(), 1, "the tail");
	// The pane's one microphone is busy until then.
	let open = json!({"q":"mic-open","stream":"two","endpoint":"3"});
	ask(&mut daemon, &open);
	assert_eq!(answers(&told(&typed))[0]["error"], "a microphone is already open");
	answers_mic(&mut daemon, wire::MicOp::Close);
	assert_eq!(told(&typed), [("r".into(), json!({"r":"mic-close","stream":"one"}))]);
	sends_audio(&mut daemon);
	assert!(told(&typed).is_empty(), "nothing after the answer");
	assert!(mic_asks(&owner).is_empty(), "asked to close once");
	ask(&mut daemon, &open);
	assert_eq!(mic_asks(&other), [wire::MicAsk::Open { rate: 16_000 }]);
}

#[test]
fn typing_in_another_viewer_stops_an_open_recording_at_once() {
	let ((mut daemon, _wake), typed, owner) = held_recording(false);
	let _other = viewer(&mut daemon, 3, wire::VERSION, &[7], true);
	types(&mut daemon, 3);
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Close]);
	assert_eq!(events(&told(&typed), "mic-ended").len(), 1);
	sends_audio(&mut daemon);
	assert!(told(&typed).is_empty());
}

#[test]
fn a_closing_recording_ends_when_its_viewer_hides_the_pane_leaves_or_stalls() {
	for how in ["hides", "leaves", "stalls"] {
		let ((mut daemon, _wake), typed, _owner, _other) = draining_recording();
		types(&mut daemon, 3);
		told(&typed);
		match how {
			"hides" => daemon.note(Note::Request(2, Request::Shown { panes: Vec::new() })),
			"leaves" => daemon.note(Note::Gone(2)),
			_ => {
				daemon.mic_due(Instant::now() + Duration::from_secs(4));
				assert!(told(&typed).is_empty(), "still in time");
				daemon.mic_due(Instant::now() + Duration::from_secs(5));
			},
		}
		let heard = told(&typed);
		assert_eq!(events(&heard, "mic-ended").len(), 1, "{how}");
		assert_eq!(answers(&heard), [json!({"r":"mic-close","stream":"one"})], "{how}");
		sends_audio(&mut daemon);
		assert!(told(&typed).is_empty(), "{how}: no audio after");
	}
}

/// Pane `7`'s program sends TSP message `verb`.
fn draws(daemon: &mut Daemon, verb: &str, body: &Value) {
	written(daemon, 7, format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
}

/// The viewer's user presses (`on`) or releases the field's key.
fn holds(daemon: &mut Daemon, on: bool) {
	let event = json!({"ev": "hold", "sf": "s", "id": "f", "key": "space", "on": on});
	let bytes = Bytes::from(format!("\x1b_tsp;e;{event}\x1b\\"));
	daemon.note(Note::Request(2, Request::Input { pane: 7, bytes }));
}

/// The viewer answers for stream `one`.
fn answers_mic(daemon: &mut Daemon, op: wire::MicOp) {
	let rate = if op == wire::MicOp::Open { 16_000 } else { 0 };
	daemon.note(Note::Request(2, Request::MicReply {
		pane: 7,
		stream: "one".into(),
		op,
		rate,
		error: None,
	}));
}

/// What a program may do to a held field so that it never reads the release.
const TAKEN: [(&str, &str, &str); 3] = [
	("closed", "x", r#"{"id":"s","keep":false}"#),
	("covered", "o", r#"{"id":"over","mode":"screen"}"#),
	("field gone", "f", r#"{"sf":"s","s":2,"ops":[["del","f"]]}"#),
];

/// A program that took the held field away can't read the release. It gets
/// the last samples, then `mic-ended`, also when it took the field away just
/// as the key came up.
#[test]
fn a_release_the_program_cannot_read_still_ends_its_recording() {
	for (why, verb, body) in TAKEN {
		let body: Value = serde_json::from_str(body).unwrap();
		for order in ["before the release", "before the close", "after the close"] {
			let ((mut daemon, _wake), typed, _owner) = held_recording(false);
			if order == "before the release" {
				draws(&mut daemon, verb, &body);
			}
			holds(&mut daemon, false);
			if order == "before the close" {
				draws(&mut daemon, verb, &body);
			}
			assert!(
				events(&told(&typed), "mic-ended").is_empty(),
				"{why} {order}: samples may follow"
			);
			daemon.note(Note::Request(2, Request::MicEvent {
				pane:   7,
				stream: "one".into(),
				event:  wire::MicEvent::Audio { pcm: Bytes::from_static(b"\x00\x40"), level: 0.5 },
			}));
			answers_mic(&mut daemon, wire::MicOp::Close);
			if order == "after the close" {
				draws(&mut daemon, verb, &body);
			}
			let said = told(&typed);
			let evs: Vec<_> = said
				.iter()
				.filter_map(|(_, body)| body["ev"].as_str())
				.filter(|ev| ev.starts_with("mic-"))
				.collect();
			assert_eq!(evs, ["mic-audio", "mic-ended"], "{why} {order}");
			ask(&mut daemon, &json!({"q":"mic-open","stream":"two","endpoint":"2"}));
			assert!(answers(&told(&typed)).is_empty(), "{why} {order}: the pane can record again");
		}
	}
}

/// An open may wait on a permission prompt for long: a release its program
/// can't read fails it at once.
#[test]
fn a_release_the_program_cannot_read_fails_a_pending_open() {
	for (why, verb, body) in TAKEN {
		let body: Value = serde_json::from_str(body).unwrap();
		for first in [true, false] {
			let ((mut daemon, _wake), typed, owner) = held_recording(true);
			if first {
				draws(&mut daemon, verb, &body);
			}
			holds(&mut daemon, false);
			if !first {
				draws(&mut daemon, verb, &body);
			}
			let failed = answers(&told(&typed));
			assert_eq!(failed.len(), 1, "{why}: {failed:?}");
			assert_eq!(failed[0]["r"], "mic-open", "{why}");
			assert!(failed[0]["error"].is_string(), "{why}");
			assert_eq!(mic_asks(&owner), [wire::MicAsk::Close], "{why}");
			answers_mic(&mut daemon, wire::MicOp::Close);
			assert!(told(&typed).is_empty(), "{why}: told once");
		}
	}
}

/// A program that reads the release closes the stream itself and hears of no
/// other end, even when it takes the field away afterwards.
#[test]
fn a_release_the_program_reads_leaves_the_close_to_it() {
	let ((mut daemon, _wake), typed, _owner) = held_recording(false);
	holds(&mut daemon, false);
	answers_mic(&mut daemon, wire::MicOp::Close);
	assert!(events(&told(&typed), "mic-ended").is_empty());
	ask(&mut daemon, &json!({"q":"mic-close","stream":"one"}));
	draws(&mut daemon, "f", &json!({"sf": "s", "s": 2, "ops": [["del", "f"]]}));
	let said = told(&typed);
	assert_eq!(answers(&said), [json!({"r":"mic-close","stream":"one"})]);
	assert!(events(&said, "mic-ended").is_empty());
}

/// A program that exits ends its recording with it.
#[test]
fn an_exited_program_ends_its_recording() {
	struct Exited;
	impl stencil_term::Link for Exited {
		fn write(&mut self, _: &[u8]) {}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}

		fn exit_status(&mut self) -> Option<i32> {
			Some(0)
		}

		fn clear(&mut self) {}
	}
	let ((mut daemon, _wake), _typed, owner) = held_recording(false);
	let p = daemon.panes.get_mut(&7).unwrap();
	let screen = stencil_term::Screen::new(80, 24);
	p.term = Terminal::remote(screen, Exited, &stencil_term::Inbox::new());
	daemon.reap();
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Close]);
}

#[test]
fn a_lost_viewer_or_program_ends_even_a_pending_microphone_open() {
	let ((mut daemon, _wake), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	hello(&mut daemon, &["mic-stream"]);
	daemon.note(Note::Request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b" ") }));
	let open = json!({"q":"mic-open","stream":"pending","endpoint":"2"});
	ask(&mut daemon, &open);
	mic_asks(&owner);
	told(&typed);
	written(&mut daemon, 7, b"\x1b]133;A\x07$ ");
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Close]);
	assert!(told(&typed).is_empty(), "no microphone replies for the shell");
	hello(&mut daemon, &["mic-stream"]);
	ask(&mut daemon, &open);
	told(&typed);
	daemon.note(Note::Gone(2));
	assert!(answers(&told(&typed))[0]["error"].is_string());
}

#[test]
fn release_during_a_permission_prompt_does_not_wait_for_the_viewer() {
	let ((mut daemon, _wake), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	hello(&mut daemon, &["mic-stream"]);
	daemon.note(Note::Request(2, Request::Input { pane: 7, bytes: Bytes::from_static(b" ") }));
	told(&typed);
	ask(&mut daemon, &json!({"q":"mic-open","stream":"pending","endpoint":"2"}));
	ask(&mut daemon, &json!({"q":"mic-close","stream":"pending"}));
	assert_eq!(mic_asks(&owner), [wire::MicAsk::Open { rate: 16_000 }, wire::MicAsk::Close]);
	let replies = answers(&told(&typed));
	assert_eq!(replies[0]["r"], "mic-open");
	assert!(replies[0]["error"].is_string());
	assert_eq!(replies[1], json!({"r":"mic-close","stream":"pending"}));
	daemon.note(Note::Request(2, Request::MicReply {
		pane:   7,
		stream: "pending".into(),
		op:     wire::MicOp::Open,
		rate:   16_000,
		error:  None,
	}));
	assert!(told(&typed).is_empty(), "late permission cannot reopen the recording");
}

/// The only substitute is the physical input. Both directions cross the
/// daemon codec, including the final partial packet after release.
#[cfg(desktop)]
#[test]
fn streamed_microphone_delivers_its_last_samples_before_the_close_reply() {
	use std::{sync::Arc, time::Duration};

	use crate::{
		daemon::client::{self, Shared, Transport, Update},
		live_audio::{LiveAudio, Media},
	};

	struct Link(flume::Sender<Bytes>);
	impl Transport for Link {
		fn send(&self, request: &Request) {
			self.0.send(Bytes::from(request.encode())).unwrap();
		}

		fn close(&self) {}

		fn rtt(&self) -> Option<Duration> {
			None
		}
	}
	let ((mut daemon, _wake), typed) = daemon();
	let owner = viewer(&mut daemon, 2, wire::VERSION, &[7], true);
	let (tx, rx) = flume::unbounded();
	let shared = Arc::new(Shared::new(Link(tx)));
	shared.welcomed(2, wire::VERSION, None);
	let client = client::Client::from_shared(Arc::clone(&shared));
	client.surfaces(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	let mut mirror = stencil_term::Screen::new(80, 24);
	mirror.set_surface_env(SurfaceEnv { enabled: true, ..SurfaceEnv::default() });
	mirror.feed(b"\x1b_tsp;o;{\"id\":\"s\"}\x1b\\");
	shared.apply(Reply::Snapshot {
		pane:       7,
		cols:       80,
		rows:       24,
		exited:     None,
		keep_open:  false,
		screen:     Bytes::from(mirror.save()),
		instance:   0,
		restart_id: 0,
	});
	let mut terminal = client
		.take_terminal(7, stencil_term::Config::default())
		.unwrap();
	let window = LiveAudio::default();
	let media = Media {
		input:      Some("selected".into()),
		output:     None,
		processing: omp_voice::live::AudioProcessing::NONE,
	};
	let relay = |daemon: &mut Daemon| {
		let bytes = rx
			.recv_timeout(Duration::from_secs(2))
			.expect("viewer response");
		daemon.note(Note::Request(2, Request::decode(bytes).unwrap()));
	};
	let dispatch = |allowed| {
		for reply in heard(&owner) {
			shared.apply(reply);
		}
		for update in client.updates() {
			if let Update::MicCall { pane, stream, conn, ask } = update {
				window.mic_with(
					1,
					&client,
					(pane, stream, conn),
					ask,
					&media,
					allowed,
					move |device, tap| {
						assert!(allowed);
						assert_eq!(device.as_deref(), Some("selected"));
						tap.push(&[0.5; 317]);
						tap.push(&[0.5; 483]);
						tap.push(&[-1., 0., 1.]);
						Ok(tap)
					},
				);
			}
		}
	};
	rx.try_iter().for_each(drop);
	hello(&mut daemon, &["mic-stream"]);
	let gesture = json!({"ev":"hold", "sf":"s", "id":"composer", "key":"space", "on":true});
	terminal.respond(|s| s.surface_event(&gesture));
	relay(&mut daemon);
	told(&typed);
	let open = json!({"q":"mic-open", "stream":"speech", "endpoint":"2", "rate":16000});
	ask(&mut daemon, &open);
	dispatch(false);
	relay(&mut daemon);
	assert!(answers(&told(&typed))[0]["error"].is_string(), "local opt-in is required");
	terminal.respond(|s| s.surface_event(&gesture));
	relay(&mut daemon);
	told(&typed);
	ask(&mut daemon, &open);
	dispatch(true);
	relay(&mut daemon);
	relay(&mut daemon);
	// Close before the last partial batch has been emitted by the worker.
	ask(&mut daemon, &json!({"q":"mic-close", "stream":"speech"}));
	dispatch(true);
	relay(&mut daemon);
	relay(&mut daemon);
	let messages = told(&typed);
	assert_eq!(messages[0].1, json!({"r":"mic-open", "stream":"speech", "rate":16000}));
	assert_eq!(messages[1].1["level"], 0.5);
	assert_eq!(messages[2].1["pcm"], "AIAAAP9/");
	assert_eq!(messages[3].1, json!({"r":"mic-close", "stream":"speech"}));
	// Disabling the viewer preference cuts off the recording locally.
	terminal.respond(|s| s.surface_event(&gesture));
	relay(&mut daemon);
	told(&typed);
	ask(&mut daemon, &json!({"q":"mic-open", "stream":"next", "endpoint":"2"}));
	dispatch(true);
	relay(&mut daemon);
	relay(&mut daemon);
	told(&typed);
	window.revoke_mic();
	relay(&mut daemon);
	let ended = told(&typed);
	assert_eq!(events(&ended, "mic-ended")[0]["stream"], "next");
	assert!(events(&ended, "mic-audio").is_empty(), "no tail after revocation");
}
