//! Git changes: the text against the version of the file the host read from
//! its repository ([`Bases`], [`CodeView::set_git_bases`]).
//!
//! **Baseline.** [`pick_first`] of `(unstaged, staged)`: text that differs from
//! the index shows its changes against the index ("vs index"); text equal
//! to the index whose index differs from `HEAD` shows the staged changes
//! against `HEAD` ("vs HEAD"); a clean file shows nothing. "Unstaged" is
//! decided on the buffer, so typing in a staged-only file switches it to
//! the index.
//!
//! **Diff.** [`Changes`] follows the document through its change log.
//! Lines are hashed (a line's terminator does not count); the base's hashes
//! are kept, and so are the text's as of the last diff with the lines
//! edited since ([`Dirty`]: which lines of that text became which lines
//! now). The first diff, at once when the bases arrive, runs whole on a
//! worker ([`work`]) on rope snapshots: the common prefix and suffix are
//! skipped and the middle diffed on the hashes with
//! `stencil_diff::myers_diff_bounded` (bounded, so two unrelated large
//! texts never stall it; past the bound the differing middle reads as one
//! modified hunk). Re-diffs, [`DEBOUNCE_MS`] after the last edit, are
//! incremental and run in [`Changes::pull`] itself, with no worker round
//! trip: the kept hashes are patched (only dirty lines rehashed). Lines
//! retyped in place whose text, before and after, matches no base line
//! keep the hunks as they are (Myers finds them unequal to every base line
//! either way). Otherwise each edit is diffed again in a window of the kept
//! hunks: the ones it touches, the next one each side when [`NEAR`], and
//! more until [`ANCHOR`] unchanged lines bound it, between the unchanged
//! lines around them. The window skips what the whole diff skips: its
//! common prefix, and at the end of the file its common suffix (first,
//! unless the window starts the file); elsewhere Myers runs on through
//! [`NEAR`] lines of its common suffix, as the whole diff runs on to the
//! next hunk. Its hunks replace the window's, and the hunks past it move
//! by its line delta. A re-diff falls back to the whole diff on the worker
//! when nothing is kept (new bases, a reload, more than [`MAX_SPLICES`]
//! dirty ranges), against `HEAD`, when capped, when no change is left
//! against a staged index (the baseline turns to `HEAD`), or when its
//! windows pass [`SYNC_LINES`] lines or one of them [`SYNC_EDIT`] changes.
//! Ties: a window keeps the alignment outside it, so where repeated lines
//! let changes align across its bounds, its hunks can split or sit
//! differently from a whole diff's, with as many changed lines (in the
//! seeded test, a handful of such ties in tens of thousands of edits, all
//! in texts rewritten past recognition).
//! Modified hunks get word marks: the i-th old line paired with the i-th
//! new one, diffed with `stencil_diff::word_ranges`; a re-diff carries the
//! marks of each line pair it leaves as it was and diffs only the others.
//!
//! **Degrading.** Past [`limits::GIT_INLINE_LINES`] lines or
//! [`limits::GIT_INLINE_HUNKS`] hunks the result is `capped`: the view keeps
//! the gutter lane only (no tints, word marks or deleted lines inline).
//! Files past the highlighting tier never diff, and a view without bases
//! does no work at all.
//!
//! **Known diffs.** A host that already has the diff (a review tool showing a
//! unified diff's hunks) hands it over with [`Changes::set_diff`]: the base
//! and the hunks are taken as they are (word marks made at once), nothing
//! is hashed or diffed until the text is edited.
//!
//! [`CodeView::set_git_bases`]: super::CodeView::set_git_bases

use std::{ops::Range, sync::Arc};

use smallvec::SmallVec;
use stencil_textbuf::{ChangeSet, Rope};

use crate::{
	document::{Change, Document, Since, Splice},
	limits,
	work::{self, Budget, Handle, Task},
};

/// Most insertions plus deletions the diff looks for.
const MAX_EDIT: usize = 20_000;
/// Quiet time after an edit before the diff reruns (ms).
pub const DEBOUNCE_MS: f64 = 300.0;
/// Most dirty ranges kept for a re-diff; past them the text is hashed and
/// diffed whole again.
const MAX_SPLICES: usize = 256;
/// A re-diff window takes in the next hunk each side of the ones its edits
/// touch when fewer unchanged lines than this separate them.
const NEAR: usize = 64;
/// Fewest unchanged lines that bound a re-diff window: it takes in hunks
/// until this many separate it from the next ones.
const ANCHOR: usize = 4;
/// Most lines a pull's re-diff hands Myers on the UI thread; past them the
/// text is diffed whole on a worker.
const SYNC_LINES: usize = 8192;
/// Most insertions plus deletions one re-diff window finds on the UI
/// thread; past them the text is diffed whole on a worker.
const SYNC_EDIT: usize = 128;
/// Most lines retyped in place that a re-diff checks against the base
/// (each a scan of its hashes) to keep the hunks as they are.
const RETYPED: usize = 8;

/// What changed in a hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// Lines only in the text.
	Added,
	/// Lines replaced.
	Modified,
	/// Lines only in the base (shown between two lines).
	Deleted,
}

/// One change against the base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
	/// What changed.
	pub kind: Kind,
	/// The text's lines (empty at the deletion point for [`Kind::Deleted`]).
	pub new:  Range<usize>,
	/// The base's lines.
	pub old:  Range<usize>,
}

impl Hunk {
	/// The change as the base sees it: the sides swapped.
	pub(crate) fn mirrored(&self) -> Self {
		let kind = match self.kind {
			Kind::Added => Kind::Deleted,
			Kind::Modified => Kind::Modified,
			Kind::Deleted => Kind::Added,
		};
		Self { kind, new: self.old.clone(), old: self.new.clone() }
	}
}

/// Maps an expanded hunk's shared unified change runs to the display map's
/// phantom rows without materializing individual visual lines. The map keeps
/// the actual new lines (and their selections, wrapping and highlighting).
pub(crate) fn phantom_rows(hunk: &Hunk) -> (usize, u32) {
	use stencil_diff::layout::{self, Side};

	let mut line = hunk.new.start;
	let mut anchor = line;
	let mut count = 0;
	for (side, range) in layout::unified_change(hunk.old.len(), hunk.new.len()) {
		match side {
			Side::Old => {
				anchor = line;
				count = range.len() as u32;
			},
			Side::New => line += range.len(),
			Side::Both => unreachable!("a change run has no context lines"),
		}
	}
	(anchor, count)
}

/// Which stored version the text is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Baseline {
	/// The index: the text has unstaged changes.
	Index,
	/// `HEAD`: the text equals the index, which has staged changes.
	Head,
}

impl Baseline {
	/// The block chrome's chip text.
	pub fn label(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Index => stencil_i18n::tr!("baseline.index"),
			Self::Head => stencil_i18n::tr!("baseline.head"),
		}
	}
}

/// The baseline for a file with `unstaged` changes (text ≠ index) and
/// `staged` ones (index ≠ `HEAD`): the index when it has unstaged changes,
/// else `HEAD` when it has staged ones, else none.
pub const fn pick_first(unstaged: bool, staged: bool) -> Option<Baseline> {
	if unstaged {
		Some(Baseline::Index)
	} else if staged {
		Some(Baseline::Head)
	} else {
		None
	}
}

/// The stored versions of a file its host read from the repository.
#[derive(Clone, Debug, Default)]
pub struct Bases {
	/// As staged in the index (`None`: untracked: no changes show).
	pub index: Option<Rope>,
	/// As committed at `HEAD` (`None`: not committed; with an index entry,
	/// every line is a staged addition).
	pub head:  Option<Rope>,
	/// The host can stage a hunk (it reads [`Changes::staged`]).
	pub stage: bool,
}

impl Bases {
	/// `base` alone, no repository behind it. It is `HEAD` too: text equal
	/// to it then has no changes, not staged ones.
	pub(crate) fn only(base: Rope) -> Self {
		Self { index: Some(base.snapshot()), head: Some(base), stage: false }
	}
}

/// Changed byte ranges within one line (word marks).
pub type Marks = SmallVec<[Range<u32>; 2]>;

/// The word marks of a modified hunk, per line of each side (empty for
/// unpaired lines, lines past [`limits::GIT_WORD_BYTES`] and hunks past
/// [`limits::GIT_WORD_LINES`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
	/// Marks of the text's lines (`hunk.new`).
	pub new: Vec<Marks>,
	/// Marks of the base's lines (`hunk.old`).
	pub old: Vec<Marks>,
}

