//! Two code views side by side as one diff ([`CodeHandle::compare`]).
//!
//! One view **leads**: it diffs its text against the other's
//! ([`git::Changes`], with no pause after edits) and hands the result over,
//! mirrored, so both sides mark the same hunks. Each side pads the hunks it
//! has fewer lines of with blank rows after its own, and the rows only the
//! leader has (a completion's lines, the inline AI prompt) are blank rows on
//! the other side: a visual row holds the same place in both.
//!
//! With equal rows one scroll offset lines both views up. Every layout hands
//! the offset it settled on to the other view within the same call, whatever
//! scrolled it, so the sides never show a frame apart. The view being laid
//! out is lent out meanwhile, which ends the exchange there.
//!
//! While compared, a view neither wraps, folds nor pins scope headers (each
//! would change one side's rows alone), and keeps its diff when the host sets
//! the file's git bases. Past the inline diff's limits
//! ([`git::Changes::capped`]) nothing is padded and the sides scroll apart.
//!
//! Where two sides don't fit, one view shows the diff alone
//! ([`CodeHandle::unify`]): the other version's lines are phantom rows in
//! it, the removed ones above the added ones.

use std::ops::Range;

use stencil_textbuf::Rope;

use crate::{CodeHandle, CodeView, Document, WrapMode, git};

/// Which version of the text a compared view shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
	/// The version before.
	Old,
	/// The version after.
	New,
}

impl Side {
	/// The other side.
	pub const fn other(self) -> Self {
		match self {
			Self::Old => Self::New,
			Self::New => Self::Old,
		}
	}
}

/// A compared view's half of the diff.
pub(crate) struct Compare {
	/// The version it shows.
	pub(crate) side:   Side,
	/// Its text is diffed here; the other view follows.
	lead:              bool,
	/// The other view.
	partner:           CodeHandle,
	/// Blank rows standing for rows only the leader shows (a follower's).
	blanks:            Vec<(usize, u32)>,
	/// What the follower was last handed.
	sent:              Option<Sent>,
	/// The offsets (vertical, horizontal) both views last agreed on.
	at:                (f64, f64),
	/// Where the host wants lines wrapped, once no longer compared.
	pub(crate) wrap:   WrapMode,
	/// Whether the host wants scope headers pinned, once no longer compared.
	pub(crate) sticky: bool,
}

/// What a follower's marks and rows were made from.
#[derive(PartialEq)]
struct Sent {
	/// [`git::Changes::revision`].
	revision: u64,
	/// The rows only the leader shows.
	extra:    Vec<(usize, u32)>,
}

/// A change's place in a compared view ([`CodeView::compared_changes`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ChangePlace {
	/// Its index in [`CodeView::hunks`].
	pub index:  usize,
	/// Its top below the viewport's top, CSS px of the view.
	pub top:    f32,
	/// The height of its rows on the longer side.
	pub height: f32,
}

/// Where line `line` of the diffed text is in its base: the line itself
/// moved by the changes above it, within a change its counterpart.
fn across(hunks: &[git::Hunk], line: usize) -> usize {
	let i = hunks.partition_point(|h| h.new.start <= line);
	let Some(h) = i.checked_sub(1).map(|i| &hunks[i]) else {
		return line;
	};
	if line >= h.new.end {
		h.old.end + (line - h.new.end)
	} else {
		(h.old.start + (line - h.new.start)).min(h.old.end)
	}
}

/// The blank rows a side needs under its half of `hunk` to be as tall as the
/// other's: the line they come before, and how many.
fn padding(hunk: &git::Hunk) -> Option<(usize, u32)> {
	let missing = hunk.old.len().checked_sub(hunk.new.len())?;
	(missing > 0).then_some((hunk.new.end, missing as u32))
}

impl CodeHandle {
	/// Shows this view and `other` as the two sides of one diff, this one as
	/// `side`: it leads, `other`'s text is what it is compared with. Again
	/// after `other`'s text changed. False when either is gone or its
	/// document is lent out.
	pub fn compare(self, ui: &mut stencil_ui::Document, other: Self, side: Side) -> bool {
		let Some(base) = other.with(ui, |ui, view, doc| {
			view.start_compare(ui, doc, side.other(), None, self);
			doc.text.snapshot()
		}) else {
			return false;
		};
		self
			.with(ui, |ui, view, doc| view.start_compare(ui, doc, side, Some(base), other))
			.is_some()
	}

