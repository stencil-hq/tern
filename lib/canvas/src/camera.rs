//! Where the view looks: page ↔ view mapping, zoom limits, and the room the
//! camera roams in.
//!
//! View coordinates are CSS px from the canvas surface's top-left; page
//! coordinates are the document's units. `view = (page − origin) · zoom`.
//!
//! The page is endless but the camera is not let loose on it: user motion
//! (drags, scrolls, pinches, inertia) keeps the view near the content
//! ([`Room`]), stretching past the limits like a rubber band and springing
//! back when it lets go.

use std::ops::{Mul, Sub};

use stencil_math::{DAffine2, DVec2};
use stencil_ui::WheelScroll;

use crate::geom::DRect;

/// The smallest zoom.
pub const MIN_ZOOM: f64 = 0.05;
/// The largest zoom.
pub const MAX_ZOOM: f64 = 16.0;

/// A view onto the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
	/// The page point at the view's top-left.
	pub origin: DVec2,
	/// View px per page unit, `MIN_ZOOM..=MAX_ZOOM`.
	pub zoom:   f64,
}

impl Default for Camera {
	fn default() -> Self {
		Self { origin: DVec2::ZERO, zoom: 1.0 }
	}
}

impl Camera {
	/// The view point showing page point `p`.
	#[must_use]
	pub fn to_view(&self, p: DVec2) -> DVec2 {
		(p - self.origin) * self.zoom
	}

	/// The page point under view point `v`.
	#[must_use]
	pub fn to_page(&self, v: DVec2) -> DVec2 {
		v / self.zoom + self.origin
	}

	/// The page → view transform.
	#[must_use]
	pub fn transform(&self) -> DAffine2 {
		DAffine2::from_scale(DVec2::splat(self.zoom)) * DAffine2::from_translation(-self.origin)
	}

	/// The page area a view of `size` (CSS px) shows.
	#[must_use]
	pub fn visible(&self, size: DVec2) -> DRect {
		DRect::from_origin_size(self.origin, (size / self.zoom).into())
	}

	/// This camera zoomed to `zoom` (clamped) keeping the page point under
	/// view point `anchor` where it is.
	#[must_use]
	pub fn zoomed_about(&self, anchor: DVec2, zoom: f64) -> Self {
		let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
		let page = self.to_page(anchor);
		Self { origin: page - anchor / zoom, zoom }
	}
}

/// Drag velocity is measured over this trailing window, ms; a release
/// later than this after the newest sample has no velocity (the pointer
/// rested before lifting).
const SAMPLE_WINDOW_MS: f64 = 80.0;
/// Samples kept for the velocity.
const SAMPLE_COUNT: usize = 8;
/// Release speed (view px/s) that starts pan inertia.
const PAN_MIN_RELEASE: f64 = 80.0;
/// Inertia speed (view px/s) below which the glide stops.
const PAN_STOP: f64 = 2.0;
/// Inertia decay rate, per second (pan and zoom).
const DECAY: f64 = 5.0;
/// The longest step one inertia tick takes, s (a stalled frame never
/// jumps).
const MAX_STEP_S: f64 = 0.05;
/// Zoom inertia bounds, natural-log zoom per second: a release slower than
/// the first does not glide, a faster one than the second is capped.
const ZOOM_MIN_RELEASE: f64 = 0.08;
const ZOOM_MAX_RELEASE: f64 = 4.0;
/// Zoom inertia below this (log zoom/s) stops.
const ZOOM_STOP: f64 = 0.002;
/// Wheel zoom: the factor is `exp(-dy · speed)` for pixel-precise deltas
/// (a pinch the host reports as Ctrl+wheel)…
const WHEEL_ZOOM_SPEED: f64 = 0.002;
/// …and for a mouse wheel's notches (40 px each: about 22% a notch).
const NOTCH_ZOOM_SPEED: f64 = 0.005;
/// Room for wheel notches on a page with no limits, view px each way.
const UNBOUNDED: f64 = 1e12;
/// A trackpad scroll ends this long after its last event, ms: a camera it
/// left stretched past the room's limits springs back then.
const WHEEL_REST_MS: f64 = 120.0;
/// Rubber band past the room's limits: the stretch starts at this share
/// of the motion and approaches a view's size (`UIScrollView`'s constant).
const ELASTIC: f64 = 0.55;
/// The spring back inside the room's limits, ms.
const BOUNCE_MS: f64 = 300.0;
/// Extra inertia decay (per second) past the room's limits: the glide runs
/// into the band and stops there.
const BOUNCE_DECAY: f64 = 30.0;
/// Inertia past the room's limits ends below this speed (view px/s).
const BOUNCE_STOP: f64 = 60.0;
/// A camera this near (view px) its place inside the room is inside.
const ROOM_SLACK: f64 = 0.5;
/// Glide of a precise (pinch-as-wheel) zoom step, tight so fingers stay
/// tracked, ms.
const PINCH_GLIDE_MS: f64 = 64.0;
/// Flights and the spring back from a rubber-banded pinch, ms.
const FLY_MS: f64 = 180.0;
/// How far a pinch stretches past the zoom limits: the overshoot (natural
/// log) approaches this, ever slower.
const STRETCH: f64 = 0.2;
/// Zoom stops for [`step`].
const STEPS: [f64; 10] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0, 8.0, 16.0];

/// How the user likes scrolling (the host's preferences: Tern's Smooth
/// scrolling and Elastic overscroll settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrolling {
	/// Mouse-wheel notches glide in ([`WheelScroll`], as scroll containers'
	/// do); off, each one lands at once.
	pub smooth:  bool,
	/// Drags, flings and trackpad scrolls stretch past the [`Room`]'s limits
	/// and spring back; off, they stop there.
	pub elastic: bool,
}

impl Default for Scrolling {
	fn default() -> Self {
		Self { smooth: true, elastic: true }
	}
}

/// A page area the host holds the camera on (`Editor::set_frame`: Tern's
/// image annotator, whose picture is all there is).
///
/// User motion zooms no further out than shows it whole and pans only within
/// it, the view keeping `pad` around it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
	/// The area, page units.
	pub area:     DRect,
	/// Room the view keeps around `area`, CSS px.
	pub pad:      f64,
	/// The most the view zooms in.
	pub max_zoom: f64,
}

impl Frame {
	/// The zoom showing the area whole in a `view` (CSS px) with the pad
	/// around it ([`MIN_ZOOM`] for non-finite geometry or a view too small
	/// for the pad).
	#[must_use]
	pub fn fit(&self, view: DVec2) -> f64 {
		let room = view - DVec2::splat(2.0 * self.pad);
		if !room.is_finite()
			|| !self.area.max().is_finite()
			|| room.x <= 0.0
			|| room.y <= 0.0
			|| self.area.w <= 0.0
			|| self.area.h <= 0.0
		{
			return MIN_ZOOM;
		}
		(room.x / self.area.w)
			.min(room.y / self.area.h)
			.clamp(MIN_ZOOM, MAX_ZOOM)
	}
}

/// Where user motion may take the camera: never far from what is on the
/// page.
///
/// The view's center stays in the content's box grown on every side by
/// the content's own size (the navigable world is three times the content
/// across), or by half the view where that is more, so the content can
/// always be pushed to the view's edge but never leaves the view stranded
/// in the empty page. On an empty page the camera roams freely. With a
/// [`Frame`] the view stays on the frame instead, between the zoom that
/// fits it and its `max_zoom`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Room {
	/// The page box of everything on the page; `None` when it is empty.
	pub content: Option<DRect>,
	/// The view's size, CSS px.
	pub view:    DVec2,
	/// The area the host holds the camera on, if any.
	pub frame:   Option<Frame>,
}

impl Room {
	/// The zooms user motion keeps to: with a [`Frame`], from the one that
	/// fits it to its `max_zoom`; else [`MIN_ZOOM`] to [`MAX_ZOOM`].
	#[must_use]
	pub fn zooms(&self) -> (f64, f64) {
		match self.frame {
			Some(frame) => {
				let fit = frame.fit(self.view);
				// A missing (NaN) cap leaves the global ceiling in effect.
				let ceiling = frame.max_zoom.min(MAX_ZOOM);
				(fit, ceiling.max(fit))
			},
			None => (MIN_ZOOM, MAX_ZOOM),
		}
	}

