//! Streaming PCM playback and system-sound capture.
//!
//! Output uses `AudioQueue` on macOS and iOS, `waveOut` on Windows,
//! `PulseAudio` on Linux (including `PipeWire`'s `PulseAudio` service), and
//! `AAudio` on Android. [`LiveOutput`] uses Web Audio in the browser. The
//! silent sink backs headless playback, the browser's synchronous
//! [`open_sink`], and unavailable devices. [`SystemCapture`] uses
//! `ScreenCaptureKit` on macOS, `WASAPI` loopback on Windows, and a
//! `PulseAudio` monitor on Linux.

#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(target_arch = "wasm32")]
use web_time::Instant;

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
mod capture;
#[cfg(linux_desktop)]
mod linux;
mod live;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_os = "windows")]
mod win;

pub use capture::{Captured, SystemCapture};
pub use live::{Fill, LiveOutput};

/// Why audio I/O failed; the message may be shown to the user.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
	/// The platform, OS version or machine does not support the operation.
	#[error("{0}")]
	Unsupported(String),
	/// There is no device to play to or record from.
	#[error("{0}")]
	NoDevice(String),
	/// The user's privacy settings refuse the operation.
	#[error("{0}")]
	Permission(String),
	/// The backend otherwise failed.
	#[error("{0}")]
	Failed(String),
}

/// Streaming PCM output consuming interleaved `f32` samples in `[-1.0, 1.0]`.
pub trait AudioSink: Send {
	/// Output sample rate in Hz.
	fn sample_rate(&self) -> u32;

	/// Number of interleaved output channels.
	fn channels(&self) -> u16;

	/// Writes interleaved PCM, blocking when the device's buffer is full.
	///
	/// # Errors
	/// The output device could not accept the samples.
	fn write_f32(&mut self, interleaved: &[f32]) -> Result<(), AudioError>;

	/// Sets the output gain in `0.0..=1.0`.
	fn set_volume(&mut self, volume: f32);

	/// Pauses output immediately.
	fn pause(&mut self);

	/// Resumes output after [`Self::pause`].
	fn resume(&mut self);

	/// Discards queued audio and resets [`Self::played_frames`] to zero.
	fn flush(&mut self);

	/// Returns the number of frames rendered since open or the last
	/// [`Self::flush`].
	fn played_frames(&self) -> u64;
}

/// Opens the platform's streaming sink, or a deterministic silent sink when
/// `silent` is set, on the web, or when the output device cannot open.
pub fn open_sink(sample_rate: u32, channels: u16, silent: bool) -> Box<dyn AudioSink> {
	let sample_rate = sample_rate.max(1);
	let channels = channels.max(1);
	if silent {
		return Box::new(SilentSink::new(sample_rate, channels));
	}

	#[cfg(any(
		target_os = "android",
		target_os = "ios",
		linux_desktop,
		target_os = "macos",
		target_os = "windows",
	))]
	{
		#[cfg(any(target_os = "macos", target_os = "ios"))]
		let sink = apple::CoreAudioSink::try_open(sample_rate, channels);
		#[cfg(target_os = "windows")]
		let sink = win::WaveOutSink::try_open(sample_rate, channels);
		#[cfg(linux_desktop)]
		let sink = linux::PulseSink::try_open(sample_rate, channels);
		#[cfg(target_os = "android")]
		let sink = android::AAudioSink::try_open(sample_rate, channels);
		match sink {
			Ok(sink) => return Box::new(sink),
			Err(err) => tracing::warn!(%err, "audio output unavailable; falling back to silent sink"),
		}
	}

	Box::new(SilentSink::new(sample_rate, channels))
}

/// Advances a monotonic playback clock against the frames written to it.
struct SilentSink {
	sample_rate:    u32,
	channels:       u16,
	base_frames:    u64,
	written_frames: u64,
	run_started:    Option<Instant>,
}

impl SilentSink {
	const fn new(sample_rate: u32, channels: u16) -> Self {
		Self { sample_rate, channels, base_frames: 0, written_frames: 0, run_started: None }
	}
}

impl AudioSink for SilentSink {
	fn sample_rate(&self) -> u32 {
		self.sample_rate
	}

	fn channels(&self) -> u16 {
		self.channels
	}

	fn write_f32(&mut self, interleaved: &[f32]) -> Result<(), AudioError> {
		let frames = (interleaved.len() / usize::from(self.channels)) as u64;
		if frames == 0 || self.run_started.is_none() {
			return Ok(());
		}
		self.written_frames = self.written_frames.saturating_add(frames);

		// Simulate a 40 ms queue. The browser thread cannot sleep; use
		// LiveOutput for paced playback there.
		#[cfg(not(target_arch = "wasm32"))]
		{
			let lead_frames = u64::from(self.sample_rate / 25).max(1);
			let excess = self
				.written_frames
				.saturating_sub(self.played_frames().saturating_add(lead_frames));
			if excess > 0 {
				let wait_secs = excess as f64 / f64::from(self.sample_rate);
				std::thread::sleep(Duration::from_secs_f64(wait_secs.min(0.015)));
			}
		}
		Ok(())
	}

	fn set_volume(&mut self, _volume: f32) {}

	fn pause(&mut self) {
		self.base_frames = self.played_frames();
		self.run_started = None;
	}

	fn resume(&mut self) {
		if self.run_started.is_none() {
			self.run_started = Some(Instant::now());
		}
	}

	fn flush(&mut self) {
		self.base_frames = 0;
		self.written_frames = 0;
		if self.run_started.is_some() {
			self.run_started = Some(Instant::now());
		}
	}

	fn played_frames(&self) -> u64 {
		let elapsed = self.run_started.map_or(0, |started| {
			(started.elapsed().as_secs_f64() * f64::from(self.sample_rate)) as u64
		});
		self
			.base_frames
			.saturating_add(elapsed)
			.min(self.written_frames)
	}
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
	use std::time::{Duration, Instant};

	use super::open_sink;

	#[test]
	fn silent_sink_plays_only_queued_frames_and_flush_resets_position() {
		let mut sink = open_sink(48_000, 2, true);
		sink.resume();
		sink.write_f32(&[0.0; 96]).unwrap();
		let deadline = Instant::now() + Duration::from_secs(1);
		while sink.played_frames() < 48 && Instant::now() < deadline {
			std::thread::sleep(Duration::from_millis(1));
		}
		assert_eq!(sink.played_frames(), 48);

		sink.pause();
		sink.write_f32(&[0.0; 96]).unwrap();
		assert_eq!(sink.played_frames(), 48);
		sink.flush();
		assert_eq!(sink.played_frames(), 0);
	}
}