/// The hunks of `text` against `base`, in order.
pub fn hunks(base: &Rope, text: &Rope) -> Vec<Hunk> {
	line_hunks(&hashes(base), &hashes(text))
}

/// The baseline and hunks of `text` against `bases` ([`pick_first`]).
pub fn compare(bases: &Bases, text: &Rope) -> (Option<Baseline>, Vec<Hunk>) {
	let Some(index) = &bases.index else {
		return (None, Vec::new());
	};
	let head = bases.head.clone().unwrap_or_default();
	choose(&hashes(index), &hashes(&head), &hashes(text))
}

/// The baseline ([`pick_first`]) and hunks of the hashed text against the
/// hashed index and `HEAD` (an uncommitted file's `HEAD` is empty).
fn choose(index: &[u64], head: &[u64], text: &[u64]) -> (Option<Baseline>, Vec<Hunk>) {
	let unstaged = line_hunks(index, text);
	match pick_first(!unstaged.is_empty(), head != index) {
		Some(Baseline::Index) => (Some(Baseline::Index), unstaged),
		Some(Baseline::Head) => (Some(Baseline::Head), line_hunks(head, text)),
		None => (None, Vec::new()),
	}
}

/// The hunks between two hashed texts: the common prefix and suffix are
/// skipped, the middle is diffed.
fn line_hunks(old: &[u64], new: &[u64]) -> Vec<Hunk> {
	let (prefix, suffix) = trim(old, new);
	let (o, n) = (&old[prefix..old.len() - suffix], &new[prefix..new.len() - suffix]);
	let mut out: Vec<Hunk> = Vec::new();
	if !middle(o, n, prefix, prefix, MAX_EDIT, &mut out) {
		// Past the bound the differing middle reads as one modified hunk.
		out.push(Hunk {
			kind: Kind::Modified,
			new:  prefix..prefix + n.len(),
			old:  prefix..prefix + o.len(),
		});
	}
	fix_end(&mut out, new.len());
	out
}

/// The lengths of the common prefix of `old` and `new` and of the common
/// suffix of what follows it.
fn trim(old: &[u64], new: &[u64]) -> (usize, usize) {
	let prefix = common_prefix(old, new);
	(prefix, common_suffix(&old[prefix..], &new[prefix..]))
}

/// The length of the common prefix of `old` and `new`.
fn common_prefix(old: &[u64], new: &[u64]) -> usize {
	old.iter().zip(new).take_while(|(a, b)| a == b).count()
}

/// The length of the common suffix of `old` and `new`.
fn common_suffix(old: &[u64], new: &[u64]) -> usize {
	old.iter()
		.rev()
		.zip(new.iter().rev())
		.take_while(|(a, b)| a == b)
		.count()
}

/// Appends the hunks between `old` (base lines from `old_at`) and `new`
/// (text lines from `new_at`) to `out`, diffed with Myers on the hashes.
/// False past `max_edit` insertions plus deletions (`out` unchanged).
fn middle(
	old: &[u64],
	new: &[u64],
	old_at: usize,
	new_at: usize,
	max_edit: usize,
	out: &mut Vec<Hunk>,
) -> bool {
	match (old.is_empty(), new.is_empty()) {
		(true, true) => {},
		(true, false) => out.push(Hunk {
			kind: Kind::Added,
			new:  new_at..new_at + new.len(),
			old:  old_at..old_at,
		}),
		(false, true) => out.push(Hunk {
			kind: Kind::Deleted,
			new:  new_at..new_at,
			old:  old_at..old_at + old.len(),
		}),
		(false, false) => match stencil_diff::myers_diff_bounded(old, new, max_edit) {
			Some(runs) => runs_to_hunks(&runs, old_at, new_at, out),
			None => return false,
		},
	}
	true
}

/// A deletion past the last line of a text of `end` lines (it lost its
/// final line and its break): its last line was modified.
fn fix_end(out: &mut Vec<Hunk>, end: usize) {
	if end > 0
		&& let Some(Hunk { old: deleted, .. }) =
			out.pop_if(|last| last.kind == Kind::Deleted && last.new.start == end)
	{
		match out.last_mut() {
			Some(prev) if prev.new.end == end => {
				prev.kind = Kind::Modified;
				prev.old.end = deleted.end;
			},
			_ => out.push(Hunk {
				kind: Kind::Modified,
				new:  end - 1..end,
				old:  deleted.start.saturating_sub(1)..deleted.end,
			}),
		}
	}
}

/// Appends the hunks of `runs` (starting at base line `old_at` and text
/// line `new_at`) to `out`: a removal next to an insertion is a
/// modification.
fn runs_to_hunks(runs: &[stencil_diff::Run], old_at: usize, new_at: usize, out: &mut Vec<Hunk>) {
	let (mut o, mut n) = (old_at, new_at);
	for run in runs {
		let count = run.count as usize;
		if run.removed {
			match out.last_mut() {
				Some(last) if last.kind == Kind::Added && last.new.end == n && last.old.start == o => {
					last.kind = Kind::Modified;
					last.old = o..o + count;
				},
				_ => out.push(Hunk { kind: Kind::Deleted, new: n..n, old: o..o + count }),
			}
			o += count;
		} else if run.added {
			match out.last_mut() {
				Some(last)
					if last.kind == Kind::Deleted && last.new.start == n && last.old.end == o =>
				{
					last.kind = Kind::Modified;
					last.new = n..n + count;
				},
				_ => out.push(Hunk { kind: Kind::Added, new: n..n + count, old: o..o }),
			}
			n += count;
		} else {
			o += count;
			n += count;
		}
	}
}

/// The hash of one line's text.
fn hash_line(line: &str) -> u64 {
	use std::hash::Hasher as _;
	let mut h = stencil_hash::hasher();
	h.write(line.as_bytes());
	h.finish()
}

/// Line hashes of `text` (a line's terminator does not count).
fn hashes(text: &Rope) -> Vec<u64> {
	let mut out = Vec::with_capacity(text.len_lines());
	for (_, line) in text.lines_at(0) {
		out.push(hash_line(&line));
	}
	out
}

/// Lines `was` of the last diffed text became lines `now` of the current
/// one: the lines edited since, which a re-diff rehashes and diffs again.
/// Kept sorted and apart ([`mark`]); between two ranges a line moved by the
/// offset after the first ([`Dirty::offset`]).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dirty {
	/// Lines of the last diffed text.
	was: Range<usize>,
	/// The current lines they became.
	now: Range<usize>,
}

impl Dirty {
	/// How far the lines below this range (up to the next one) moved.
	const fn offset(&self) -> isize {
		self.now.end as isize - self.was.end as isize
	}
}

/// Records splice `s` (in current lines) in `dirty`: the ranges it touches
/// merge with it, the ones below move by its line delta.
fn mark(dirty: &mut Vec<Dirty>, s: Splice) {
	let (at, end) = (s.at, s.at + s.removed);
	let i = dirty.partition_point(|d| d.now.end < at);
	let j = i + dirty[i..].partition_point(|d| d.now.start <= end);
	// The offset of the lines after range `k - 1`.
	let offset = |k: usize| k.checked_sub(1).map_or_default(|k| dirty[k].offset());
	let (start, was_start) = match dirty[i..j].first() {
		Some(d) if d.now.start <= at => (d.now.start, d.was.start),
		_ => (at, at.wrapping_sub_signed(offset(i))),
	};
	let (stop, was_stop) = match dirty[i..j].last() {
		Some(d) if d.now.end >= end => (d.now.end, d.was.end),
		_ => (end, end.wrapping_sub_signed(offset(j))),
	};
	let delta = s.inserted as isize - s.removed as isize;
	let merged = Dirty { was: was_start..was_stop, now: start..stop.wrapping_add_signed(delta) };
	if i == j {
		dirty.insert(i, merged);
	} else {
		dirty[i] = merged;
		dirty.drain(i + 1..j);
	}
	for d in &mut dirty[i + 1..] {
		d.now = d.now.start.wrapping_add_signed(delta)..d.now.end.wrapping_add_signed(delta);
	}
}

