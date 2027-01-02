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
//! Agents › Live voice (the system route on Android) and applies those
//! settings' echo cancellation, noise suppression and auto gain ([`Media`]),
//! and answers with the peer's SDP offer; `live-answer` applies the remote
//! answer, `live-mute` mutes, `live-close` closes the peer. While a call
//! runs its microphone's and speaker's levels go to the program 20 times a
//! second at most; a peer that fails ends its call and tells the program
//! why. So does a call that got no `live-answer` for [`UNANSWERED`]: its
//! program gave it up.
//!
//! On a phone a call first needs the phone's own side
//! ([`LiveAudio::on_phone`]): the microphone permission and a service that
//! keeps the call going off the screen, for one call at a time. That and the
//! peer have [`PHONE_START`] to start. A running call also ends once its
//! microphone delivered nothing for [`UNHEARD`]. However the call ends, the
//! peer closes its devices, then the phone's side goes. The program hears of an
//! end, as the answer to its `live-close` or as `live-ended`, only after all
//! that: it moves a call by closing it and offering another.
//!
//! The peers run on the interactive I/O runtime ([`stencil_os::io`]), their
//! callbacks on its thread; the calls live in a map they share with the UI
//! thread.

use std::{
	collections::HashMap,
	pin::Pin,
	sync::{
		Arc, Weak,
		atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
	},
	time::Duration,
};

use omp_voice::{
	audio::{CaptureOptions, open_capture},
	live::{AudioProcessing, LiveCallbacks, LiveOptions, LivePeerCore},
	processing::PROCESSING_SAMPLE_RATE,
};
use parking_lot::Mutex;
use stencil_thread::Qos;
use tokio::time::Instant;

use crate::{
	daemon::{
		client::Client,
		wire::{LiveAsk, LiveEvent, LiveOp},
	},
	session::hosts::HostId,
	settings::Settings,
};

#[cfg(all(test, desktop))]
pub(crate) mod tests;

/// How often the levels go to the program at most.
const LEVELS_EVERY: Duration = Duration::from_millis(50);

/// How long a call on a phone may take to start: the phone's side, the
/// user's answer to its permission question included, then the peer. omp
/// waits 15 seconds for its `live-offer` and closes nothing after that: a
/// microphone opened later would stay open.
const PHONE_START: Duration = Duration::from_secs(10);

/// How long a running call on a phone goes on without its microphone. That
/// one reports its level 20 times a second while it captures, also when muted
/// or silenced by Android. omp-voice reopens a lost one five times in a row
/// at most and tells nobody when it gives up, 14.5 seconds after the loss: 2
/// for each of the six streams to count as stalled, and 2.5 of waits in
/// between. The rest is margin for opens that take their time.
const UNHEARD: Duration = Duration::from_secs(20);

/// How long a call waits for its `live-answer` after its offer. An offer that
/// came too late, say because a desktop's user took their time to allow the
/// microphone, gets none, nor a `live-close`: omp gave the call up, and its
/// microphone would stay open. omp answers once its live server took the offer
/// and the call's control socket is open, for which it tries five times, 15
/// seconds each, with 3 of waits in between. The rest is margin for the server,
/// which omp sets no limit.
const UNANSWERED: Duration = Duration::from_secs(90);

/// Why a second `live-offer` of a call failed.
const OFFERED: &str = "the call is already offered";

/// Why a query of a call this window does not host failed.
const NO_CALL: &str = "no such call";

/// Why a `live-offer` to a phone hosting another call failed.
const BUSY: &str = "Another call is using the microphone.";

/// Why a `live-offer` failed whose phone was not ready in time.
const NOT_READY: &str =
	"The microphone was not ready in time. Allow it on the device, then start the call again.";

/// Why a call on a phone ended that heard nothing of its microphone for
/// [`UNHEARD`]; it goes into a sentence of the program's, which has a full
/// stop of its own.
const NO_MICROPHONE: &str = "the device's microphone stopped; start the call again";

/// Why a call ended, on a phone or a desktop, that got no `live-answer` for
/// [`UNANSWERED`]; it goes into the same sentence.
const NOT_ANSWERED: &str = "the call was not answered in time; start the call again";

/// Why a `live-offer` failed whose call was closed before it started.
const ENDED: &str = "the call ended";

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
		// A phone routes both ends together, even if settings were copied from
		// a desktop.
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

