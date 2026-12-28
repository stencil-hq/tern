//! Bidirectional runs on the editor's fixed column grid. The document,
//! wrapping, and tab stops stay in source order. Tabs and inlay boxes keep
//! their columns and separate text that may reorder on either side.

use std::ops::Range;

use stencil_ui::text::{Direction, bidi_runs};

use crate::cells::{Clusters, advance, line_cols};

/// Fixed-width visual positions for a source row's bidi runs.
#[derive(Debug, Default)]
pub struct CellOrder {
	/// Nonidentity segments, sorted by source column.
	runs: Vec<Run>,
}

#[derive(Debug)]
struct Run {
	source: Range<u32>,
	visual: u32,
	rtl:    bool,
}

impl Run {
	const fn edge(&self, source: u32) -> u32 {
		self.visual
			+ if self.rtl {
				self.source.end - source
			} else {
				source - self.source.start
			}
	}

	const fn end(&self) -> u32 {
		self.visual + (self.source.end - self.source.start)
	}
}

impl CellOrder {
	/// Rebuilds the maps for a row or label that has changed.
	pub(crate) fn update(
		&mut self,
		text: &str,
		from: u32,
		display: u32,
		tab: u32,
		hints: impl Iterator<Item = u32>,
	) {
		self.runs.clear();
		// The smallest UTF-8 lead byte of a bidi trigger is 0xd6.
		if !text.bytes().any(|b| b >= 0xd6) {
			return;
		}
		let mut hints = hints.peekable();
		if hints.peek().is_none() && !text.contains('\t') {
			self.segment(text, display);
			return;
		}
		let mut col = from;
		let mut start = (0, display);
		for (at, cluster) in Clusters::from(text, 0) {
			let here = col - from + display;
			let hint = hints.next_if(|&h| h <= here).is_some();
			while hints.next_if(|&h| h <= here).is_some() {}
			let width = advance(cluster, col, tab);
			if hint || cluster == "\t" {
				self.segment(&text[start.0..at], start.1);
				start = if cluster == "\t" {
					(at + 1, here + width)
				} else {
					(at, here)
				};
			}
			col += width;
		}
		self.segment(&text[start.0..], start.1);
	}

	fn segment(&mut self, text: &str, start: u32) {
		let runs = bidi_runs(text, Direction::Ltr);
		if !runs.iter().any(|&(_, rtl)| rtl) {
			return;
		}
		let mut visual = start;
		let mut runs = runs
			.into_iter()
			.map(|(bytes, rtl)| {
				let width = line_cols(&text[bytes.clone()], 1);
				let out = (bytes.start, width, visual, rtl);
				visual += width;
				out
			})
			.collect::<smallvec::SmallVec<[_; 8]>>();
		runs.sort_unstable_by_key(|r| r.0);
		let mut source = start;
		for (_, width, visual, rtl) in runs {
			let end = source + width;
			if width > 0 && (source != visual || rtl) {
				self.runs.push(Run { source: source..end, visual, rtl });
			}
			source = end;
		}
	}

	fn run(&self, col: u32) -> Option<&Run> {
		self
			.runs
			.get(self.runs.partition_point(|r| r.source.end <= col))
			.filter(|r| r.source.contains(&col))
	}

	/// Visual left edge of an interval inside one run.
	pub(crate) fn cell(&self, col: u32, width: u32) -> u32 {
		self.run(col).map_or(col, |r| {
			r.edge(if r.rtl {
				(col + width).min(r.source.end)
			} else {
				col
			})
		})
	}

	/// Visual edge after the preceding cell, or before the first at row start.
	pub(crate) fn caret(&self, col: u32, row_start: u32) -> u32 {
		let probe = if col > row_start { col - 1 } else { col };
		self.run(probe).map_or(col, |r| r.edge(col))
	}

	/// Source column under the pointer, retaining the fraction for caret hits.
	pub(crate) fn hit(&self, col: f64) -> f64 {
		let Some(r) = self
			.runs
			.iter()
			.find(|r| col >= f64::from(r.visual) && col < f64::from(r.end()))
		else {
			return col;
		};
		if r.rtl {
			(f64::from(r.source.start) + (f64::from(r.end()) - col))
				.min(f64::from(r.source.end).next_down())
		} else {
			f64::from(r.source.start) + (col - f64::from(r.visual))
		}
	}

	/// End of the right-to-left shaping run at `col`, if any.
	pub(crate) fn rtl_end(&self, col: u32) -> Option<u32> {
		self.run(col).filter(|r| r.rtl).map(|r| r.source.end)
	}

	/// Pieces of a source range in visual columns; a selection may straddle
	/// more than one direction without including the cells between them.
	pub(crate) fn pieces(&self, mut a: u32, b: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
		let first = self.runs.partition_point(|r| r.source.end <= a);
		let mut runs = self.runs[first..].iter().peekable();
		std::iter::from_fn(move || {
			if a >= b {
				return None;
			}
			let from = a;
			match runs.peek().copied() {
				Some(run) if run.source.start <= a => {
					a = b.min(run.source.end);
					let edges = (run.edge(from), run.edge(a));
					runs.next();
					Some(if run.rtl { (edges.1, edges.0) } else { edges })
				},
				other => {
					a = other.map_or(b, |r| b.min(r.source.start));
					Some((from, a))
				},
			}
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_source_selection_can_skip_the_middle_of_a_mixed_line() {
		let mut order = CellOrder::default();
		order.update("// سلام 123\tبب", 0, 0, 4, std::iter::empty());
		assert_eq!(order.cell(3, 1), 10);
		assert_eq!(order.cell(6, 1), 7);
		assert_eq!(order.cell(8, 1), 3);
		assert_eq!(order.cell(12, 1), 13);
		assert_eq!(order.pieces(1, 5).collect::<Vec<_>>(), [(1, 3), (9, 11)]);
		assert_eq!(order.caret(4, 0), 10);
		assert_eq!(order.hit(10.75), 3.25);
		assert_eq!(order.hit(10.25), 3.75);
	}

	#[test]
	fn an_inlay_keeps_its_anchor_between_rtl_runs() {
		let mut order = CellOrder::default();
		order.update("سلام", 10, 4, 4, std::iter::once(6));
		assert_eq!(order.cell(4, 1), 5);
		assert_eq!(order.cell(6, 1), 7);
		assert_eq!(order.hit(6.75), 7.25);
	}
}
