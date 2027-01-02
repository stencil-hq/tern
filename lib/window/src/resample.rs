//! Precise scrolls (trackpads, the Magic Mouse) paced by the display.
//!
//! A trackpad reports on its own clock, out of step with the display's.
//! Applied as they arrive, a 120 Hz display shows two reports' travel in one
//! frame and none in the next, and momentum reported at 60 Hz moves a
//! 120 Hz view every other frame: scrolling drawn at full frame rate still
//! looks as if it dropped frames. [`Resampler`] holds the reports back a
//! little and gives each frame the travel at its presentation time less
//! that delay, interpolated between the reports around it, as Android's
//! input resampling does (WebKit paces macOS momentum to the display for
//! the same reason): a steady swipe moves the same distance every frame.
//!
//! The delay adapts to the device and the display. A frame starts some time
//! before it presents, and the report after the newest one it has may
//! arrive just after it starts: up to a report's spacing plus its trip to
//! the app after the newest one's stamp. The delay covers the most of each
//! seen within [`WINDOW`], so a frame never runs past the reports it has
//! (it would have to stop short of where the scroll was), however the
//! device's clock drifts against the display's. It rises at once and eases
//! back by at most [`EASE`] of the time passing, a speed-up no one sees.
//!
//! Reports that begin or end a gesture or its momentum keep their order and
//! travel and go out whole once the display time passes them; the
//! `Changed` reports between them are travel only, sent as one event per
//! frame.

use std::collections::VecDeque;

use stencil_math::DVec2;
use stencil_platform::{Event, Modifiers, ScrollPhase, Vec2};

/// Longest spacing (s) of reports in one stream: a longer one is a pause,
/// which costs one uneven frame rather than a longer delay from then on.
/// Travel after a pause spreads over at most this long before its report.
const GAP: f64 = 0.025;
/// Longest delay (s): a device reporting sparser than this scrolls in its
/// own steps rather than lagging further.
const MAX_DELAY: f64 = 0.05;
/// How long (s) the delay keeps covering the worst it has seen.
const WINDOW: f64 = 1.0;
/// Share of the time passing by which the delay eases back.
const EASE: f64 = 0.02;

/// A precise [`Event::Scroll`] that happened at host time `time` (s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
	/// Host time (s) of the report or, for travel split by a frame, of the
	/// frame's display time.
	pub time: f64,
	pos:      Vec2,
	/// Scroll travel (pt, DOM sign).
	delta:    DVec2,
	phase:    ScrollPhase,
	momentum: ScrollPhase,
	mods:     Modifiers,
}

impl Report {
	/// `event` at host time `time`, when it is a precise scroll.
	pub const fn of(event: &Event, time: f64) -> Option<Self> {
		match *event {
			Event::Scroll { pos, dx, dy, precise: true, phase, momentum, mods, .. } => {
				Some(Self { time, pos, delta: DVec2::new(dx, dy), phase, momentum, mods })
			},
			_ => None,
		}
	}

	/// The scroll event that dispatches it.
	pub const fn event(&self) -> Event {
		Event::Scroll {
			pos:      self.pos,
			dx:       self.delta.x,
			dy:       self.delta.y,
			precise:  true,
			notches:  0.0,
			phase:    self.phase,
			momentum: self.momentum,
			mods:     self.mods,
		}
	}

	/// Whether it carries only travel, which frames may split: a `Changed`
	/// step of a gesture or of its momentum, or a scroll without phases.
	const fn travel(&self) -> bool {
		matches!(
			(self.phase, self.momentum),
			(ScrollPhase::Changed, ScrollPhase::None)
				| (ScrollPhase::None, ScrollPhase::Changed | ScrollPhase::None)
		)
	}

	const fn moves(&self) -> bool {
		self.delta.x != 0.0 || self.delta.y != 0.0
	}
}