/// The calls this window hosts.
#[derive(Default)]
struct Calls {
	/// Those that start or run.
	open:    HashMap<Key, Arc<Hosted>>,
	/// Those that ended ([`take`]) until they closed ([`close`]): another
	/// `live-close` waits for that too, and a phone is still busy.
	closing: HashMap<Key, Arc<Hosted>>,
}

/// The calls, shared with their peers' callbacks.
type Shared = Mutex<Calls>;

/// What the phone's side of a call says: that it runs, then why it does not
/// or no longer does.
pub type PhoneNews = Result<(), &'static str>;

/// A peer's start: its SDP offer, or why there is none.
type Starting = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

/// Starts a call's peer.
type StartPeer = dyn Fn(Arc<LivePeerCore>) -> Starting + Send + Sync;

/// The phone's side of calls ([`LiveAudio::on_phone`]).
struct Phone {
	/// Starts a call's, which goes on until what it returns is dropped.
	start:  Box<dyn Fn(flume::Sender<PhoneNews>) -> Box<dyn Send> + Send + Sync>,
	/// [`PHONE_START`], but for tests.
	within: Duration,
}

/// The live audio calls this window hosts.
#[derive(Clone)]
pub struct LiveAudio {
	/// The calls.
	calls:      Arc<Shared>,
	/// Opens a call's devices; the tests' opens none.
	start_peer: Arc<StartPeer>,
	/// `None` on a desktop, whose calls need nothing but their devices.
	phone:      Option<Arc<Phone>>,
	/// [`UNHEARD`], but for tests; a desktop's calls have no such limit.
	unheard:    Duration,
	/// [`UNANSWERED`], but for tests.
	unanswered: Duration,
}

impl Default for LiveAudio {
	#[cfg(target_os = "android")]
	fn default() -> Self {
		use stencil_platform::android::voice::{Call, PCM_FLOAT};

		/// What omp-voice records in, at [`PROCESSING_SAMPLE_RATE`]: its
		/// `crates/voice/src/device/android.rs` asks `AAudio` for that, and
		/// exports no name for it. Other apps' calls mostly take 16 bits, as
		/// WebRTC does.
		const ENCODING: i32 = PCM_FLOAT;

		Self::on_phone(|news| Box::new(Call::start(news, PROCESSING_SAMPLE_RATE, ENCODING)))
	}

	#[cfg(not(target_os = "android"))]
	fn default() -> Self {
		Self::new(None)
	}
}

/// One hosted call's media. The peer comes first: a call dropped with its
/// window, not closed, closes its devices before it lets go of the phone too.
struct Hosted {
	/// The WebRTC peer: the microphone and speaker are its own.
	peer:   Arc<LivePeerCore>,
	/// The levels the program hears next.
	levels: Arc<Levels>,
	/// The phone's side, once started; locked while the call starts.
	phone:  tokio::sync::Mutex<Option<Box<dyn Send>>>,
	/// Told when the call closes, for a start under way on a phone.
	closed: tokio::sync::Notify,
}

/// A call's levels between two reports: `f32` bits.
struct Levels {
	/// The microphone's latest RMS (after its processing).
	input:    AtomicU32,
	/// The speaker's latest RMS.
	output:   AtomicU32,
	/// When the call began to start.
	began:    Instant,
	/// When the microphone last reported, in milliseconds after `began`: its
	/// worker says so itself and waits for nobody.
	captured: AtomicU64,
	/// The program's `live-answer` came. Set with the calls locked, and only
	/// while this one is open: [`UNANSWERED`] does not end it any more.
	answered: AtomicBool,
	/// The call stopped: no more reports.
	stopped:  AtomicBool,
}

impl Levels {
	/// Those of a call that begins to start.
	fn new() -> Self {
		Self {
			input:    AtomicU32::new(0),
			output:   AtomicU32::new(0),
			began:    Instant::now(),
			captured: AtomicU64::new(0),
			answered: AtomicBool::new(false),
			stopped:  AtomicBool::new(false),
		}
	}

	/// The peer's latest report, which came at `at`.
	#[expect(clippy::cast_possible_truncation, reason = "levels in [0, 1], a call's milliseconds")]
	fn heard(&self, input: f64, output: f64, at: Instant) {
		self
			.input
			.store((input as f32).to_bits(), Ordering::Relaxed);
		self
			.output
			.store((output as f32).to_bits(), Ordering::Relaxed);
		let captured = (at - self.began).as_millis() as u64;
		self.captured.store(captured, Ordering::Relaxed);
	}