	/// `camera` brought inside: its zoom within [`Self::zooms`] (about the
	/// view's center), its center within the limits.
	#[must_use]
	pub fn hold(&self, camera: Camera) -> Camera {
		let (lo, hi) = self.zooms();
		let from = if camera.zoom > 0.0 { camera.zoom } else { lo };
		let zoom = from.clamp(lo, hi);
		let center = camera.origin + self.half(from);
		let half = self.half(zoom);
		// Without a measurable view center, keep the page origin in place.
		if !center.is_finite() || !half.is_finite() {
			return Camera { zoom, ..camera };
		}
		let center = match self.limits(zoom) {
			Some(limits) => center.max(limits.origin()).min(limits.max()),
			None if self.frame.is_some() => return Camera { zoom, ..camera },
			None => center,
		};
		Camera { origin: center - half, zoom }
	}

	/// The page box the view's center stays in at `zoom`; `None` on an
	/// empty page. With a frame, the view stays on it and its pad: an axis
	/// the view is longer than that on keeps the frame centered. Non-finite
	/// frame geometry imposes no pan limits.
	#[must_use]
	pub fn limits(&self, zoom: f64) -> Option<DRect> {
		let half = self.half(zoom);
		if let Some(frame) = self.frame {
			let pad = DVec2::splat(frame.pad / zoom);
			let (lo, hi) = (frame.area.origin() - pad + half, frame.area.max() + pad - half);
			if !lo.is_finite() || !hi.is_finite() {
				return None;
			}
			let mid = frame.area.center();
			let axis = |lo: f64, hi: f64, mid: f64| if lo <= hi { (lo, hi) } else { (mid, mid) };
			let (x0, x1) = axis(lo.x, hi.x, mid.x);
			let (y0, y1) = axis(lo.y, hi.y, mid.y);
			return Some(DRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 });
		}
		let content = self.content?;
		let margin = DVec2::from(content.size()).max(half);
		Some(DRect {
			x: content.x - margin.x,
			y: content.y - margin.y,
			w: content.w + 2.0 * margin.x,
			h: content.h + 2.0 * margin.y,
		})
	}

	/// `camera` moved the least distance that puts its center within the
	/// limits.
	#[must_use]
	pub fn clamp(&self, camera: Camera) -> Camera {
		let half = self.half(camera.zoom);
		let center = self.pin(camera.origin + half, camera.zoom);
		Camera { origin: center - half, ..camera }
	}

	/// The view center `center` (page) moved the least distance that puts
	/// it within the limits at `zoom`.
	fn pin(&self, center: DVec2, zoom: f64) -> DVec2 {
		self
			.limits(zoom)
			.map_or(center, |l| center.max(l.origin()).min(l.max()))
	}

	/// Whether `camera`'s center is past the limits.
	#[must_use]
	pub fn outside(&self, camera: &Camera) -> bool {
		(self.clamp(*camera).origin - camera.origin).length() * camera.zoom > ROOM_SLACK
	}

	/// Half the view at `zoom`, page units.
	fn half(&self, zoom: f64) -> DVec2 {
		self.view * (0.5 / zoom)
	}

	/// The camera at `zoom` showing the free center `raw` (page): `raw`
	/// within the limits, past them stretched like a rubber band that gives
	/// at most a view's size.
	fn elastic(&self, raw: DVec2, zoom: f64) -> Camera {
		let center = self.limits(zoom).map_or(raw, |l| {
			let reach = self.view / zoom;
			DVec2::new(band(raw.x, l.x, l.x + l.w, reach.x), band(raw.y, l.y, l.y + l.h, reach.y))
		});
		Camera { origin: center - self.half(zoom), zoom }
	}

	/// The free center `camera` shows ([`Self::elastic`] undone), so motion
	/// that starts while the camera is stretched carries on from there.
	fn free(&self, camera: &Camera) -> DVec2 {
		let c = camera.origin + self.half(camera.zoom);
		self.limits(camera.zoom).map_or(c, |l| {
			let reach = self.view / camera.zoom;
			DVec2::new(unband(c.x, l.x, l.x + l.w, reach.x), unband(c.y, l.y, l.y + l.h, reach.y))
		})
	}
}

/// `x` between `lo` and `hi`; past them, a rubber band whose stretch grows
/// ever slower toward `reach`.
fn band(x: f64, lo: f64, hi: f64, reach: f64) -> f64 {
	let stretch = |over: f64| {
		if reach > 0.0 {
			over * ELASTIC * reach / (over * ELASTIC + reach)
		} else {
			0.0
		}
	};
	if x < lo {
		lo - stretch(lo - x)
	} else if x > hi {
		hi + stretch(x - hi)
	} else {
		x
	}
}

/// The `x` [`band`] stretches to `shown` (a stretch at or past `reach`
/// counts as just under it).
fn unband(shown: f64, lo: f64, hi: f64, reach: f64) -> f64 {
	let free = |over: f64| {
		if reach > 0.0 {
			let over = over.min(reach * 0.999);
			over * reach / (ELASTIC * (reach - over))
		} else {
			0.0
		}
	};
	if shown < lo {
		lo - free(lo - shown)
	} else if shown > hi {
		hi + free(shown - hi)
	} else {
		shown
	}
}

/// The camera's animations: drags, scrolls, pinches, inertia and flights.
///
/// Drag pans glide on after a quick release; mouse-wheel notches glide in
/// with the critically damped [`WheelScroll`] scroll containers use (pans
/// on both axes, and zooms anchored under the pointer), so a wheel turned
/// steadily moves steadily; trackpad pinches and pinch-like wheels glide
/// anchored; flights go to a target (zoom to fit, to selection, steps).
/// User motion stays in a [`Room`]: past its limits drags, trackpad
/// scrolls and inertia stretch like a rubber band, and once the motion ends
/// the camera springs back (or they stop there: [`Scrolling::elastic`]);
/// wheel notches stop at the limits. Flights go where they are sent.
///
/// Frame-rate independent: everything advances by input or tick
/// timestamps (ms).
#[derive(Debug, Default)]
pub struct Motion {
	/// How the user likes scrolling.
	scrolling: Scrolling,
	/// The latest input or tick time, ms: the next tick's step starts here.
	clock:     Option<f64>,
	/// The drag pan's latest view point.
	drag:      Option<DVec2>,
	/// The drag's travel so far (view px), sampled for the release velocity.
	travel:    DVec2,
	samples:   Samples<DVec2>,
	/// Where the drag, the scroll or the inertia under way would put the
	/// view's center without the room's limits (page): the camera shows it
	/// rubber-banded.
	free:      Option<DVec2>,
	/// Pan inertia, view px/s.
	velocity:  DVec2,
	/// Zoom inertia after a pinch.
	spin:      Option<Spin>,
	/// An eased camera move.
	glide:     Option<Glide>,
	/// A pinch in progress.
	pinch:     Option<Pinch>,
	/// When the trackpad scroll under way ends (ms).
	rest:      Option<f64>,
	/// The user moved the camera since it last settled: once the motion
	/// ends it springs back inside the room.
	loose:     bool,
	/// Mouse-wheel notches gliding in, view px across and down.
	notches:   [WheelScroll; 2],
	/// Mouse-wheel zoom notches gliding in, in wheel px of log zoom (each
	/// [`NOTCH_ZOOM_SPEED`] of natural-log zoom).
	zooming:   WheelScroll,
	/// The view point a wheel zoom keeps still, and the page point under it.
	anchor:    Option<(DVec2, DVec2)>,
}

/// Zoom inertia about a fixed view point.
#[derive(Clone, Copy, Debug)]
struct Spin {
	/// View point that stays over `page`.
	anchor:   DVec2,
	page:     DVec2,
	/// Natural-log zoom per second.
	velocity: f64,
}

/// An eased move from one camera to another.
#[derive(Clone, Copy, Debug)]
struct Glide {
	from:     Camera,
	to:       Camera,
	start:    f64,
	duration: f64,
	/// A zoom glide keeps page point `.1` under view point `.0` on every
	/// frame instead of interpolating the origin.
	anchor:   Option<(DVec2, DVec2)>,
}

/// A pinch in progress.
#[derive(Clone, Copy, Debug)]
struct Pinch {
	/// The fingers' latest center, view px.
	at:      DVec2,
	/// The zoom the fingers ask for, before the rubber band.
	raw:     f64,
	/// `ln(raw)` over time, for the release's zoom velocity.
	samples: Samples<f64>,
}