/// Precise scroll reports waiting for the frames that show them.
///
/// Each frame calls [`Self::frame`] with its presentation time, then sends
/// what [`Self::next`] yields; any other event first sends everything
/// ([`Self::flush`]) so nothing overtakes it.
#[derive(Debug, Default)]
pub struct Resampler {
	/// Reports not yet sent in full, oldest first.
	queue:   VecDeque<Report>,
	/// The travel of the front report already sent.
	sent:    DVec2,
	/// Time of the last report sent in full.
	last:    f64,
	/// Time of the newest report, and whether it was travel.
	newest:  Option<(f64, bool)>,
	/// Presentation time (s) of the last frame.
	target:  f64,
	/// Host time (s) the current frame shows, never going back.
	display: f64,
	/// How long before they present frames start.
	ahead:   Peak,
	/// How long after the previous report's stamp a stream's reports
	/// arrive: their spacing plus their trip to the app.
	behind:  Peak,
	/// How far the display time runs behind the presentation time (s).
	delay:   f64,
}

impl Resampler {
	/// Queues a report that arrived at host time `arrived` (s); one stamped
	/// before the newest counts as at it.
	pub fn push(&mut self, mut report: Report, arrived: f64) {
		if let Some((newest, travel)) = self.newest {
			report.time = report.time.max(newest);
			if travel && report.travel() && report.time - newest <= GAP {
				self.behind.push(report.time, arrived - newest);
			}
		}
		self.newest = Some((report.time, report.travel()));
		self.queue.push_back(report);
	}

	/// Whether reports wait for frames.
	pub const fn pending(&self) -> bool {
		!self.queue.is_empty()
	}

	/// Starts the frame that started at host time `now` (s) to present at
	/// `target`.
	pub fn frame(&mut self, now: f64, target: f64) {
		self.ahead.push(target, target - now);
		self.ahead.expire(target - WINDOW);
		self.behind.expire(target - WINDOW);
		// Without reports lately, nothing says the delay should change.
		if let Some(behind) = self.behind.most() {
			let need = (self.ahead.most().unwrap_or(0.0) + behind).min(MAX_DELAY);
			let eased = EASE.mul_add(-(target - self.target).max(0.0), self.delay);
			self.delay = if need > self.delay {
				need
			} else {
				eased.max(need)
			};
		}
		self.target = target;
		self.display = self.display.max(target - self.delay);
	}

	/// Makes every waiting report due at once, for an event that must not
	/// overtake them.
	pub const fn flush(&mut self) {
		if let Some((newest, _)) = self.newest {
			self.display = self.display.max(newest);
		}
	}

	/// The next scroll the current frame sends: reports its display time
	/// passed, in order, with the travel between them summed into one
	/// event, then the share of the next report's travel reached so far.
	pub fn next(&mut self) -> Option<Report> {
		let mut travel: Option<Report> = None;
		while let Some(&front) = self.queue.front() {
			if front.time > self.display {
				if front.travel() {
					// `last` ≤ `display` < `front.time`: the span is never empty.
					let from = self.last.max(front.time - GAP);
					let t = ((self.display - from) / (front.time - from)).clamp(0.0, 1.0);
					let reached = front.delta * t;
					let step = reached - self.sent;
					self.sent = reached;
					add(&mut travel, Report { time: self.display, delta: step, ..front });
				}
				break;
			}
			if !front.travel() {
				// The travel before it goes first, in its own event.
				if travel.is_some_and(|t| t.moves()) {
					break;
				}
				self.queue.pop_front();
				self.last = front.time;
				return Some(front);
			}
			self.queue.pop_front();
			self.last = front.time;
			let rest = front.delta - self.sent;
			self.sent = DVec2::ZERO;
			add(&mut travel, Report { delta: rest, ..front });
		}
		travel.filter(Report::moves)
	}
}

/// The most of the values pushed since a time.
#[derive(Debug, Default)]
struct Peak(
	/// Values with their times, each larger than all after it.
	VecDeque<(f64, f64)>,
);