	/// Why the call, offered at `offered`, is over at `now`, if it is: on a
	/// phone its microphone reported nothing for `unheard`, since the offer if
	/// it has not yet (a desktop's, `None`, may deliver nothing for a while), or
	/// no `live-answer` came for `unanswered`.
	fn over(
		&self,
		offered: Instant,
		now: Instant,
		unheard: Option<Duration>,
		unanswered: Duration,
	) -> Option<&'static str> {
		let captured = self.began + Duration::from_millis(self.captured.load(Ordering::Relaxed));
		let unheard_for = now.saturating_duration_since(captured.max(offered));
		if unheard.is_some_and(|most| unheard_for >= most) {
			Some(NO_MICROPHONE)
		} else if now - offered >= unanswered && !self.answered.load(Ordering::Relaxed) {
			Some(NOT_ANSWERED)
		} else {
			None
		}
	}

	/// The levels to report now.
	fn take(&self) -> (f32, f32) {
		let input = f32::from_bits(self.input.load(Ordering::Relaxed));
		let output = f32::from_bits(self.output.load(Ordering::Relaxed));
		(input, output)
	}
}

impl Hosted {
	/// Opens the microphone and speaker with `start_peer`, on a `phone` once
	/// its side of the call runs (which says so to `news`, read from `heard`):
	/// the peer's SDP offer. On a phone the call's close, the end of the phone's
	/// side and [`Phone::within`] each end a start under way.
	async fn start(
		&self,
		start_peer: &StartPeer,
		phone: Option<&Phone>,
		news: flume::Sender<PhoneNews>,
		heard: &flume::Receiver<PhoneNews>,
	) -> Result<String, String> {
		let mut held = self.phone.lock().await;
		let Some(phone) = phone else {
			return start_peer(Arc::clone(&self.peer)).await;
		};
		let late = Instant::now() + phone.within;
		let given_up = async {
			tokio::select! {
				biased;
				() = self.closed.notified() => ENDED,
				() = tokio::time::sleep_until(late) => NOT_READY,
			}
		};
		tokio::pin!(given_up);
		let ready = async {
			*held = Some((phone.start)(news));
			heard.recv_async().await.unwrap_or(Err(ENDED))
		};
		tokio::select! {
			biased;
			why = &mut given_up => Err(why),
			ready = ready => ready,
		}?;
		let mut starting = start_peer(Arc::clone(&self.peer));
		let why = tokio::select! {
			biased;
			why = &mut given_up => why,
			Ok(Err(why)) = heard.recv_async() => why,
			started = &mut starting => return match started {
				// Opening the speaker blocks this thread, and its timers.
				Ok(_) if Instant::now() >= late => Err(NOT_READY.to_owned()),
				started => started,
			},
		};
		// The closed peer gives up at once. Dropped instead, its start could
		// leave a device open.
		self.peer.close().await;
		let _ = starting.await;
		Err(why.to_owned())
	}

	/// Closes the peer, its microphone and speaker, then lets go of the
	/// phone. A start under way gives up first. Each of several at a time
	/// returns once all that is done.
	async fn close(&self) {
		self.closed.notify_one();
		self.peer.close().await;
		let mut phone = self.phone.lock().await;
		if let Some(side) = phone.take() {
			// The closed peer does not wait for a microphone the system is still
			// opening: omp-voice closes that one once it opened. Its opens take
			// turns on one thread, so this one, which opens nothing, ends after
			// it. However long that takes, the phone must go on saying that its
			// microphone may be open.
			let last = open_capture(PROCESSING_SAMPLE_RATE, CaptureOptions::default(), || {
				None::<(fn(&[f32]), ())>
			});
			let _ = last.await;
			// Letting go waits for the system: not on the thread every call runs
			// on. A pool that refuses the work drops it, and the side with it.
			let _ = stencil_os::unblock(Qos::Interactive, move || drop(side)).await;
		}
	}
}

impl LiveAudio {
	/// Calls on `phone`, or with `None` on a desktop.
	fn new(phone: Option<Phone>) -> Self {
		Self {
			calls:      Arc::default(),
			start_peer: Arc::new(|peer| Box::pin(async move { Box::pin(peer.create_offer()).await })),
			phone:      phone.map(Arc::new),
			unheard:    UNHEARD,
			unanswered: UNANSWERED,
		}
	}

