//! The ability can replace its surface without replacing the running app.
mod geometry;
mod geometry_keyboard;
#[allow(dead_code, reason = "only the touch gestures are shared with iOS")]
#[path = "../ios/gesture.rs"]
mod gesture;
mod host;
mod ime;
mod keys;
mod keys_layout;
mod refresh;
mod vsync;

use std::{
	ffi::c_void,
	ptr::NonNull,
	sync::{
		LazyLock, OnceLock,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use flume::{Receiver, Sender};
use geometry_keyboard::{Curve, Keyboard};
pub use host::Host;
use stencil_thread::{Builder, Qos};
use vsync::VSync;

use crate::{
	App, AppPhase, Event, PointerButton, PointerType, Vec2, WindowOptions,
	conventions::{MultiClick, Press},
};

pub(crate) const MULTI_CLICK: MultiClick = MultiClick { interval: 0.3, slop: 4.0 };

static MAILBOX: LazyLock<(Sender<Message>, Receiver<Message>)> = LazyLock::new(flume::unbounded);
static WAKING: AtomicBool = AtomicBool::new(false);
static ON_FAILURE: OnceLock<extern "C" fn()> = OnceLock::new();
static FAILED: AtomicBool = AtomicBool::new(false);

enum Message {
	Create(OwnedWindow, [u32; 2]),
	Resize(usize, [u32; 2]),
	Destroy(usize, Sender<()>),
	Configuration(f64, bool),
	Insets([u32; 5]),
	Keyboard(u32, u32, u32, Curve),
	KeyboardEnd(bool, u32),
	Focus(bool),
	Active(bool),
	Frame(usize, f64),
	Wake,
	Event(Event),
	Touch(usize, i32, Vec<TouchPoint>, f64),
	Ime(u64, Event),
	Key(keys_layout::Stroke),
	Back(Sender<bool>),
}

#[link(name = "native_window")]
unsafe extern "C" {
	fn OH_NativeWindow_NativeObjectReference(window: *mut c_void) -> i32;
	fn OH_NativeWindow_NativeObjectUnreference(window: *mut c_void) -> i32;
}

struct OwnedWindow(NonNull<c_void>);

// SAFETY: a retained OHNativeWindow can be transferred to the rendering thread.
// Only that thread uses this reference, and drops it after the GPU surface.
unsafe impl Send for OwnedWindow {}

impl Drop for OwnedWindow {
	fn drop(&mut self) {
		// SAFETY: balances the reference taken by the create callback.
		unsafe { OH_NativeWindow_NativeObjectUnreference(self.0.as_ptr()) };
	}
}

fn post(message: Message) {
	let _ = MAILBOX.0.send(message);
}

fn send_event(event: Event) {
	post(Message::Event(event));
}

/// Wakes the native event loop from worker threads.
#[derive(Clone)]
pub struct Proxy;

impl Proxy {
	/// Coalesces outstanding wakeups.
	pub fn wake(&self) {
		if !WAKING.swap(true, Ordering::AcqRel) {
			post(Message::Wake);
		}
	}
}

/// Starts the process-wide event loop. The failure callback must dispatch
/// to the current ability from any thread.
pub fn start(main: fn(), on_failure: extern "C" fn()) {
	if ON_FAILURE.set(on_failure).is_err() {
		if FAILED.load(Ordering::Acquire) {
			on_failure();
		}
		return;
	}
	if let Err(error) = Builder::new("stencil-ui", Qos::Interactive)
		.stack_size(8 * 1024 * 1024)
		.spawn(move || {
			main();
			startup_failed();
		}) {
		tracing::error!(%error, "cannot start UI thread");
		startup_failed();
	}
}

/// Reports an application startup failure.
pub fn startup_failed() {
	if !FAILED.swap(true, Ordering::AcqRel) {
		tracing::error!("native application startup failed");
		if let Some(notify) = ON_FAILURE.get() {
			notify();
		}
	}
}

#[cfg(not(feature = "locale"))]
#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_locale(_language: *const std::ffi::c_char, _clock24: bool) {}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_config(density: f32, font_scale: f32, dark: bool) {
	let scale = f64::from(density) * f64::from(font_scale);
	if scale.is_finite() && scale > 0.0 {
		post(Message::Configuration(scale, dark));
	}
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_foreground(active: bool) {
	post(Message::Active(active));
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_keyboard(
	start: u32,
	end: u32,
	ms: u32,
	kind: i32,
	a: f64,
	b: f64,
	c: f64,
	d: f64,
) {
	post(Message::Keyboard(start, end, ms, Curve::new(kind, [a, b, c, d])));
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_keyboard_end(showing: bool, height: u32) {
	post(Message::KeyboardEnd(showing, height));
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_window_focus(focused: bool) {
	post(Message::Focus(focused));
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_insets(l: u32, t: u32, r: u32, b: u32, keyboard: u32) {
	post(Message::Insets([l, t, r, b, keyboard]));
}

#[unsafe(no_mangle)]
unsafe extern "C" fn stencil_ohos_surface_created(window: *mut c_void, w: u32, h: u32) {
	let Some(window) = NonNull::new(window) else {
		return;
	};
	// SAFETY: XComponent lends this window until its destruction callback.
	if unsafe { OH_NativeWindow_NativeObjectReference(window.as_ptr()) } == 0 {
		post(Message::Create(OwnedWindow(window), [w, h]));
	} else {
		tracing::error!("cannot retain native window");
	}
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_surface_changed(window: *mut c_void, w: u32, h: u32) {
	post(Message::Resize(window.addr(), [w, h]));
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_surface_destroyed(window: *mut c_void) {
	let (done, dropped) = flume::bounded(1);
	post(Message::Destroy(window.addr(), done));
	if dropped.recv_timeout(Duration::from_secs(1)).is_err() {
		tracing::warn!("surface teardown pending, keeping native window referenced");
	}
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TouchPoint {
	id: i32,
	x:  f32,
	y:  f32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn stencil_ohos_touch(
	window: *mut c_void,
	action: i32,
	points: *const TouchPoint,
	len: usize,
	time_ns: i64,
) {
	if points.is_null() || !(1..=10).contains(&len) {
		return;
	}
	// SAFETY: XComponent passes a stack array of len initialized points for this
	// call.
	let points = unsafe { std::slice::from_raw_parts(points, len) };
	if points.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
		post(Message::Touch(window.addr(), action, points.to_vec(), time_ns as f64 / 1e9));
	}
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_low_memory() {
	send_event(Event::Power(crate::PowerEvent::LowMemory));
}

#[unsafe(no_mangle)]
extern "C" fn stencil_ohos_back() -> bool {
	if FAILED.load(Ordering::Acquire) {
		return false;
	}
	let (reply, result) = flume::bounded(1);
	post(Message::Back(reply));
	result
		.recv_timeout(Duration::from_millis(100))
		.unwrap_or(false)
}

fn detach_surface(
	app: &mut impl App,
	host: &mut Host,
	pressed: &mut keys_layout::Pressed,
	last_press: &mut Option<Press>,
) {
	*last_press = None;
	host.blur(app);
	if let Some(event) = pressed.focus(false) {
		app.event(host, event);
	}
	app.surface_destroyed(host);
}

/// Drives a single app on the native UI thread across surface replacements.
pub fn run(_options: WindowOptions, mut app: impl App) -> ! {
	let mut host = Host::default();
	host.period = 1.0 / 60.0;
	let mut attached = false;
	let mut generation = 1usize;
	let mut pending = false;
	let mut fallback = None;
	let mut deferred = false;
	let mut early_events = Vec::new();
	let mut last_press = None;
	let vsync = VSync::new();
	let mut refresh = refresh::Refresh::default();
	let mut requested = 0;
	let mut reported = None;
	let mut keyboard = Keyboard::default();
	let mut moving = false;
	let mut window_focus = true;
	let mut pressed = keys_layout::Pressed::default();
	loop {
		let mut timeout = None;
		if host.can_present() {
			if host.due.is_some_and(|t| t <= host.now()) {
				host.due = None;
				host.request_frame();
			}
			if host.frame && !pending && fallback.is_none() {
				pending = vsync
					.as_ref()
					.is_some_and(|clock| clock.request(generation));
				if !pending {
					fallback = Some(host.now() + host.period);
				}
			}
			if let Some(deadline) = fallback {
				timeout = Some((deadline - host.now()).max(0.0));
			}
			if !host.frame {
				timeout = host.due.map(|t| (t - host.now()).max(0.0));
			}
		}
		if let Some(clock) = &vsync {
			if !host.can_present() {
				refresh = refresh::Refresh::default();
			}
			let (hz, release) = refresh.requested(host.now(), host.gate.limit());
			if hz != requested {
				clock.set_rate(hz);
				requested = hz;
			}
			if let Some(wait) = release {
				timeout = Some(timeout.map_or(wait, |t| t.min(wait)));
			}
		}
		let message = if timeout == Some(0.0) && host.frame {
			Message::Frame(generation, host.now())
		} else if let Some(seconds) = timeout {
			match MAILBOX
				.1
				.recv_timeout(Duration::from_secs_f64(seconds.min(86400.0)))
			{
				Ok(message) => message,
				Err(_) => continue,
			}
		} else {
			MAILBOX.1.recv().expect("process mailbox")
		};
		let mut frame = None;
		match message {
			Message::Create(window, pixels) => {
				if host.window.is_some() && attached {
					detach_surface(&mut app, &mut host, &mut pressed, &mut last_press);
				}
				host.window = Some(window);
				keyboard.interrupt();
				host.geometry.pixels = pixels;
				reported = None;
				generation = generation.wrapping_add(1);
				pending = false;
				fallback = None;
				if attached {
					app.surface_created(&mut host);
				} else {
					app.attached(&mut host);
					attached = true;
					for event in std::mem::take(&mut early_events) {
						app.event(&mut host, event);
					}
					let phase = host.phase();
					app.event(&mut host, Event::AppPhase(phase));
				}
				if deferred {
					deferred = false;
					app.wake(&mut host);
				}
			},
			Message::Resize(id, pixels) if host.owns(id) => {
				if host.geometry.pixels != pixels {
					keyboard.interrupt();
					host.geometry.pixels = pixels;
				}
			},
			Message::Destroy(id, done) => {
				if !host.owns(id) {
					let _ = done.send(());
					continue;
				}
				if host.window.is_some() && attached {
					detach_surface(&mut app, &mut host, &mut pressed, &mut last_press);
				}
				host.window = None;
				keyboard.interrupt();
				pending = false;
				fallback = None;
				generation = generation.wrapping_add(1);
				let _ = done.send(());
			},
			Message::Configuration(scale, dark) => {
				host.geometry.scale = scale;
				if std::mem::replace(&mut host.dark, dark) != dark && attached {
					app.event(&mut host, Event::Appearance { dark });
				}
			},
			Message::Insets(insets) => {
				keyboard.observe(insets[4]);
				host.geometry.insets = insets;
			},
			Message::Keyboard(begin, end, ms, curve) if host.can_present() => {
				keyboard.begin(host.now(), begin, end, ms, curve);
			},
			Message::KeyboardEnd(showing, height) => keyboard.settle(showing, height),
			Message::Focus(on) => window_focus = on,
			Message::Active(active) => {
				if std::mem::replace(&mut host.active, active) == active {
					continue;
				}
				if !active {
					#[cfg(feature = "sound")]
					crate::sound::stop_all();
					keyboard.interrupt();
				}
				generation = generation.wrapping_add(1);
				pending = false;
				fallback = None;
				if attached {
					if !active {
						app.event(&mut host, Event::AppPhase(AppPhase::Inactive));
					}
					let phase = host.phase();
					app.event(&mut host, Event::AppPhase(phase));
				}
				host.request_frame();
			},
			Message::Wake => {
				WAKING.store(false, Ordering::Release);
				if attached && host.window.is_some() {
					app.wake(&mut host);
				} else {
					deferred = true;
				}
			},
			Message::Frame(token, timestamp) if token == generation => {
				pending = false;
				fallback = None;
				if let Some(period) = vsync.as_ref().and_then(VSync::period) {
					host.period = period;
				}
				let target = timestamp + host.period;
				if host.can_present() && host.frame && host.gate.allows(target, host.refresh_hz()) {
					keyboard.advance(target);
					frame = Some(target);
				}
			},
			Message::Event(event) if attached => {
				app.event(&mut host, event);
			},
			Message::Event(event) => early_events.push(event),
			Message::Ime(token, event) if host.ime.accepts(token) && pressed.focused() => {
				ime::dispatch(&mut app, &mut host, event);
			},
			Message::Back(reply) => {
				let taken = attached
					&& !reply.is_disconnected()
					&& (host.ime.hide_keyboard(host.geometry.insets[4])
						|| app.event(&mut host, Event::Back));
				let _ = reply.send(taken);
			},
			Message::Key(stroke) if pressed.focused() => {
				pressed.dispatch(&mut app, &mut host, stroke);
			},
			Message::Touch(window, action, points, time)
				if host.owns(window) && host.can_present() =>
			{
				let touches = points
					.into_iter()
					.map(|point| {
						let pos = host.geometry.position(point.x, point.y);
						let clicks = if action == 0 {
							let press = Press::next(
								last_press,
								time,
								pos,
								PointerButton::Primary,
								MULTI_CLICK.for_taps(),
							);
							last_press = Some(press);
							press.clicks
						} else {
							1
						};
						gesture::Touch {
							key: point.id as usize,
							pos,
							kind: PointerType::Touch,
							pressure: 0.0,
							tilt: Vec2::ZERO,
							clicks,
							time,
						}
					})
					.collect::<Vec<_>>();
				let first = &touches[0];
				refresh.touch(action, first.key, first.pos, time, host.now());
				host.touch(&mut app, action, &touches);
			},
			_ => {},
		}
		host.geometry.insets[4] = keyboard.height;
		if keyboard.moving() && !host.can_present() {
			keyboard.interrupt();
			host.geometry.insets[4] = keyboard.height;
		}
		if attached && host.window.is_some() {
			let on = host.active && window_focus;
			if let Some(event) = pressed.focus(on) {
				if on {
					host.ime.set_focused(true);
				} else {
					last_press = None;
					host.blur(&mut app);
				}
				app.event(&mut host, event);
				host.request_frame();
			}
			if moving != keyboard.moving() {
				moving = keyboard.moving();
				app.event(&mut host, Event::KeyboardAnimation(moving));
				host.request_frame();
				if !moving {
					reported = None;
				}
			}
		}
		if !host.can_present() {
			reported = None;
			last_press = None;
			host.cancel_touches(&mut app);
			continue;
		}
		if reported != Some(host.geometry) {
			reported = Some(host.geometry);
			let (size, scale) = (host.size(), host.scale());
			app.resized(&mut host, size, scale);
			frame.get_or_insert_with(|| host.now());
		}
		if let Some(target) = frame {
			host.draw(&mut app, target);
		}
		if moving {
			host.request_frame();
		}
	}
}