	/// Shows this view as `side` of a diff with `other`'s text in this view
	/// alone, `other`'s lines inline ([`Self::compare`] puts them side by
	/// side again). False when either is gone or its document is lent out.
	pub fn unify(self, ui: &mut stencil_ui::Document, other: Self, side: Side) -> bool {
		let Some(base) = other.with(ui, |ui, view, doc| {
			view.end_compare(ui, doc);
			doc.text.snapshot()
		}) else {
			return false;
		};
		self
			.with(ui, |ui, view, doc| view.start_unified(ui, doc, side, base))
			.is_some()
	}

	/// Follows edits to the text of `other`, which this view leads in a diff
	/// ([`Self::compare`], [`Self::unify`]). False when either is gone or its
	/// document is lent out.
	pub fn rebase(self, ui: &mut stencil_ui::Document, other: Self) -> bool {
		let Some((base, hunks)) = other.with(ui, |_, view, doc| {
			view.catch_up(doc);
			let hunks = view.compare.is_some().then(|| view.hunks().to_vec());
			(doc.text.snapshot(), hunks)
		}) else {
			return false;
		};
		self
			.with(ui, |ui, view, doc| {
				view.catch_up(doc);
				view.git.changes.rebase(base, hunks.as_deref());
				view.rail.marks_key = None;
				let now = ui.now;
				view.pull_git(ui, doc, now);
				view.sync_phantoms(true);
				view.layout(ui, doc);
			})
			.is_some()
	}
}

impl CodeView {
	/// Becomes `side` of a diff with `partner`; `base` (the leader's): the
	/// text it diffs against.
	fn start_compare(
		&mut self,
		ui: &mut stencil_ui::Document,
		doc: &Document,
		side: Side,
		base: Option<Rope>,
		partner: CodeHandle,
	) {
		self.catch_up(doc);
		self.close_peek(ui);
		self.close_hover(ui);
		self.text.map.unfold(|_, _| true);
		let lead = base.is_some();
		let (wrap, sticky) = self
			.compare
			.as_ref()
			.map_or((self.text.wrap, self.text.sticky_scroll), |c| (c.wrap, c.sticky));
		self.unified = None;
		self.close_hunk_bar(ui);
		self.git.changes.set_live(lead);
		self.git.changes.set_bases(base.map(git::Bases::only));
		self.compare = Some(Compare {
			side,
			lead,
			partner,
			blanks: Vec::new(),
			sent: None,
			at: (self.offset(), self.scroll.x),
			wrap,
			sticky,
		});
		self.set_sticky_scroll(ui, sticky);
		self.set_wrap(ui, doc, wrap);
		self.rail.marks_key = None;
		self.sync_phantoms(true);
		self.layout(ui, doc);
	}

	/// Stops being a side of a side-by-side diff: wraps and pins scope
	/// headers as its host wants again. The changes stay.
	fn end_compare(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		if let Some(c) = self.compare.take() {
			self.set_sticky_scroll(ui, c.sticky);
			self.set_wrap(ui, doc, c.wrap);
		}
	}

	/// Shows the whole diff as `side`, against `base`.
	fn start_unified(
		&mut self,
		ui: &mut stencil_ui::Document,
		doc: &Document,
		side: Side,
		base: Rope,
	) {
		self.catch_up(doc);
		self.close_peek(ui);
		self.end_compare(ui, doc);
		self.unified = Some(side);
		self.git.changes.set_live(true);
		self.git.changes.set_bases(Some(git::Bases::only(base)));
		self.rail.marks_key = None;
		self.sync_phantoms(true);
		self.layout(ui, doc);
	}

	/// The phantom rows of `hunk`'s base lines shown inline: the line they
	/// come before, and how many. A unified diff's old side has them (the
	/// added lines) under its own.
	pub(crate) fn base_rows(&self, hunk: &git::Hunk) -> (usize, u32) {
		if self.unified == Some(Side::Old) {
			(hunk.new.end, hunk.old.len() as u32)
		} else {
			git::phantom_rows(hunk)
		}
	}

