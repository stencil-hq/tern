//! How a file block's toolbar gives way to a narrow block, one step at a
//! time: the location drops whole folder crumbs from its middle (`work ›
//! … › files ›`), then the facts (`Ln 12, Col 4`, `1920 × 1080`) hide, the
//! folders shorten to nothing, back/forward hide, and the mode control
//! folds into one toggle button. The file name ellipsizes last (CSS), so
//! the mode control and `⋯` never leave the bar.
//!
//! The parts' natural widths are measured once per content change (one
//! forced layout with every part shown, [`measure`]), each folder crumb
//! with its chevron; after that a resize costs a compare and, when the
//! room changed, picking the crumbs that fit ([`shorten`]) and a few class
//! toggles.

use stencil_ui::{Document, NodeId};

/// Geist's tabular digit advance (em): the facts set in sans with
/// `tabular-nums`, and what changes their length is mostly digits (`Ln 9`
/// → `Ln 10`), so a length change converts to width without a layout.
const DIGIT_ADV: f32 = 0.6;
/// A cell of the facts (11.5px, `.ed-facts` in `file.css`).
const FACT_CELL: f32 = 11.5 * DIGIT_ADV;
/// Rounding the measured widths may cost (px): a part this much too wide
/// still fits.
const SLACK: f32 = 0.5;

/// How far the toolbar gives way, least first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
	/// Everything shows.
	#[default]
	Whole,
	/// The facts hide (`no-facts`).
	NoFacts,
	/// Back and forward hide too (`no-nav`).
	NoNav,
	/// The mode control folds into its toggle (`compact-mode`).
	Compact,
}

impl Step {
	/// Every step, least giving way first.
	const ALL: [Self; 4] = [Self::Whole, Self::NoFacts, Self::NoNav, Self::Compact];

	/// Sets the toolbar's classes for this step.
	pub fn apply(self, ui: &mut Document, bar: NodeId) {
		ui.toggle_class(bar, "no-facts", self != Self::Whole);
		ui.toggle_class(bar, "no-nav", matches!(self, Self::NoNav | Self::Compact));
		ui.toggle_class(bar, "compact-mode", self == Self::Compact);
	}
}

/// The toolbar's parts [`measure`] reads.
pub struct Parts {
	/// `.ed-bar`.
	pub bar:      NodeId,
	/// The back button (forward follows it).
	pub back:     NodeId,
	/// `.ed-loc`.
	pub loc:      NodeId,
	/// `.ed-step`s: each folder crumb with the chevron after it, outermost
	/// first.
	pub steps:    Vec<NodeId>,
	/// `.ed-gap`: `…` and its chevron, standing in for the folders left out.
	pub gap:      NodeId,
	/// `.ed-facts`.
	pub facts:    NodeId,
	/// `.ed-modes`, the mode control's slot.
	pub modes:    NodeId,
	/// `.ed-mode-t`, the folded mode control.
	pub toggle:   NodeId,
	/// The Python selector slot before `⋯`.
	pub language: NodeId,
	/// `⋯`, the bar's last part but for `close`.
	pub more:     NodeId,
	/// A block's close button after `⋯`
	/// ([`FileView::add_close`](crate::FileView::add_close)).
	pub close:    Option<NodeId>,
}

/// The toolbar's natural widths in the bar's CSS px (unzoomed), each part
/// with the gap after it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Widths {
	/// What never gives way: the padding, the location without its
	/// folders, the chips, the view's tools and `⋯`.
	pub rest:    f32,
	/// Each folder crumb with its chevron, outermost first.
	pub steps:   Vec<f32>,
	/// `…` with its chevron.
	pub gap:     f32,
	/// The facts, as measured.
	pub facts:   f32,
	/// The facts' length (cells) when measured.
	pub cells:   usize,
	/// Back and forward.
	pub nav:     f32,
	/// The mode control.
	pub modes:   f32,
	/// The mode control folded into its toggle.
	pub compact: f32,
	/// Whether the close button showed (counted in `rest`).
	pub close:   bool,
}

/// Which folder crumbs a room shows: the first `lead`, then `…` when
/// `gap`, then the last `tail`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trail {
	/// Folders shown from the start.
	pub lead: usize,
	/// `…` stands in for the folders between.
	pub gap:  bool,
	/// Folders shown from the end.
	pub tail: usize,
}

impl Trail {
	/// All `n` folders.
	pub const fn all(n: usize) -> Self {
		Self { lead: n, gap: false, tail: 0 }
	}

	/// Whether folder `i` of `n` shows.
	pub const fn shows(self, i: usize, n: usize) -> bool {
		i < self.lead || i + self.tail >= n
	}
}

