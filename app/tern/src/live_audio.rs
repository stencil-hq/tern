//! The live audio this window hosts for a pane's program on another
//! machine (the TSP feature `live-audio`).
//!
//! omp's `/live` voice has its microphone, speaker and WebRTC peer here
//! while omp signals and converses there
//! (`docs/src/protocol/live-audio.md`).
//!
//! The pane's daemon routes the program's `live-*` queries to this window
//! as [`Update::LiveCall`](crate::daemon::client::Update::LiveCall)s, and
//! only then does a call start: a `live-offer` starts omp-voice's
//! [`LivePeerCore`], which opens the microphone and speaker from Settings ›
//! Agents › Live voice (the system route on iOS) and applies those settings'
//! echo cancellation, noise suppression and auto gain ([`Media`]),
//! and answers with the peer's SDP offer; `live-answer` applies the remote
//! answer, `live-mute` mutes, `live-close` closes the peer. While a call
//! runs its microphone's and speaker's levels go to the program 20 times a
//! second at most; a peer that fails ends its call and tells the program
//! why.
//!
//! The peers run on the interactive I/O runtime ([`stencil_os::io`]), their
//! callbacks on its thread; the calls live in a map they share with the UI
//! thread.

use std::{
	collections::HashMap,
	sync::{
		Arc, Weak,
		atomic::{AtomicBool, AtomicU32, Ordering},
	},
	time::Duration,
};

use omp_voice::live::{AudioProcessing, LiveCallbacks, LiveOptions, LivePeerCore};
use parking_lot::Mutex;
use stencil_thread::Qos;

use crate::{
	daemon::{
		client::Client,
		wire::{LiveAsk, LiveEvent, LiveOp},
	},
	session::hosts::HostId,
	settings::Settings,
};

/// How often the levels go to the program at most.
const LEVELS_EVERY: Duration = Duration::from_millis(50);

/// Why a second `live-offer` of a call failed.
const OFFERED: &str = "the call is already offered";

/// Why a query of a call this window does not host failed.
const NO_CALL: &str = "no such call";

/// The devices a call opens (`None`: the system default) and how its
/// microphone is cleaned (Settings › Agents › Live voice).
#[derive(Clone, Debug)]
pub struct Media {
	/// The microphone's id ([`omp_voice::device::list_inputs`]).
	pub input:      Option<String>,
	/// The speaker's id ([`omp_voice::device::list_outputs`]).
	pub output:     Option<String>,
	/// Echo cancellation, noise suppression and auto gain.
	pub processing: AudioProcessing,
}

impl Media {
	/// What `settings` says.
	#[must_use]
	pub fn of(settings: &Settings) -> Self {
		// iOS routes both ends together, even if settings were copied from a
		// desktop.
		let id = |id: &str| (cfg!(desktop) && !id.is_empty()).then(|| id.to_owned());
		Self {
			input:      id(&settings.live_input),
			output:     id(&settings.live_output),
			processing: AudioProcessing {
				echo_cancellation: settings.live_echo_cancellation,
				noise_suppression: settings.live_noise_suppression,
				auto_gain:         settings.live_auto_gain,
			},
		}
	}

	/// The peer's options.
	fn options(&self) -> LiveOptions {
		LiveOptions {
			audio_dump_dir: None,
			input_device:   self.input.clone(),
			output_device:  self.output.clone(),
			processing:     self.processing,
		}
	}
}

/// A call: the host it came from, the connection there, the pane and the
/// program's token.
type Key = (HostId, u64, u64, String);

/// The calls this window hosts, shared with their peers' callbacks.
type Shared = Mutex<HashMap<Key, Arc<Hosted>>>;

/// The live audio calls this window hosts.
#[derive(Clone, Default)]
pub struct LiveAudio {
	/// By call.
	calls: Arc<Shared>,
}

/// One hosted call's media.
struct Hosted {
	/// The WebRTC peer: the microphone and speaker are its own.
	peer:   Arc<LivePeerCore>,
	/// The levels the program hears next.
	levels: Arc<Levels>,
}

