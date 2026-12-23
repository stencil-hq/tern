//! The turn rail's scrubber: a finger that rests [`HOLD_MS`] on the
//! scrollbar's track of a chat (its marks, [`Grid::set_marks`]) grabs it,
//! and its drag scrubs through the turns. The track widens (`.tv-bar.scrub`),
//! a knob follows the finger 1:1 with a bubble naming the turn under it
//! (its label, "turn N of M"), and the view jumps to each turn the knob
//! reaches; lifting narrows the track again. The host feels the grab and
//! every turn crossed ([`crate::TermAction::Scrubbed`]).
//!
//! Phone chats also grab on drag and open the prompt sheet on tap. Other
//! grids pan before the hold and glide to a tapped tick. Desktop pointers
//! keep the rail's press, thumb drag and paging.

use stencil_kit::rail::{self as overview, Hit};
use stencil_term::Terminal;
use stencil_ui::{
	Document, Event, NodeId, TimerId,
	css::{Property as P, Transform},
};

use crate::{Grid, GridNode, TermAction, Tick, Touch, lend};

/// How long a finger rests on the rail before it grabs it (ms).
const HOLD_MS: f64 = 300.0;

/// What a scrub of the turn rail tells its host
/// ([`crate::TermAction::Scrubbed`]), which may pair it with a haptic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scrub {
	/// The finger held long enough: the rail is grabbed.
	Grab,
	/// The knob reached another turn and the view jumped to it.
	Turn,
}

/// The scrubber's elements in the track (`.tv-grip`): the knob and the
/// bubble beside it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Grip {
	/// `.tv-grip`, moved to the finger by a `transform`.
	pub el:    NodeId,
	/// The bubble's first line: the turn's label.
	pub title: NodeId,
	/// The bubble's second line: "turn N of M".
	pub sub:   NodeId,
}

/// A finger on the rail.
#[derive(Clone, Copy, Debug)]
pub struct Finger {
	/// Its travel; past the touch slop before the hold it is a pan.
	touch:           Touch,
	/// It held: the rail is grabbed and its drag scrubs.
	held:            bool,
	/// The hold's timer, until it fires or the finger pans or lifts.
	timer:           Option<TimerId>,
	/// The tick the knob is on while scrubbing.
	pub(crate) turn: Option<usize>,
}

/// A press on the track: a finger on a chat's rail starts waiting for the
/// hold and is taken here (true); anything else is the track's own press.
pub fn down(doc: &mut Document, root: NodeId, ev: &Event) -> bool {
	let Some(mut node) = doc.take_state::<GridNode>(root) else {
		return false;
	};
	if node.grid.track.tick_at.is_empty() || (!doc.direct(ev.pointer) && !node.grid.track.phone) {
		doc.set_state(root, node);
		return false;
	}
	let grid = &mut node.grid;
	grid.scrolling.glide = None;
	grid.scrolling.motion.clear();
	let caught = grid.fingers.coast.take().is_some() && grid.fingers.inline.is_some();
	if let Some(timer) = grid.track.finger.and_then(|f| f.timer) {
		doc.cancel_timer_for(root, timer);
	}
	// On a phone ([`Grid::set_touch`]) a finger that lands on a coasting
	// transcript only stops it: neither its rest nor its lift asks for more,
	// though a drag still takes the dashes.
	let timer = (!caught).then(|| doc.after_for(root, HOLD_MS, move |doc| hold(doc, root)));
	grid.track.finger = Some(Finger { touch: Touch::new(ev), held: false, timer, turn: None });
	grid.show_bar(doc);
	doc.set_state(root, node);
	true
}

/// The finger rested: the rail widens, the knob lands under it and the
/// view goes to the turn there.
fn hold(doc: &mut Document, root: NodeId) {
	let mut grabbed = false;
	lend(doc, root, |grid, doc, term| {
		let Some(term) = term else {
			return;
		};
		let Some(finger) = &mut grid.track.finger else {
			return;
		};
		finger.timer = None;
		if finger.touch.panned {
			return;
		}
		finger.held = true;
		let y = finger.touch.y;
		doc.add_class(grid.track.bar, "scrub");
		grid.show_bar(doc);
		seek(doc, grid, term, y);
		grabbed = true;
	});
	if grabbed {
		doc.emit(root, TermAction::Scrubbed(Scrub::Grab));
	}
}