/// How the toolbar fits a room: its step and the folders shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
	/// How far it gives way.
	pub step:  Step,
	/// The folder crumbs shown ([`shorten`]).
	pub trail: Trail,
}

impl Widths {
	/// The width the toolbar needs at `step`, the folders aside, with facts
	/// `facts` wide.
	fn base(&self, step: Step, facts: f32) -> f32 {
		match step {
			Step::Whole => self.rest + facts + self.nav + self.modes,
			Step::NoFacts => self.rest + self.nav + self.modes,
			Step::NoNav => self.rest + self.modes,
			Step::Compact => self.rest + self.compact,
		}
	}

	/// The folders at their shortest before the facts hide: `…` and the
	/// last folder (all of them when that is narrower).
	fn tail(&self) -> f32 {
		let all: f32 = self.steps.iter().sum();
		self
			.steps
			.last()
			.map_or_default(|last| all.min(self.gap + last))
	}

	/// The least giving way that fits `room` with facts `cells` long, and
	/// the folder crumbs that fit the room left.
	pub fn fit(&self, room: f32, cells: usize) -> Fit {
		// Facts of another length than measured: their width follows from
		// the difference (an empty slot has no box, measured or not).
		#[expect(clippy::cast_precision_loss, reason = "a few dozen cells")]
		let facts = if self.facts > 0.0 && cells > 0 {
			(self.facts + (cells as f32 - self.cells as f32) * FACT_CELL).max(0.0)
		} else {
			0.0
		};
		// Whole keeps the last folder; the later steps may shorten the
		// folders to nothing.
		let tail = self.tail();
		let need = |step: Step| self.base(step, facts) + if step == Step::Whole { tail } else { 0.0 };
		let step = Step::ALL
			.into_iter()
			.find(|&step| need(step) <= room + SLACK)
			.unwrap_or(Step::Compact);
		Fit { step, trail: shorten(&self.steps, self.gap, room - self.base(step, facts)) }
	}
}

/// Folder crumbs `steps` wide (`gap`: the `…` standing in for those left
/// out) in `room`, cut only between crumbs: all of them, else the last
/// folder after `…` with as many leading folders as fit, then more
/// trailing ones (the last first). Short of room: `…` and the last folder,
/// then `…`, then nothing.
pub fn shorten(steps: &[f32], gap: f32, room: f32) -> Trail {
	let n = steps.len();
	let Some(&last) = steps
		.last()
		.filter(|_| steps.iter().sum::<f32>() > room + SLACK)
	else {
		return Trail::all(n);
	};
	let mut used = gap + last;
	if used > room + SLACK {
		return Trail { lead: 0, gap: gap <= room + SLACK, tail: 0 };
	}
	let (mut lead, mut tail) = (0, 1);
	while lead + tail < n && used + steps[lead] <= room + SLACK {
		used += steps[lead];
		lead += 1;
	}
	while lead + tail < n && used + steps[n - 1 - tail] <= room + SLACK {
		used += steps[n - 1 - tail];
		tail += 1;
	}
	Trail { lead, gap: true, tail }
}

/// Request natural widths, then collect them on the next post-layout fit.
/// The caller keeps the whole toolbar visible until the measurement lands.
pub fn measure(ui: &mut Document, p: &Parts) -> Option<Widths> {
	if !ui.has_class(p.bar, "measure") {
		ui.add_class(p.bar, "measure");
		ui.wake_at(ui.now);
		return None;
	}
	let widths = read(ui, p);
	ui.remove_class(p.bar, "measure");
	widths
}