/// The latest few timestamped values of a growing quantity.
#[derive(Clone, Copy, Debug, Default)]
struct Samples<T> {
	ring: [(f64, T); SAMPLE_COUNT],
	len:  usize,
	next: usize,
}

impl<T> Samples<T>
where
	T: Copy + Sub<Output = T> + Mul<f64, Output = T>,
{
	const fn clear(&mut self) {
		self.len = 0;
		self.next = 0;
	}

	fn newest(&self) -> Option<(f64, T)> {
		(self.len > 0).then(|| self.ring[(self.next + SAMPLE_COUNT - 1) % SAMPLE_COUNT])
	}

	/// Records `value` at `time` (a clock running backwards is held still).
	fn push(&mut self, time: f64, value: T) {
		let time = self.newest().map_or(time, |(newest, _)| time.max(newest));
		self.ring[self.next] = (time, value);
		self.next = (self.next + 1) % SAMPLE_COUNT;
		self.len = (self.len + 1).min(SAMPLE_COUNT);
	}

	/// The rate of change per second over the trailing window, released at
	/// `now`; `None` when the newest sample is older than the window.
	fn velocity(&self, now: f64) -> Option<T> {
		let (newest_time, newest) = self.newest()?;
		if now - newest_time > SAMPLE_WINDOW_MS {
			return None;
		}
		let newest_index = (self.next + SAMPLE_COUNT - 1) % SAMPLE_COUNT;
		let (oldest_time, oldest) = (1..self.len)
			.map(|i| self.ring[(newest_index + SAMPLE_COUNT - i) % SAMPLE_COUNT])
			.take_while(|(time, _)| newest_time - time <= SAMPLE_WINDOW_MS)
			.last()?;
		let elapsed = newest_time - oldest_time;
		(elapsed > 0.0).then(|| (newest - oldest) * (1000.0 / elapsed))
	}
}

impl Motion {
	/// Takes the user's scrolling preferences (the host's, as they change).
	pub const fn set_scrolling(&mut self, scrolling: Scrolling) {
		self.scrolling = scrolling;
	}

	/// The user's scrolling preferences in use.
	#[must_use]
	pub const fn scrolling(&self) -> Scrolling {
		self.scrolling
	}

	/// A drag pan starts at view point `at`; a camera stretched past the
	/// room's limits carries on from where it shows.
	pub fn grab(&mut self, camera: &Camera, at: DVec2, time: f64, room: &Room) {
		self.stop();
		self.clock = Some(time);
		self.drag = Some(at);
		self.travel = DVec2::ZERO;
		self.samples.clear();
		self.samples.push(time, DVec2::ZERO);
		self.free = Some(room.free(camera));
		self.loose = true;
	}

	/// The drag pan moved to `at`: the page follows the pointer, stretching
	/// past the room's limits.
	pub fn drag(&mut self, camera: &mut Camera, at: DVec2, time: f64, room: &Room) {
		self.clock = Some(time);
		let Some(last) = self.drag else {
			self.grab(camera, at, time, room);
			return;
		};
		let delta = at - last;
		let free = self.free.unwrap_or_else(|| room.free(camera)) - delta / camera.zoom;
		*camera = self.show(room, free, camera.zoom);
		self.drag = Some(at);
		self.travel += delta;
		self.samples.push(time, self.travel);
	}

	/// The drag pan ended at `at`: inertia from the recent velocity (none
	/// when the pointer rested before lifting); a camera stretched past the
	/// room's limits springs back instead.
	pub fn release(&mut self, camera: &mut Camera, at: DVec2, time: f64, room: &Room) {
		self.clock = Some(time);
		if self.drag.is_some_and(|last| last != at) {
			self.drag(camera, at, time, room);
		}
		if self.drag.take().is_none() {
			return;
		}
		let velocity = self.samples.velocity(time).unwrap_or_default();
		self.samples.clear();
		if velocity.length() >= PAN_MIN_RELEASE && !room.outside(camera) {
			self.velocity = velocity;
		} else {
			self.settle(camera, time, room);
		}
	}

	/// The drag pan was called off: the camera stays, without inertia,
	/// springing back inside the room when stretched past it.
	pub fn drop_drag(&mut self, camera: &Camera, time: f64, room: &Room) {
		if self.drag.take().is_some() {
			self.samples.clear();
			self.settle(camera, time, room);
		}
	}

	/// A wheel or trackpad scroll: pans by `delta` (view px), or zooms
	/// about `at` when `zoom`.
	///
	/// `delta` follows the web convention: positive `y` scrolls down (the
	/// view moves down the page). A trackpad's (`precise`) pan follows the
	/// fingers, stretching past the room's limits until the scroll rests,
	/// and its zoom (a pinch reported as a wheel) glides 64 ms, compounding
	/// from the glide in flight; a pan during such a glide carries its
	/// anchor along. A mouse wheel's notches glide in on the shared wheel
	/// spring ([`WheelScroll`]), or land at once without
	/// [`Scrolling::smooth`]: pans stop at the room's limits, zooms at the
	/// zoom limits, keeping the page point under the pointer.
	#[expect(clippy::too_many_arguments, reason = "one scroll event, unpacked")]
	pub fn wheel(
		&mut self,
		camera: &mut Camera,
		at: DVec2,
		delta: DVec2,
		precise: bool,
		zoom: bool,
		time: f64,
		room: &Room,
	) {
		self.clock = Some(time);
		if !delta.is_finite() || delta == DVec2::ZERO || (zoom && delta.y == 0.0) {
			return;
		}
		self.loose = true;
		self.velocity = DVec2::ZERO;
		self.spin = None;
		if !precise {
			self.notch(camera, at, delta, zoom, time, room);
			return;
		}
		// The fingers drive the view themselves.
		self.drop_notches();
		if zoom {
			let target = self.target(camera).zoom * (-delta.y * WHEEL_ZOOM_SPEED).exp();
			self.glide_zoom(camera, at, target, time, PINCH_GLIDE_MS, room.zooms());
			return;
		}
		let shift = delta / camera.zoom;
		match &mut self.glide {
			Some(Glide { to, anchor: Some((_, page)), .. }) => {
				*page += shift;
				to.origin += shift;
				camera.origin += shift;
			},
			glide => {
				*glide = None;
				let free = match self.free {
					Some(free) if self.rest.is_some() => free,
					_ => room.free(camera),
				} + shift;
				*camera = self.show(room, free, camera.zoom);
				self.rest = Some(time + WHEEL_REST_MS);
			},
		}
	}

	/// A mouse wheel's notch: its travel joins the wheel springs' (pan
	/// across and down in view px, or zoom in wheel px of log zoom about
	/// `at`), bounded by the room's and the zoom limits; without
	/// [`Scrolling::smooth`] it all lands now.
	fn notch(
		&mut self,
		camera: &mut Camera,
		at: DVec2,
		delta: DVec2,
		zoom: bool,
		time: f64,
		room: &Room,
	) {
		// A notch takes over from a glide (a flight, a pinch's zoom).
		self.glide = None;
		self.rest = None;
		self.free = None;
		if zoom {
			let (lo, hi) = room.zooms();
			let floor = lo.ln() / NOTCH_ZOOM_SPEED;
			let position = camera.zoom.ln() / NOTCH_ZOOM_SPEED - floor;
			let end = hi.ln() / NOTCH_ZOOM_SPEED - floor;
			self.zooming.push(-delta.y, time, position, end);
			self.anchor = Some((at, camera.to_page(at)));
		} else {
			let center = camera.origin + room.half(camera.zoom);
			let limits = room.limits(camera.zoom);
			for (axis, notches) in self.notches.iter_mut().enumerate() {
				if delta[axis] == 0.0 {
					continue;
				}
				let (position, end) = limits.map_or((UNBOUNDED, 2.0 * UNBOUNDED), |l| {
					let (lo, hi) = (l.origin()[axis], l.max()[axis]);
					((center[axis] - lo) * camera.zoom, (hi - lo) * camera.zoom)
				});
				notches.push(delta[axis], time, position, end);
			}
		}
		if !self.scrolling.smooth {
			self.glide_notches(camera, time, false, room.zooms());
		}
	}