/// Patches `hashes` (of the last diffed text) into the hashes of `text` by
/// `dirty`: only the dirty lines are hashed. False when they do not fit
/// (hash it whole instead).
fn patch(hashes: &mut Vec<u64>, dirty: &[Dirty], text: &Rope) -> bool {
	for d in dirty {
		// The ranges above are patched: `was` starts where `now` does.
		let at = d.now.start;
		if at + d.was.len() > hashes.len() {
			return false;
		}
		hashes.splice(at..at + d.was.len(), std::iter::repeat_n(0, d.now.len()));
	}
	if hashes.len() != text.len_lines() {
		return false;
	}
	for line in dirty.iter().flat_map(|d| d.now.clone()) {
		hashes[line] = hash_line(&text.line(line));
	}
	true
}

/// `h` moved down by `shift` text lines.
fn moved(h: &Hunk, shift: isize) -> Hunk {
	let new = h.new.start.wrapping_add_signed(shift)..h.new.end.wrapping_add_signed(shift);
	Hunk { kind: h.kind, new, old: h.old.clone() }
}

/// `h` (in lines of the last diffed text) moved with the dirty ranges
/// above it (the ones it overlaps keep its lines until the next diff).
fn through(h: &Hunk, dirty: &[Dirty]) -> Hunk {
	let above = dirty.partition_point(|d| d.was.end <= h.new.start);
	moved(h, above.checked_sub(1).map_or_default(|i| dirty[i].offset()))
}

/// The hunks from `kept` (the last diff's, of the text `base` and `text`
/// had then) re-diffed where `dirty` edited it since, into `out` (see the
/// module docs). False when a window is too large to redo here.
fn redo_hunks(
	kept: &[Hunk],
	dirty: &[Dirty],
	base: &[u64],
	text: &[u64],
	out: &mut Vec<Hunk>,
) -> bool {
	/// The kept hunks a re-diff of `was` redoes: the ones it touches, the
	/// next each side when [`NEAR`], and more until [`ANCHOR`] unchanged
	/// lines separate them from the rest.
	fn reach(kept: &[Hunk], was: &Range<usize>, was_len: usize) -> Range<usize> {
		// The unchanged lines above hunk `k` (above the end past the last).
		let run = |k: usize| {
			let start = kept.get(k).map_or(was_len, |h| h.new.start);
			start - k.checked_sub(1).map_or_default(|k| kept[k].new.end)
		};
		let mut a = kept.partition_point(|h| h.new.end < was.start);
		let mut b = kept.partition_point(|h| h.new.start <= was.end);
		// The lines the edit and the hunks it touches span.
		let top = kept[a..b]
			.first()
			.map_or(was.start, |h| h.new.start.min(was.start));
		let bottom = kept[a..b]
			.last()
			.map_or(was.end, |h| h.new.end.max(was.end));
		if a > 0 && top - kept[a - 1].new.end < NEAR {
			a -= 1;
		}
		if b < kept.len() && kept[b].new.start - bottom < NEAR {
			b += 1;
		}
		while a > 0 && run(a) < ANCHOR {
			a -= 1;
		}
		while b < kept.len() && run(b) < ANCHOR {
			b += 1;
		}
		a..b
	}
	out.clear();
	let Some(last) = dirty.last() else {
		out.extend_from_slice(kept);
		return true;
	};
	// The last diffed text's length.
	let was_len = text.len().wrapping_sub_signed(last.offset());
	let (mut shift, mut copied, mut budget, mut i) = (0isize, 0, SYNC_LINES, 0);
	while i < dirty.len() {
		// Windows whose hunks meet redo as one.
		let mut hunks = reach(kept, &dirty[i].was, was_len);
		let mut j = i + 1;
		while let Some(d) = dirty.get(j) {
			let next = reach(kept, &d.was, was_len);
			if next.start > hunks.end {
				break;
			}
			hunks.end = next.end;
			j += 1;
		}
		// Between the unchanged lines around its hunks.
		let (old_lo, new_lo) = hunks
			.start
			.checked_sub(1)
			.map_or_default(|k| (kept[k].old.end, kept[k].new.end));
		let (old_hi, new_hi) = kept
			.get(hunks.end)
			.map_or((base.len(), was_len), |h| (h.old.start, h.new.start));
		let after = dirty[j - 1].offset();
		let (new_lo, new_hi) = (new_lo.wrapping_add_signed(shift), new_hi.wrapping_add_signed(after));
		let fits =
			old_lo <= old_hi && old_hi <= base.len() && new_lo <= new_hi && new_hi <= text.len();
		debug_assert!(fits, "a re-diff window past its texts");
		if !fits {
			return false;
		}
		out.extend(kept[copied..hunks.start].iter().map(|h| moved(h, shift)));
		let (o, n) = (&base[old_lo..old_hi], &text[new_lo..new_hi]);
		// Skipped as the whole diff skips them: at the end of the file its
		// common suffix, before Myers runs from the hunk above (or, from the
		// start, after the common prefix); elsewhere Myers runs on through
		// [`NEAR`] lines of the window's common suffix, as the whole diff
		// runs on to the next hunk.
		let (prefix, suffix) = match (hunks.start, hunks.end == kept.len()) {
			(1.., true) => {
				let suffix = common_suffix(o, n);
				(common_prefix(&o[..o.len() - suffix], &n[..n.len() - suffix]), suffix)
			},
			(0, true) => trim(o, n),
			(_, false) => {
				let (prefix, suffix) = trim(o, n);
				(prefix, suffix.saturating_sub(NEAR))
			},
		};
		let (o, n) = (&o[prefix..o.len() - suffix], &n[prefix..n.len() - suffix]);
		budget = match budget.checked_sub(o.len() + n.len()) {
			Some(left) => left,
			None => return false,
		};
		if !middle(o, n, old_lo + prefix, new_lo + prefix, SYNC_EDIT, out) {
			return false;
		}
		(shift, copied, i) = (after, hunks.end, j);
	}
	out.extend(kept[copied..].iter().map(|h| moved(h, shift)));
	fix_end(out, text.len());
	true
}

/// Whether `h` gets word marks: modified, and not past
/// [`limits::GIT_WORD_LINES`].
fn marked(h: &Hunk) -> bool {
	h.kind == Kind::Modified
		&& h.old.len() <= limits::GIT_WORD_LINES
		&& h.new.len() <= limits::GIT_WORD_LINES
}

/// Sets `w`'s marks of line pair `i` of `h` (none past
/// [`limits::GIT_WORD_BYTES`]).
fn mark_pair(w: &mut Words, h: &Hunk, i: usize, base: &Rope, text: &Rope) {
	let (a, b) = (base.line(h.old.start + i), text.line(h.new.start + i));
	w.old[i].clear();
	w.new[i].clear();
	if a.len() > limits::GIT_WORD_BYTES || b.len() > limits::GIT_WORD_BYTES {
		return;
	}
	let (old, new) = stencil_diff::word_ranges(&a, &b);
	w.old[i].extend(old.into_iter().map(|r| r.start as u32..r.end as u32));
	w.new[i].extend(new.into_iter().map(|r| r.start as u32..r.end as u32));
}

/// The word marks of `h` (none unless [`marked`]).
fn hunk_words(h: &Hunk, base: &Rope, text: &Rope) -> Words {
	if !marked(h) {
		return Words::default();
	}
	let mut w = Words { new: vec![Marks::new(); h.new.len()], old: vec![Marks::new(); h.old.len()] };
	for i in 0..h.old.len().min(h.new.len()) {
		mark_pair(&mut w, h, i, base, text);
	}
	w
}

/// The word marks of `hunks` (modified ones; others get none).
fn words(hunks: &[Hunk], base: &Rope, text: &Rope) -> Vec<Words> {
	hunks.iter().map(|h| hunk_words(h, base, text)).collect()
}

