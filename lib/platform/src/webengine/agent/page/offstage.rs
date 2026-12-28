//! A driven block needs presentation only while it shows. For a thumbnail
//! use the host's one-shot `capture`: it paints the current document even
//! with composition suppressed, owns its buffers and restores suppression
//! on success, failure or timeout. This is not a frame shown to the user.

use std::{
	cell::Cell,
	rc::Rc,
	time::{Duration, Instant},
};

use dispatch2::{DispatchQoS, DispatchQueue, DispatchTime, GlobalQueueIdentifier, MainThreadBound};
use objc2::MainThreadMarker;
use serde_json::{Value as Json, json};
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_image::{Format, Limits};

use super::{super::Incoming, Answer, Inner, Page, SCALES};
use crate::{WebViewEvent, WebViewSnapshot, dispatch::Post as _};

/// The host waits up to four seconds for a viewport capture. Bound the
/// whole request too, including queueing, decoding and any retake.
const PATIENCE: Duration = Duration::from_secs(5);

/// Release the waiter before the overview's fallback. The first frame
/// can still refresh the open overview after this deadline.
const PAINT_WAIT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Default, PartialEq)]
enum Preview {
	#[default]
	Ready,
	Blank,
	Waiting,
	Requested(Instant),
	/// The waiter heard `SnapshotFailed`. Keep the reader for a late frame.
	Late,
}

/// Frames and navigation events travel separately. Only reuse a frame
/// from before the commit if we saw it during this load, the page stayed
/// presented and the host then reported the load complete.
#[derive(Clone, Copy, Default, PartialEq)]
enum EarlyFrame {
	#[default]
	None,
	Loading,
	Drawn,
	Committed,
	Loaded,
}

type ReadStill = Box<dyn FnOnce() -> Option<WebViewSnapshot>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
	#[default]
	Normal,
	/// Wait for the old screen's surfaces. If the page comes back early,
	/// restart with the latest visibility (even a static page needs a new
	/// first frame after the screen was retired).
	Draining {
		restore: Option<bool>,
	},
	Stopped,
}

#[derive(Debug, PartialEq)]
enum Completion {
	Drop,
	Retake,
	Report(WebViewEvent),
}

#[derive(Default)]
pub(super) struct Offstage {
	stage:    Cell<Stage>,
	/// At most one outstanding request. Its start also identifies late
	/// answers from a prior request after the page moved on.
	asked:    Cell<Option<Instant>>,
	revision: Cell<u64>,
	preview:  Cell<Preview>,
	early:    Cell<EarlyFrame>,
	on_paint: Cell<Option<ReadStill>>,
}

impl Offstage {
	pub(super) fn active(&self) -> bool {
		self.stage.get() != Stage::Normal
	}

	pub(super) fn defer_visibility(&self, visible: bool) -> bool {
		if let Stage::Draining { restore: Some(_) } = self.stage.get() {
			self.stage.set(Stage::Draining { restore: Some(visible) });
		}
		self.active()
	}

	pub(super) fn reset(&self) {
		self.stage.set(Stage::Normal);
		self.cancel();
	}

	/// Leaves the offstage mode: whether a still was asked for that will not
	/// come.
	fn restore(&self, visible: bool) -> bool {
		if matches!(self.stage.get(), Stage::Draining { .. }) {
			self.stage.set(Stage::Draining { restore: Some(visible) });
		} else {
			self.stage.set(Stage::Normal);
		}
		self.cancel()
	}

	const fn drained(&self) -> Option<Stage> {
		let Stage::Draining { restore } = self.stage.get() else {
			return None;
		};
		Some(self.stage.replace(if restore.is_some() {
			Stage::Normal
		} else {
			Stage::Stopped
		}))
	}

	/// Keep demand across navigation and resize, but discard the old pixels.
	pub(super) fn invalidate(&self) {
		self.revision.set(self.revision.get().wrapping_add(1));
	}

	/// Drops the still asked for: whether one was, whose waiter is to hear
	/// that it will not come.
	pub(super) fn cancel(&self) -> bool {
		let pending = self.cancel_visible();
		self.asked.take().is_some() || pending
	}

	fn cancel_visible(&self) -> bool {
		if self.on_paint.take().is_none() {
			return false;
		}
		self.preview.replace(Preview::Waiting) != Preview::Late
	}

	pub(super) fn forget_early_frame(&self) {
		self.early.set(EarlyFrame::None);
	}

	fn request(&self, now: Instant) -> bool {
		if self
			.asked
			.get()
			.is_some_and(|at| now.duration_since(at) < PATIENCE)
		{
			// A new preview can follow an in-page change with no navigation
			// event. Share one retake, not the earlier request's pixels.
			self.invalidate();
			return false;
		}
		self.asked.set(Some(now));
		true
	}

