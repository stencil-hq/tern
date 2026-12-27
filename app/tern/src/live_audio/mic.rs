//! Microphone-only recording for a remote pane. The same device backend as
//! live calls resamples to speech rate. Opening can wait on OS permission;
//! neither that nor processing or transport runs on the UI or audio thread.

use std::{sync::atomic::AtomicU64, time::Instant};

use bytes::Bytes;
use omp_voice::{
	audio::{CaptureOptions, CaptureStream},
	dump::{SampleTap, SampleWait, sample_channel},
};
use sonora::config::{
	AdaptiveDigital, GainController2, HighPassFilter, NoiseSuppression, NoiseSuppressionLevel,
};
use stencil_term::MIC_RATE;

use super::*;
use crate::daemon::wire::{MicAsk, MicEvent, MicOp, Request};

/// One 10 ms processing frame. Five frames fit comfortably in an APC.
const FRAME: usize = MIC_RATE as usize / 100;
const PACKET: usize = FRAME * 5;
const POLL: Duration = Duration::from_millis(20);
const STALL: Duration = Duration::from_secs(5);

/// A window records only one utterance at a time. A worker holds a weak
/// reference so closing the window releases a recording even during open.
#[derive(Clone, Default)]
pub(super) struct Streams(Arc<Mutex<Option<Recording>>>);

struct Recording {
	key:    Key,
	client: Client,
	stop:   Arc<AtomicBool>,
	/// Its microphone opened: stopped, it still sends its last samples.
	opened: bool,
}

impl Recording {
	/// Whether it was stopped before its microphone opened: nothing of it is
	/// left to send, though its worker may wait on the device for long.
	fn canceled(&self) -> bool {
		self.stop.load(Ordering::Acquire) && !self.opened
	}
}

/// However a recording ends, the next press is a new one's: its worker may
/// still wait on the device long after it was revoked.
impl Drop for Recording {
	fn drop(&mut self) {
		self.client.unbind_mic(&self.stop);
	}
}

impl Streams {
	pub(super) fn reconnected(&self, host: HostId, conn: Option<u64>) {
		let mut current = self.0.lock();
		if current
			.as_ref()
			.is_some_and(|r| r.key.0 == host && Some(r.key.1) != conn)
		{
			*current = None;
		}
	}
}

/// Keep all replies, including the final flush, on the originating link.
struct Route {
	client: Client,
	conn:   (u64, u64),
	pane:   u64,
	stream: String,
}

impl Route {
	fn answer(&self, op: MicOp, error: Option<String>) {
		let rate = if op == MicOp::Open && error.is_none() {
			MIC_RATE
		} else {
			0
		};
		self.client.send_mic(self.conn, &Request::MicReply {
			pane: self.pane,
			stream: self.stream.clone(),
			op,
			rate,
			error,
		});
	}

	fn event(&self, event: MicEvent) {
		self.client.send_mic(self.conn, &Request::MicEvent {
			pane: self.pane,
			stream: self.stream.clone(),
			event,
		});
	}
}

impl LiveAudio {
	/// Revoking local approval stops an open recording as well.
	pub(crate) fn revoke_mic(&self) {
		self.mics.0.lock().take();
	}

	/// Host `host` left the window: its recording ends.
	pub(crate) fn end_mic(&self, host: HostId) {
		self.mics.reconnected(host, None);
	}

	/// Apply a microphone request using the viewer's settings, not the host's.
	pub(crate) fn mic(
		&self,
		host: HostId,
		client: &Client,
		ids: (u64, String, (u64, u64)),
		ask: MicAsk,
		media: &Media,
		allowed: bool,
	) {
		self.mic_with(host, client, ids, ask, media, allowed, |device, tap| {
			CaptureStream::start(MIC_RATE, CaptureOptions { device }, move |samples| tap.push(samples))
		});
	}