/// The word marks of `hunks` (a re-diff of `kept` by `dirty`) into `out`.
/// A modified hunk `kept` had from the same base line pairs lines as it
/// did: its marks (and their buffers) carry over for each pair whose text
/// line is not dirty and was that pair's before; only the others are
/// diffed.
fn carry_words(
	hunks: &[Hunk],
	kept: &[Hunk],
	words: &mut [Words],
	dirty: &[Dirty],
	base: &Rope,
	text: &Rope,
	out: &mut Vec<Words>,
) {
	// The line of the last diffed text that current line `line` was
	// (`None`: dirty).
	let was_line = |line: usize| {
		let d = dirty.partition_point(|d| d.now.end <= line);
		if dirty.get(d).is_some_and(|d| d.now.start <= line) {
			return None;
		}
		Some(line.wrapping_sub_signed(d.checked_sub(1).map_or_default(|d| dirty[d].offset())))
	};
	out.clear();
	// `k` walks `kept` by base line.
	let mut k = 0;
	for h in hunks {
		if !marked(h) {
			out.push(Words::default());
			continue;
		}
		while kept.get(k).is_some_and(|c| c.old.start < h.old.start) {
			k += 1;
		}
		let before = (k..kept.len())
			.take_while(|&c| kept[c].old.start == h.old.start)
			.find(|&c| {
				marked(&kept[c])
					&& words.get(c).is_some_and(|w| {
						w.old.len() == kept[c].old.len() && w.new.len() == kept[c].new.len()
					})
			});
		let Some(c) = before else {
			out.push(hunk_words(h, base, text));
			continue;
		};
		let was = &kept[c];
		let mut w = std::mem::take(&mut words[c]);
		let (pairs, known) = (h.old.len().min(h.new.len()), was.old.len().min(was.new.len()));
		w.old.resize_with(h.old.len(), Marks::new);
		w.new.resize_with(h.new.len(), Marks::new);
		for i in 0..pairs {
			// The line this pair's text line was when its marks were made.
			let paired = was.new.start + i;
			if i >= known || was_line(h.new.start + i) != Some(paired) {
				mark_pair(&mut w, h, i, base, text);
			}
		}
		// Unpaired lines have none.
		w.old[pairs..].iter_mut().for_each(Marks::clear);
		w.new[pairs..].iter_mut().for_each(Marks::clear);
		out.push(w);
	}
}

/// What a diff produced.
struct Outcome {
	/// Which bases it ran against ([`Changes::set_bases`] bumps it).
	generation: u64,
	/// The baseline picked.
	baseline:   Option<Baseline>,
	/// The hunks against it.
	hunks:      Vec<Hunk>,
	/// Word marks, one per hunk (none when capped).
	words:      Vec<Words>,
	/// Too large to show inline.
	capped:     bool,
	/// The text's line hashes at `version`.
	text:       Arc<Vec<u64>>,
	/// The index's line hashes.
	index:      Arc<Vec<u64>>,
	/// `HEAD`'s line hashes.
	head:       Arc<Vec<u64>>,
}

/// Line hashes of a document: shared, so a re-diff reuses them.
type Hashes = Arc<Vec<u64>>;

/// The hashes kept from an earlier diff.
type KeptHashes = (Option<(Hashes, Vec<Dirty>)>, Option<Hashes>, Option<Hashes>);

/// The index's and `HEAD`'s line hashes.
type BaseHashes = (Option<Hashes>, Option<Hashes>);

/// The diff on a worker.
struct Diff {
	/// See [`Outcome::generation`].
	generation: u64,
	/// The index.
	index:      Rope,
	/// `HEAD` (empty when not committed).
	head:       Rope,
	/// The text.
	text:       Rope,
	/// Hashes kept from an earlier diff: the text's (with the dirty ranges
	/// that lead from them to `text`), the index's and `HEAD`'s.
	kept:       KeptHashes,
}

impl Diff {
	/// Runs the diff.
	fn outcome(&mut self) -> Outcome {
		let text = match self.kept.0.take() {
			Some((prev, dirty)) if dirty.is_empty() => prev,
			Some((prev, dirty)) => {
				let mut text = Arc::unwrap_or_clone(prev);
				if !patch(&mut text, &dirty, &self.text) {
					text = hashes(&self.text);
				}
				Arc::new(text)
			},
			None => Arc::new(hashes(&self.text)),
		};
		let index = self
			.kept
			.1
			.take()
			.unwrap_or_else(|| Arc::new(hashes(&self.index)));
		let head = self
			.kept
			.2
			.take()
			.unwrap_or_else(|| Arc::new(hashes(&self.head)));
		let (baseline, hunks) = choose(&index, &head, &text);
		let base = if baseline == Some(Baseline::Head) {
			&self.head
		} else {
			&self.index
		};
		let capped = hunks.len() > limits::GIT_INLINE_HUNKS
			|| text.len() > limits::GIT_INLINE_LINES
			|| base.len_lines() > limits::GIT_INLINE_LINES;
		let words = if capped {
			Vec::new()
		} else {
			words(&hunks, base, &self.text)
		};
		Outcome { generation: self.generation, baseline, hunks, words, capped, text, index, head }
	}
}

impl Task for Diff {
	type Out = Outcome;

	fn run(&mut self, _budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let span = tracing::trace_span!(
			"git_diff",
			hunks = tracing::field::Empty,
			capped = tracing::field::Empty
		)
		.entered();
		let outcome = self.outcome();
		span.record("hunks", outcome.hunks.len());
		span.record("capped", outcome.capped);
		if outcome.capped {
			tracing::debug!(hunks = outcome.hunks.len(), "inline git diff capped by the limits");
		}
		out.push(outcome);
		true
	}
}

/// The hunk marking document line `line` (a deletion marks the line after
/// it), found by binary search in `hunks`.
pub fn at(hunks: &[Hunk], line: usize) -> Option<&Hunk> {
	find(hunks, line).map(|i| &hunks[i])
}

/// The index of the hunk marking document line `line` (see [`at`]).
pub fn find(hunks: &[Hunk], line: usize) -> Option<usize> {
	let i = hunks.partition_point(|h| h.new.end.max(h.new.start + 1) <= line);
	hunks
		.get(i)
		.filter(|h| {
			if h.kind == Kind::Deleted {
				h.new.start == line
			} else {
				h.new.contains(&line)
			}
		})
		.map(|_| i)
}

/// The index of the hunk whose base lines (deleted, or replaced) would
/// show above document line `line`.
pub fn above(hunks: &[Hunk], line: usize) -> Option<usize> {
	let i = hunks.partition_point(|h| h.new.start < line);
	(i..hunks.len())
		.take_while(|&i| hunks[i].new.start == line)
		.find(|&i| !hunks[i].old.is_empty())
}

/// The first line of the hunk after document line `line` (`back`: before
/// it), wrapping around; `last` is the text's last line (a deletion at the
/// end marks it). `None` without hunks.
pub fn step(hunks: &[Hunk], line: usize, last: usize, back: bool) -> Option<usize> {
	let start = |h: &Hunk| h.new.start.min(last);
	if back {
		hunks
			.iter()
			.rev()
			.map(start)
			.find(|&s| s < line)
			.or_else(|| hunks.last().map(start))
	} else {
		hunks
			.iter()
			.map(start)
			.find(|&s| s > line)
			.or_else(|| hunks.first().map(start))
	}
}

/// The byte where line `line` of `rope` starts (its end past the last line).
fn line_byte(rope: &Rope, line: usize) -> usize {
	if line >= rope.len_lines() {
		rope.len()
	} else {
		rope.line_to_byte(line)
	}
}

/// What [`Changes::pull`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pull {
	/// New hunks landed.
	pub landed:  bool,
	/// When to call again (a debounced diff is due then).
	pub wake_at: Option<f64>,
}

/// A text's git changes, kept up to date (see the module docs). A code view
/// owns one; the rendered Markdown editor may own another for its margin
/// marks ([`Changes::changed_lines`]).
#[derive(Default)]
pub struct Changes {
	/// The stored versions (`None`: no repository, no work).
	bases:       Option<Bases>,
	/// Bumped by every [`Changes::set_bases`].
	generation:  u64,
	/// The baseline of the hunks shown.
	baseline:    Option<Baseline>,
	/// The hunks shown.
	hunks:       Vec<Hunk>,
	/// Their word marks (one per hunk, or none).
	words:       Vec<Words>,
	/// The hunks are too many to show inline.
	capped:      bool,
	/// The document version followed.
	seen:        Option<u64>,
	/// The text's line hashes as of the last diff's snapshot (`None`: the
	/// next diff hashes it whole).
	text:        Option<Arc<Vec<u64>>>,
	/// The lines edited since that snapshot.
	dirty:       Vec<Dirty>,
	/// The last diff's hunks, in lines of its snapshot (what a re-diff
	/// redoes around the dirty lines).
	kept:        Vec<Hunk>,
	/// Scratch for re-diffs: the hunks and word marks built.
	spare:       (Vec<Hunk>, Vec<Words>),
	/// The index's and `HEAD`'s line hashes.
	base_hashes: BaseHashes,
	/// The diff running.
	task:        Option<Handle<Outcome>>,
	/// The document version the running or last diff snapshotted.
	diffed:      Option<u64>,
	/// When the next diff may start (0: as soon as asked).
	due:         f64,
	/// Re-diffs follow each edit at once ([`Changes::set_live`]).
	live:        bool,
	/// Bumped whenever the hunks may have changed.
	revision:    u64,
}