	/// Moves the camera by the wheel springs' share at `time` (all that is
	/// left when not `animate`), its zoom within `(lo, hi)`.
	fn glide_notches(
		&mut self,
		camera: &mut Camera,
		time: f64,
		animate: bool,
		(lo, hi): (f64, f64),
	) {
		let pan =
			DVec2::new(self.notches[0].step(time, animate), self.notches[1].step(time, animate));
		if pan != DVec2::ZERO {
			let shift = pan / camera.zoom;
			camera.origin += shift;
			if let Some((_, page)) = &mut self.anchor {
				*page += shift;
			}
		}
		let zoom = self.zooming.step(time, animate);
		if zoom != 0.0
			&& let Some((view, page)) = self.anchor
		{
			let zoom = (camera.zoom.ln() + zoom * NOTCH_ZOOM_SPEED)
				.exp()
				.clamp(lo, hi);
			*camera = Camera { origin: page - view / zoom, zoom };
		}
		if !self.zooming.active() {
			self.anchor = None;
		}
	}

	/// The camera at `zoom` showing the free center `free` (page), which it
	/// keeps for the motion to carry on from: rubber-banded past the room's
	/// limits, or stopped at them when scrolling is not elastic.
	fn show(&mut self, room: &Room, free: DVec2, zoom: f64) -> Camera {
		let free = if self.scrolling.elastic {
			free
		} else {
			room.pin(free, zoom)
		};
		self.free = Some(free);
		room.elastic(free, zoom)
	}

	/// Drops the wheel notches still gliding in (another input took over).
	const fn drop_notches(&mut self) {
		self.notches[0].clear();
		self.notches[1].clear();
		self.zooming.clear();
		self.anchor = None;
	}

	/// A zoom step by `factor` about view point `at` with no gesture around
	/// it (a pinch the host reports as Ctrl+wheel): glides there in 64 ms,
	/// compounding with the step in flight, within the room's zooms.
	pub fn zoom_step(&mut self, camera: &Camera, at: DVec2, factor: f64, time: f64, room: &Room) {
		self.clock = Some(time);
		if !factor.is_finite() || factor <= 0.0 {
			return;
		}
		self.loose = true;
		let target = self.target(camera).zoom * factor;
		self.glide_zoom(camera, at, target, time, PINCH_GLIDE_MS, room.zooms());
	}

	/// A pinch step: the fingers' center `at` and the zoom factor since the
	/// last step; `end` on lift (rubber-bands back inside the zoom limits).
	///
	/// The page point under the previous center follows the fingers, so a
	/// moving pinch pans too. Past the zoom limits the zoom stretches ever
	/// slower (a rubber band); released there it springs back, else a quick
	/// release keeps zooming and slows down. Left past the room's limits,
	/// the camera springs back inside once it rests.
	pub fn pinch(
		&mut self,
		camera: &mut Camera,
		at: DVec2,
		scale: f64,
		end: bool,
		time: f64,
		room: &Room,
	) {
		self.clock = Some(time);
		if self.pinch.is_none() {
			self.stop();
			self.drag = None;
			self.free = None;
			self.pinch = Some(Pinch { at, raw: camera.zoom, samples: Samples::default() });
		}
		self.loose = true;
		let Some(pinch) = &mut self.pinch else {
			return;
		};
		let scale = if scale.is_finite() && scale > 0.0 {
			scale
		} else {
			1.0
		};
		let page = camera.to_page(pinch.at);
		let zooms = room.zooms();
		pinch.raw = (pinch.raw * scale).clamp(MIN_ZOOM * 1e-3, MAX_ZOOM * 1e3);
		let zoom = rubber(pinch.raw, zooms);
		*camera = Camera { origin: page - at / zoom, zoom };
		pinch.at = at;
		pinch.samples.push(time, pinch.raw.ln());
		if !end {
			return;
		}
		let samples = pinch.samples;
		self.pinch = None;
		let limited = zoom.clamp(zooms.0, zooms.1);
		if limited != zoom {
			self.glide_zoom(camera, at, limited, time, FLY_MS, zooms);
			return;
		}
		let velocity = samples
			.velocity(time)
			.unwrap_or_default()
			.clamp(-ZOOM_MAX_RELEASE, ZOOM_MAX_RELEASE);
		if velocity.abs() >= ZOOM_MIN_RELEASE && !room.outside(camera) {
			self.spin = Some(Spin { anchor: at, page: camera.to_page(at), velocity });
		} else {
			self.settle(camera, time, room);
		}
	}

	/// The pinch's contacts were taken away: it ends without inertia (a
	/// rubber-banded zoom still springs back inside the limits, the camera
	/// inside the room).
	pub fn cancel_pinch(&mut self, camera: &Camera, time: f64, room: &Room) {
		let Some(pinch) = self.pinch.take() else {
			return;
		};
		self.clock = Some(time);
		let zooms = room.zooms();
		let limited = camera.zoom.clamp(zooms.0, zooms.1);
		if limited == camera.zoom {
			self.settle(camera, time, room);
		} else {
			self.glide_zoom(camera, pinch.at, limited, time, FLY_MS, zooms);
		}
	}

	/// Flies to `target` (eased; a jump when `instant`, landed by the next
	/// [`Motion::tick`]). The target's zoom is clamped to the limits; the
	/// camera stays where it lands, in the room or not, but for a room with a
	/// [`Frame`], which holds it ([`Room::hold`]).
	pub fn fly(&mut self, camera: &Camera, target: Camera, instant: bool, time: f64, room: &Room) {
		self.stop();
		self.clock = Some(time);
		self.free = None;
		self.loose = false;
		let to = if room.frame.is_some() {
			room.hold(target)
		} else {
			Camera { zoom: target.zoom.clamp(MIN_ZOOM, MAX_ZOOM), ..target }
		};
		let duration = if instant { 0.0 } else { FLY_MS };
		self.glide = Some(Glide { from: *camera, to, start: time, duration, anchor: None });
	}

	/// Advances to `time`; whether the camera is still moving. Once the
	/// user's motion ends past the room's limits, the camera springs back.
	pub fn tick(&mut self, camera: &mut Camera, time: f64, room: &Room) -> bool {
		let was = self.moving();
		let dt = self
			.clock
			.map_or_default(|clock| ((time - clock) / 1000.0).max(0.0));
		self.clock = Some(time);
		let step = dt.min(MAX_STEP_S);
		let travel = (1.0 - (-DECAY * step).exp()) / DECAY;
		let decay = (-DECAY * dt).exp();
		if let Some(glide) = self.glide {
			let t = if glide.duration > 0.0 {
				((time - glide.start) / glide.duration).clamp(0.0, 1.0)
			} else {
				1.0
			};
			let e = ease_out_cubic(t);
			let zoom = glide.from.zoom + (glide.to.zoom - glide.from.zoom) * e;
			let origin = match glide.anchor {
				Some((view, page)) => page - view / zoom,
				None => glide.from.origin + (glide.to.origin - glide.from.origin) * e,
			};
			*camera = if t >= 1.0 {
				glide.to
			} else {
				Camera { origin, zoom }
			};
			if t >= 1.0 {
				self.glide = None;
			}
		} else if let Some(spin) = &mut self.spin {
			let (lo, hi) = room.zooms();
			let zoom = (camera.zoom * (spin.velocity * travel).exp()).clamp(lo, hi);
			*camera = Camera { origin: spin.page - spin.anchor / zoom, zoom };
			spin.velocity *= decay;
			let limited = (zoom == lo && spin.velocity < 0.0) || (zoom == hi && spin.velocity > 0.0);
			if spin.velocity.abs() < ZOOM_STOP || limited {
				self.spin = None;
			}
		} else if self.velocity != DVec2::ZERO {
			let free =
				self.free.unwrap_or_else(|| room.free(camera)) - self.velocity * travel / camera.zoom;
			*camera = self.show(room, free, camera.zoom);
			if !self.scrolling.elastic {
				// Hard edges: the glide stops where it meets one.
				let held = self.free.unwrap_or(free) - free;
				for axis in 0..2 {
					if held[axis] != 0.0 {
						self.velocity[axis] = 0.0;
					}
				}
			}
			// Past the limits the glide runs into the band and stops there.
			let (decay, stop) = if room.outside(camera) {
				((-(DECAY + BOUNCE_DECAY) * dt).exp(), BOUNCE_STOP)
			} else {
				(decay, PAN_STOP)
			};
			self.velocity *= decay;
			if self.velocity.length() < stop {
				self.velocity = DVec2::ZERO;
			}
		}
		self.glide_notches(camera, time, true, room.zooms());
		if self.rest.is_some_and(|rest| time >= rest) {
			self.rest = None;
		}
		if was && !self.moving() {
			self.settle(camera, time, room);
		}
		self.moving()
	}