	/// The hunk whose base lines show inline above `line`
	/// ([`Self::base_rows`]).
	pub(crate) fn base_hunk(&self, line: usize) -> Option<usize> {
		let hunks = self.git.changes.hunks();
		if self.unified != Some(Side::Old) {
			return git::above(hunks, line);
		}
		let i = hunks.partition_point(|h| h.new.end < line);
		hunks
			.get(i)
			.filter(|h| h.new.end == line && !h.old.is_empty())
			.map(|_| i)
	}

	/// The version this view shows of a side-by-side diff.
	pub fn compared(&self) -> Option<Side> {
		self.compare.as_ref().map(|c| c.side)
	}

	/// Whether a compared view's sides line up: false past the inline
	/// diff's limits, where they scroll apart.
	pub fn aligned(&self, doc: &Document) -> bool {
		self.compare.is_some() && !self.git.changes.capped() && doc.meta.tier().highlight()
	}

	/// The rows a compared view adds: padding under its shorter hunks, and
	/// blank rows for those only the leader shows.
	pub(crate) fn compare_rows(&self) -> Vec<(usize, u32)> {
		let Some(c) = &self.compare else {
			return Vec::new();
		};
		let mut rows = c.blanks.clone();
		if !self.git.changes.capped() {
			rows.extend(self.git.changes.hunks().iter().filter_map(padding));
		}
		rows
	}

	/// Whether blank row `k` of the ones a compared view added above `line`
	/// pads a hunk (else it stands for a row only the leader shows).
	pub(crate) fn pads(&self, line: usize, k: u32) -> bool {
		self.compare.as_ref().is_some_and(|c| {
			let blanks: u32 = c
				.blanks
				.iter()
				.filter(|&&(at, _)| at == line)
				.map(|&(_, n)| n)
				.sum();
			k >= blanks
		})
	}

	/// The visual rows change `hunk` takes, padding included.
	pub(crate) fn change_rows(&self, hunk: &git::Hunk) -> Range<u64> {
		let map = &self.text.map;
		let tall = hunk.new.len().max(hunk.old.len()) as u64;
		let end = map.lines().end;
		let top = if hunk.new.is_empty() {
			// Its padding ends where the line after it starts.
			let below = if hunk.new.start >= end {
				map.rows()
			} else {
				map.row_of(hunk.new.start)
			};
			below.saturating_sub(tall)
		} else {
			map.row_of(hunk.new.start)
		};
		top..top + tall.max(1)
	}

	/// The changes the viewport of a compared view shows.
	pub fn compared_changes(&self) -> Vec<ChangePlace> {
		if self.compare.is_none() || self.font.metrics.is_none() || self.git.changes.capped() {
			return Vec::new();
		}
		let h = self.row_h();
		let zoom = f64::from(self.font.zoom);
		let (from, view) = (self.offset(), f64::from(self.text.size[1]));
		self
			.git
			.changes
			.hunks()
			.iter()
			.enumerate()
			.filter_map(|(index, hunk)| {
				let rows = self.change_rows(hunk);
				let top = (rows.start as f64).mul_add(h, -from);
				let height = (rows.end - rows.start) as f64 * h;
				(top < view && top + height > 0.0).then(|| ChangePlace {
					index,
					top: (top / zoom) as f32,
					height: (height / zoom) as f32,
				})
			})
			.collect()
	}

	/// The width of a text column, CSS px of the view (0 before its first
	/// layout).
	pub fn column_width(&self) -> f32 {
		self.font.metrics.map_or(0.0, |m| m.w / self.font.zoom)
	}

	/// The height of a row, CSS px of the view (0 before its first layout).
	pub fn row_height(&self) -> f32 {
		self.font.metrics.map_or(0.0, |m| m.h / self.font.zoom)
	}

	/// The change the primary caret is on or was last past (0-based), as a
	/// change counter shows it.
	pub fn current_change(&self, doc: &Document) -> Option<usize> {
		let line = doc.text.byte_to_line(self.sels.primary().head);
		let last = doc.text.len_lines() - 1;
		self
			.git
			.changes
			.hunks()
			.partition_point(|h| h.new.start.min(last) <= line)
			.checked_sub(1)
	}

