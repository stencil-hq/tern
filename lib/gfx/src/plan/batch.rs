//! Joining draws of one pipeline that other draws came between ([`Batches`]).
//!
//! A table or list plans a background, a text, a background, a text: a
//! pipeline change and a draw each. Draws that touch no common pixel may run
//! in either order, so a draw joins an earlier one of its pipeline when it
//! overlaps none recorded in between. The instances stay where the plan
//! recorded them (glyph runs are reused from there next plan) and are put in
//! drawing order as they are uploaded. A joined draw keeps what each of its
//! draws covers ([`Part`]), so a damage rect runs only those it reaches.

use std::ops::Range;

use super::*;
use crate::canvas::bounds_reach;

/// Draws looked back over for one to join.
const LOOK_BACK: usize = 8;
/// Rectangles kept per draw to tell what it covers.
const STRIPS: u32 = 64;
/// The newest of them that may be of the row being drawn.
const ROW_STRIPS: usize = 4;
/// Ends a chain of [`Batches::spans`] or [`Batches::strips`].
const END: u32 = u32::MAX;

/// One of the draws a joined draw was made from.
#[derive(Debug)]
struct Part {
	bounds: Rect,
	/// Past its last instance; it begins where the part before it ends, the
	/// first where its draw does.
	end:    u32,
}

/// The instances of one planned draw, and the next that joined it.
#[derive(Debug)]
struct Span {
	range:  Range<u32>,
	bounds: Rect,
	next:   u32,
}

/// A draw and what joined it.
#[derive(Debug)]
struct Batch {
	draw:       Draw,
	/// Its instance ranges in `spans`, in drawing order.
	first_span: u32,
	last_span:  u32,
	/// The rectangles covering it in `strips`, newest first, and their count.
	strip:      u32,
	strips:     u32,
}

/// The drawing order of a plan's instances.
#[derive(Debug, Default)]
pub struct Batches {
	/// Ranges of `prims` in the order their draws read them.
	order:  Vec<Range<u32>>,
	/// Instances in `order`.
	len:    u32,
	/// The parts of the joined draws, which [`Draw::parts`] indexes.
	parts:  Vec<Part>,
	/// The draws of the pass being joined.
	open:   Vec<Batch>,
	spans:  Vec<Span>,
	strips: Vec<(Rect, u32)>,
}

