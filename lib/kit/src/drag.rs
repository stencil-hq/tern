//! Shared pointer drag mechanics; hosts own visuals and model changes.
//!
//! Native system drags leave the window and are driven by the operating
//! system after the initial arm; only their in-window target handling is here.

use stencil_math::Vec2;
use stencil_ui::{Document, NodeId, ScrollBehavior, TimerId};

pub mod window;

/// The axes on which a press must travel before lifting.
#[derive(Clone, Copy, Debug)]
pub enum Axis {
	/// Distance in both axes.
	Both,
	/// Vertical distance only.
	Vertical,
	/// Horizontal distance only.
	Horizontal,
}

/// A press waiting to cross a movement threshold.
#[derive(Clone, Copy, Debug)]
pub struct Arm {
	start:     Vec2,
	threshold: f32,
	axis:      Axis,
	active:    bool,
}

impl Arm {
	/// Arms a press at viewport coordinates with the given threshold and axes.
	pub const fn new(start: Vec2, threshold: f32, axis: Axis) -> Self {
		Self { start, threshold, axis, active: false }
	}

	/// Whether this press has become a drag.
	pub const fn active(self) -> bool {
		self.active
	}

	/// Updates a press, returning true once the drag is active.
	pub fn advance(&mut self, point: Vec2) -> bool {
		if self.active {
			return true;
		}
		let delta = point - self.start;
		let distance = match self.axis {
			Axis::Both => delta.length(),
			Axis::Vertical => delta.y.abs(),
			Axis::Horizontal => delta.x.abs(),
		};
		self.active = distance >= self.threshold;
		self.active
	}
}

/// Captures the pointer on an element which survives the drag.
pub fn capture(doc: &mut Document, node: NodeId) {
	doc.set_pointer_capture(node);
}

/// The outcome of a drag, carrying the host's drag state in either case.
pub enum Finish<T> {
	/// Commit the host's current drop target.
	Commit(T),
	/// Cancel without committing a drop.
	Cancel(T),
}

/// Dispatches a drag outcome to host callbacks and an optional accessibility
/// hook.
///
/// Hosts without an existing live region may omit `announce`.
pub fn finish<A, T>(
	app: &mut A,
	outcome: Finish<T>,
	on_commit: impl FnOnce(&mut A, T),
	on_cancel: impl FnOnce(&mut A, T),
	announce: Option<fn(&mut A, &str)>,
) {
	match outcome {
		Finish::Commit(state) => {
			on_commit(app, state);
			if let Some(announce) = announce {
				announce(app, &stencil_i18n::tr!("drag.complete"));
			}
		},
		Finish::Cancel(state) => {
			on_cancel(app, state);
			if let Some(announce) = announce {
				announce(app, &stencil_i18n::tr!("drag.canceled"));
			}
		},
	}
}

/// A position relative to a drop target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
	/// Before the target.
	Before,
	/// Inside the target.
	Into,
	/// After the target.
	After,
}

/// Resolves a coordinate against a row, reserving `inside` of its size for
/// into.
pub fn row_zone(position: f32, start: f32, size: f32, inside: f32) -> Zone {
	let middle = start + size / 2.0;
	let half = size * inside.clamp(0.0, 1.0) / 2.0;
	if half == 0.0 {
		if position < middle {
			Zone::Before
		} else {
			Zone::After
		}
	} else if position <= middle - half {
		Zone::Before
	} else if position >= middle + half {
		Zone::After
	} else {
		Zone::Into
	}
}

/// Hit-tests a viewport point and lets the host resolve the hit to a drop
/// target.
pub fn target<T>(
	doc: &mut Document,
	point: Vec2,
	resolve: impl FnOnce(&mut Document, NodeId) -> Option<T>,
) -> Option<T> {
	let node = doc.hit_test(point.x, point.y)?;
	resolve(doc, node)
}

/// Computes edge scroll speed in viewport pixels per tick.
pub fn edge_speed(y: f32, top: f32, height: f32, zoom: f32, band: f32, max: f32) -> f32 {
	let (above, below) = ((y - top) / zoom, (top + height - y) / zoom);
	zoom
		* if above < band {
			-max * ((band - above) / band).min(1.0)
		} else if below < band {
			max * ((band - below) / band).min(1.0)
		} else {
			0.0
		}
}

/// Edge-scroll speed and the single scheduled tick for a drag.
#[derive(Clone, Copy, Debug, Default)]
pub struct AutoScroll {
	speed: f32,
	timer: Option<TimerId>,
	/// The node the pending tick is scheduled on, for [`Self::stop`].
	owner: Option<NodeId>,
}

impl AutoScroll {
	/// Updates the speed and schedules a tick on `owner` when one is needed.
	pub fn update(
		&mut self,
		doc: &mut Document,
		owner: NodeId,
		speed: f32,
		tick: impl FnOnce(&mut Document) + 'static,
	) {
		self.speed = speed;
		if speed != 0.0 && self.timer.is_none() && doc.contains(owner) {
			self.owner = Some(owner);
			self.timer = Some(doc.after_for(owner, 16.0, tick));
		}
	}

	/// Marks a tick as fired and returns its current speed.
	pub const fn tick(&mut self) -> f32 {
		self.timer = None;
		self.speed
	}

	/// Stops scrolling and cancels a pending tick.
	pub fn stop(&mut self, doc: &mut Document) {
		self.speed = 0.0;
		if let Some(timer) = self.timer.take()
			&& let Some(owner) = self.owner.take()
		{
			doc.cancel_timer_for(owner, timer);
		}
	}
}

/// Scrolls one drag tick along the chosen axis, returning whether it moved.
pub fn scroll_axis(doc: &mut Document, scroller: NodeId, speed: f32, axis: Axis) -> bool {
	let (left, top) = {
		let s = doc.node(scroller).scroll;
		(s.x, s.y)
	};
	let (x, y) = match axis {
		Axis::Horizontal => (left + speed, top),
		Axis::Vertical | Axis::Both => (left, top + speed),
	};
	doc.scroll_to(scroller, x, y, ScrollBehavior::Auto);
	doc.node(scroller).scroll != Vec2::new(left, top)
}

/// Scrolls one vertical drag tick and returns whether the scroller moved.
pub fn scroll(doc: &mut Document, scroller: NodeId, speed: f32) -> bool {
	scroll_axis(doc, scroller, speed, Axis::Vertical)
}