impl Changes {
	/// Whether a re-diff runs at the pull after each edit instead of once
	/// edits pause ([`DEBOUNCE_MS`]).
	pub(crate) const fn set_live(&mut self, live: bool) {
		self.live = live;
	}

	/// Changes whenever the hunks may have (never back to an earlier value).
	pub(crate) const fn revision(&self) -> u64 {
		self.revision
	}

	/// Shows `of`'s changes from its base's side: `doc` is what `of`
	/// compares with, `base` the text it follows. No diff runs.
	pub(crate) fn mirror(&mut self, doc: &Document, of: &Self, base: Rope) {
		self.set_bases(Some(Bases::only(base)));
		self.baseline = of.baseline;
		self.capped = of.capped;
		self.hunks.clear();
		self.hunks.extend(of.hunks.iter().map(Hunk::mirrored));
		self.words.clear();
		self.words.extend(
			of.words
				.iter()
				.map(|w| Words { new: w.old.clone(), old: w.new.clone() }),
		);
		self.seen = Some(doc.version);
		self.diffed = Some(doc.version);
	}

	/// Compares with `bases` from now on (`None`: no repository; the
	/// changes clear). The first diff starts at the next pull.
	pub fn set_bases(&mut self, bases: Option<Bases>) {
		self.generation += 1;
		self.revision += 1;
		self.bases = bases.filter(|b| b.index.is_some());
		self.task = None;
		self.text = None;
		self.dirty.clear();
		self.kept.clear();
		self.base_hashes = (None, None);
		self.diffed = None;
		self.due = 0.0;
		if self.bases.is_none() {
			self.baseline = None;
			self.hunks.clear();
			self.words.clear();
			self.capped = false;
		}
	}

	/// Compares with `base`, an edit of the text compared with so far. Until
	/// the next diff lands the hunks keep their places in the base from
	/// `mirrored`: the same hunks as the base's own view followed them.
	pub(crate) fn rebase(&mut self, base: Rope, mirrored: Option<&[Hunk]>) {
		self.set_bases(Some(Bases::only(base)));
		if let Some(mirrored) = mirrored.filter(|m| m.len() == self.hunks.len()) {
			for (hunk, seen) in self.hunks.iter_mut().zip(mirrored) {
				hunk.old = seen.new.clone();
			}
		}
	}

	/// Shows `hunks` of `doc`'s current text against `base`, a diff the host
	/// already has (no diff runs; an edit re-diffs against `base` as the
	/// index). Word marks are made here, on the calling thread.
	pub fn set_diff(&mut self, doc: &Document, base: Rope, hunks: Vec<Hunk>) {
		self.set_bases(Some(Bases { index: Some(base), head: None, stage: false }));
		let base = self
			.bases
			.as_ref()
			.and_then(|b| b.index.as_ref())
			.expect("set just now");
		self.capped = hunks.len() > limits::GIT_INLINE_HUNKS
			|| doc.text.len_lines() > limits::GIT_INLINE_LINES
			|| base.len_lines() > limits::GIT_INLINE_LINES;
		self.words = if self.capped {
			Vec::new()
		} else {
			words(&hunks, base, &doc.text)
		};
		self.baseline = (!hunks.is_empty()).then_some(Baseline::Index);
		self.hunks = hunks;
		self.seen = Some(doc.version);
		self.diffed = Some(doc.version);
	}

	/// Whether there are bases to compare with.
	pub const fn active(&self) -> bool {
		self.bases.is_some()
	}

	/// The baseline of the hunks shown (`None`: no changes, or no bases).
	pub const fn baseline(&self) -> Option<Baseline> {
		self.baseline
	}

	/// The stored text the hunks compare with.
	pub fn base(&self) -> Option<&Rope> {
		let bases = self.bases.as_ref()?;
		match self.baseline? {
			Baseline::Index => bases.index.as_ref(),
			Baseline::Head => bases.head.as_ref(),
		}
	}

	/// Whether a hunk can be staged: the host stages and the hunks compare
	/// with the index.
	pub fn can_stage(&self) -> bool {
		self.baseline == Some(Baseline::Index) && self.bases.as_ref().is_some_and(|b| b.stage)
	}

	/// The hunks, in order.
	pub fn hunks(&self) -> &[Hunk] {
		&self.hunks
	}

	/// The word marks of hunk `i` (`None`: none computed).
	pub fn words(&self, i: usize) -> Option<&Words> {
		self.words.get(i)
	}

	/// Whether the changes are too many to show inline (gutter lane only).
	pub const fn capped(&self) -> bool {
		self.capped
	}