impl Batches {
	/// The instances to upload, in order.
	pub(crate) fn instances<'a>(&self, prims: &'a [Prim]) -> impl Iterator<Item = &'a [Prim]> {
		self
			.order
			.iter()
			.map(|span| &prims[span.start as usize..span.end as usize])
	}

	/// How many instances [`Self::instances`] gives.
	pub(crate) const fn len(&self) -> usize {
		self.len as usize
	}

	/// The instance ranges `draw` issues where only what `reached` accepts
	/// shows: the runs of its parts it accepts, or its whole range when
	/// nothing joined it.
	pub(crate) fn runs(
		&self,
		draw: &Draw,
		reached: impl Fn(&Rect) -> bool + Clone,
	) -> impl Iterator<Item = Range<u32>> + Clone {
		let mut parts = self.parts[draw.parts.start as usize..draw.parts.end as usize].iter();
		let mut at = draw.range.start;
		let mut whole = draw.parts.is_empty().then(|| draw.range.clone());
		std::iter::from_fn(move || {
			let mut run = whole.take();
			for part in &mut parts {
				let start = std::mem::replace(&mut at, part.end);
				if reached(&part.bounds) {
					run.get_or_insert(start..start).end = part.end;
				} else if run.is_some() {
					break;
				}
			}
			run
		})
	}

	/// Joins the draws of each pass of `ops`, whose ranges then index the
	/// uploaded instances. `globals` are the passes', by slot.
	pub(super) fn join(&mut self, ops: &mut [Op], globals: &[Globals]) {
		self.order.clear();
		self.parts.clear();
		self.len = 0;
		for op in ops {
			match op {
				Op::Pass { draws, .. } => self.join_pass(draws),
				Op::Compose { slots, .. } => {
					for slot in slots {
						// Slots replay the same draws, and each uploads its
						// own copy of them: only of those reaching its region.
						let g = &globals[slot.globals as usize / SLOT as usize];
						slot
							.draws
							.retain(|d| bounds_reach(&d.bounds, g.origin, g.scale, slot.rect));
						self.join_pass(&mut slot.draws);
					}
				},
				_ => {},
			}
		}
	}

	fn join_pass(&mut self, draws: &mut Vec<Draw>) {
		self.spans.clear();
		self.strips.clear();
		for draw in draws.drain(..) {
			let span = self.spans.len() as u32;
			self
				.spans
				.push(Span { range: draw.range.clone(), bounds: draw.bounds, next: END });
			if let Some(at) = self.earlier(&draw) {
				let batch = &mut self.open[at];
				self.spans[batch.last_span as usize].next = span;
				batch.last_span = span;
				batch.draw.bounds = batch.draw.bounds.union(&draw.bounds);
				if batch.draw.tex == Tex::Dummy {
					batch.draw.tex = draw.tex;
				}
				cover(&mut self.strips, batch, draw.bounds);
			} else {
				let bounds = draw.bounds;
				let mut batch =
					Batch { draw, first_span: span, last_span: span, strip: END, strips: 0 };
				cover(&mut self.strips, &mut batch, bounds);
				self.open.push(batch);
			}
		}
		for Batch { mut draw, first_span, last_span, .. } in self.open.drain(..) {
			// Composites index an array of their own, uploaded as planned.
			if !draw.pipe.composites() {
				let start = self.len;
				let first_part = self.parts.len() as u32;
				let mut at = first_span;
				while let Some(Span { range, bounds, next }) = self.spans.get(at as usize) {
					self.len += range.end - range.start;
					match self.order.last_mut() {
						Some(last) if last.end == range.start => last.end = range.end,
						_ => self.order.push(range.clone()),
					}
					if first_span != last_span {
						self.parts.push(Part { bounds: *bounds, end: self.len });
					}
					at = *next;
				}
				draw.range = start..self.len;
				draw.parts = first_part..self.parts.len() as u32;
			}
			draws.push(draw);
		}
	}

	/// The batch `draw` can join: it overlaps none recorded after that one.
	fn earlier(&self, draw: &Draw) -> Option<usize> {
		if draw.pipe.composites() || !measured(&draw.bounds) {
			return None;
		}
		for (at, batch) in self.open.iter().enumerate().rev().take(LOOK_BACK) {
			let overlaps = self.overlaps(batch, &draw.bounds);
			let (a, b) = (batch.draw.tex, draw.tex);
			if batch.draw.pipe == draw.pipe
				&& measured(&batch.draw.bounds)
				&& (a == b || a == Tex::Dummy || b == Tex::Dummy)
				&& !(overlaps && two_pass(draw.pipe))
			{
				return Some(at);
			}
			if overlaps {
				return None;
			}
		}
		None
	}

	fn overlaps(&self, batch: &Batch, bounds: &Rect) -> bool {
		if !measured(&batch.draw.bounds) {
			return true;
		}
		if !batch.draw.bounds.intersects(bounds) {
			return false;
		}
		let mut at = batch.strip;
		while let Some((strip, next)) = self.strips.get(at as usize) {
			if strip.intersects(bounds) {
				return true;
			}
			at = *next;
		}
		false
	}
}

/// Whether `pipe` runs one pass over a whole draw before the next: its
/// instances must not overlap.
const fn two_pass(pipe: Pipe) -> bool {
	cfg_select! {
		windows => matches!(pipe, Pipe::TextLcd),
		_ => {
			let _ = pipe;
			false
		},
	}
}

/// Adds `bounds` to what covers `batch`: widens a recent rectangle of its
/// row, or starts another while few are kept.
fn cover(strips: &mut Vec<(Rect, u32)>, batch: &mut Batch, bounds: Rect) {
	let mut at = batch.strip;
	for _ in 0..ROW_STRIPS {
		let Some((strip, next)) = strips.get_mut(at as usize) else {
			break;
		};
		let shared = strip.bottom().min(bounds.bottom()) - strip.y.max(bounds.y);
		if shared * 2.0 >= strip.h.min(bounds.h) {
			*strip = strip.union(&bounds);
			return;
		}
		at = *next;
	}
	if batch.strips == STRIPS {
		let (strip, _) = &mut strips[batch.strip as usize];
		*strip = strip.union(&bounds);
		return;
	}
	strips.push((bounds, batch.strip));
	batch.strip = strips.len() as u32 - 1;
	batch.strips += 1;
}