impl Peak {
	fn push(&mut self, at: f64, value: f64) {
		while self.0.pop_back_if(|&mut (_, v)| v <= value).is_some() {}
		self.0.push_back((at, value));
	}

	/// Forgets the values pushed before `since`.
	fn expire(&mut self, since: f64) {
		while self.0.pop_front_if(|&mut (at, _)| at < since).is_some() {}
	}

	fn most(&self) -> Option<f64> {
		self.0.front().map(|&(_, v)| v)
	}
}

/// Adds `step` to the travel a frame sends, which takes the step's time,
/// place, phases and modifiers.
fn add(travel: &mut Option<Report>, step: Report) {
	let sum = travel.map_or_default(|t| t.delta);
	*travel = Some(Report { delta: sum + step.delta, ..step });
}

#[cfg(test)]
mod tests {
	use super::*;

	fn report(time: f64, dy: f64, phase: ScrollPhase, momentum: ScrollPhase) -> Report {
		Report {
			time,
			pos: Vec2::default(),
			delta: DVec2::new(0.0, dy),
			phase,
			momentum,
			mods: Modifiers::default(),
		}
	}

	/// How long after its stamp report `i` reaches the app (s): 1–4 ms.
	fn lag(i: usize) -> f64 {
		[0.001, 0.0035, 0.002, 0.004, 0.0015, 0.003][i % 6]
	}

	/// Plays `reports` (sorted by time), each arriving [`lag`] after it was
	/// stamped, into frames presented every `refresh` s from `first` on,
	/// each starting one refresh before it presents. Returns the events of
	/// every frame.
	fn play(reports: &[Report], first: f64, refresh: f64) -> Vec<Vec<Report>> {
		let mut resampler = Resampler::default();
		let mut frames = Vec::new();
		let mut next = 0;
		let mut target = first;
		while next < reports.len() || resampler.pending() {
			while next < reports.len() && reports[next].time + lag(next) <= target - refresh {
				resampler.push(reports[next], reports[next].time + lag(next));
				next += 1;
			}
			resampler.frame(target - refresh, target);
			frames.push(std::iter::from_fn(|| resampler.next()).collect());
			target += refresh;
		}
		frames
	}

	/// A swipe at a steady `speed` (pt/s) reported about every `spacing` s,
	/// each report the travel since the one before.
	fn swipe(count: usize, spacing: f64, speed: f64) -> Vec<Report> {
		let stamp = |i: usize| {
			let jitter = [0.0, 0.0011, -0.0007, 0.0004, -0.0012][i % 5];
			(i as f64).mul_add(spacing, 1.0) + jitter
		};
		(0..count)
			.map(|i| {
				let travel = if i == 0 {
					spacing
				} else {
					stamp(i) - stamp(i - 1)
				} * speed;
				report(stamp(i), travel, ScrollPhase::Changed, ScrollPhase::None)
			})
			.collect()
	}

	fn travel(frames: &[Vec<Report>]) -> Vec<f64> {
		frames
			.iter()
			.map(|f| f.iter().map(|r| r.delta.y).sum())
			.collect()
	}

	#[test]
	fn a_steady_swipe_moves_evenly_every_frame_whatever_the_report_rate() {
		// Momentum at 60 Hz, fingers at 90 Hz and at a 120 Hz drifting
		// against the display's, on a 120 Hz display whose refreshes fall
		// anywhere between reports.
		let refresh = 1.0 / 120.0;
		for spacing in [1.0 / 60.0, 1.0 / 90.0, 1.004 / 120.0] {
			for offset in [0.0, 0.002, 0.0041, 0.006] {
				let reports = swipe(240, spacing, 720.0);
				let sent: f64 = reports.iter().map(|r| r.delta.y).sum();
				let moved = travel(&play(&reports, 1.0 + offset, refresh));
				let total: f64 = moved.iter().sum();
				assert!((total - sent).abs() < 1e-6, "all the travel arrives: {total} of {sent}");
				// Once the delay has seen the stamps' and arrivals' worst case
				// (their cycles meet every 30 reports), every frame moves the
				// swipe's speed times the refresh.
				let even = 720.0 * refresh;
				for (i, &dy) in moved.iter().enumerate().skip(72).take(150) {
					assert!((dy - even).abs() < 0.05, "frame {i} moved {dy}, not {even}: {moved:?}");
				}
			}
		}
	}