	fn finish(
		&self,
		at: Instant,
		revision: u64,
		now: Instant,
		still: Option<WebViewSnapshot>,
	) -> Completion {
		if self.asked.get() != Some(at) {
			return Completion::Drop;
		}
		let expired = now.duration_since(at) >= PATIENCE;
		if !expired && self.revision.get() != revision {
			return Completion::Retake;
		}
		self.cancel();
		Completion::Report(
			still
				.filter(|_| !expired)
				.map_or(WebViewEvent::SnapshotFailed, WebViewEvent::Snapshot),
		)
	}
}

impl Page {
	/// Sets whether the page runs offstage. Stopping presentation gives the
	/// host back even buffers in use by the GPU, so first stop taking new
	/// frames and wait for the screen to release the ones it holds. Returns
	/// whether a still asked for offstage will not come: the caller reports
	/// it ([`WebViewEvent::SnapshotFailed`]).
	pub(crate) fn offstage(&self, active: bool, visible: bool, drained: bool) -> bool {
		let state = &self.inner.offstage;
		if active {
			state.forget_early_frame();
			self.inner.frames.set_shown(false);
			if drained {
				state.stage.set(Stage::Stopped);
				self.inner.show(false);
			} else {
				state.stage.set(Stage::Draining { restore: None });
			}
			// No frame will arrive now. Hand the demand to the host instead.
			if state.cancel_visible() {
				self.snapshot_offstage();
			}
			false
		} else {
			let unanswered = state.restore(visible);
			if drained {
				// The presenter may just have learned that the host destroyed
				// the last buffer. No further release is owed in that case.
				self.drained();
			}
			self.set_visible(visible);
			unanswered
		}
	}

	/// The app no longer holds any of the presentation's buffers.
	pub(crate) fn drained(&self) {
		let state = &self.inner.offstage;
		let Some(Stage::Draining { restore }) = state.drained() else {
			return;
		};
		self.inner.show(false);
		if let Some(visible) = restore {
			self.inner.show(visible);
		} else if let Some(at) = state.asked.get() {
			self.inner.capture_still(at);
		}
	}

	/// Read the presenter only after it shows the committed document.
	/// Multiple requests before its first paint share the same still.
	pub(crate) fn snapshot(&self, read: impl FnOnce() -> Option<WebViewSnapshot> + 'static) {
		if self.snapshot_offstage() {
			return;
		}
		let inner = &self.inner;
		let state = &inner.offstage;
		match state.preview.get() {
			Preview::Ready => inner.report_snapshot(read()),
			Preview::Blank => inner.report_snapshot(None),
			Preview::Waiting | Preview::Requested(_) | Preview::Late => {
				if !inner.shown.get() || inner.seen.borrow().failed {
					inner.report_snapshot(None);
				} else if state.early.get() == EarlyFrame::Loaded {
					state.on_paint.take();
					state.preview.set(Preview::Ready);
					inner.report_snapshot(read());
				} else {
					state.on_paint.set(Some(Box::new(read)));
					if !matches!(state.preview.get(), Preview::Requested(_)) {
						inner.arm_still_timeout();
					}
				}
			},
		}
	}

	/// Handles a request for a native still, or leaves it to the presenter
	/// if the page has a screen.
	pub(crate) fn snapshot_offstage(&self) -> bool {
		let state = &self.inner.offstage;
		if !matches!(state.stage.get(), Stage::Stopped | Stage::Draining { restore: None }) {
			return false;
		}
		let at = Instant::now();
		if state.request(at) && state.stage.get() == Stage::Stopped {
			self.inner.capture_still(at);
		}
		true
	}
}

impl Inner {
	fn report_snapshot(&self, still: Option<WebViewSnapshot>) {
		self.report(still.map_or(WebViewEvent::SnapshotFailed, WebViewEvent::Snapshot));
	}

	pub(super) fn start_load(&self) {
		self.offstage.invalidate();
		self
			.offstage
			.early
			.set(if self.shown.get() && !self.offstage.active() {
				EarlyFrame::Loading
			} else {
				EarlyFrame::None
			});
	}

	pub(super) fn load_progress(&self, progress: f64) {
		let early = &self.offstage.early;
		if progress >= 1.0 {
			early.set(match early.get() {
				EarlyFrame::Committed | EarlyFrame::Loaded => EarlyFrame::Loaded,
				_ => EarlyFrame::None,
			});
		} else if matches!(early.get(), EarlyFrame::None | EarlyFrame::Loaded)
			&& self.shown.get()
			&& !self.offstage.active()
		{
			// The host also reports loads started by the page itself.
			early.set(EarlyFrame::Loading);
		}
	}