	/// Calls on a phone, one at a time: each opens its microphone only once
	/// what `start` started for it says it runs, and drops that when it
	/// ended, its devices closed.
	#[must_use]
	pub fn on_phone(
		start: impl Fn(flume::Sender<PhoneNews>) -> Box<dyn Send> + Send + Sync + 'static,
	) -> Self {
		Self::new(Some(Phone { start: Box::new(start), within: PHONE_START }))
	}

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
				let hosted = self.calls.lock().open.get(&key).map(|hosted| {
					hosted.levels.answered.store(true, Ordering::Relaxed);
					Arc::clone(hosted)
				});
				let Some(hosted) = hosted else {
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
				let muting = match self.calls.lock().open.get(&key) {
					Some(hosted) => {
						hosted.peer.set_muted(muted);
						Ok(None)
					},
					None => Err(NO_CALL.to_owned()),
				};
				answer(client, key, LiveOp::Mute, muting);
			},
			LiveAsk::Close => {
				let hosted =
					take(&self.calls, &key).or_else(|| self.calls.lock().closing.get(&key).cloned());
				let Some(hosted) = hosted else {
					answer(client, key, LiveOp::Close, Ok(None));
					return;
				};
				let calls = Arc::downgrade(&self.calls);
				let client = client.clone();
				stencil_os::io(Qos::Interactive).spawn(async move {
					close(&calls, &hosted).await;
					answer(&client, key, LiveOp::Close, Ok(None));
				});
			},
		}
	}

	/// Starts call `key`'s peer, which opens the microphone and speaker,
	/// and answers with its SDP offer.
	fn offer(&self, key: Key, client: &Client, media: &Media) {
		let refused = {
			let calls = self.calls.lock();
			if calls.open.contains_key(&key) {
				Some(OFFERED)
			} else {
				let busy = !(calls.open.is_empty() && calls.closing.is_empty());
				(self.phone.is_some() && busy).then_some(BUSY)
			}
		};
		if let Some(error) = refused {
			answer(client, key, LiveOp::Offer, Err(error.to_owned()));
			return;
		}
		let levels = Arc::new(Levels::new());
		let peer = Arc::new(LivePeerCore::new(
			callbacks(Arc::downgrade(&self.calls), key.clone(), client, &levels),
			media.options(),
		));
		let hosted = Arc::new(Hosted {
			peer,
			levels,
			phone: tokio::sync::Mutex::default(),
			closed: tokio::sync::Notify::new(),
		});
		self
			.calls
			.lock()
			.open
			.insert(key.clone(), Arc::clone(&hosted));
		let calls = Arc::downgrade(&self.calls);
		let client = client.clone();
		let start_peer = Arc::clone(&self.start_peer);
		let phone = self.phone.clone();
		let unheard = phone.is_some().then_some(self.unheard);
		let unanswered = self.unanswered;
		stencil_os::io(Qos::Interactive).spawn(async move {
			let (news, heard) = flume::unbounded();
			let started = hosted
				.start(&*start_peer, phone.as_deref(), news, &heard)
				.await;
			// The call may have been closed, or its window, as it started.
			let ours = calls.upgrade().is_some_and(|calls| {
				let calls = calls.lock();
				calls
					.open
					.get(&key)
					.is_some_and(|call| Arc::ptr_eq(call, &hosted))
			});
			let sdp = match started {
				Ok(sdp) if ours => sdp,
				started => {
					if ours && let Some(calls) = calls.upgrade() {
						take(&calls, &key);
					}
					close(&calls, &hosted).await;
					let error = started.err().unwrap_or_else(|| ENDED.to_owned());
					answer(&client, key, LiveOp::Offer, Err(error));
					return;
				},
			};
			report_levels(&calls, &client, &key, &hosted.levels, unheard, unanswered);
			drop(hosted);
			answer(&client, key.clone(), LiveOp::Offer, Ok(Some(sdp)));
			// The phone's side can end first, the app swiped out of Recents;
			// without one, or once the call ended, there is nothing to hear.
			if let Ok(Err(error)) = heard.recv_async().await {
				fail(&calls, &key, &client, error.to_owned());
			}
		});
	}

	/// Host `host`'s connection is now `conn` (`None`: it is gone): the
	/// calls of any other end with it, as its daemon ended them.
	pub fn reconnected(&self, host: HostId, conn: Option<u64>) {
		let ended: Vec<Key> = self
			.calls
			.lock()
			.open
			.keys()
			.filter(|key| key.0 == host && Some(key.1) != conn)
			.cloned()
			.collect();
		for key in ended {
			if let Some(hosted) = take(&self.calls, &key) {
				let calls = Arc::downgrade(&self.calls);
				stencil_os::io(Qos::Interactive).spawn(async move { close(&calls, &hosted).await });
			}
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
		levels:  Box::new(move |input, output| heard.heard(input, output, Instant::now())),
		failure: Box::new(move |error| fail(&calls, &key, &client, error)),
	}
}