	/// The changed lines and what changed: added and modified runs of the
	/// text, and each deletion as the empty range at the line it precedes.
	/// For block-level change marks (rendered Markdown's margin).
	pub fn changed_lines(&self) -> impl Iterator<Item = (Range<usize>, Kind)> + '_ {
		self.hunks.iter().map(|h| (h.new.clone(), h.kind))
	}

	/// Follows `doc` through its change log: hunks below an edit shift with
	/// it until the next diff lands, and the splices are kept for the
	/// incremental rehash.
	pub fn follow(&mut self, doc: &Document) {
		let Some(seen) = self.seen.filter(|_| self.bases.is_some()) else {
			self.seen = Some(doc.version);
			self.text = None;
			self.dirty.clear();
			return;
		};
		match doc.since(seen) {
			Since::Current => {},
			Since::Changes(changes) => {
				for (_, change) in changes {
					match change {
						Change::Edit(_, splices) => {
							for s in splices {
								self.splice(*s);
							}
						},
						Change::Append { splice, .. } => self.splice(*splice),
						Change::Reset => self.forget_text(),
					}
				}
			},
			Since::Lost => self.forget_text(),
		}
		self.seen = Some(doc.version);
	}

	/// Lines `s` changed: hunks below shift; the lines are marked dirty.
	fn splice(&mut self, s: Splice) {
		self.revision += 1;
		shift(&mut self.hunks, s);
		if self.text.is_some() || self.task.is_some() {
			mark(&mut self.dirty, s);
			if self.dirty.len() > MAX_SPLICES {
				self.forget_text();
			}
		}
	}

	/// Drops the kept text hashes (the next diff hashes it whole).
	fn forget_text(&mut self) {
		self.text = None;
		self.dirty.clear();
		// A running diff's hashes could not be patched to the text either.
		if self.task.take().is_some() {
			self.diffed = None;
		}
	}

	/// Follows `doc`, takes a finished diff and starts the next one when
	/// due (debounced after edits; Full tier only).
	pub fn pull(&mut self, doc: &Document, now: f64) -> Pull {
		let mut out = Pull::default();
		if self.bases.is_none() {
			return out;
		}
		self.follow(doc);
		if let Some(task) = &self.task {
			let mut got = None;
			let done = task.drain(|o| got = Some(o));
			// A diff has one outcome: once it is here the task is over.
			if done || got.is_some() {
				self.task = None;
			}
			if let Some(o) = got.filter(|o| o.generation == self.generation) {
				// Edits made while it ran move its hunks like the old ones.
				self.hunks.clear();
				self
					.hunks
					.extend(o.hunks.iter().map(|h| through(h, &self.dirty)));
				self.kept = o.hunks;
				self.words = o.words;
				self.baseline = o.baseline;
				self.capped = o.capped;
				self.text = Some(o.text);
				self.base_hashes = (Some(o.index), Some(o.head));
				self.revision += 1;
				out.landed = true;
			}
		}
		if self.task.is_none() && self.diffed != Some(doc.version) && doc.meta.tier().highlight() {
			if self.due == 0.0 && self.diffed.is_some() && !self.live {
				self.due = now + DEBOUNCE_MS;
			}
			if now >= self.due {
				self.due = 0.0;
				self.diffed = Some(doc.version);
				if self.redo(doc) {
					self.revision += 1;
					out.landed = true;
					return out;
				}
				let Some(bases) = &self.bases else { return out };
				let text = self
					.text
					.take()
					.map(|t| (t, std::mem::take(&mut self.dirty)));
				let task = Diff {
					generation: self.generation,
					index:      bases.index.clone().unwrap_or_default(),
					head:       bases.head.clone().unwrap_or_default(),
					text:       doc.text.snapshot(),
					kept:       (text, self.base_hashes.0.clone(), self.base_hashes.1.clone()),
				};
				self.task = Some(work::spawn(task, doc.waker().clone()));
			} else {
				out.wake_at = Some(self.due);
			}
		}
		out
	}

	/// The re-diff of `doc` on this thread (see the module docs): the kept
	/// hunks redone around the dirty lines. False when it cannot be done
	/// here (a whole diff on a worker then; once the hashes are patched to
	/// `doc` it hashes nothing again).
	fn redo(&mut self, doc: &Document) -> bool {
		let _span = tracing::trace_span!("git_redo", dirty = self.dirty.len()).entered();
		let (Some(bases), Some(text), (Some(index), Some(head))) =
			(&self.bases, &mut self.text, &self.base_hashes)
		else {
			return false;
		};
		if self.capped || self.baseline == Some(Baseline::Head) {
			return false;
		}
		let hashes = Arc::make_mut(text);
		// Lines retyped in place whose text matches no base line, before or
		// after: Myers finds every base line unequal to them either way, so
		// the hunks stay (only marks change).
		let retyped = self.dirty.iter().all(|d| d.was.len() == d.now.len())
			&& self.dirty.iter().map(|d| d.was.len()).sum::<usize>() <= RETYPED
			&& self
				.dirty
				.iter()
				.flat_map(|d| d.was.clone())
				.all(|l| hashes.get(l).is_some_and(|h| !index.contains(h)));
		if !patch(hashes, &self.dirty, &doc.text) {
			self.forget_text();
			return false;
		}
		let (hunks, words) = &mut self.spare;
		let redone = if retyped
			&& self
				.dirty
				.iter()
				.flat_map(|d| d.now.clone())
				.all(|l| !index.contains(&hashes[l]))
		{
			hunks.clear();
			hunks.extend_from_slice(&self.kept);
			true
		} else {
			redo_hunks(&self.kept, &self.dirty, index, hashes, hunks)
		};
		// No changes against the index: a staged file compares with `HEAD`.
		if !redone || (hunks.is_empty() && !Arc::ptr_eq(index, head) && index != head) {
			self.dirty.clear();
			return false;
		}
		let base = bases.index.as_ref().expect("bases have an index");
		self.capped = hunks.len() > limits::GIT_INLINE_HUNKS
			|| hashes.len() > limits::GIT_INLINE_LINES
			|| base.len_lines() > limits::GIT_INLINE_LINES;
		if self.capped {
			words.clear();
		} else {
			carry_words(hunks, &self.kept, &mut self.words, &self.dirty, base, &doc.text, words);
		}
		self.baseline = (!hunks.is_empty()).then_some(Baseline::Index);
		std::mem::swap(&mut self.kept, hunks);
		std::mem::swap(&mut self.words, words);
		self.hunks.clear();
		self.hunks.extend_from_slice(&self.kept);
		self.dirty.clear();
		true
	}

	/// Whether a diff is running or due (the view's tests wait on it).
	pub const fn busy(&self) -> bool {
		self.task.is_some()
	}

	/// Whether the next diff waits for edits to pause ([`DEBOUNCE_MS`] on the
	/// document clock).
	pub fn debouncing(&self) -> bool {
		self.due > 0.0
	}

	/// Whether the hunks shown are `doc`'s current ones: no bases, a tier
	/// that never diffs, or the last diff ran on this version and landed.
	pub fn settled(&self, doc: &Document) -> bool {
		self.bases.is_none()
			|| !doc.meta.tier().highlight()
			|| (self.task.is_none()
				&& self.diffed == Some(doc.version)
				&& self.seen == Some(doc.version))
	}

	/// The edit reverting `hunk` to the base's lines in `text`.
	pub fn revert(&self, text: &Rope, hunk: &Hunk) -> Option<ChangeSet> {
		let base = self.base()?;
		let mut range = line_byte(text, hunk.new.start)..line_byte(text, hunk.new.end);
		// Lines added past a base whose last line has no break: the break
		// that started them goes too.
		let unterminated = !base.is_empty() && base.line_to_byte(base.len_lines() - 1) < base.len();
		if hunk.old.is_empty()
			&& hunk.old.start == base.len_lines()
			&& unterminated
			&& range.end == text.len()
			&& hunk.new.start > 0
		{
			range.start = text.line_range(hunk.new.start - 1).end;
		}
		let old = base.text(line_byte(base, hunk.old.start)..line_byte(base, hunk.old.end));
		let changes = ChangeSet::replace(text.len(), range, old);
		(!changes.is_empty()).then_some(changes)
	}

	/// The patch staging `hunk` of `text` ([`stage_patch`]; `None` unless
	/// the host stages and the hunks compare with the index).
	pub fn stage_patch(&self, text: &Rope, hunk: &Hunk) -> Option<String> {
		if !self.can_stage() {
			return None;
		}
		Some(stage_patch(self.bases.as_ref()?.index.as_ref()?, text, hunk))
	}
}

/// Lines of context around a staged hunk (git's default).
const CONTEXT: usize = 3;

/// One line of a patch hunk: its side (`b' '`, `b'-'`, `b'+'`) and its
/// text with its terminator (none: the file's last line has no break).
type PatchLine<'a> = (u8, std::borrow::Cow<'a, str>);

/// Line `line` of `rope` with its terminator (empty past the last break).
fn full_line(rope: &Rope, line: usize) -> std::borrow::Cow<'_, str> {
	rope.text(line_byte(rope, line)..line_byte(rope, line + 1))
}

/// The unified-diff hunk that stages `hunk` of `text` into `index`.
///
/// It is `@@ … @@` and its lines, with [`CONTEXT`] lines of the index around
/// it. The host applies it to the index under the file's `diff --git` header
/// ([`crate::CodeAction::Stage`]), as the git block's line staging applies its
/// partial patches (`stencil_vcs::GitRepo::apply_patch`, cached). Lines
/// keep their terminators (`\r\n` too); a last line without one gets git's
/// `\ No newline at end of file`.
pub fn stage_patch(index: &Rope, text: &Rope, hunk: &Hunk) -> String {
	let before = hunk.old.start.saturating_sub(CONTEXT)..hunk.old.start;
	let after = hunk.old.end..(hunk.old.end + CONTEXT).min(index.len_lines());
	let mut lines: Vec<PatchLine<'_>> =
		Vec::with_capacity(before.len() + hunk.old.len() + hunk.new.len() + after.len() + 1);
	lines.extend(before.clone().map(|l| (b' ', full_line(index, l))));
	// The index's last line (no break) with text lines added after it: git
	// removes it and adds it back with the break the text gave it.
	if let Some(last) = lines.last_mut()
		&& hunk.old.is_empty()
		&& !hunk.new.is_empty()
		&& !last.1.is_empty()
		&& !last.1.ends_with('\n')
		&& hunk.new.start > 0
	{
		last.0 = b'-';
		let again = full_line(text, hunk.new.start - 1);
		lines.push((b'+', again));
	}
	lines.extend(hunk.old.clone().map(|l| (b'-', full_line(index, l))));
	lines.extend(hunk.new.clone().map(|l| (b'+', full_line(text, l))));
	lines.extend(after.map(|l| (b' ', full_line(index, l))));
	// The empty "line" past a final break is no line to git.
	lines.retain(|(_, s)| !s.is_empty());
	let count = |skip: u8| lines.iter().filter(|(k, _)| *k != skip).count();
	let (old, new) = (count(b'+'), count(b'-'));
	// git numbers from 1; an empty side names the line before it.
	let start = |n: usize| {
		if n == 0 {
			before.start
		} else {
			before.start + 1
		}
	};
	let mut out = format!("@@ -{},{old} +{},{new} @@\n", start(old), start(new));
	for (kind, s) in &lines {
		out.push(char::from(*kind));
		out.push_str(s);
		if !s.ends_with('\n') {
			out.push_str("\n\\ No newline at end of file\n");
		}
	}
	out
}