	pub(super) fn wait_for_paint(&self, blank: bool) {
		self.drop_visible_still();
		let early = &self.offstage.early;
		early.set(if !blank && early.get() == EarlyFrame::Drawn {
			EarlyFrame::Committed
		} else {
			EarlyFrame::None
		});
		self.offstage.preview.set(if blank {
			// A blank document need not send any frame to replace the old one.
			Preview::Blank
		} else {
			self.frames.committed(Instant::now());
			Preview::Waiting
		});
	}

	/// Start the clock only when a visible page is asked for a still. Time
	/// spent hidden says nothing about which document the presenter holds.
	fn arm_still_timeout(&self) {
		let Some(block) = self.block() else {
			self.drop_visible_still();
			return;
		};
		let (heard, wake) = self.host.waker();
		let asked = Instant::now();
		self.offstage.preview.set(Preview::Requested(asked));
		let when = DispatchTime::try_from(PAINT_WAIT).unwrap_or(DispatchTime::NOW);
		let queued = DispatchQueue::main().post_after(when, move || {
			if heard.send(Incoming::StillDue { block, asked }).is_ok() {
				wake.wake();
			}
		});
		if queued.is_err() {
			self.expire_still(asked);
		}
	}

	pub(in super::super) fn expire_still(&self, through: Instant) {
		if self.shown.get()
			&& matches!(self.offstage.preview.get(), Preview::Requested(asked) if asked <= through)
		{
			if self.offstage.early.get() == EarlyFrame::Loaded {
				self.offstage.preview.set(Preview::Ready);
				if let Some(read) = self.offstage.on_paint.take() {
					self.report_snapshot(read());
				}
			} else {
				self.offstage.preview.set(Preview::Late);
				self.report_snapshot(None);
			}
		}
	}

	pub(super) fn drop_visible_still(&self) {
		if self.offstage.cancel_visible() {
			self.report_snapshot(None);
		}
	}

	/// A script can draw into about:blank without another navigation. A
	/// real frame makes it readable, but is not a navigation notification.
	pub(super) fn frame_shown(&self, block: u32, at: Instant) {
		match self.offstage.early.get() {
			EarlyFrame::Loading => self.offstage.early.set(EarlyFrame::Drawn),
			EarlyFrame::Committed | EarlyFrame::Loaded => self.offstage.forget_early_frame(),
			EarlyFrame::None | EarlyFrame::Drawn => {},
		}
		let first = self.frames.painted(block, at);
		let preview = self.offstage.preview.replace(Preview::Ready);
		if first && preview != Preview::Blank {
			self.report(WebViewEvent::Painted);
		}
		if let Some(read) = self.offstage.on_paint.take() {
			let still = read();
			if preview != Preview::Late || still.is_some() {
				self.report_snapshot(still);
			}
		}
	}

	/// The page is gone or failed: a still asked for never comes.
	pub(super) fn drop_still(&self) {
		if self.offstage.cancel() {
			self.report(WebViewEvent::SnapshotFailed);
		}
	}

	fn finish_still(self: &Rc<Self>, at: Instant, revision: u64, still: Option<WebViewSnapshot>) {
		match self.offstage.finish(at, revision, Instant::now(), still) {
			Completion::Drop => {},
			Completion::Retake => self.capture_still(at),
			Completion::Report(event) => self.report(event),
		}
	}

	fn capture_still(self: &Rc<Self>, at: Instant) {
		let revision = self.offstage.revision.get();
		if at.elapsed() >= PATIENCE {
			self.finish_still(at, revision, None);
			return;
		}
		let this = Rc::downgrade(self);
		let captured = move |answer: Answer| {
			let Some(page) = this
				.upgrade()
				.filter(|p| p.offstage.asked.get() == Some(at))
			else {
				return;
			};
			// Don't decode an answer we already know cannot be used.
			if page.offstage.revision.get() != revision || at.elapsed() >= PATIENCE {
				page.finish_still(at, revision, None);
				return;
			}
			let Ok(answer) = answer else {
				page.finish_still(at, revision, None);
				return;
			};
			let mtm = MainThreadMarker::new().expect("the main thread hears the host");
			let target = MainThreadBound::new(this, mtm);
			DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
				DispatchQoS::UserInitiated,
			))
			.post(move || {
				let still = decode(&answer);
				DispatchQueue::main().post(move || {
					let mtm = MainThreadMarker::new().expect("the main queue");
					let Some(page) = target.into_inner(mtm).upgrade() else {
						return;
					};
					page.finish_still(at, revision, still);
				});
			});
		};
		let scale = self.scale.get().clamp(SCALES.0, SCALES.1);
		self.send("capture", json!({ "format": "png", "scale": scale }), Some(Box::new(captured)));
	}
}

