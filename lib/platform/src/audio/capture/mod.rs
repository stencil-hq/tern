//! Records the system's playback rather than a microphone input.

use std::path::Path;

use super::AudioError;

#[cfg(linux_desktop)]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

/// What a [`SystemCapture`] hands its callback.
pub enum Captured<'a> {
	/// Recorded sound at [`SystemCapture::RATE`] Hz, with
	/// [`SystemCapture::CHANNELS`] interleaved channels and a whole number of
	/// frames.
	Samples(&'a [f32]),
	/// Recording stopped for good; nothing follows.
	Failed(AudioError),
}

#[cfg(desktop)]
type Deliver = Box<dyn FnMut(Captured<'_>) + Send>;

/// Records system sound until dropped. Supported on macOS 13+, Windows and
/// Linux with `PulseAudio` or `PipeWire`'s `PulseAudio` service.
pub struct SystemCapture {
	#[cfg(target_os = "macos")]
	_backend: mac::AudioCapture,
	#[cfg(windows)]
	_backend: win::Recording,
	#[cfg(linux_desktop)]
	_backend: linux::Monitor,
	#[cfg(not(desktop))]
	_backend: std::convert::Infallible,
}

impl SystemCapture {
	/// Number of interleaved channels (stereo).
	pub const CHANNELS: u16 = 2;
	/// Sample rate in Hz.
	pub const RATE: u32 = 48_000;

	/// Whether this machine can record what it plays.
	#[cfg_attr(
		not(any(target_os = "macos", linux_desktop)),
		expect(clippy::missing_const_for_fn, reason = "macOS and Linux probe for a capture backend")
	)]
	pub fn available() -> bool {
		#[cfg(target_os = "macos")]
		{
			mac::available()
		}
		#[cfg(windows)]
		{
			win::available()
		}
		#[cfg(linux_desktop)]
		{
			linux::available()
		}
		#[cfg(not(desktop))]
		{
			false
		}
	}

	/// Starts recording and calls `deliver` on the capture's thread. Drop the
	/// capture from outside that callback. macOS excludes apps with this
	/// process's bundle identifier.
	///
	/// On Linux, `runtime_dir` is the graphical session's `XDG_RUNTIME_DIR`
	/// (or `None` for this process's default sound server); ignored elsewhere.
	pub fn start(
		runtime_dir: Option<&Path>,
		deliver: Box<dyn FnMut(Captured<'_>) + Send>,
	) -> Result<Self, AudioError> {
		#[cfg(not(linux_desktop))]
		let _ = runtime_dir;
		#[cfg(target_os = "macos")]
		{
			mac::open(deliver).map(|backend| Self { _backend: backend })
		}
		#[cfg(windows)]
		{
			win::open(deliver).map(|backend| Self { _backend: backend })
		}
		#[cfg(linux_desktop)]
		{
			linux::open(runtime_dir, deliver).map(|backend| Self { _backend: backend })
		}
		#[cfg(not(desktop))]
		{
			drop(deliver);
			Err(AudioError::Unsupported(String::new()))
		}
	}
}

#[cfg(desktop)]
fn start_failure(error: &(impl std::fmt::Display + ?Sized)) -> AudioError {
	AudioError::Failed(stencil_i18n::tr!("audio.start", error = stencil_i18n::Arg::display(&error)))
}

#[cfg(desktop)]
fn capture_stopped(error: &(impl std::fmt::Display + ?Sized)) -> AudioError {
	AudioError::Failed(stencil_i18n::tr!(
		"audio.stopped",
		error = stencil_i18n::Arg::display(&error)
	))
}

#[cfg(any(linux_desktop, windows))]
fn no_device() -> AudioError {
	AudioError::NoDevice(stencil_i18n::tr!("audio.no_device").into_owned())
}