/// A drag grabs a phone chat's rail, elsewhere it pans until held.
pub fn moved(doc: &mut Document, root: NodeId, ev: &Event) -> bool {
	let mut handled = false;
	let mut turned = false;
	lend(doc, root, |grid, doc, term| {
		let Some(term) = term else {
			return;
		};
		let Some(finger) = &mut grid.track.finger else {
			return;
		};
		handled = true;
		let panned = finger.touch.panned;
		let dy = finger.touch.track(ev, doc.host_config().tuning.touch_slop);
		if finger.held {
			turned = seek(doc, grid, term, ev.y);
			grid.show_bar(doc);
		} else {
			if !panned && finger.touch.panned {
				if let Some(timer) = finger.timer.take() {
					doc.cancel_timer_for(root, timer);
				}
				// A sideways drag is the system's Back.
				let start = finger.touch.start;
				let along = (ev.y - start.y).abs() > (ev.x - start.x).abs();
				if grid.track.phone && along {
					finger.held = true;
					doc.add_class(grid.track.bar, "scrub");
					turned = seek(doc, grid, term, ev.y);
					grid.show_bar(doc);
					return;
				}
			}
			if finger.touch.panned {
				super::wheel::scroll_by(doc, grid, term, ev, dy, true);
			}
		}
	});
	if turned {
		doc.emit(root, TermAction::Scrubbed(Scrub::Turn));
	}
	handled
}

/// The finger lifted (true: it was one on the rail): a scrub lets the rail
/// narrow, a tap on a tick glides to its mark.
pub fn up(doc: &mut Document, root: NodeId, ev: &Event) -> bool {
	let mut handled = false;
	lend(doc, root, |grid, doc, term| {
		let Some(finger) = grid.track.finger.take() else {
			return;
		};
		handled = true;
		// A tap lifts while the hold still waits.
		let tap = finger.timer.is_some();
		if let Some(timer) = finger.timer {
			doc.cancel_timer_for(root, timer);
		}
		if finger.held {
			doc.remove_class(grid.track.bar, "scrub");
		} else if finger.touch.panned {
			// It scrolled the transcript, so on a phone its flick coasts on as
			// one there does.
			if grid.fingers.inline.is_some() {
				grid.fingers.coast = finger.touch.flick(doc, ev);
			}
		} else if tap && grid.track.phone {
			doc.emit(root, TermAction::Prompts);
		} else if tap
			&& let Some(term) = term
			&& let Some(Hit::Mark(i)) = overview::tap(doc, grid.track.bar, ev.y)
			&& let Some(&Tick { key, index, .. }) = grid.track.tick_at.get(i)
		{
			grid.glide_to(doc, term, key, index, false);
		}
		grid.show_bar(doc);
	});
	handled
}

/// The system took the finger away: the rail lets go where it is.
pub fn cancel(ui: &mut Document, grid: &mut Grid) {
	let Some(finger) = grid.track.finger.take() else {
		return;
	};
	if let Some(timer) = finger.timer {
		ui.cancel_timer_for(grid.root, timer);
	}
	ui.remove_class(grid.track.bar, "scrub");
}

/// Puts the knob at viewport y `y` on the track and, when the tick nearest
/// it is another than before, names its turn in the bubble and jumps the
/// view there (true).
fn seek(ui: &mut Document, grid: &mut Grid, term: &mut Terminal, y: f32) -> bool {
	// The grip hangs from the bar's top, the track its padding further in.
	let top = ui.rect(grid.track.bar).raw().y;
	let track = overview::track_rect(ui, grid.track.bar);
	let y = (y - track.y).clamp(0.0, track.h.max(0.0));
	let inset = 28.0_f32.min(track.h.max(0.0) / 2.0);
	let grip = y.clamp(inset, (track.h - inset).max(inset));
	ui.style(grid.track.grip.el)
		.set(P::Transform, Transform::translate_y(track.y - top + grip));
	let nearest = grid
		.track
		.tick_at
		.iter()
		.enumerate()
		.min_by(|(_, a), (_, b)| (a.y - y).abs().total_cmp(&(b.y - y).abs()))
		.map(|(i, _)| i);
	let Some(finger) = &mut grid.track.finger else {
		return false;
	};
	let (Some(n), true) = (nearest, nearest != finger.turn) else {
		return false;
	};
	finger.turn = Some(n);
	let tick = &grid.track.tick_at[n];
	let (key, index) = (tick.key, tick.index);
	ui.set_text(grid.track.grip.title, &tick.label);
	let of = grid.track.tick_at.len();
	ui.set_text(grid.track.grip.sub, &stencil_i18n::tr!("grid.turn_of", turn = n + 1, total = of));
	if let Some(to) = grid.mark_scroll(key, index, false) {
		grid.jump_to(ui, term, to);
	}
	true
}