	/// The device is the only platform boundary. Dropping it stops capture.
	pub(crate) fn mic_with<D: 'static>(
		&self,
		host: HostId,
		client: &Client,
		(pane, stream, conn): (u64, String, (u64, u64)),
		ask: MicAsk,
		media: &Media,
		allowed: bool,
		open: impl FnOnce(Option<String>, SampleTap) -> Result<D, String> + Send + 'static,
	) {
		if !client.mic_current(conn) {
			return;
		}
		let route = Route { client: client.clone(), conn, pane, stream };
		let key = (host, conn.0, pane, route.stream.clone());
		let mut current = self.mics.0.lock();
		if ask == MicAsk::Close {
			if let Some(recording) = current.as_ref().filter(|r| r.key == key) {
				recording.stop.store(true, Ordering::Release);
			} else {
				route.answer(MicOp::Close, None);
			}
			return;
		}
		let gesture = client.take_mic_gesture(pane);
		let denied = if !allowed {
			Some("Enable Remote dictation in Settings › Agents › Chat on the viewing device.")
		} else if !gesture {
			Some("Hold a push-to-talk key or tap the dictation button in this pane.")
		} else if current.as_ref().is_some_and(|r| !r.canceled()) {
			Some("The microphone is already recording.")
		} else if ask != (MicAsk::Open { rate: MIC_RATE }) {
			Some("Unsupported microphone rate.")
		} else {
			None
		};
		if let Some(error) = denied {
			route.answer(MicOp::Open, Some(error.to_owned()));
			return;
		}
		let stop = Arc::new(AtomicBool::new(false));
		client.bind_mic(pane, &stop);
		*current =
			Some(Recording { key, client: client.clone(), stop: Arc::clone(&stop), opened: false });
		let owner = Arc::downgrade(&self.mics.0);
		let device = media.input.clone();
		let flags = media.processing;
		let stream = route.stream.clone();
		let result = stencil_thread::Builder::new("tern-mic", Qos::User).spawn(move || {
			let active = || Arc::strong_count(&stop) > 1 && route.client.mic_current(conn);
			let (tap, source) = sample_channel(Arc::new(AtomicU64::new(0)));
			let mut opened = false;
			let done = (|| {
				if !active() || stop.load(Ordering::Acquire) {
					return Ok(());
				}
				let capture = open(device, tap)?;
				// Decided under the lock a new press takes: it replaces a
				// recording canceled by now, and waits for one that opened.
				// The window is held no longer than that: a recording that
				// kept it alive would outlive it.
				let records = owner
					.upgrade()
					.is_some_and(|owner| match owner.lock().as_mut() {
						Some(own) if Arc::ptr_eq(&stop, &own.stop) && !own.canceled() => {
							own.opened = true;
							true
						},
						_ => false,
					});
				if !records {
					return Ok(());
				}
				if !active() {
					return Ok(());
				}
				let mut pipeline = Pipeline::new(flags);
				route.answer(MicOp::Open, None);
				opened = true;
				let mut heard = Instant::now();
				let send = |event| {
					if active() {
						route.event(event);
					}
				};
				while active() && !stop.load(Ordering::Acquire) {
					match source.recv_timeout(POLL, |s| pipeline.push(s, send)) {
						Ok(()) => heard = Instant::now(),
						Err(SampleWait::Timeout) if heard.elapsed() < STALL => {},
						Err(_) => return Err(String::from("The microphone stopped delivering audio.")),
					}
				}
				drop(capture);
				if active() {
					source.drain(|s| pipeline.push(s, send));
					pipeline.finish(send);
				}
				Ok(())
			})();
			if let Some(owner) = owner.upgrade() {
				let mut entry = owner.lock();
				if entry.as_ref().is_some_and(|r| Arc::ptr_eq(&stop, &r.stop)) {
					// Its stop goes too, before a new hold can arrive.
					*entry = None;
				}
			}
			if stop.load(Ordering::Acquire) {
				route.answer(MicOp::Close, None);
			} else {
				let error = done
					.err()
					.unwrap_or_else(|| "Microphone access ended.".to_owned());
				if opened {
					route.event(MicEvent::Ended { error: Some(error) });
				} else {
					route.answer(MicOp::Open, Some(error));
				}
			}
		});
		if let Err(error) = result {
			*current = None;
			Route { client: client.clone(), conn, pane, stream }
				.answer(MicOp::Open, Some(error.to_string()));
		}
	}
}

