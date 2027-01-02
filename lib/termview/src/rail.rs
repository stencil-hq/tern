//! The turn rail's scrubber: a finger that rests [`HOLD_MS`] on the
//! scrollbar's track of a chat (its marks, [`Grid::set_marks`]) grabs it,
//! and its drag scrubs through the turns. The track widens (`.tv-bar.scrub`),
//! a knob follows the finger 1:1 with a bubble naming the turn under it
//! (its label, "turn N of M"), and the view jumps to each turn the knob
//! reaches; lifting narrows the track again. The host feels the grab and
//! every turn crossed ([`crate::TermAction::Scrubbed`]).
//!
//! Before the hold the finger is a plain one: a drag pans the transcript
//! as one anywhere on the grid does, and a tap on a tick glides to its
//! mark as a press does, on the lift instead of the touch-down
//! ([`stencil_kit::rail::tap`]), unless another mark's took its place by
//! then. Pointers that don't touch the screen keep the rail's press, thumb
//! drag and paging.

use std::sync::Arc;

use stencil_kit::rail::{self as overview, Hit};
use stencil_math::Vec2;
use stencil_term::{SurfaceId, Terminal};
use stencil_ui::{
	Document, Event, NodeId, TimerId,
	css::{Property as P, Transform},
};

use crate::{Grid, GridNode, TermAction, Tick, lend};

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
#[derive(Clone, Debug)]
pub struct Finger {
	/// Where it touched down (viewport px).
	start:  Vec2,
	/// Its last y (viewport px).
	y:      f32,
	/// It moved past the touch slop before the hold: a pan.
	panned: bool,
	/// It held: the rail is grabbed and its drag scrubs.
	held:   bool,
	/// The hold's timer, until it fires or the finger pans or lifts.
	timer:  Option<TimerId>,
	/// The mark whose tick it touched down on, which a tap glides to: its
	/// block and [`crate::Mark::id`].
	tap:    Option<(SurfaceId, Arc<str>)>,
	/// The mark scrubbing last took the view to: its block and
	/// [`crate::Mark::id`].
	on:     Option<(SurfaceId, Arc<str>)>,
}

/// A press on the track: a finger on a chat's rail starts waiting for the
/// hold and is taken here (true); anything else is the track's own press.
pub fn down(doc: &mut Document, root: NodeId, ev: &Event) -> bool {
	if !doc.direct(ev.pointer) {
		return false;
	}
	let Some(mut node) = doc.take_state::<GridNode>(root) else {
		return false;
	};
	if node.grid.track.tick_at.is_empty() {
		doc.set_state(root, node);
		return false;
	}
	let grid = &mut node.grid;
	grid.scrolling.glide = None;
	grid.scrolling.motion.clear();
	grid.fingers.coast = None;
	if let Some(timer) = grid.track.finger.as_ref().and_then(|f| f.timer) {
		doc.cancel_timer_for(root, timer);
	}
	let timer = doc.after_for(root, HOLD_MS, move |doc| hold(doc, root));
	let tap = tapped(doc, grid, ev.y).map(|t| (t.key, Arc::clone(&t.id)));
	grid.track.finger = Some(Finger {
		start: Vec2::new(ev.x, ev.y),
		y: ev.y,
		panned: false,
		held: false,
		timer: Some(timer),
		tap,
		on: None,
	});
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
		if finger.panned {
			return;
		}
		finger.held = true;
		let y = finger.y;
		doc.add_class(grid.track.bar, "scrub");
		grid.show_bar(doc);
		seek(doc, grid, term, y);
		grabbed = true;
	});
	if grabbed {
		doc.emit(root, TermAction::Scrubbed(Scrub::Grab));
	}
}