	#[test]
	fn gesture_boundaries_keep_their_order_and_travel() {
		use ScrollPhase::{Began, Changed, Ended, None};
		let reports = [
			report(1.000, 4.0, Began, None),
			report(1.008, 6.0, Changed, None),
			report(1.016, 6.0, Changed, None),
			report(1.020, 0.0, Ended, None),
			report(1.030, 9.0, None, Began),
			report(1.046, 8.0, None, Changed),
			report(1.062, 7.0, None, Changed),
			report(1.070, 0.0, None, Ended),
		];
		let sent: Vec<Report> = play(&reports, 1.0, 1.0 / 120.0)
			.into_iter()
			.flatten()
			.collect();
		let phases: Vec<_> = sent
			.iter()
			.filter(|r| !r.travel())
			.map(|r| (r.phase, r.momentum, r.delta.y))
			.collect();
		assert_eq!(phases, [
			(Began, None, 4.0),
			(Ended, None, 0.0),
			(None, Began, 9.0),
			(None, Ended, 0.0)
		]);
		let ended = sent.iter().position(|r| r.phase == Ended).unwrap();
		let fingers: f64 = sent[..ended].iter().map(|r| r.delta.y).sum();
		assert!((fingers - 16.0).abs() < 1e-9, "the fingers' travel lands before Ended: {fingers}");
		assert!(
			sent[1..ended]
				.iter()
				.all(|r| (r.phase, r.momentum) == (Changed, None))
		);
		let total: f64 = sent.iter().map(|r| r.delta.y).sum();
		assert!((total - 40.0).abs() < 1e-9, "{total}");
	}

	#[test]
	fn a_flush_sends_everything_waiting_at_once() {
		use ScrollPhase::{Changed, Ended, None};
		let mut resampler = Resampler::default();
		resampler.push(report(1.000, 5.0, Changed, None), 1.002);
		resampler.push(report(1.008, 5.0, Changed, None), 1.010);
		resampler.push(report(1.010, 0.0, Ended, None), 1.012);
		resampler.frame(1.004, 1.012);
		resampler.flush();
		let sent: Vec<_> = std::iter::from_fn(|| resampler.next())
			.map(|r| (r.phase, r.delta.y))
			.collect();
		assert_eq!(sent, [(Changed, 10.0), (Ended, 0.0)]);
		assert!(!resampler.pending());
	}

	#[test]
	fn pauses_and_ends_of_streams_do_not_add_delay() {
		let refresh = 1.0 / 120.0;
		let mut resampler = Resampler::default();
		let mut frame = 0;
		for stream in 0..20 {
			let start = f64::from(stream) * 0.3 + 1.0;
			for i in 0..10 {
				let r = report(
					f64::from(i).mul_add(0.008, start),
					5.0,
					ScrollPhase::Changed,
					ScrollPhase::None,
				);
				loop {
					let target = f64::from(frame).mul_add(refresh, 1.0);
					if target - refresh >= r.time + 0.002 {
						break;
					}
					resampler.frame(target - refresh, target);
					while resampler.next().is_some() {}
					frame += 1;
				}
				resampler.push(r, r.time + 0.002);
			}
		}
		// A stream at 120 Hz arriving 2 ms late, on frames starting a
		// refresh before they present, needs no more than two refreshes.
		assert!(resampler.delay < 0.019, "{}", resampler.delay);
	}
}