/// Reads the widths off the measuring layout, in the bar's CSS px (window
/// px over its `zoom`, so they hold at any zoom).
fn read(ui: &Document, p: &Parts) -> Option<Widths> {
	let has = |n: NodeId| ui.node(n).layout().has_box;
	if !has(p.bar) || !has(p.loc) || !has(p.more) {
		return None;
	}
	let z = ui.node(p.bar).style().computed.zoom();
	let x = |n: NodeId| ui.offset_in(n, p.bar)[0] / z;
	let w = |n: NodeId| if has(n) { ui.box_size(n).w / z } else { 0.0 };
	// A part runs from its left edge to the next shown part's (the gap
	// between them goes with it).
	let span = |part: NodeId, next: &[NodeId]| {
		if !has(part) {
			return 0.0;
		}
		next
			.iter()
			.copied()
			.find(|&n| has(n))
			.map_or_else(|| w(part), |n| x(n) - x(part))
	};
	let nav = if has(p.back) {
		x(p.loc) - x(p.back)
	} else {
		0.0
	};
	let facts = span(p.facts, &[p.modes, p.toggle, p.language, p.more]);
	let modes = span(p.modes, &[p.toggle, p.language, p.more]);
	let compact = span(p.toggle, &[p.language, p.more]);
	let steps: Vec<f32> = p.steps.iter().map(|&s| w(s)).collect();
	let gap = w(p.gap);
	let close = p.close.filter(|&n| has(n));
	let last = close.unwrap_or(p.more);
	let l = ui.node(p.bar).layout();
	let whole = x(last) + w(last) + (l.padding.right + l.border.right) / z;
	Some(Widths {
		rest: whole - nav - facts - modes - compact - steps.iter().sum::<f32>() - gap,
		steps,
		gap,
		facts,
		cells: 0,
		nav,
		modes,
		compact,
		close: close.is_some(),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A bar with 200 px that never give way, 90 px facts of 12 cells,
	/// 56 px of history buttons, a 140 px mode control and a 30 px toggle.
	const W: Widths = Widths {
		rest:    200.0,
		steps:   Vec::new(),
		gap:     20.0,
		facts:   90.0,
		cells:   12,
		nav:     56.0,
		modes:   140.0,
		compact: 30.0,
		close:   false,
	};

	/// `work › src › tern › files ›`: 50, 40, 50 and 60 px.
	fn folders() -> Widths {
		Widths { steps: vec![50.0, 40.0, 50.0, 60.0], ..W }
	}

	#[test]
	fn gives_way_facts_then_history_then_the_mode_control() {
		// Whole keeps `… › files ›`: 80 px.
		let w = folders();
		let whole = 486.0 + 80.0;
		assert_eq!(w.fit(whole, 12).step, Step::Whole);
		assert_eq!(w.fit(whole - 1.0, 12).step, Step::NoFacts);
		assert_eq!(w.fit(396.0, 12).step, Step::NoFacts);
		assert_eq!(w.fit(395.0, 12).step, Step::NoNav);
		assert_eq!(w.fit(340.0, 12).step, Step::NoNav);
		assert_eq!(w.fit(339.0, 12).step, Step::Compact);
		// Narrower still, the toggle stays (the name ellipsizes).
		assert_eq!(w.fit(100.0, 12).step, Step::Compact);
	}

	#[test]
	fn facts_follow_their_length() {
		// Four cells shorter: the facts fit ~26 px sooner.
		assert_eq!(W.fit(460.0, 8).step, Step::Whole);
		assert_eq!(W.fit(460.0, 12).step, Step::NoFacts);
		// No facts: nothing to hide first.
		let none = Widths { facts: 0.0, cells: 0, ..W };
		assert_eq!(none.fit(396.0, 0).step, Step::Whole);
	}

	#[test]
	fn the_folders_take_the_room_left() {
		// Past the facts' step, what is left of the room goes to the
		// folders, cut between crumbs.
		assert_eq!(folders().fit(396.0 + 130.0, 12), Fit {
			step:  Step::NoFacts,
			trail: Trail { lead: 1, gap: true, tail: 1 },
		});
		assert_eq!(folders().fit(396.0 + 80.0, 12), Fit {
			step:  Step::NoFacts,
			trail: Trail { lead: 0, gap: true, tail: 1 },
		});
	}

	#[test]
	fn folders_drop_from_the_middle() {
		let steps = [50.0, 40.0, 50.0, 60.0];
		assert_eq!(shorten(&steps, 20.0, 200.0), Trail::all(4));
		// The last folder after `…`, then leading folders, then more
		// trailing ones.
		assert_eq!(shorten(&steps, 20.0, 199.0), Trail { lead: 2, gap: true, tail: 1 });
		assert_eq!(shorten(&steps, 20.0, 130.0), Trail { lead: 1, gap: true, tail: 1 });
		assert_eq!(shorten(&[90.0, 10.0, 20.0], 20.0, 50.0), Trail { lead: 0, gap: true, tail: 2 });
		// Short of room: `…` and the last folder, `…`, nothing.
		assert_eq!(shorten(&steps, 20.0, 80.0), Trail { lead: 0, gap: true, tail: 1 });
		assert_eq!(shorten(&steps, 20.0, 79.0), Trail { lead: 0, gap: true, tail: 0 });
		assert_eq!(shorten(&steps, 20.0, 19.0), Trail::default());
		// No folders: nothing to cut.
		assert_eq!(shorten(&[], 20.0, 0.0), Trail::all(0));
	}

	#[test]
	fn a_trail_shows_its_ends() {
		let t = Trail { lead: 1, gap: true, tail: 2 };
		let shown: Vec<bool> = (0..5).map(|i| t.shows(i, 5)).collect();
		assert_eq!(shown, [true, false, false, true, true]);
		assert!((0..3).all(|i| Trail::all(3).shows(i, 3)));
		assert!(!(0..3).any(|i| Trail::default().shows(i, 3)));
	}
}