/// Ends call `key`, which failed with `error`, and tells its program once it
/// closed. One that ended before is not told of here: its program closed it,
/// or its connection is gone.
fn fail(calls: &Weak<Shared>, key: &Key, client: &Client, error: String) {
	fail_if(calls, key, client, error, |_| true);
}

/// [`fail`]s call `key` if `over` says so ([`take_if`]).
fn fail_if(
	calls: &Weak<Shared>,
	key: &Key,
	client: &Client,
	error: String,
	over: impl FnOnce(&Levels) -> bool,
) {
	let Some(hosted) = calls.upgrade().and_then(|calls| take_if(&calls, key, over)) else {
		return;
	};
	let (calls, client) = (Weak::clone(calls), client.clone());
	let (_, _, pane, call) = key.clone();
	stencil_os::io(Qos::Interactive).spawn(async move {
		close(&calls, &hosted).await;
		client.tell_live(pane, call, LiveEvent::Ended { error: Some(error) });
	});
}

/// Ends call `key`, if it is open: its levels stop, and it is closing until
/// [`close`] closed it.
fn take(calls: &Shared, key: &Key) -> Option<Arc<Hosted>> {
	take_if(calls, key, |_| true)
}

/// [`take`]s call `key` if `over` says so. The calls are locked from then on:
/// no `live-answer` comes in between.
fn take_if(calls: &Shared, key: &Key, over: impl FnOnce(&Levels) -> bool) -> Option<Arc<Hosted>> {
	let mut calls = calls.lock();
	calls.open.get(key).filter(|call| over(&call.levels))?;
	let hosted = calls.open.remove(key)?;
	hosted.levels.stopped.store(true, Ordering::Relaxed);
	calls.closing.insert(key.clone(), Arc::clone(&hosted));
	Some(hosted)
}

/// Closes `hosted`, which ended ([`take`]): once this returns, the phone can
/// host another call.
async fn close(calls: &Weak<Shared>, hosted: &Arc<Hosted>) {
	hosted.close().await;
	if let Some(calls) = calls.upgrade() {
		calls
			.lock()
			.closing
			.retain(|_, call| !Arc::ptr_eq(call, hosted));
	}
}

/// Sends call `key`'s levels every [`LEVELS_EVERY`] while they change,
/// until it stops. The call, just offered, fails once it is over
/// ([`Levels::over`]): without a `live-answer` for `unanswered`, and on a
/// phone without its microphone for `unheard`.
fn report_levels(
	calls: &Weak<Shared>,
	client: &Client,
	key: &Key,
	levels: &Arc<Levels>,
	unheard: Option<Duration>,
	unanswered: Duration,
) {
	let (calls, client, key) = (Weak::clone(calls), client.clone(), key.clone());
	let levels = Arc::clone(levels);
	let offered = Instant::now();
	stencil_os::io(Qos::Interactive).spawn(async move {
		let (_, _, pane, call) = &key;
		let mut tick = tokio::time::interval(LEVELS_EVERY);
		tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		let mut last = (0.0, 0.0);
		loop {
			tick.tick().await;
			if levels.stopped.load(Ordering::Relaxed) {
				return;
			}
			// This thread can be held up: the time that passed counts, whatever
			// ticks it missed, and so does what came in that time.
			let now = Instant::now();
			let over = |levels: &Levels| levels.over(offered, now, unheard, unanswered);
			if let Some(why) = over(&levels) {
				fail_if(&calls, &key, &client, why.to_owned(), |levels| over(levels).is_some());
				// An answer that came just now kept the call.
				if over(&levels).is_some() {
					return;
				}
			}
			let (input, output) = levels.take();
			if (input, output) != last {
				last = (input, output);
				client.tell_live(*pane, call.clone(), LiveEvent::Levels { input, output });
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