/// Hunks below `s` shift with it (the ones it touches keep their lines
/// until the next diff).
fn shift(hunks: &mut [Hunk], s: Splice) {
	let delta = s.inserted as isize - s.removed as isize;
	if delta == 0 {
		return;
	}
	for h in hunks.iter_mut().filter(|h| h.new.start >= s.at + s.removed) {
		h.new = (h.new.start as isize + delta) as usize..(h.new.end as isize + delta) as usize;
	}
}

#[cfg(test)]
mod tests {
	use stencil_textbuf::Builder;

	use super::*;

	fn rope(s: &str) -> Rope {
		let mut b = Builder::new();
		b.push(s);
		b.finish()
	}

	#[test]
	fn unified_phantoms_precede_new_lines_for_unequal_changes() {
		for (old, new) in [(3..5, 7..10), (3..6, 7..8), (3..5, 7..7)] {
			let count = old.len() as u32;
			let hunk = Hunk { kind: Kind::Modified, old, new };
			assert_eq!(phantom_rows(&hunk), (7, count));
		}
	}

	#[test]
	fn hunks_classify_added_modified_and_deleted_lines() {
		let base = rope("a\nb\nc\nd\ne\n");
		let text = rope("a\nB\nc\ne\nf\n");
		let h = hunks(&base, &text);
		assert_eq!(h, [
			Hunk { kind: Kind::Modified, new: 1..2, old: 1..2 },
			Hunk { kind: Kind::Deleted, new: 3..3, old: 3..4 },
			Hunk { kind: Kind::Added, new: 4..5, old: 5..5 },
		]);
		assert_eq!(at(&h, 1).map(|h| h.kind), Some(Kind::Modified));
		assert_eq!(at(&h, 3).map(|h| h.kind), Some(Kind::Deleted));
		assert_eq!(at(&h, 4).map(|h| h.kind), Some(Kind::Added));
		assert_eq!(at(&h, 0), None);
		assert_eq!(at(&h, 2), None);
	}

	#[test]
	fn losing_the_final_line_and_its_break_modifies_the_new_last_line() {
		let h = hunks(&rope("a\nb"), &rope("a"));
		assert_eq!(h, [Hunk { kind: Kind::Modified, new: 0..1, old: 0..2 }]);
	}

	#[test]
	fn baseline_is_the_index_with_unstaged_changes_else_head_with_staged_ones() {
		let committed = rope("one\ntwo\n");
		let staged = rope("one\n2\n");
		// Unstaged changes win: against the index.
		let bases =
			Bases { index: Some(staged.clone()), head: Some(committed.clone()), stage: false };
		let (baseline, h) = compare(&bases, &rope("one\n2\nthree\n"));
		assert_eq!(baseline, Some(Baseline::Index));
		assert_eq!(h, [Hunk { kind: Kind::Added, new: 2..3, old: 2..2 }]);
		// Only staged changes: against HEAD.
		let (baseline, h) = compare(&bases, &staged);
		assert_eq!(baseline, Some(Baseline::Head));
		assert_eq!(h, [Hunk { kind: Kind::Modified, new: 1..2, old: 1..2 }]);
		// Clean, or untracked: nothing.
		let clean =
			Bases { index: Some(committed.clone()), head: Some(committed.clone()), stage: false };
		assert_eq!(compare(&clean, &committed), (None, Vec::new()));
		assert_eq!(compare(&Bases::default(), &committed), (None, Vec::new()));
		// Staged as a new file: every line added against HEAD.
		let new = Bases { index: Some(committed.clone()), head: None, stage: false };
		assert_eq!(
			compare(&new, &committed),
			(Some(Baseline::Head), vec![Hunk { kind: Kind::Added, new: 0..2, old: 0..0 }])
		);
		assert_eq!(pick_first(true, true), Some(Baseline::Index));
		assert_eq!(pick_first(false, false), None);
	}

	#[test]
	fn rehashing_edited_lines_matches_hashing_the_whole_text() {
		let before = rope("a\nb\nc\nd\n");
		let after = rope("a\nB\nnew\nc\nd\n");
		// Line 1 edited, then a line inserted after it: one dirty range.
		let mut dirty = Vec::new();
		mark(&mut dirty, Splice { at: 1, removed: 1, inserted: 1 });
		mark(&mut dirty, Splice { at: 2, removed: 1, inserted: 2 });
		assert_eq!(dirty, [Dirty { was: 1..3, now: 1..4 }]);
		let mut patched = hashes(&before);
		assert!(patch(&mut patched, &dirty, &after));
		assert_eq!(patched, hashes(&after));
		// Ranges that no longer fit: hash it whole.
		let wrong = [Dirty { was: 9..10, now: 9..10 }];
		assert!(!patch(&mut hashes(&before), &wrong, &after));
	}

	#[test]
	fn dirty_ranges_merge_where_edits_meet_and_move_below_them() {
		let mut dirty = Vec::new();
		// Lines 10..12 became one line; line 20 (now 19) became three.
		mark(&mut dirty, Splice { at: 10, removed: 2, inserted: 1 });
		mark(&mut dirty, Splice { at: 19, removed: 1, inserted: 3 });
		assert_eq!(dirty, [Dirty { was: 10..12, now: 10..11 }, Dirty { was: 20..21, now: 19..22 }]);
		// Two lines inserted above both move them.
		mark(&mut dirty, Splice { at: 0, removed: 1, inserted: 3 });
		assert_eq!(dirty, [
			Dirty { was: 0..1, now: 0..3 },
			Dirty { was: 10..12, now: 12..13 },
			Dirty { was: 20..21, now: 21..24 }
		]);
		// An edit from inside the second through the third joins them.
		mark(&mut dirty, Splice { at: 12, removed: 10, inserted: 1 });
		assert_eq!(dirty, [Dirty { was: 0..1, now: 0..3 }, Dirty { was: 10..21, now: 12..15 }]);
	}

	#[test]
	fn reverting_every_hunk_gives_back_the_base() {
		for (base, text) in [
			("a\nb\nc\nd\ne\n", "a\nB\nc\ne\nf\n"),
			("one\ntwo", "zero\none\ntwo\nthree"),
			("x\ny\n", "x\ny"),
			("", "new\n"),
		] {
			let (base, mut text) = (rope(base), rope(text));
			let changes = Changes {
				bases: Some(Bases { index: Some(base.clone()), head: None, stage: false }),
				baseline: Some(Baseline::Index),
				..Changes::default()
			};
			// Last hunk first, so the earlier ones keep their lines.
			for h in hunks(&base, &text).iter().rev() {
				if let Some(edit) = changes.revert(&text, h) {
					edit.apply(&mut text);
				}
			}
			assert_eq!(text.text(0..text.len()), base.text(0..base.len()));
		}
	}

	#[test]
	fn a_staged_hunk_is_a_patch_of_the_index_with_context() {
		let index = rope("1\n2\n3\n4\nb\n5\n6\n7\n8\n");
		let text = rope("1\n2\n3\n4\nB\r\n5\n6\n7\n8\nend");
		let h = hunks(&index, &text);
		assert_eq!(
			stage_patch(&index, &text, &h[0]),
			"@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-b\n+B\r\n 5\n 6\n 7\n"
		);
		// Added past the index's last line: the text's last line has no
		// break.
		assert_eq!(
			stage_patch(&index, &text, &h[1]),
			"@@ -7,3 +7,4 @@\n 6\n 7\n 8\n+end\n\\ No newline at end of file\n"
		);
		// Lines added after an index line without a break: that line comes
		// back with the text's break.
		let (index, text) = (rope("a\nb"), rope("a\nb\nc\n"));
		let h = hunks(&index, &text);
		assert_eq!(
			stage_patch(&index, &text, &h[0]),
			"@@ -1,2 +1,3 @@\n a\n-b\n\\ No newline at end of file\n+b\n+c\n"
		);
		// Into an empty index.
		let (index, text) = (rope(""), rope("x\n"));
		let h = hunks(&index, &text);
		assert_eq!(stage_patch(&index, &text, &h[0]), "@@ -0,0 +1,1 @@\n+x\n");
		// Staging needs the index as the baseline and a host that stages.
		let changes = Changes {
			bases: Some(Bases { index: Some(index), head: None, stage: false }),
			baseline: Some(Baseline::Index),
			..Changes::default()
		};
		assert_eq!(changes.stage_patch(&text, &h[0]), None);
	}

