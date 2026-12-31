//! Joining draws of one pipeline that other draws came between ([`Batches`]).
//!
//! A table or list plans a background, a text, a background, a text: a
//! pipeline change and a draw each. Draws that touch no common pixel may run
//! in either order, so a draw joins an earlier one of its pipeline when it
//! overlaps none recorded in between. The instances stay where the plan
//! recorded them (glyph runs are reused from there next plan) and are put in
//! drawing order as they are uploaded.

use std::ops::Range;

use super::*;

/// Draws looked back over for one to join.
const LOOK_BACK: usize = 8;
/// Rectangles kept per draw to tell what it covers.
const STRIPS: u32 = 64;
/// The newest of them that may be of the row being drawn.
const ROW_STRIPS: usize = 4;
/// Ends a chain of [`Batches::spans`] or [`Batches::strips`].
const END: u32 = u32::MAX;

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
	/// The draws of the pass being joined.
	open:   Vec<Batch>,
	spans:  Vec<(Range<u32>, u32)>,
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

	/// The instance at `at` in drawing order, as [`Draw::range`] counts them.
	pub(crate) fn instance<'a>(&self, prims: &'a [Prim], mut at: u32) -> Option<&'a Prim> {
		for span in &self.order {
			let len = span.end - span.start;
			if at < len {
				return prims.get((span.start + at) as usize);
			}
			at -= len;
		}
		None
	}

	/// How many instances [`Self::instances`] gives.
	pub(crate) const fn len(&self) -> usize {
		self.len as usize
	}

	/// Joins the draws of each pass of `ops`, whose ranges then index the
	/// uploaded instances.
	pub(super) fn join(&mut self, ops: &mut [Op]) {
		self.order.clear();
		self.len = 0;
		for op in ops {
			match op {
				Op::Pass { draws, .. } => self.join_pass(draws),
				Op::Compose { slots, .. } => {
					for slot in slots {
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
			self.spans.push((draw.range.clone(), END));
			if let Some(at) = self.earlier(&draw) {
				let batch = &mut self.open[at];
				self.spans[batch.last_span as usize].1 = span;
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
		for Batch { mut draw, first_span, .. } in self.open.drain(..) {
			// Composites index an array of their own, uploaded as planned.
			if !draw.pipe.composites() {
				let start = self.len;
				let mut at = first_span;
				while let Some((span, next)) = self.spans.get(at as usize) {
					self.len += span.end - span.start;
					match self.order.last_mut() {
						Some(last) if last.end == span.start => last.end = span.end,
						_ => self.order.push(span.clone()),
					}
					at = *next;
				}
				draw.range = start..self.len;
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
