//! The window's own microphone and speaker for a hosted Carly's realtime
//! voice.
//!
//! A hosted Carly has no microphone where she runs, so the window opens its
//! own WebRTC peer (omp-voice's [`LivePeerCore`], as [`crate::live_audio`]
//! does for a pane's program) with the devices of Settings › Agents › Live
//! voice. The peer's SDP offer goes to her host
//! ([`Brain::voice_connect`](super::brain::Brain::voice_connect)), whose omp
//! answers it ([`Voice::Answer`](tern_carly::Voice::Answer)); the audio then
//! runs between this window and the voice service, never through the daemon.
//!
//! The peer runs on the interactive I/O runtime ([`stencil_os::io`]); what it
//! reports waits for the window's [`HostedVoice::poll`], numbered by call, so
//! nothing a stopped call still says reaches the next one.

use std::sync::{
	Arc,
	atomic::{AtomicBool, AtomicU32, Ordering},
};

use omp_voice::live::{LiveCallbacks, LivePeerCore};
use stencil_thread::{Qos, Wake};

use crate::live_audio::Media;

/// What a call's peer reports, each with the call's generation.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PeerEvent {
	/// The peer's SDP offer, or why it has none (no microphone, say).
	OfferReady(u64, Result<String, String>),
	/// The host's SDP answer could not be applied.
	AnswerFailed(u64, String),
	/// The running call's connection failed.
	PeerFailed(u64, String),
}

impl PeerEvent {
	/// The call it is about.
	const fn generation(&self) -> u64 {
		match self {
			Self::OfferReady(generation, _)
			| Self::AnswerFailed(generation, _)
			| Self::PeerFailed(generation, _) => *generation,
		}
	}
}

/// The loudness steps between silence and full scale: finer ones don't show
/// on the orb.
const LEVEL_STEPS: f32 = 128.0;

/// A call's loudness, for the window to show once it changed.
#[derive(Default)]
struct Level {
	/// The latest, in [`LEVEL_STEPS`] of the RMS's square root (as the orb
	/// spreads it).
	steps:   AtomicU32,
	/// The window has not shown it yet.
	changed: AtomicBool,
	/// The call stopped: no more reports.
	stopped: AtomicBool,
}

impl Level {
	/// The peer's latest microphone and speaker RMS (0–1): whether the window
	/// must be woken for it.
	#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a level in [0, 1]")]
	fn heard(&self, input: f64, output: f64) -> bool {
		let loudness = (input.max(output) as f32).clamp(0.0, 1.0).sqrt();
		let steps = (loudness * LEVEL_STEPS).round() as u32;
		self.steps.swap(steps, Ordering::Relaxed) != steps
			&& !self.stopped.load(Ordering::Relaxed)
			&& !self.changed.swap(true, Ordering::AcqRel)
	}

	/// The loudness (RMS, 0–1) since the last look, if it changed.
	#[expect(clippy::cast_precision_loss, reason = "at most LEVEL_STEPS")]
	fn take(&self) -> Option<f32> {
		self.changed.swap(false, Ordering::AcqRel).then(|| {
			let loudness = self.steps.load(Ordering::Relaxed) as f32 / LEVEL_STEPS;
			loudness * loudness
		})
	}
}

/// The call under way.
struct ActiveCall {
	/// Which call it is: its events carry it.
	generation: u64,
	/// The voice asked for (empty: the host's setting).
	voice:      String,
	/// The WebRTC peer: the microphone and speaker are its own.
	peer:       Arc<LivePeerCore>,
	/// How loud it is.
	level:      Arc<Level>,
}

/// The realtime voice this window hosts the media of, one call at a time.
/// Dropping it closes the microphone.
pub(super) struct HostedVoice {
	/// The last call's generation; every start and stop moves it on.
	generation: u64,
	/// The call under way.
	call:       Option<ActiveCall>,
	/// Where peers report.
	tx:         flume::Sender<PeerEvent>,
	/// What they reported.
	rx:         flume::Receiver<PeerEvent>,
}

impl Default for HostedVoice {
	fn default() -> Self {
		let (tx, rx) = flume::unbounded();
		Self { generation: 0, call: None, tx, rx }
	}
}

impl Drop for HostedVoice {
	fn drop(&mut self) {
		self.stop();
	}
}

impl HostedVoice {
	/// Starts a call as `voice` on `media`'s devices, stopping the one before:
	/// the peer opens them, then its [`PeerEvent::OfferReady`] wakes `wake`.
	pub(super) fn start(&mut self, media: &Media, voice: String, wake: Wake) {
		let (generation, peer) = self.open(media, voice, &wake);
		let tx = self.tx.clone();
		stencil_os::io(Qos::Interactive).spawn(async move {
			let offer = Box::pin(peer.create_offer()).await;
			let _ = tx.send(PeerEvent::OfferReady(generation, offer));
			wake.wake();
		});
	}

	/// Makes a new call the one under way, its peer idle; its generation and
	/// peer.
	fn open(&mut self, media: &Media, voice: String, wake: &Wake) -> (u64, Arc<LivePeerCore>) {
		self.stop();
		let generation = self.generation;
		let level = Arc::new(Level::default());
		let peer = Arc::new(LivePeerCore::new(
			callbacks(generation, &level, self.tx.clone(), wake.clone()),
			media.options(),
		));
		self.call = Some(ActiveCall { generation, voice, peer: Arc::clone(&peer), level });
		(generation, peer)
	}