/// A call's levels between two reports: `f32` bits.
#[derive(Default)]
struct Levels {
	/// The microphone's latest RMS (after its processing).
	input:   AtomicU32,
	/// The speaker's latest RMS.
	output:  AtomicU32,
	/// The call stopped: no more reports.
	stopped: AtomicBool,
}

impl Levels {
	/// The peer's latest report.
	#[expect(clippy::cast_possible_truncation, reason = "levels in [0, 1]")]
	fn heard(&self, input: f64, output: f64) {
		self
			.input
			.store((input as f32).to_bits(), Ordering::Relaxed);
		self
			.output
			.store((output as f32).to_bits(), Ordering::Relaxed);
	}

	/// The levels to report now.
	fn take(&self) -> (f32, f32) {
		let input = f32::from_bits(self.input.load(Ordering::Relaxed));
		let output = f32::from_bits(self.output.load(Ordering::Relaxed));
		(input, output)
	}
}

impl Hosted {
	/// Stops the level reports and closes the peer, its microphone and
	/// speaker.
	fn stop(&self) {
		self.levels.stopped.store(true, Ordering::Relaxed);
		let peer = Arc::clone(&self.peer);
		stencil_os::io(Qos::Interactive).spawn(async move { peer.close().await });
	}
}

impl LiveAudio {
	/// Acts on what pane `pane`'s program on host `host` asks of its call
	/// `call` ([`Update::LiveCall`](crate::daemon::client::Update::LiveCall),
	/// which came over connection `conn` of `client`), and answers it. A
	/// call from a connection since replaced is dropped: its daemon ended
	/// it.
	pub fn call(
		&self,
		host: HostId,
		client: &Client,
		(pane, call, conn): (u64, String, u64),
		ask: LiveAsk,
		media: &Media,
	) {
		if client.conn_id() != conn {
			return;
		}
		let key = (host, conn, pane, call);
		match ask {
			LiveAsk::Offer => self.offer(key, client, media),
			LiveAsk::Answer { sdp } => {
				let Some(hosted) = self.calls.lock().get(&key).cloned() else {
					answer(client, key, LiveOp::Answer, Err(NO_CALL.to_owned()));
					return;
				};
				let client = client.clone();
				stencil_os::io(Qos::Interactive).spawn(async move {
					let applied = hosted.peer.accept_answer(sdp).await.map(|()| None);
					answer(&client, key, LiveOp::Answer, applied);
				});
			},
			LiveAsk::Mute { muted } => {
				let muting = match self.calls.lock().get(&key) {
					Some(hosted) => {
						hosted.peer.set_muted(muted);
						Ok(None)
					},
					None => Err(NO_CALL.to_owned()),
				};
				answer(client, key, LiveOp::Mute, muting);
			},
			LiveAsk::Close => {
				let hosted = self.calls.lock().remove(&key);
				let client = client.clone();
				match hosted {
					Some(hosted) => {
						hosted.levels.stopped.store(true, Ordering::Relaxed);
						stencil_os::io(Qos::Interactive).spawn(async move {
							hosted.peer.close().await;
							answer(&client, key, LiveOp::Close, Ok(None));
						});
					},
					None => answer(&client, key, LiveOp::Close, Ok(None)),
				}
			},
		}
	}

	/// Starts call `key`'s peer, which opens the microphone and speaker,
	/// and answers with its SDP offer.
	fn offer(&self, key: Key, client: &Client, media: &Media) {
		if self.calls.lock().contains_key(&key) {
			answer(client, key, LiveOp::Offer, Err(OFFERED.to_owned()));
			return;
		}
		let levels = Arc::new(Levels::default());
		let peer = Arc::new(LivePeerCore::new(
			callbacks(Arc::downgrade(&self.calls), key.clone(), client, &levels),
			media.options(),
		));
		let hosted = Arc::new(Hosted { peer, levels });
		self.calls.lock().insert(key.clone(), Arc::clone(&hosted));
		let calls = Arc::downgrade(&self.calls);
		let client = client.clone();
		stencil_os::io(Qos::Interactive).spawn(async move {
			let offered = Box::pin(hosted.peer.create_offer()).await;
			if offered.is_err() {
				forget(&calls, &key);
				hosted.stop();
			} else {
				report_levels(&client, &key, &hosted.levels);
			}
			answer(&client, key, LiveOp::Offer, offered.map(Some));
		});
	}