	/// Hands the other view what a layout settled on: the leader's changes
	/// when they moved, and the scroll offset.
	pub(crate) fn sync_partner(&mut self, ui: &mut stencil_ui::Document, doc: &Document) {
		let Some(c) = &self.compare else {
			return;
		};
		if self.font.metrics.is_none() {
			return;
		}
		let (partner, lead) = (c.partner, c.lead);
		let sent =
			lead.then(|| Sent { revision: self.git.changes.revision(), extra: self.extra_rows() });
		let changed = lead && sent != c.sent;
		let linked = self.aligned(doc);
		let at = (self.offset(), self.scroll.x);
		if !changed && (!linked || at == c.at) {
			return;
		}
		let changes = &self.git.changes;
		let blanks = || {
			let hunks = changes.hunks();
			let rows = sent.iter().flat_map(|s| &s.extra);
			rows.map(|&(line, n)| (across(hunks, line), n)).collect()
		};
		let handed = partner
			.with(ui, |ui, view, other| {
				if changed {
					view.follow_changes(other, changes, doc.text.snapshot(), blanks());
				}
				view.follow_offset(ui, other, linked.then_some(at));
			})
			.is_some();
		if handed && let Some(c) = &mut self.compare {
			c.at = at;
			c.sent = sent;
		}
	}

	/// Takes the leader's `changes` from the other side: `base` is its text,
	/// `blanks` the rows only it shows.
	fn follow_changes(
		&mut self,
		doc: &Document,
		changes: &git::Changes,
		base: Rope,
		blanks: Vec<(usize, u32)>,
	) {
		self.catch_up(doc);
		self.git.changes.mirror(doc, changes, base);
		if let Some(c) = &mut self.compare {
			c.blanks = blanks;
		}
		self.rail.marks_key = None;
		self.sync_phantoms(true);
	}

	/// Lays out scrolled to `at`, where the other view settled (`None`:
	/// where it stands). The offset may clamp: what it became counts as
	/// agreed, or a side with shorter lines would drag the other back.
	fn follow_offset(
		&mut self,
		ui: &mut stencil_ui::Document,
		doc: &Document,
		at: Option<(f64, f64)>,
	) {
		if let Some((y, x)) = at {
			self.clear_wheel();
			self.set_offset(y);
			if self.scroll.x != x {
				self.scroll.x = x;
				self.invalidate_windows();
			}
		}
		self.layout(ui, doc);
		let at = (self.offset(), self.scroll.x);
		if let Some(c) = &mut self.compare {
			c.at = at;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The hunks of `new` against `old`.
	fn diff(old: &str, new: &str) -> Vec<git::Hunk> {
		git::hunks(&Rope::from(old), &Rope::from(new))
	}

	#[test]
	fn both_sides_take_as_many_rows() {
		let cases = [
			("a\nb\nc\n", "a\nc\n"),
			("a\nc\n", "a\nb\nb\nc\n"),
			("a\nb\n", "x\ny\nz\n"),
			("a", "a\nb"),
			("a\nb", "a"),
			("", "a\nb\n"),
			("a\nb\n", ""),
			("one\ntwo\nthree\nfour\n", "zero\none\n2\nthree\n"),
		];
		for (old, new) in cases {
			let hunks = diff(old, new);
			let mirrored: Vec<_> = hunks.iter().map(git::Hunk::mirrored).collect();
			let rows = |text: &str, hunks: &[git::Hunk]| {
				let pads: u32 = hunks.iter().filter_map(padding).map(|(_, n)| n).sum();
				Rope::from(text).len_lines() + pads as usize
			};
			assert_eq!(rows(new, &hunks), rows(old, &mirrored), "{old:?} against {new:?}");
		}
	}

	#[test]
	fn a_line_maps_past_the_changes_above_it() {
		// Line 0 stays, 1 is new, "b" moves from 1 to 2, "c" is replaced.
		let hunks = diff("a\nb\nc\nd\n", "a\nnew\nb\nC\nC2\nd\n");
		let mapped: Vec<_> = (0..=6).map(|line| across(&hunks, line)).collect();
		assert_eq!(mapped, [0, 1, 1, 2, 3, 3, 4]);
	}
}