	/// Applies the host's SDP answer to the call under way, which connects
	/// it; a failure wakes `wake` with [`PeerEvent::AnswerFailed`].
	pub(super) fn accept_answer(&self, sdp: String, wake: Wake) {
		let Some(call) = &self.call else {
			return;
		};
		let (generation, peer, tx) = (call.generation, Arc::clone(&call.peer), self.tx.clone());
		stencil_os::io(Qos::Interactive).spawn(async move {
			if let Err(why) = peer.accept_answer(sdp).await {
				let _ = tx.send(PeerEvent::AnswerFailed(generation, why));
				wake.wake();
			}
		});
	}

	/// Ends the call under way, if any, closing its microphone and speaker;
	/// what its peer still reports is dropped.
	pub(super) fn stop(&mut self) {
		self.generation += 1;
		if let Some(call) = self.call.take() {
			call.level.stopped.store(true, Ordering::Relaxed);
			stencil_os::io(Qos::Interactive).spawn(async move { call.peer.close().await });
		}
	}

	/// What the call under way reported since the last look, oldest first.
	pub(super) fn poll(&self) -> Vec<PeerEvent> {
		let current = self.call.as_ref().map(|call| call.generation);
		self
			.rx
			.try_iter()
			.filter(|event| Some(event.generation()) == current)
			.collect()
	}

	/// The louder of microphone and speaker (RMS, 0–1), once it changed.
	pub(super) fn changed_level(&self) -> Option<f32> {
		self.call.as_ref()?.level.take()
	}

	/// The voice the call under way asked for (empty: the host's setting).
	pub(super) fn voice(&self) -> &str {
		self.call.as_ref().map_or("", |call| &call.voice)
	}

	/// Whether a call is under way (its microphone open or opening).
	pub(super) const fn is_active(&self) -> bool {
		self.call.is_some()
	}
}

/// What call `generation`'s peer calls: its loudness goes to `level`, a
/// failure to `tx`, both waking `wake`. Its data channel is omp's to read.
fn callbacks(
	generation: u64,
	level: &Arc<Level>,
	tx: flume::Sender<PeerEvent>,
	wake: Wake,
) -> LiveCallbacks {
	let heard = Arc::clone(level);
	let call = Arc::clone(level);
	let louder = wake.clone();
	LiveCallbacks {
		event:   Box::new(|_| {}),
		levels:  Box::new(move |input, output| {
			if heard.heard(input, output) {
				louder.wake();
			}
		}),
		failure: Box::new(move |why| {
			if call.stopped.load(Ordering::Relaxed) {
				return;
			}
			let _ = tx.send(PeerEvent::PeerFailed(generation, why));
			wake.wake();
		}),
	}
}

#[cfg(test)]
mod tests {
	use omp_voice::live::AudioProcessing;

	use super::*;

	/// The system's devices.
	fn media() -> Media {
		Media { input: None, output: None, processing: AudioProcessing::default() }
	}

	#[test]
	fn a_stopped_calls_late_news_never_reaches_the_next_call() {
		let mut voice = HostedVoice::default();
		let (first, _) = voice.open(&media(), String::from("marin"), &Wake::Noop);
		let late = || PeerEvent::OfferReady(first, Ok(String::from("late offer")));
		voice.tx.send(late()).unwrap();
		voice.stop();
		assert!(!voice.is_active());
		assert_eq!(voice.poll(), []);

		let (second, _) = voice.open(&media(), String::new(), &Wake::Noop);
		voice.tx.send(late()).unwrap();
		voice
			.tx
			.send(PeerEvent::PeerFailed(first, String::from("late failure")))
			.unwrap();
		let offer = || PeerEvent::OfferReady(second, Ok(String::from("offer")));
		voice.tx.send(offer()).unwrap();
		assert_eq!(voice.poll(), [offer()]);
	}

	#[test]
	fn an_answer_the_peer_refuses_is_reported_for_its_call() {
		let (tx, woken) = flume::unbounded();
		let mut voice = HostedVoice::default();
		let (call, _) = voice.open(&media(), String::new(), &Wake::Noop);
		// The peer never started, so it takes no answer.
		voice.accept_answer(String::from("v=0"), Wake::Channel(tx));
		woken
			.recv_timeout(std::time::Duration::from_secs(10))
			.expect("the failure wakes the window");
		assert!(matches!(voice.poll()[..], [PeerEvent::AnswerFailed(failed, _)] if failed == call));
	}

	#[test]
	fn the_louder_side_wakes_the_window_once_per_change() {
		let mut voice = HostedVoice::default();
		voice.open(&media(), String::new(), &Wake::Noop);
		let level = Arc::clone(&voice.call.as_ref().expect("a call").level);
		// Silence, as while the microphone's permission is asked for.
		assert!(!level.heard(0.0, 0.0));
		assert_eq!(voice.changed_level(), None);
		assert!(level.heard(0.25, 0.0625));
		// Not shown yet: one wake carries the latest.
		assert!(!level.heard(0.25, 0.5625));
		assert_eq!(voice.changed_level(), Some(0.5625));
		assert!(!level.heard(0.5625, 0.0));
		assert_eq!(voice.changed_level(), None);
		voice.stop();
		assert!(!level.heard(0.25, 0.25));
		assert_eq!(voice.changed_level(), None);
	}
}