	/// Hosts a call for host `host` that opens no device; its peer.
	#[cfg(all(test, desktop))]
	pub(crate) fn host_silent(&self, host: HostId, client: &Client) -> Arc<LivePeerCore> {
		let key = (host, client.conn_id(), 7, String::from("call"));
		let levels = Arc::new(Levels::default());
		let peer = Arc::new(LivePeerCore::new(
			callbacks(Arc::downgrade(&self.calls), key.clone(), client, &levels),
			LiveOptions::default(),
		));
		let hosted = Hosted { peer: Arc::clone(&peer), levels };
		self.calls.lock().insert(key, Arc::new(hosted));
		peer
	}

	/// Host `host`'s connection is now `conn` (`None`: it is gone): the
	/// calls of any other end with it, as its daemon ended them.
	pub fn reconnected(&self, host: HostId, conn: Option<u64>) {
		let mut ended = Vec::new();
		self.calls.lock().retain(|key, hosted| {
			let keep = key.0 != host || Some(key.1) == conn;
			if !keep {
				ended.push(Arc::clone(hosted));
			}
			keep
		});
		for hosted in ended {
			hosted.stop();
		}
	}
}

/// Call `key`'s peer callbacks: the microphone's and speaker's levels go
/// to `levels`; a failure ends the call and tells the program why. Its data
/// channel's events are the program's to read elsewhere.
fn callbacks(
	calls: Weak<Shared>,
	key: Key,
	client: &Client,
	levels: &Arc<Levels>,
) -> LiveCallbacks {
	let heard = Arc::clone(levels);
	let client = client.clone();
	LiveCallbacks {
		event:   Box::new(|_| {}),
		levels:  Box::new(move |input, output| heard.heard(input, output)),
		failure: Box::new(move |error| {
			if let Some(hosted) = forget(&calls, &key) {
				hosted.stop();
			}
			let (_, _, pane, call) = key.clone();
			client.tell_live(pane, call, LiveEvent::Ended { error: Some(error) });
		}),
	}
}

/// Takes call `key` out of `calls`, if both still are.
fn forget(calls: &Weak<Shared>, key: &Key) -> Option<Arc<Hosted>> {
	calls.upgrade()?.lock().remove(key)
}

/// Sends call `key`'s levels every [`LEVELS_EVERY`] while they change,
/// until it stops.
fn report_levels(client: &Client, key: &Key, levels: &Arc<Levels>) {
	let (client, levels) = (client.clone(), Arc::clone(levels));
	let (_, _, pane, call) = key.clone();
	stencil_os::io(Qos::Interactive).spawn(async move {
		let mut tick = tokio::time::interval(LEVELS_EVERY);
		tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		let mut last = (0.0, 0.0);
		loop {
			tick.tick().await;
			if levels.stopped.load(Ordering::Relaxed) {
				return;
			}
			let (input, output) = levels.take();
			if (input, output) != last {
				last = (input, output);
				client.tell_live(pane, call.clone(), LiveEvent::Levels { input, output });
			}
		}
	});
}

/// Answers query `op` of call `key`: `Ok` with the SDP offer, if any, or
/// why it failed.
fn answer(client: &Client, key: Key, op: LiveOp, done: Result<Option<String>, String>) {
	let (_, _, pane, call) = key;
	let (sdp, error) = match done {
		Ok(sdp) => (sdp, None),
		Err(error) => (None, Some(error)),
	};
	client.answer_live(pane, call, op, sdp, error);
}