/// A move of the finger on the rail (true: it was one): scrubs once held,
/// else pans the transcript past the slop (and gives up the hold).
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
		let dy = finger.y - ev.y;
		finger.y = ev.y;
		if finger.held {
			turned = seek(doc, grid, term, ev.y);
			grid.show_bar(doc);
		} else {
			let start = finger.start;
			let slop = doc.host_config().tuning.touch_slop;
			if !finger.panned && Vec2::new(ev.x, ev.y).distance(start) > slop {
				finger.panned = true;
				if let Some(timer) = finger.timer.take() {
					doc.cancel_timer_for(root, timer);
				}
			}
			if finger.panned {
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
/// narrow, a tap on a tick glides to its mark while the tick there is still
/// that mark's.
pub fn up(doc: &mut Document, root: NodeId) -> bool {
	let mut handled = false;
	lend(doc, root, |grid, doc, term| {
		let Some(finger) = grid.track.finger.take() else {
			return;
		};
		handled = true;
		if let Some(timer) = finger.timer {
			doc.cancel_timer_for(root, timer);
		}
		if finger.held {
			doc.remove_class(grid.track.bar, "scrub");
		} else if !finger.panned
			&& let Some(term) = term
			&& let Some((key, id)) = finger.tap
			&& let Some(tick) = tapped(doc, grid, finger.start.y)
			&& tick.key == key
			&& tick.id == id
		{
			let index = tick.index;
			grid.glide_to(doc, term, key, index, false);
		}
		grid.show_bar(doc);
	});
	handled
}

/// The tick a finger's tap at viewport y `y` is on.
fn tapped<'a>(doc: &Document, grid: &'a Grid, y: f32) -> Option<&'a Tick> {
	match overview::tap(doc, grid.track.bar, y)? {
		Hit::Mark(i) => grid.track.tick_at.get(i),
		_ => None,
	}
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

/// Names a scrub's turn anew once the ticks are placed, as they may have been
/// renamed or regrouped, or more loaded above: the bubble stays with the mark
/// the view is at, names the turn nearest the knob once that mark is gone,
/// and closes when none is left. The view stays until the finger moves.
pub fn rename(ui: &mut Document, grid: &mut Grid) {
	let Some(finger) = grid.track.finger.as_ref().filter(|f| f.held) else {
		return;
	};
	let y = finger.y - overview::track_rect(ui, grid.track.bar).y;
	match turn(grid, finger).or_else(|| nearest(grid, y)) {
		Some(n) => name(ui, grid, n),
		None => cancel(ui, grid),
	}
}

/// Puts the knob at viewport y `y` on the track and, when the tick nearest
/// it is another than before, names its turn in the bubble and jumps the
/// view there (true).
fn seek(ui: &mut Document, grid: &mut Grid, term: &mut Terminal, y: f32) -> bool {
	// The grip hangs from the bar's top, the track its padding further in.
	let top = ui.rect(grid.track.bar).raw().y;
	let track = overview::track_rect(ui, grid.track.bar);
	let y = (y - track.y).clamp(0.0, track.h.max(0.0));
	ui.style(grid.track.grip.el)
		.set(P::Transform, Transform::translate_y(track.y - top + y));
	let nearest = nearest(grid, y);
	let Some(finger) = &grid.track.finger else {
		return false;
	};
	let (Some(n), true) = (nearest, nearest != turn(grid, finger)) else {
		return false;
	};
	name(ui, grid, n);
	let Tick { key, index, ref id, .. } = grid.track.tick_at[n];
	let on = Some((key, Arc::clone(id)));
	if let Some(finger) = &mut grid.track.finger {
		finger.on = on;
	}
	if let Some(to) = grid.mark_scroll(key, index, false) {
		grid.scroll_to(ui, term, to);
	}
	true
}

/// The tick of the turn `finger` scrubbed to: its mark's own, else the one
/// before it, which its mark shares. `None` before the first and once that
/// mark is gone.
fn turn(grid: &Grid, finger: &Finger) -> Option<usize> {
	let (key, id) = finger.on.as_ref()?;
	let block = grid.surfaces.blocks.iter().find(|b| b.key == *key)?;
	let at = block.marks.iter().position(|m| m.id == *id)?;
	grid
		.track
		.tick_at
		.iter()
		.rposition(|t| t.key == *key && t.index <= at)
}

/// The tick nearest `y` px down the track.
fn nearest(grid: &Grid, y: f32) -> Option<usize> {
	grid
		.track
		.tick_at
		.iter()
		.enumerate()
		.min_by(|(_, a), (_, b)| (a.y - y).abs().total_cmp(&(b.y - y).abs()))
		.map(|(i, _)| i)
}

/// Names tick `n`'s turn in the bubble.
fn name(ui: &mut Document, grid: &Grid, n: usize) {
	let tick = &grid.track.tick_at[n];
	ui.set_text(grid.track.grip.title, &tick.label);
	// Counted in turns, also where a tick stands for a topic of several.
	let (mut turn, mut total) = (tick.index + 1, 0);
	for &(_, at) in &grid.surfaces.anchors {
		if at == tick.key {
			turn += total;
		}
		total += grid
			.surfaces
			.blocks
			.iter()
			.find(|b| b.key == at)
			.map_or(0, |b| b.marks.len());
	}
	ui.set_text(grid.track.grip.sub, &stencil_i18n::tr!("grid.turn_of", turn = turn, total = total));
}
