//! What Android wants of an app in a voice call, beside the audio streams.
//!
//! A [`Call`] is the activity's Java side of one (`VoiceService`): it asks
//! for the microphone permission when the app has none yet, starts the
//! foreground service that lets the microphone go on off the screen (under a
//! notification that says so), and sets the system's audio up for a
//! conversation on a connected headset, else the loudspeaker (`VoiceRoute`).
//! The caller opens its microphone and speaker once it hears that the
//! service runs, and drops the [`Call`] after it closed them.
//!
//! The service can end first: when the user swipes the app out of Recents,
//! the activity is destroyed, or the system takes the service. So can the
//! microphone: Android silences it for a phone call, for example. The caller
//! hears either and closes its devices. The process ends with the activity,
//! which waits a moment for that ([`wait_closed`]).

use std::{
	ffi::c_void,
	sync::atomic::{AtomicI64, Ordering},
	time::{Duration, Instant},
};

use jni::{
	EnvUnowned, NativeMethod,
	errors::ThrowRuntimeExAndDefault,
	jni_sig, jni_str,
	objects::{JClass, JValue},
};
use parking_lot::{Condvar, Mutex};

use super::storage::with_activity;

/// `VoiceService`'s state of a call whose service runs; the others end it
/// ([`reason`]).
const STARTED: i32 = 0;
/// The user does not let the app use the microphone.
const DENIED: i32 = 1;
/// The app is not on the screen, from where alone a call may start.
const HIDDEN: i32 = 2;
/// The service did not start.
const FAILED: i32 = 3;
/// The service goes, or the activity: the call must end.
const GONE: i32 = 4;
/// Android silences the microphone: the call must end.
const SILENCED: i32 = 5;

/// `AudioFormat.ENCODING_PCM_FLOAT`, for [`Call::start`].
pub const PCM_FLOAT: i32 = 4;

/// How long the ending process waits for the call to close its devices.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// What a [`Call`]'s caller hears: `Ok` once it may open the microphone, or
/// why it may not, and later why the call must end, if it must before it is
/// dropped.
pub type News = Result<(), &'static str>;

/// The call that is on, and who hears of it.
static CALL: Mutex<Option<(i64, flume::Sender<News>)>> = Mutex::new(None);

/// Told when [`CALL`] ends.
static CLOSED: Condvar = Condvar::new();

/// Why a call in `state` ended. What kept one from starting is shown as it
/// is, hence whole sentences; what ended a running one goes into a sentence
/// of the program's, which has a full stop of its own.
const fn reason(state: i32) -> &'static str {
	match state {
		DENIED => {
			"The microphone was denied on the device. Allow it in the app's system settings, then \
			 start the call again."
		},
		HIDDEN => "The app must be open on the device to start a call.",
		GONE => "the call was ended on the device",
		SILENCED => {
			"Android silenced the microphone (a phone call, another app, or microphone access is \
			 blocked); start the call again when it is free"
		},
		_ => "The device could not start its microphone service.",
	}
}

/// A voice call's hold on the device; dropping it lets go. One at a time:
/// drop the last before the next.
#[must_use = "a call ends when it is dropped"]
pub struct Call(i64);

impl Call {
	/// Starts a call, asking the user for the microphone first if need be.
	///
	/// The caller will record mono at `sample_rate` in `encoding`, one of
	/// `AudioFormat`'s ([`PCM_FLOAT`]): the system tells of every app's
	/// recordings, and the call's is known by that.
	pub fn start(news: flume::Sender<News>, sample_rate: u32, encoding: i32) -> Self {
		static NEXT: AtomicI64 = AtomicI64::new(1);
		let call = Self(NEXT.fetch_add(1, Ordering::Relaxed));
		*CALL.lock() = Some((call.0, news));
		let started = with_activity(|env, activity| {
			let class = env.get_object_class(activity)?;
			// SAFETY: the method is static on this class, and its Java
			// signature matches the native function's arguments and result.
			unsafe {
				env.register_native_methods(class, &[NativeMethod::from_raw_parts(
					jni_str!("nativeVoice"),
					jni_str!("(JI)V"),
					native_voice as *mut c_void,
				)])?;
			}
			env.call_method(activity, jni_str!("startVoice"), jni_sig!("(JII)V"), &[
				JValue::Long(call.0),
				JValue::Int(sample_rate.cast_signed()),
				JValue::Int(encoding),
			])?;
			Ok(())
		});
		if let Err(error) = started {
			tracing::warn!(%error, "cannot start a voice call");
			hear(call.0, FAILED);
		}
		call
	}
}

impl Drop for Call {
	fn drop(&mut self) {
		let stopped = with_activity(|env, activity| {
			env.call_method(activity, jni_str!("stopVoice"), jni_sig!("(J)V"), &[JValue::Long(
				self.0,
			)])?;
			Ok(())
		});
		if let Err(error) = stopped {
			tracing::warn!(%error, "cannot stop the voice call");
		}
		CALL.lock().take_if(|(id, _)| *id == self.0);
		CLOSED.notify_all();
	}
}

/// Call `id` is in `state` now, as `VoiceService` says.
fn hear(id: i64, state: i32) {
	tracing::info!(id, state, "voice call");
	if let Some((current, news)) = &*CALL.lock()
		&& *current == id
	{
		let _ = news.send(if state == STARTED {
			Ok(())
		} else {
			Err(reason(state))
		});
	}
}

/// Waits a moment for a call to close its devices, which it was told to as
/// the activity was destroyed: the process ends next.
pub(super) fn wait_closed() {
	let until = Instant::now() + CLOSE_WAIT;
	let mut call = CALL.lock();
	while call.is_some() && !CLOSED.wait_until(&mut call, until).timed_out() {}
}

/// Called only by `VoiceService` through `StencilActivity.nativeVoice`.
/// `EnvUnowned` catches Rust panics before they could unwind through the JVM.
extern "system" fn native_voice<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	call: i64,
	state: i32,
) {
	env.with_env(|_| -> jni::errors::Result<()> {
		hear(call, state);
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}