	/// Checks that `hunks` align `base` and `text` (the lines around them
	/// equal) and returns their cost: lines removed plus lines added.
	fn cost(hunks: &[Hunk], base: &[u64], text: &[u64]) -> usize {
		let (mut o, mut n, mut cost) = (0, 0, 0);
		for h in hunks {
			assert_eq!(base[o..h.old.start], text[n..h.new.start], "{hunks:?}");
			let kind = match (h.old.is_empty(), h.new.is_empty()) {
				(true, _) => Kind::Added,
				(false, true) => Kind::Deleted,
				(false, false) => Kind::Modified,
			};
			assert_eq!(h.kind, kind, "{h:?}");
			cost += h.old.len() + h.new.len();
			(o, n) = (h.old.end, h.new.end);
		}
		assert_eq!(base[o..], text[n..], "{hunks:?}");
		cost
	}

	#[test]
	fn re_diffs_switch_between_index_and_head_as_the_text_leaves_and_meets_the_index() {
		use stencil_textbuf::{EditKind, Selections, Transaction, encoding};

		use crate::FileMeta;

		// "b" is staged; the text equals the index.
		let bases = Bases { index: Some(rope("a\nb\n")), head: Some(rope("a\n")), stage: true };
		let waker: stencil_thread::Wake = stencil_thread::Wake::Noop;
		let meta = FileMeta::new("t.rs", crate::Kind::Code, 4, encoding::Meta::default(), false);
		let mut doc = Document::new(rope("a\nb\n"), meta, &waker);
		let mut changes = Changes::default();
		changes.set_bases(Some(bases));
		let mut now = 0.0;
		let mut edit =
			|doc: &mut Document, changes: &mut Changes, range: Range<usize>, insert: &str| {
				let tx = Transaction {
					changes: ChangeSet::replace(doc.text.len(), range, insert),
					before:  Selections::caret(0),
					after:   Selections::caret(0),
					kind:    EditKind::Insert,
					at_ms:   now,
				};
				doc.apply(&tx);
				now = changes.pull(doc, now).wake_at.unwrap_or(now);
				while !changes.settled(doc) {
					changes.pull(doc, now);
					std::thread::yield_now();
				}
			};
		while !changes.settled(&doc) {
			changes.pull(&doc, 0.0);
			std::thread::yield_now();
		}
		assert_eq!(changes.baseline(), Some(Baseline::Head));
		assert_eq!(changes.hunks(), [Hunk { kind: Kind::Added, new: 1..2, old: 1..1 }]);
		// Typing leaves the index: against it from now on.
		edit(&mut doc, &mut changes, 0..0, "x");
		assert_eq!(changes.baseline(), Some(Baseline::Index));
		assert_eq!(changes.hunks(), [Hunk { kind: Kind::Modified, new: 0..1, old: 0..1 }]);
		// Typing on keeps the line modified.
		edit(&mut doc, &mut changes, 1..1, "y");
		assert_eq!(changes.hunks(), [Hunk { kind: Kind::Modified, new: 0..1, old: 0..1 }]);
		// Back to the index: the staged changes show again, against HEAD.
		edit(&mut doc, &mut changes, 0..2, "");
		assert_eq!(changes.baseline(), Some(Baseline::Head));
		assert_eq!(changes.hunks(), [Hunk { kind: Kind::Added, new: 1..2, old: 1..1 }]);
	}

	#[test]
	fn re_diffs_match_a_whole_diff_after_every_edit() {
		use stencil_textbuf::{EditKind, Selections, Transaction, encoding};

		use crate::FileMeta;

		let (mut edits, mut on_thread, mut ties) = (0, 0, 0);
		// Dense changes (a few dozen lines apart), sparse ones (a few hundred
		// apart: windows stay apart from far hunks) and very sparse ones
		// (thousands of unchanged lines between hunks).
		for (lines, modify, drop) in [(400, 37, 53), (1500, 211, 173), (8000, 1999, 2501)] {
			let seed = 0x9e37_79b9_7f4a_7c15_u64 ^ lines as u64;
			let mut state = seed;
			let mut rng = move |n: usize| {
				state ^= state << 13;
				state ^= state >> 7;
				state ^= state << 17;
				(state % n.max(1) as u64) as usize
			};
			// Unique lines between repeated ones (blank, braces), and a text
			// with a change every few dozen lines.
			let line = |i: usize| match i % 7 {
				0 => String::new(),
				3 => "}".to_owned(),
				_ => format!("let v{i} = f({}, {});", i * 31 % 97, i % 5),
			};
			let base: String = (0..lines).map(|i| line(i) + "\n").collect();
			let text: String = (0..lines)
				.filter(|i| i % drop != 20)
				.map(|i| match i % modify {
					5 => format!("let v{i} = g({});\n", i % 11),
					9 => line(i) + "\nextra();\n",
					_ => line(i) + "\n",
				})
				.collect();
			let base = rope(&base);
			let bases = Bases { index: Some(base.clone()), head: Some(base.clone()), stage: false };
			let waker: stencil_thread::Wake = stencil_thread::Wake::Noop;
			let meta = FileMeta::new(
				"t.rs",
				crate::Kind::Code,
				text.len() as u64,
				encoding::Meta::default(),
				false,
			);
			let mut doc = Document::new(rope(&text), meta, &waker);
			let mut changes = Changes::default();
			changes.set_bases(Some(bases.clone()));
			let mut now = 0.0;
			while !changes.settled(&doc) {
				changes.pull(&doc, now);
				std::thread::yield_now();
			}
			let base_hashes = hashes(&base);
			for k in 0..64 {
				let t = &doc.text;
				let len = t.len_lines();
				// Half the edits land on or next to a hunk.
				let l = match changes
					.hunks()
					.get(rng(changes.hunks().len()))
					.filter(|_| rng(2) == 0)
				{
					Some(h) => (h.new.start + rng(3)).saturating_sub(1).min(len - 1),
					None => rng(len),
				};
				let (start, end) = (line_byte(t, l), line_byte(t, l + 1));
				let mid = start + (end - start) / 2;
				let (range, insert) = match rng(11) {
					0 => (start..start, format!("fresh {k}\n")),
					1 => (start..end, String::new()),
					2 => (start..start, format!("w{k} ")),
					3 => (mid..mid, "\n".to_owned()),
					4 if end > start && t.text(end - 1..end) == "\n" => (end - 1..end, String::new()),
					5 => (start..start, ["}\n", "\n"][rng(2)].to_owned()),
					6 => (0..0, format!("top {k}\n")),
					7 => (t.len()..t.len(), format!("tail {k}\n")),
					8 if l < base.len_lines() => (start..end, full_line(&base, l).into_owned()),
					9 => (start..line_byte(t, l + 3), String::new()),
					_ => (line_byte(t, len - 1)..t.len(), String::new()),
				};
				let tx = Transaction {
					changes: ChangeSet::replace(t.len(), range, insert),
					before:  Selections::caret(0),
					after:   Selections::caret(0),
					kind:    EditKind::Insert,
					at_ms:   now,
				};
				let before = doc.version;
				doc.apply(&tx);
				if doc.version == before {
					continue;
				}
				edits += 1;
				now = changes.pull(&doc, now).wake_at.expect("a debounced diff");
				changes.pull(&doc, now);
				on_thread += usize::from(changes.task.is_none());
				while !changes.settled(&doc) {
					changes.pull(&doc, now);
					std::thread::yield_now();
				}
				let (baseline, whole) = compare(&bases, &doc.text);
				assert_eq!(changes.baseline(), baseline, "edit {k}");
				let text_hashes = hashes(&doc.text);
				if changes.hunks() != whole {
					// A tie: another alignment as short.
					ties += 1;
					assert_eq!(
						cost(changes.hunks(), &base_hashes, &text_hashes),
						cost(&whole, &base_hashes, &text_hashes),
						"seed {seed:x}, edit {k}: {:?} vs {whole:?}",
						changes.hunks()
					);
				}
				if !changes.capped() {
					for (i, h) in changes.hunks().iter().enumerate() {
						assert_eq!(
							changes.words(i),
							Some(&hunk_words(h, &base, &doc.text)),
							"edit {k}, hunk {h:?}"
						);
					}
				}
			}
		}
		assert!(on_thread * 10 >= edits * 9, "{on_thread} of {edits} re-diffs on the thread");
		assert!(ties * 50 <= edits, "{ties} ties in {edits} edits");
	}
}