/// The live voice noise suppressor and adaptive gain at 16 kHz. There is
/// no speaker to supply a render reference for echo cancellation here.
struct Pipeline {
	engine:  Option<sonora::AudioProcessing>,
	samples: [f32; PACKET],
	used:    usize,
}

impl Pipeline {
	fn new(flags: AudioProcessing) -> Self {
		let engine = (flags.noise_suppression || flags.auto_gain).then(|| {
			let stream = sonora::StreamConfig::new(MIC_RATE, 1);
			sonora::AudioProcessing::builder()
				.config(sonora::Config {
					high_pass_filter: Some(HighPassFilter::default()),
					noise_suppression: flags.noise_suppression.then(|| NoiseSuppression {
						level: NoiseSuppressionLevel::High,
						..NoiseSuppression::default()
					}),
					gain_controller2: flags.auto_gain.then(|| GainController2 {
						adaptive_digital: Some(AdaptiveDigital::default()),
						..GainController2::default()
					}),
					..sonora::Config::default()
				})
				.capture_config(stream)
				.render_config(stream)
				.build()
		});
		Self { engine, samples: [0.; PACKET], used: 0 }
	}

	fn push(&mut self, mut samples: &[f32], send: impl Fn(MicEvent)) {
		while !samples.is_empty() {
			let n = samples.len().min(PACKET - self.used);
			self.samples[self.used..self.used + n].copy_from_slice(&samples[..n]);
			self.used += n;
			samples = &samples[n..];
			if self.used == PACKET {
				self.finish(&send);
			}
		}
	}

	/// Pad only the processor's last frame, never the transmitted audio.
	#[expect(
		clippy::cast_possible_truncation,
		clippy::cast_precision_loss,
		reason = "clamped i16 and at most 800 samples"
	)]
	fn finish(&mut self, send: impl Fn(MicEvent)) {
		if self.used == 0 {
			return;
		}
		if let Some(engine) = &mut self.engine {
			let end = self.used.next_multiple_of(FRAME);
			self.samples[self.used..end].fill(0.);
			let mut processed = [0.; FRAME];
			for frame in self.samples[..end].as_chunks_mut::<FRAME>().0 {
				if engine
					.process_capture_f32(&[frame], &mut [&mut processed])
					.is_ok()
				{
					frame.copy_from_slice(&processed);
				}
			}
		}
		let mut pcm = Vec::with_capacity(2 * self.used);
		let mut sum = 0.;
		for sample in &self.samples[..self.used] {
			let sample = sample.clamp(-1., 1.);
			sum += sample * sample;
			pcm.extend_from_slice(&((sample * 32768.).round() as i16).to_le_bytes());
		}
		let level = (sum / self.used as f32).sqrt();
		self.used = 0;
		send(MicEvent::Audio { pcm: Bytes::from(pcm), level });
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn processed_microphone_packets_have_no_padding_in_the_last_word() {
		let mut pipeline = Pipeline::new(AudioProcessing::default());
		let (tx, rx) = flume::unbounded();
		let send = |event| tx.send(event).unwrap();
		pipeline.push(&[0.25; PACKET + 7], send);
		pipeline.finish(send);
		let packets: Vec<_> = rx
			.try_iter()
			.map(|event| {
				let MicEvent::Audio { pcm, level } = event else {
					panic!("expected audio")
				};
				assert!((0.0..=1.0).contains(&level));
				pcm.len()
			})
			.collect();
		assert_eq!(packets, [1600, 14]);
	}
}