	/// Whether an animation is running (a glide, inertia, a pinch, wheel
	/// notches gliding in, a trackpad scroll not yet at rest).
	#[must_use]
	pub fn moving(&self) -> bool {
		self.glide.is_some()
			|| self.spin.is_some()
			|| self.pinch.is_some()
			|| self.velocity != DVec2::ZERO
			|| self.rest.is_some()
			|| self.notches.iter().any(WheelScroll::active)
			|| self.zooming.active()
	}

	/// Stops every animation where it is.
	pub const fn stop(&mut self) {
		self.glide = None;
		self.spin = None;
		self.velocity = DVec2::ZERO;
		self.rest = None;
		self.drop_notches();
	}

	/// Where `camera` lands once the eased move under way (a flight, a zoom
	/// glide) ends; `camera` itself without one.
	#[must_use]
	pub const fn landing(&self, camera: &Camera) -> Camera {
		match self.glide {
			Some(glide) => glide.to,
			None => *camera,
		}
	}

	/// Where the camera is headed: a zoom glide's destination, else the
	/// camera itself (wheel steps compound from it).
	const fn target(&self, camera: &Camera) -> Camera {
		match self.glide {
			Some(glide) if glide.anchor.is_some() => glide.to,
			_ => *camera,
		}
	}

	/// Glides to `zoom` (clamped to `(lo, hi)`) keeping the page point
	/// under view point `at` there.
	fn glide_zoom(
		&mut self,
		camera: &Camera,
		at: DVec2,
		zoom: f64,
		time: f64,
		duration: f64,
		(lo, hi): (f64, f64),
	) {
		let zoom = zoom.clamp(lo, hi);
		let page = camera.to_page(at);
		let to = Camera { origin: page - at / zoom, zoom };
		self.velocity = DVec2::ZERO;
		self.spin = None;
		self.glide =
			Some(Glide { from: *camera, to, start: time, duration, anchor: Some((at, page)) });
	}

	/// The user's motion ended at `camera`: past the room's limits it
	/// springs back inside.
	fn settle(&mut self, camera: &Camera, time: f64, room: &Room) {
		self.free = None;
		if std::mem::take(&mut self.loose) && room.outside(camera) {
			let to = room.clamp(*camera);
			self.glide =
				Some(Glide { from: *camera, to, start: time, duration: BOUNCE_MS, anchor: None });
		}
	}
}

/// Front-loaded easing: fast start, gentle landing.
fn ease_out_cubic(t: f64) -> f64 {
	1.0 - (1.0 - t).powi(3)
}

/// The zoom a pinch shows for its unclamped zoom `raw`: `raw` within the
/// limits `(lo, hi)`; past either a rubber band whose overshoot grows ever
/// slower toward [`STRETCH`] (in log space, so both ends feel alike).
fn rubber(raw: f64, (lo, hi): (f64, f64)) -> f64 {
	let band = |over: f64| over * STRETCH / (over + STRETCH);
	if raw > hi {
		hi * band((raw / hi).ln()).exp()
	} else if raw < lo {
		lo * (-band((lo / raw).ln())).exp()
	} else {
		raw
	}
}

/// The camera showing `bounds` (page) centered in a `view` (CSS px) with
/// `pad` px around it, zoomed no further in than `max_zoom`.
#[must_use]
pub fn fit(bounds: DRect, view: DVec2, pad: f64, max_zoom: f64) -> Camera {
	let room = view - DVec2::splat(2.0 * pad);
	let mut zoom = max_zoom.min(MAX_ZOOM);
	if bounds.w > 0.0 && room.x > 0.0 {
		zoom = zoom.min(room.x / bounds.w);
	}
	if bounds.h > 0.0 && room.y > 0.0 {
		zoom = zoom.min(room.y / bounds.h);
	}
	let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
	Camera { origin: bounds.center() - view * 0.5 / zoom, zoom }
}