fn decode(answer: &Json) -> Option<WebViewSnapshot> {
	let bytes = STANDARD.decode(answer.get("data")?.as_str()?).ok()?;
	// The host's largest frame is 16384 device pixels on a side.
	let limits = Limits { side: 16384, pixels: 16384 * 16384 };
	let image = stencil_image::decode(Format::Png, &bytes, limits)
		.ok()?
		.premultiply();
	Some(WebViewSnapshot { width: image.width, height: image.height, rgba: image.into_bytes() })
}

#[cfg(test)]
mod tests {
	use stencil_color::Rgba8;

	use super::*;

	fn pixel() -> WebViewSnapshot {
		WebViewSnapshot { width: 1, height: 1, rgba: vec![255; 4] }
	}

	#[test]
	fn overlapping_previews_retake_after_in_page_changes_without_parallel_captures() {
		let state = Offstage::default();
		let at = Instant::now();
		assert!(state.request(at));
		let later = at + Duration::from_millis(320);
		assert!(!state.request(later));
		assert!(!state.request(later));
		assert_eq!(state.finish(at, 0, later, Some(pixel())), Completion::Retake);
		assert_eq!(
			state.finish(at, state.revision.get(), later, Some(pixel())),
			Completion::Report(WebViewEvent::Snapshot(pixel()))
		);
	}

	#[test]
	fn a_failed_still_releases_the_waiter_and_allows_an_immediate_retry() {
		let state = Offstage::default();
		let at = Instant::now();
		assert!(state.request(at));
		assert_eq!(state.finish(at, 0, at, None), Completion::Report(WebViewEvent::SnapshotFailed));
		assert!(state.request(at + Duration::from_millis(1)));
		assert_eq!(state.finish(at, 0, at, Some(pixel())), Completion::Drop);
	}

	#[test]
	fn a_still_crossing_navigation_cannot_publish_the_previous_page() {
		let state = Offstage::default();
		let at = Instant::now();
		assert!(state.request(at));
		let old = state.revision.get();
		state.invalidate();
		assert_eq!(state.finish(at, old, at, Some(pixel())), Completion::Retake);
		assert_eq!(
			state.finish(at, state.revision.get(), at, Some(pixel())),
			Completion::Report(WebViewEvent::Snapshot(pixel()))
		);
		assert_eq!(state.finish(at, old, at, None), Completion::Drop);
	}

	#[test]
	fn late_answers_cannot_consume_new_demand_or_follow_a_closed_page() {
		let state = Offstage::default();
		let at = Instant::now();
		let next = at + PATIENCE;
		assert!(state.request(at));
		assert_eq!(
			state.finish(at, 0, next, Some(pixel())),
			Completion::Report(WebViewEvent::SnapshotFailed)
		);
		assert!(state.request(next));
		assert_eq!(state.finish(at, 0, next, None), Completion::Drop);
		state.reset();
		assert_eq!(state.finish(next, 0, next, Some(pixel())), Completion::Drop);
	}

	#[test]
	fn restoring_during_gpu_retirement_waits_for_the_last_release() {
		let state = Offstage::default();
		state.stage.set(Stage::Draining { restore: None });
		let at = Instant::now();
		assert!(state.request(at));
		assert!(state.restore(false), "the still asked for does not come");
		assert!(state.defer_visibility(true));
		assert_eq!(state.drained(), Some(Stage::Draining { restore: Some(true) }));
		assert!(!state.active());
		assert_eq!(state.drained(), None);
		assert_eq!(state.finish(at, 0, at, Some(pixel())), Completion::Drop);
	}

	#[test]
	fn hidden_release_cancels_captures_and_does_not_stop_the_next_presentation() {
		for stage in [Stage::Stopped, Stage::Draining { restore: None }] {
			let state = Offstage::default();
			state.stage.set(stage);
			let at = Instant::now();
			assert!(state.request(at));
			assert!(state.restore(false), "the still asked for does not come");
			if stage != Stage::Stopped {
				assert_eq!(state.drained(), Some(Stage::Draining { restore: Some(false) }));
			}
			assert_eq!(state.finish(at, 0, at, Some(pixel())), Completion::Drop);
			assert!(!state.defer_visibility(true));
		}
	}

	#[test]
	fn hosted_stills_are_premultiplied_and_bad_images_are_dropped() {
		let mut png = Vec::new();
		stencil_image::encode_png(2, 1, &[Rgba8([200, 100, 0, 128]); 2], &mut png).unwrap();
		let still = decode(&json!({ "data": STANDARD.encode(&png) })).unwrap();
		assert_eq!((still.width, still.height), (2, 1));
		assert_eq!(still.rgba, [100, 50, 0, 128, 100, 50, 0, 128]);
		assert!(decode(&json!({ "data": "AQID" })).is_none());
	}
}