/// The next zoom stop above (`up`) or below the current zoom.
#[must_use]
pub fn step(zoom: f64, up: bool) -> f64 {
	// A zoom a hair off a stop counts as on it.
	const SLACK: f64 = 1e-6;
	if up {
		STEPS
			.into_iter()
			.find(|&s| s > zoom * (1.0 + SLACK))
			.unwrap_or(MAX_ZOOM)
	} else {
		STEPS
			.into_iter()
			.rev()
			.find(|&s| s < zoom * (1.0 - SLACK))
			.unwrap_or(MIN_ZOOM)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const FRAME: f64 = 1000.0 / 120.0;

	/// A room no motion here reaches the limits of.
	fn open() -> Room {
		Room {
			content: Some(DRect::new(-1e9, -1e9, 2e9, 2e9)),
			view:    DVec2::new(800.0, 600.0),
			frame:   None,
		}
	}

	/// A 100-unit square of content at the origin seen in an 800×600 view:
	/// at zoom 1 the view's center stays in x −400..500, y −300..400.
	fn small() -> Room {
		Room {
			content: Some(DRect::new(0.0, 0.0, 100.0, 100.0)),
			view:    DVec2::new(800.0, 600.0),
			frame:   None,
		}
	}

	/// The view's center, page.
	fn center(camera: &Camera) -> DVec2 {
		camera.to_page(DVec2::new(400.0, 300.0))
	}

	/// Ticks from `now` until the camera rests; the time it rested at.
	fn settle(motion: &mut Motion, camera: &mut Camera, mut now: f64, room: &Room) -> f64 {
		for _ in 0..100_000 {
			now += FRAME;
			if !motion.tick(camera, now, room) {
				return now;
			}
		}
		panic!("the camera never came to rest");
	}

	#[test]
	fn zoom_keeps_the_anchor_still_and_clamps() {
		let camera = Camera { origin: DVec2::new(100.0, -40.0), zoom: 1.5 };
		let anchor = DVec2::new(320.0, 200.0);
		let page = camera.to_page(anchor);
		let zoomed = camera.zoomed_about(anchor, 4.0);
		assert!((zoomed.to_view(page) - anchor).length() < 1e-9);
		assert_eq!(camera.zoomed_about(anchor, 1e6).zoom, MAX_ZOOM);
		assert!((camera.transform().transform_point2(page) - anchor).length() < 1e-9);
	}

	#[test]
	fn the_room_reaches_a_content_size_or_half_a_view_past_the_content() {
		let room = small();
		let limits = |zoom| room.limits(zoom).expect("content");
		assert_eq!(limits(1.0), DRect::new(-400.0, -300.0, 900.0, 700.0), "half a view wins");
		assert_eq!(limits(8.0), DRect::new(-100.0, -100.0, 300.0, 300.0), "the content's size");
		let empty = Room { content: None, ..room };
		let anywhere = Camera { origin: DVec2::splat(1e7), zoom: 2.0 };
		assert!(!empty.outside(&anywhere) && empty.clamp(anywhere) == anywhere, "an empty page");
		let far = Camera { origin: DVec2::new(5000.0, -5000.0), zoom: 1.0 };
		assert!(room.outside(&far));
		let back = room.clamp(far);
		assert!(!room.outside(&back));
		assert_eq!(center(&back), DVec2::new(500.0, -300.0), "the nearest place inside");
	}

	#[test]
	fn a_drag_pans_with_the_pointer_and_a_fast_release_glides_about_v_over_k() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::ZERO, zoom: 2.0 };
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		// 8 px per 8 ms: 1000 px/s.
		for i in 1..=6 {
			motion.drag(&mut camera, DVec2::new(8.0 * f64::from(i), 0.0), 8.0 * f64::from(i), &room);
		}
		assert!((camera.origin.x + 24.0).abs() < 1e-9, "content follows the pointer");
		motion.release(&mut camera, DVec2::new(48.0, 0.0), 50.0, &room);
		assert!(motion.moving(), "a fast release glides");
		let before = camera.origin.x;
		settle(&mut motion, &mut camera, 50.0, &room);
		// v0/k = 200 view px = 100 page units at zoom 2, minus the tail
		// under the stop speed.
		let glide = before - camera.origin.x;
		assert!((glide - 100.0).abs() < 1.0, "glided {glide}");
	}

	#[test]
	fn a_release_after_resting_does_not_fling() {
		// A1: a fast 300 px drag, held still for 600 ms, then released.
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		for i in 1..=4 {
			motion.drag(&mut camera, DVec2::new(75.0 * f64::from(i), 0.0), 16.0 * f64::from(i), &room);
		}
		let rested = camera;
		motion.release(&mut camera, DVec2::new(300.0, 0.0), 664.0, &room);
		assert!(!motion.moving());
		assert!(!motion.tick(&mut camera, 680.0, &room));
		assert_eq!(camera, rested);
	}

	#[test]
	fn a_slow_release_stays_put_and_its_last_step_lands_at_once() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		for i in 1..=6 {
			motion.drag(&mut camera, DVec2::new(0.2 * f64::from(i), 0.0), 8.0 * f64::from(i), &room);
		}
		motion.release(&mut camera, DVec2::new(0.2 * 6.0, 1.0), 50.0, &room);
		assert!(!motion.moving(), "25 px/s is under the release floor");
		assert!((camera.origin.y + 1.0).abs() < 1e-9, "the release's own step applies");
	}

	#[test]
	fn inertia_is_frame_rate_independent() {
		let room = open();
		let run = |frame: f64| {
			let mut motion = Motion::default();
			let mut camera = Camera::default();
			motion.grab(&camera, DVec2::ZERO, 0.0, &room);
			for i in 1..=5 {
				let t = 10.0 * f64::from(i);
				motion.drag(&mut camera, DVec2::new(10.0, 6.0) * f64::from(i), t, &room);
			}
			motion.release(&mut camera, DVec2::new(50.0, 30.0), 50.0, &room);
			let mut now = 50.0;
			while motion.tick(&mut camera, now + frame, &room) {
				now += frame;
			}
			camera.origin
		};
		let (slow, fast) = (run(1000.0 / 60.0), run(1000.0 / 144.0));
		let travel = slow.length();
		assert!(travel > 100.0);
		assert!(slow.distance(fast) / travel < 0.01, "{slow} vs {fast}");
	}

	#[test]
	fn a_drag_past_the_room_stretches_less_and_less_and_springs_back() {
		let room = small();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(-350.0, -250.0), zoom: 1.0 };
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		// The pointer runs right: the view runs left, past x = −400.
		let mut stretch = Vec::new();
		for i in 1..=8 {
			let x = 250.0 * f64::from(i);
			motion.drag(&mut camera, DVec2::new(x, 0.0), 8.0 * f64::from(i), &room);
			stretch.push(-400.0 - center(&camera).x);
		}
		assert!(stretch[0] < 0.0, "inside the room the view follows freely");
		assert!(stretch[7] > 0.0 && stretch[7] < 800.0, "stretched, at most a view: {stretch:?}");
		let gains: Vec<f64> = stretch.array_windows().map(|&[a, b]| b - a).collect();
		assert!(gains.array_windows().skip(1).all(|&[a, b]| b < a), "ever stiffer: {gains:?}");
		// Held still, then lifted: back to the limit, no fling.
		motion.release(&mut camera, DVec2::new(2000.0, 0.0), 600.0, &room);
		assert!(motion.moving(), "springs back");
		let rested = settle(&mut motion, &mut camera, 600.0, &room);
		assert!(rested - 600.0 <= BOUNCE_MS + FRAME);
		assert!((center(&camera).x + 400.0).abs() < 1e-9, "{}", center(&camera).x);
		// A grab mid-stretch carries on from where the camera shows.
		motion.grab(&camera, DVec2::ZERO, 1000.0, &room);
		motion.drag(&mut camera, DVec2::new(300.0, 0.0), 1008.0, &room);
		let shown = center(&camera).x;
		motion.grab(&camera, DVec2::ZERO, 1010.0, &room);
		motion.drag(&mut camera, DVec2::new(0.0, 0.0), 1012.0, &room);
		assert!((center(&camera).x - shown).abs() < 1e-6, "no jump on a fresh grab");
	}

	#[test]
	fn a_fling_runs_into_the_room_limit_and_springs_back_inside() {
		let room = small();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(-350.0, -250.0), zoom: 1.0 };
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		// 4000 px/s to the right: the view heads left, fast.
		for i in 1..=6 {
			motion.drag(&mut camera, DVec2::new(32.0 * f64::from(i), 0.0), 8.0 * f64::from(i), &room);
		}
		motion.release(&mut camera, DVec2::new(192.0, 0.0), 48.0, &room);
		assert!(motion.moving());
		let mut deepest: f64 = 0.0;
		let mut now = 48.0;
		while motion.tick(&mut camera, now + FRAME, &room) {
			now += FRAME;
			deepest = deepest.max(-400.0 - center(&camera).x);
		}
		assert!(deepest > 0.0 && deepest < 200.0, "overshot a little: {deepest}");
		assert!((center(&camera).x + 400.0).abs() < 1e-9, "rests at the limit");
		assert!(now - 48.0 < 1500.0, "settles quickly: {now}");
	}

	#[test]
	fn trackpad_scrolls_pan_at_once_stretch_past_the_room_and_spring_back_once_at_rest() {
		let room = small();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(10.0, 10.0), zoom: 2.0 };
		motion.wheel(&mut camera, DVec2::ZERO, DVec2::new(-20.0, 40.0), true, false, 0.0, &room);
		assert_eq!(camera.origin, DVec2::new(0.0, 30.0), "scrolling down moves down the page");
		// Far down: stretched, still while the scroll goes on.
		for i in 1..=40 {
			let t = 8.0 * f64::from(i);
			motion.wheel(&mut camera, DVec2::ZERO, DVec2::new(0.0, 80.0), true, false, t, &room);
			assert!(motion.tick(&mut camera, t, &room), "not at rest yet");
		}
		let limit = room.limits(2.0).expect("content").max().y;
		let over = center(&camera).y - limit;
		assert!(over > 0.0 && over < 300.0, "{over}");
		let rested = settle(&mut motion, &mut camera, 320.0, &room);
		assert!(rested >= 320.0 + WHEEL_REST_MS, "waits for the scroll to rest");
		assert!((center(&camera).y - limit).abs() < 1e-9);
	}

	#[test]
	fn wheel_notches_glide_in_add_up_and_stop_at_the_room_limits() {
		let room = small();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(-350.0, -250.0), zoom: 1.0 };
		let notch = |motion: &mut Motion, camera: &mut Camera, delta: DVec2, t: f64| {
			motion.wheel(camera, DVec2::ZERO, delta, false, false, t, &room);
		};
		notch(&mut motion, &mut camera, DVec2::new(0.0, 40.0), 0.0);
		assert_eq!(camera.origin.y, -250.0, "a notch glides in");
		motion.tick(&mut camera, 30.0, &room);
		let part = camera.origin.y + 250.0;
		assert!(part > 0.0 && part < 40.0, "under way: {part}");
		notch(&mut motion, &mut camera, DVec2::new(0.0, 40.0), 30.0);
		settle(&mut motion, &mut camera, 30.0, &room);
		assert!((camera.origin.y + 170.0).abs() < 1e-9, "two notches, 80 px: {}", camera.origin.y);
		notch(&mut motion, &mut camera, DVec2::new(40.0, 0.0), 2000.0);
		settle(&mut motion, &mut camera, 2000.0, &room);
		assert!((camera.origin.x + 310.0).abs() < 1e-9, "sideways: {}", camera.origin.x);
		for i in 0..200 {
			let t = 3000.0 + 10.0 * f64::from(i);
			notch(&mut motion, &mut camera, DVec2::new(0.0, 120.0), t);
			motion.tick(&mut camera, t, &room);
		}
		settle(&mut motion, &mut camera, 5000.0, &room);
		assert!((center(&camera).y - 400.0).abs() < 1e-9, "the wheel stops at the limit");
	}

	#[test]
	fn without_smoothing_notches_land_at_once_and_without_elastic_edges_drags_stop_there() {
		let room = small();
		let mut motion = Motion::default();
		motion.set_scrolling(Scrolling { smooth: false, elastic: false });
		let mut camera = Camera { origin: DVec2::new(-350.0, -250.0), zoom: 1.0 };
		motion.wheel(&mut camera, DVec2::ZERO, DVec2::new(0.0, 40.0), false, false, 0.0, &room);
		assert_eq!(camera.origin.y, -210.0, "landed");
		assert!(!motion.moving());
		let anchor = DVec2::new(100.0, 100.0);
		let page = camera.to_page(anchor);
		let dy = -std::f64::consts::LN_2 / NOTCH_ZOOM_SPEED;
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), false, true, 10.0, &room);
		assert!((camera.zoom - 2.0).abs() < 1e-9 && camera.to_page(anchor).distance(page) < 1e-9);
		// A drag far past the left limit stops dead there, and turning back
		// moves at once.
		let mut camera = Camera { origin: DVec2::new(-350.0, -250.0), zoom: 1.0 };
		motion.grab(&camera, DVec2::ZERO, 100.0, &room);
		motion.drag(&mut camera, DVec2::new(2000.0, 0.0), 116.0, &room);
		assert!((center(&camera).x + 400.0).abs() < 1e-9, "{}", center(&camera).x);
		motion.drag(&mut camera, DVec2::new(1990.0, 0.0), 132.0, &room);
		assert!((center(&camera).x + 390.0).abs() < 1e-9, "{}", center(&camera).x);
		motion.release(&mut camera, DVec2::new(1990.0, 0.0), 700.0, &room);
		assert!(!motion.moving(), "nothing to spring back from");
	}

	#[test]
	fn an_unmeasurable_frame_keeps_the_origin_and_still_caps_zoom() {
		let view = DVec2::splat(100.0);
		let area = DRect::new(0.0, 0.0, 10.0, 10.0);
		let frame = Frame { area, pad: 0.0, max_zoom: 4.0 };
		let camera = Camera { origin: DVec2::new(11.0, -7.0), zoom: 1.0 };
		for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
			for (view, frame) in [
				(view, Frame { pad: bad, ..frame }),
				(DVec2::new(bad, view.y), frame),
				(view, Frame { area: DRect { h: bad, ..area }, ..frame }),
			] {
				let room = Room { view, frame: Some(frame), content: None };
				assert_eq!(room.zooms(), (MIN_ZOOM, 4.0));
				assert_eq!(room.hold(camera), camera);
				assert_eq!(room.hold(Camera { zoom: 8.0, ..camera }), Camera { zoom: 4.0, ..camera });
			}
		}
	}

	#[test]
	fn a_missing_zoom_cap_preserves_the_fit_and_the_global_ceiling() {
		let frame =
			Frame { area: DRect::new(0.0, 0.0, 40.0, 40.0), pad: 10.0, max_zoom: f64::NAN };
		let room = Room { view: DVec2::splat(100.0), frame: Some(frame), content: None };
		assert_eq!(room.zooms(), (2.0, MAX_ZOOM));
		let fit = Camera { origin: DVec2::splat(-5.0), zoom: 2.0 };
		assert_eq!(room.hold(Camera::default()), fit);
		assert_eq!(room.hold(Camera { zoom: f64::NAN, ..fit }), fit);
		let inside = Camera { origin: DVec2::splat(5.0), zoom: 4.0 };
		assert_eq!(room.hold(inside), inside);
		let capped = Room { frame: Some(Frame { max_zoom: 1.0, ..frame }), ..room };
		assert_eq!(capped.hold(inside), fit);
	}

	/// A frame holds the view on it: no zoom out past its fit, no pan off it
	/// and its pad; a drag past its edge stretches and springs back.
	#[test]
	fn a_frame_holds_the_view_on_it() {
		// A 400×200 picture in an 824×424 view, 12 px around: it fits at 2.
		let area = DRect::new(0.0, 0.0, 400.0, 200.0);
		let room = Room {
			content: Some(area),
			view:    DVec2::new(824.0, 424.0),
			frame:   Some(Frame { area, pad: 12.0, max_zoom: 8.0 }),
		};
		assert_eq!(room.zooms(), (2.0, 8.0));
		let fit = room.hold(Camera { origin: DVec2::new(500.0, -300.0), zoom: 0.5 });
		assert_eq!(fit, Camera { origin: DVec2::new(-6.0, -6.0), zoom: 2.0 });
		// At 4× the view (206×106 units) stays on the picture and its 3-unit pad.
		let held = room.hold(Camera { origin: DVec2::new(1000.0, 1000.0), zoom: 4.0 });
		assert_eq!(held.origin, DVec2::new(197.0, 97.0));
		let mut motion = Motion::default();
		let mut camera = held;
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		motion.drag(&mut camera, DVec2::new(-300.0, 0.0), 10.0, &room);
		assert!(camera.origin.x > 197.0, "stretched past the edge: {}", camera.origin.x);
		motion.release(&mut camera, DVec2::new(-300.0, 0.0), 400.0, &room);
		let mut t = 400.0;
		while motion.tick(&mut camera, t, &room) {
			t += 16.0;
			assert!(t < 2000.0, "it springs back in time");
		}
		assert!((camera.origin.x - 197.0).abs() < 1e-6, "{}", camera.origin.x);
	}

	#[test]
	fn flights_land_where_they_are_sent_even_out_of_the_room() {
		let room = small();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		let target = Camera { origin: DVec2::new(9000.0, 0.0), zoom: 1.0 };
		motion.fly(&camera, target, true, 0.0, &room);
		settle(&mut motion, &mut camera, 0.0, &room);
		assert_eq!(camera, target);
	}

	#[test]
	fn a_wheel_notch_zoom_glides_in_about_the_pointer_and_lands_exactly() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(40.0, -25.0), zoom: 1.0 };
		let anchor = DVec2::new(300.0, 200.0);
		let page = camera.to_page(anchor);
		// exp(ln 2) = 2: this much wheel doubles the zoom.
		let dy = -std::f64::consts::LN_2 / NOTCH_ZOOM_SPEED;
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), false, true, 0.0, &room);
		let (mut now, mut previous) = (0.0, camera.zoom);
		while motion.tick(&mut camera, now + FRAME, &room) {
			now += FRAME;
			assert!(camera.to_page(anchor).distance(page) < 1e-9, "the anchor drifted");
			assert!(camera.zoom >= previous && camera.zoom < 2.0);
			previous = camera.zoom;
		}
		assert!(now > 2.0 * FRAME, "it glided");
		assert!((camera.zoom - 2.0).abs() < 1e-9, "{}", camera.zoom);
		assert!(camera.to_page(anchor).distance(page) < 1e-9);
	}

	#[test]
	fn a_pinch_reported_as_a_wheel_glides_anchored_and_lands_on_time() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(40.0, -25.0), zoom: 1.0 };
		let anchor = DVec2::new(300.0, 200.0);
		let page = camera.to_page(anchor);
		let dy = -std::f64::consts::LN_2 / WHEEL_ZOOM_SPEED;
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), true, true, 0.0, &room);
		let frames = ((PINCH_GLIDE_MS - 1e-9) / FRAME).floor() as u32;
		for frame in 1..=frames {
			let now = f64::from(frame) * FRAME;
			assert!(motion.tick(&mut camera, now, &room), "still gliding at {now}");
			assert!(camera.to_page(anchor).distance(page) < 1e-9, "the anchor drifted");
			assert!(camera.zoom < 2.0);
		}
		assert!(!motion.tick(&mut camera, PINCH_GLIDE_MS, &room), "the glide ends on time");
		assert!((camera.zoom - 2.0).abs() < 1e-12);
		assert!(camera.to_page(anchor).distance(page) < 1e-9);
	}

	#[test]
	fn quick_wheel_steps_compound_from_the_glide_target() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		let anchor = DVec2::new(200.0, 150.0);
		let dy = -std::f64::consts::LN_2 / NOTCH_ZOOM_SPEED;
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), false, true, 0.0, &room);
		motion.tick(&mut camera, 50.0, &room);
		let mid = camera.zoom;
		assert!(mid > 1.0 && mid < 2.0);
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), false, true, 50.0, &room);
		let mut previous = camera.zoom;
		assert_eq!(previous, mid, "retargeting does not jump");
		let mut now = 50.0;
		while motion.tick(&mut camera, now + FRAME, &room) {
			now += FRAME;
			assert!(camera.zoom >= previous, "the zoom never reverses");
			previous = camera.zoom;
		}
		assert!((camera.zoom - 4.0).abs() < 1e-9, "no distance lost: {}", camera.zoom);
	}

	#[test]
	fn a_pan_during_a_zoom_glide_carries_it() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		let anchor = DVec2::new(100.0, 100.0);
		let dy = -std::f64::consts::LN_2 / WHEEL_ZOOM_SPEED;
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), true, true, 0.0, &room);
		motion.tick(&mut camera, 30.0, &room);
		let page = camera.to_page(anchor);
		motion.wheel(&mut camera, anchor, DVec2::new(24.0, 0.0), true, false, 30.0, &room);
		assert!(motion.moving(), "the pan kept the glide");
		let shifted = page + DVec2::new(24.0 / camera.zoom, 0.0);
		settle(&mut motion, &mut camera, 30.0, &room);
		assert!((camera.zoom - 2.0).abs() < 1e-9);
		assert!(camera.to_page(anchor).distance(shifted) < 1e-9, "the glide moved with the pan");
		// Mouse notches alike: a pan notch during a zoom notch moves the page
		// point the zoom keeps still, and both land in full.
		let mut camera = Camera::default();
		let dy = -std::f64::consts::LN_2 / NOTCH_ZOOM_SPEED;
		motion.wheel(&mut camera, anchor, DVec2::new(0.0, dy), false, true, 100.0, &room);
		motion.tick(&mut camera, 110.0, &room);
		let page = camera.to_page(anchor);
		motion.wheel(&mut camera, anchor, DVec2::new(24.0, 0.0), false, false, 110.0, &room);
		settle(&mut motion, &mut camera, 110.0, &room);
		assert!((camera.zoom - 2.0).abs() < 1e-9, "{}", camera.zoom);
		let moved = camera.to_page(anchor) - page;
		assert!(moved.x >= 12.0 - 1e-9 && moved.x <= 24.0 && moved.y.abs() < 1e-9, "{moved}");
	}

	#[test]
	fn a_pinch_rubber_bands_past_the_limit_and_springs_back() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::ZERO, zoom: 8.0 };
		let at = DVec2::new(400.0, 300.0);
		let page = camera.to_page(at);
		let mut zooms = Vec::new();
		for i in 0..6 {
			motion.pinch(&mut camera, at, 2.0, false, 16.0 * f64::from(i), &room);
			zooms.push(camera.zoom);
			assert!(camera.to_page(at).distance(page) < 1e-9, "the pinch is anchored");
		}
		assert!(zooms[1] > MAX_ZOOM, "stretches past the limit");
		assert!(zooms.is_sorted_by(|a, b| a < b), "keeps stretching");
		assert!(zooms[5] < MAX_ZOOM * STRETCH.exp(), "but never past the band");
		let overshoot = |i: usize| zooms[i] / zooms[i - 1];
		assert!(overshoot(5) < overshoot(2), "ever slower");
		// Held still, then lifted: springs back to the limit, anchored.
		motion.pinch(&mut camera, at, 1.0, true, 1000.0, &room);
		assert!(motion.moving());
		let mut now = 1000.0;
		while motion.tick(&mut camera, now + FRAME, &room) {
			now += FRAME;
			assert!(camera.to_page(at).distance(page) < 1e-9);
		}
		assert_eq!(camera.zoom, MAX_ZOOM);
		assert!(now - 1000.0 <= FLY_MS + FRAME);
	}

	#[test]
	fn a_pinch_that_ends_past_the_room_springs_back_inside() {
		let room = small();
		let mut motion = Motion::default();
		let mut camera = Camera { origin: DVec2::new(-350.0, -250.0), zoom: 1.0 };
		// Two fingers drag the page far left without zooming.
		for i in 0..=10 {
			let at = DVec2::new(400.0 - 150.0 * f64::from(i), 300.0);
			motion.pinch(&mut camera, at, 1.0, i == 10, 600.0 * f64::from(i), &room);
		}
		assert!(room.outside(&camera));
		settle(&mut motion, &mut camera, 6000.0, &room);
		assert!(!room.outside(&camera));
	}

	#[test]
	fn a_moving_pinch_pans_with_its_center() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		let start = DVec2::new(100.0, 100.0);
		let page = camera.to_page(start);
		motion.pinch(&mut camera, start, 1.0, false, 0.0, &room);
		let end = DVec2::new(160.0, 80.0);
		motion.pinch(&mut camera, end, 1.5, false, 16.0, &room);
		assert!((camera.zoom - 1.5).abs() < 1e-12);
		assert!(camera.to_page(end).distance(page) < 1e-9, "the page point follows the fingers");
	}

	#[test]
	fn a_quick_pinch_release_keeps_zooming_and_a_rested_one_does_not() {
		// D18: zoom inertia after the fingers lift.
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		let at = DVec2::new(300.0, 200.0);
		let page = camera.to_page(at);
		for i in 0..5 {
			motion.pinch(&mut camera, at, 1.05, false, 10.0 * f64::from(i), &room);
		}
		motion.pinch(&mut camera, at, 1.0, true, 45.0, &room);
		let released = camera.zoom;
		assert!(motion.moving(), "the zoom keeps going");
		let mut now = 45.0;
		while motion.tick(&mut camera, now + FRAME, &room) {
			now += FRAME;
			assert!(camera.to_page(at).distance(page) < 1e-9, "zoom inertia is anchored");
		}
		assert!(camera.zoom > released * 1.01, "{} after {released}", camera.zoom);

		let mut motion = Motion::default();
		let mut camera = Camera::default();
		for i in 0..5 {
			motion.pinch(&mut camera, at, 1.05, false, 10.0 * f64::from(i), &room);
		}
		motion.pinch(&mut camera, at, 1.0, true, 600.0, &room);
		assert!(!motion.moving(), "fingers rested before lifting");
	}

	#[test]
	fn a_flight_eases_out_and_an_instant_one_jumps() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		let target = Camera { origin: DVec2::new(100.0, 0.0), zoom: 2.0 };
		motion.fly(&camera, target, false, 0.0, &room);
		assert!(motion.tick(&mut camera, FLY_MS / 2.0, &room));
		// ease-out cubic at one half: 0.875, front-loaded.
		assert!((camera.origin.x - 87.5).abs() < 1e-9, "{}", camera.origin.x);
		assert!(!motion.tick(&mut camera, FLY_MS, &room));
		assert_eq!(camera, target);

		let mut camera = Camera::default();
		motion.fly(&camera, target, true, 500.0, &room);
		assert!(!motion.tick(&mut camera, 500.0, &room));
		assert_eq!(camera, target);
	}

	#[test]
	fn a_new_grab_stops_inertia() {
		let room = open();
		let mut motion = Motion::default();
		let mut camera = Camera::default();
		motion.grab(&camera, DVec2::ZERO, 0.0, &room);
		motion.drag(&mut camera, DVec2::new(40.0, 0.0), 20.0, &room);
		motion.release(&mut camera, DVec2::new(40.0, 0.0), 20.0, &room);
		assert!(motion.moving());
		motion.tick(&mut camera, 36.0, &room);
		motion.grab(&camera, DVec2::new(5.0, 5.0), 40.0, &room);
		assert!(!motion.moving());
	}

	#[test]
	fn fit_centers_the_bounds_inside_the_padding_and_caps_the_zoom() {
		let view = DVec2::new(1000.0, 800.0);
		let bounds = DRect::new(0.0, 0.0, 468.0, 100.0);
		let camera = fit(bounds, view, 32.0, MAX_ZOOM);
		assert!((camera.zoom - 2.0).abs() < 1e-9, "width-limited: {}", camera.zoom);
		assert!((camera.to_view(bounds.center()) - view * 0.5).length() < 1e-9);
		let tiny = fit(DRect::new(10.0, 10.0, 10.0, 10.0), view, 32.0, 1.0);
		assert_eq!(tiny.zoom, 1.0);
		assert!((tiny.to_view(DVec2::new(15.0, 15.0)) - view * 0.5).length() < 1e-9);
		let point = fit(DRect::new(5.0, 5.0, 0.0, 0.0), view, 32.0, 4.0);
		assert_eq!(point.zoom, 4.0, "an empty box takes the max zoom");
		let huge = fit(DRect::new(0.0, 0.0, 1e9, 1.0), view, 32.0, 1.0);
		assert_eq!(huge.zoom, MIN_ZOOM);
	}

	#[test]
	fn steps_walk_the_stops_and_stop_at_the_limits() {
		assert_eq!(step(1.0, true), 1.5);
		assert_eq!(step(1.0, false), 0.75);
		assert_eq!(step(1.2, true), 1.5);
		assert_eq!(step(1.2, false), 1.0);
		assert_eq!(step(1.0 + 1e-9, true), 1.5, "a hair off a stop is on it");
		assert_eq!(step(16.0, true), MAX_ZOOM);
		assert_eq!(step(0.1, false), MIN_ZOOM);
		assert_eq!(step(MIN_ZOOM, true), 0.1);
	}
}
