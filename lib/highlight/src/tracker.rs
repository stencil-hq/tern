//! Incremental highlighting of an editable text: a [`Tracker`].
//!
//! One worker thread per tracker lexes the text top to bottom and keeps the
//! parser state (a `(ParseState, ScopeStack)`) at about every
//! [`CHECKPOINT`]th line, so any line can be re-lexed from the nearest
//! checkpoint above it. The UI thread owns a window of per-line spans
//! around the viewport ([`WINDOW`] lines), fed by batches the worker
//! publishes and pulled with [`Tracker::sync`].
//!
//! - **Frontier.** Lines above `known` are exact: their checkpoints and
//!   published spans came from the true state. Everything the exact pass wrote
//!   below `known` before an edit (checkpoints, cached spans) stays, shifted by
//!   the edit, and each edit leaves a *dirty* mark at its first line.
//! - **Convergence.** An edit pulls `known` back to its line. The pass re-lexes
//!   from the checkpoint above it and, at each stored checkpoint it reaches,
//!   compares the new state with the stored one (`PartialEq`). Equal means
//!   everything the old pass derived from there up to the next dirty mark still
//!   holds, so `known` jumps there and lexing stops: an edit inside a function
//!   body costs a few dozen lines, while opening a block comment re-lexes on
//!   (viewport first, since it is in line order).
//! - **Priority.** Explicit requests from [`Tracker::want`] (exact re-lex of
//!   viewport lines the window lacks, then speculation) come before the pass,
//!   which serves edits and fills the rest of the file. An atomic generation,
//!   checked before every line read (including safe-start lookups), pre-empts
//!   each worker within one line; the pass keeps what it did on the current
//!   text (its state becomes the frontier).
//! - **Speculation.** A viewport more than [`SPECULATE`] lines past the
//!   frontier is lexed from a fresh state at a nearby *safe* line (see
//!   [`safe_start`]); those spans are [`Exact::Speculative`] until the pass
//!   arrives and replaces the lines that differ.
//! - **No flash.** An edit keeps the edited lines' spans (and shifts all later
//!   ones) until new ones arrive; [`Tracker::lex_now`] re-lexes the edited line
//!   synchronously when its start state is cached (the worker publishes start
//!   states for a band of [`STARTS_MARGIN`] lines around the viewport, which
//!   moves only once the viewport leaves it: scrolling re-lexes a band's worth
//!   of lines at a time, not a checkpoint's lead-in per line). A line wider
//!   than the viewport lexes only through the columns it shows plus
//!   [`NOW_MARGIN`] (syntect costs about 0.8 µs a char of dense code), keeps
//!   spans for the shown part and is [`Exact::Speculative`] until the worker's
//!   exact re-lex, which follows every edit.
//! - **Batches** publish every [`BATCH_TIME`] of work or [`BATCH_LINES`] lines
//!   and call `wake`; while [`Tracker::pause`]d nothing is published and the
//!   worker parks.
//! - Lines over [`LINE_CAP`] chars lex only their start.
//! - **Captures.** Every tracker is registered on the thread that started it,
//!   so [`settle`] can block until each one's viewport lines are exact
//!   (offscreen captures, which then tick the views to pull them).
//! - **Grammar sets.** Every state holds the grammar set it started on and
//!   lexes with it alone. [`refresh`] re-resolves the trackers whose grammar
//!   resolved against an older set as [`Tracker::set_grammar`] does (spans stay
//!   until their replacements arrive); the UI half drops its start states at
//!   the next [`Tracker::sync`].

use std::{
	cell::RefCell,
	collections::VecDeque,
	ops::Range,
	sync::{
		Arc, Weak,
		atomic::{AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex, MutexGuard};
use stencil_thread::{Builder, Qos};

use super::{
	Grammar, Lang,
	syntax::{self, Parser, generation, push_merged},
	token::{Exact, Lines, Run, Token},
};

/// Parser state at the start of a line.
#[derive(Clone, PartialEq, Eq)]
struct State(Parser);

#[expect(clippy::non_send_fields_in_send_ty, reason = "see the safety comment")]
// SAFETY: a `Parser` is `!Send`/`!Sync` only through its syntect
// `ParseState`, and that only through the Oniguruma
// `Region` of a backreferencing context's captures: a plain heap block the
// value owns exclusively (cloning copies it, dropping frees it), with no
// thread affinity and no interior mutability. Moving a state to another
// thread is therefore sound, and so is sharing one: through `&State` (the
// interned checkpoints behind `Arc`) it is only read, by `clone` and `==`.
unsafe impl Send for State {}
// SAFETY: see above; nothing mutates a `State` through a shared reference.
unsafe impl Sync for State {}

impl State {
	/// The state at the start of a `lang` text.
	fn fresh(lang: &Lang) -> Self {
		Self(lang.fresh())
	}
}

/// A grammar's resolution on the worker.
#[derive(Clone, PartialEq, Eq)]
enum Resolved {
	/// Not resolved yet.
	Pending,
	/// No grammar in the set of this [`generation`]: the text stays plain.
	Plain(u64),
	/// This grammar.
	Lang(Lang),
}

impl Resolved {
	/// The [`generation`] of the set it resolved against (`None`: pending).
	fn generation(&self) -> Option<u64> {
		match self {
			Self::Pending => None,
			Self::Plain(generation) => Some(*generation),
			Self::Lang(lang) => Some(lang.generation()),
		}
	}
}

/// Lines between checkpoints the pass adds.
const CHECKPOINT: usize = 32;
/// Most lines of spans the UI keeps around the viewport.
const WINDOW: usize = 8192;
/// The window recenters when the viewport comes this close to its edge.
const MARGIN: usize = 1024;
/// Lines past each edge of the viewport whose start states the UI keeps;
/// the band recenters when the viewport leaves it. Each recentering
/// re-lexes the lines it adds from the checkpoint above them, so a band a
/// checkpoint wide re-lexes each line scrolled through about twice.
const STARTS_MARGIN: usize = CHECKPOINT;
/// Most lines one published batch holds before `wake`.
const BATCH_LINES: usize = 400;
/// Most work one published batch holds before `wake`.
const BATCH_TIME: Duration = Duration::from_millis(4);
/// Never-lexed lines left that start a pre-lex helper.
const PRE_MIN: usize = 20_000;
/// A viewport this far past the frontier is lexed speculatively.
const SPECULATE: usize = 5000;
/// How far above the viewport speculation looks for a safe line.
const SAFE_LOOK: usize = 1000;
/// How far above a candidate safe line the block-comment scan looks.
const COMMENT_LOOK: usize = 64;
/// Chars of a line lexed; the rest stays plain.
const LINE_CAP: usize = 10_000;
/// Most chars [`Tracker::lex_now`] lexes on the UI thread.
const NOW_CAP: usize = 1000;
/// Chars [`Tracker::lex_now`] lexes past the viewport's columns, so the
/// lookaheads of the shown part see the text they test. Truncation is not
/// exact in general; over this repo's sources (178k cuts) the shown part
/// matched the whole line's lex for Rust, Go, Python, HTML, CSS and TSX at
/// 64, with 4 in 10k TypeScript and 35 in 15k Markdown cuts differing
/// (lookaheads to a line's `=>` or end); at 32 Rust still matched and
/// TypeScript differed in 19.
const NOW_MARGIN: usize = 64;

/// Incremental highlighting of an editable text (see the module docs).
///
/// Call [`Self::edit`] with every new snapshot, [`Self::want`] with the
/// viewport's rows, and [`Self::sync`] when `wake` fires (sync before want
/// within a frame); read spans with [`Self::spans`].
pub struct Tracker {
	/// Shared with the worker.
	shared:      Arc<Shared>,
	/// Spans of the lines around the viewport.
	win:         Ring<Slot>,
	/// Start states of the viewport's lines and [`STARTS_MARGIN`] around
	/// them, for [`Self::lex_now`].
	starts:      Ring<Option<Box<State>>>,
	/// Lines of the current text.
	len:         usize,
	/// The latest resolution pulled from the worker.
	lang:        Resolved,
	/// [`Inner::grammars`] when `lang` and `starts` were last reset.
	grammars:    u64,
	/// The published batches last pulled (buffers reused).
	spare:       Out,
	/// Line buffer for [`Self::lex_now`].
	buf:         String,
	/// Chars at a line's start the viewport shows (`None`: whole lines).
	cols:        Option<usize>,
	/// The pending exact request: id, lines.
	asked_exact: Option<(u64, Range<usize>)>,
	/// The pending speculative request: id, lines.
	asked_spec:  Option<(u64, Range<usize>)>,
	/// The next request id.
	next_id:     u64,
	/// Publishing is deferred.
	paused:      bool,
}

/// One cached line of the window.
#[derive(Default)]
struct Slot {
	/// Its spans.
	runs: Vec<Run>,
	/// Whether it has spans, and how exact.
	has:  Option<Exact>,
}

/// Lines the worker published since the last sync.
#[derive(Default)]
struct Out {
	/// Published lines, in publishing order.
	lines:      Vec<Pub>,
	/// Their spans (`Pub::runs` index here).
	runs:       Vec<Run>,
	/// The id of the last exact request completed.
	exact_done: Option<u64>,
	/// The id of the last speculative request completed.
	spec_done:  Option<u64>,
}

impl Out {
	/// Forgets everything, keeping the buffers.
	fn clear(&mut self) {
		self.lines.clear();
		self.runs.clear();
		self.exact_done = None;
		self.spec_done = None;
	}
}

/// One published line.
struct Pub {
	/// Its line.
	line:  usize,
	/// How exact.
	exact: Exact,
	/// Its spans in [`Out::runs`].
	runs:  Range<usize>,
	/// Its start state (viewport lines of an exact lex only).
	start: Option<Box<State>>,
	/// An edit above it came after it was lexed: it holds only if the pass
	/// converges before it, so it may refresh a line the window shows but
	/// never fills an empty one (which the pass or a re-lex fills).
	stale: bool,
}

/// What the UI and the worker share, under the lock.
struct Inner {
	/// The grammar asked for.
	grammar:  Grammar,
	/// Its resolution.
	lang:     Resolved,
	/// Bumped by [`Tracker::set_grammar`] and [`refresh`].
	grammars: u64,
	/// The current text.
	text:     Arc<dyn Lines>,
	/// Bumped by every edit and grammar change: work of an older value is
	/// discarded.
	edits:    u64,
	/// Lines `..known` are exact.
	known:    usize,
	/// The exact state at `known` when no checkpoint sits there.
	front:    Option<(usize, Box<State>)>,
	/// Lines `..reach` hold results of an exact pass (stale past `known`).
	reach:    usize,
	/// Checkpoints: state at the start of the line, sorted by line. Equal
	/// states share one allocation ([`Worker::intern`]): code revisits a few
	/// states (top level, inside a function, …) over and over.
	ckpts:    Vec<(usize, Arc<State>)>,
	/// First lines of edits past `known` the pass has not re-lexed, sorted.
	dirty:    Vec<usize>,
	/// The viewport rows (start states published for these).
	rows:     Range<usize>,
	/// The UI's window (spans published for these).
	window:   Range<usize>,
	/// Exact re-lex asked for: id, lines (all below `known`).
	exact:    Option<(u64, Range<usize>)>,
	/// Speculative lex asked for: id, lines.
	spec:     Option<(u64, Range<usize>)>,
	/// Published, not yet synced.
	out:      Out,
	/// Publishing is deferred: the worker parks.
	paused:   bool,
	/// The tracker is dropped (or has no worker): the worker exits.
	stop:     bool,
	/// The worker holds a task.
	busy:     bool,
	/// The worker holds an exact or speculative request.
	serving:  bool,
	/// At the UI's last ask it held exact spans and start states for every
	/// viewport line.
	shown:    bool,
	/// The pre-lex helper's chunk, while one runs or waits to be met.
	pre:      Option<Pre>,
	/// The last pre-lex chunk id.
	pre_ids:  u64,
}

/// A chunk of never-lexed lines a helper thread lexes ahead of the exact
/// pass, from a guessed state at a safe line. Its states are candidates:
/// when the pass meets one equal to its own (convergence), everything the
/// helper derived from there is exact, and the pass jumps to its end.
struct Pre {
	/// Which chunk (the helper's work of an older one is dropped).
	id:    u64,
	/// Candidate states at the start of their lines, sorted by line.
	ckpts: Vec<(usize, Arc<State>)>,
	/// Lines `..done` of the chunk are lexed (`state` is at `done`).
	done:  usize,
	/// The state at the start of line `done`.
	state: Option<Box<State>>,
}

impl Inner {
	/// Whether the viewport's lines are exact and published, or never will
	/// be (stopped, paused, no grammar).
	fn settled(&self) -> bool {
		if self.stop || self.paused {
			return true;
		}
		match self.lang {
			Resolved::Pending => false,
			Resolved::Plain(_) => true,
			Resolved::Lang(_) => {
				!self.serving
					&& self.exact.is_none()
					&& self.spec.is_none()
					&& self.known >= self.rows.end.min(self.text.len())
			},
		}
	}

	/// The first pre-lexed candidate line after `line` (`usize::MAX`: none).
	fn pre_after(&self, line: usize) -> usize {
		self.pre.as_ref().map_or(usize::MAX, |p| {
			p.ckpts
				.get(p.ckpts.partition_point(|c| c.0 <= line))
				.map_or(usize::MAX, |c| c.0)
		})
	}

	/// Stops the pre-lex helper and forgets its chunk.
	fn cancel_pre(&mut self, shared: &Shared) {
		if self.pre.take().is_some() {
			shared.pre_epoch.fetch_add(1, Ordering::AcqRel);
		}
	}

	/// When the pass's `state` at checkpoint `i` (just written) equals the
	/// helper's candidate there, takes the helper's work as exact: its later
	/// candidates become checkpoints and the frontier jumps to its end.
	/// Whether it did.
	fn adopt(&mut self, shared: &Shared, i: usize, state: &State) -> bool {
		let line = self.ckpts[i].0;
		let Some(pre) = &self.pre else {
			return false;
		};
		let Ok(j) = pre.ckpts.binary_search_by_key(&line, |c| c.0) else {
			return false;
		};
		if *pre.ckpts[j].1 != *state {
			return false;
		}
		let Some(mut pre) = self.pre.take() else {
			return false;
		};
		shared.pre_epoch.fetch_add(1, Ordering::AcqRel);
		#[cfg(test)]
		shared.adopted.fetch_add(1, Ordering::Relaxed);
		// The chunk lies past everything lexed before (`pre_start`), so no
		// checkpoint follows this one.
		self.ckpts.truncate(i + 1);
		self.ckpts.extend(pre.ckpts.drain(j + 1..));
		let passed = self.dirty.partition_point(|&d| d < pre.done);
		self.dirty.drain(..passed);
		self.known = pre.done;
		self.reach = self.reach.max(pre.done);
		self.front = pre.state.map(|s| (pre.done, s));
		true
	}

	/// Index of the last checkpoint at or above `line`.
	fn ckpt_before(&self, line: usize) -> Option<usize> {
		self.ckpts.partition_point(|c| c.0 <= line).checked_sub(1)
	}

	/// The exact state to lex from for line `line` (below or at `known`):
	/// the frontier's when it is closer, else the nearest exact checkpoint's,
	/// else a fresh one at line 0. A checkpoint at `known` itself may be
	/// stale (a deletion shifts the state after it there), so it is skipped.
	fn start_for(&self, line: usize, lang: &Lang) -> (usize, State) {
		let known = self.known;
		let ck = self
			.ckpts
			.partition_point(|c| c.0 < line || (c.0 == line && line < known))
			.checked_sub(1)
			.map(|i| &self.ckpts[i]);
		match (&self.front, ck) {
			(Some((at, state)), ck) if *at <= line && ck.is_none_or(|c| c.0 < *at) => {
				(*at, (**state).clone())
			},
			(_, Some((at, state))) => (*at, (**state).clone()),
			_ => (0, State::fresh(lang)),
		}
	}

	/// Resolves the grammar again and forgets everything lexed: the worker
	/// lexes from the top; published spans stay with the UI until their
	/// replacements arrive.
	fn regrammar(&mut self) {
		self.grammars += 1;
		self.lang = Resolved::Pending;
		self.edits += 1;
		self.known = 0;
		self.front = None;
		self.reach = 0;
		self.ckpts.clear();
		self.dirty.clear();
		self.exact = None;
		self.spec = None;
		self.out.clear();
		self.pre = None;
	}

	/// Maps the bookkeeping through an edit: lines `at..at + removed`
	/// became `at..at + inserted`.
	fn edit(&mut self, text: Arc<dyn Lines>, at: usize, removed: usize, inserted: usize) {
		let shift = |l: usize| {
			if l <= at {
				Some(l)
			} else if l < at + removed {
				None
			} else {
				Some(l - removed + inserted)
			}
		};
		self.text = text;
		self.edits += 1;
		// Data past the frontier is only as good as a comparison at the
		// frontier would show: when an edit pulls the frontier back, the old
		// one becomes a boundary convergence must not jump over.
		let frontier = (self.known > at && self.known < self.reach).then_some(self.known);
		if self.known > at {
			self.known = at;
			if self.front.as_ref().is_some_and(|f| f.0 > at) {
				self.front = None;
			}
		}
		self.ckpts.retain_mut(|(l, _)| {
			shift(*l).is_some_and(|n| {
				*l = n;
				true
			})
		});
		// A deletion lands the state after it on the state before it: the
		// earlier one is the true one.
		self.ckpts.dedup_by(|b, a| a.0 == b.0);
		if self.reach > at {
			self.reach = shift(self.reach).unwrap_or(at);
		}
		for d in &mut self.dirty {
			*d = shift(*d).unwrap_or(at);
		}
		let marks = [(at < self.reach).then_some(at), frontier.map(|k| shift(k).unwrap_or(at))];
		for mark in marks.into_iter().flatten() {
			if let Err(i) = self.dirty.binary_search(&mark) {
				self.dirty.insert(i, mark);
			}
		}
		self.exact = None;
		self.spec = None;
		// The helper lexes the old text; `Tracker::edit` stops it.
		self.pre = None;
		// Published lines move with their text (a pure insertion at `at`
		// pushes line `at` down); replaced ones go.
		self.out.lines.retain_mut(|p| {
			if p.line >= at + removed {
				p.line = p.line - removed + inserted;
				p.start = None;
				p.stale = true;
			} else if p.line >= at {
				return false;
			}
			true
		});
	}
}

/// The tracker's shared half.
struct Shared {
	/// Bookkeeping and published output.
	inner:     Mutex<Inner>,
	/// Signaled when the worker has something to do.
	ready:     Condvar,
	/// Signaled when the worker published, moved the frontier or finished
	/// a task ([`settle`] waits on it).
	progress:  Condvar,
	/// Bumped whenever the worker's current task goes stale.
	epoch:     AtomicU64,
	/// Called after each published batch.
	wake:      Box<dyn Fn() + Send + Sync>,
	/// Bumped whenever the pre-lex helper's chunk goes stale.
	pre_epoch: AtomicU64,
	/// Lines lexed by the worker.
	#[cfg(test)]
	lexed:     AtomicU64,
	/// Pre-lexed chunks the pass took over.
	#[cfg(test)]
	adopted:   AtomicU64,
}

impl Shared {
	/// Pre-empts the worker's current task and wakes it.
	fn poke(&self) {
		self.epoch.fetch_add(1, Ordering::AcqRel);
		self.ready.notify_one();
	}
}

thread_local! {
	/// The trackers started on this thread, for [`settle`].
	static TRACKERS: RefCell<Vec<Weak<Shared>>> = const { RefCell::new(Vec::new()) };
}

/// Blocks until every live tracker started on this thread has its
/// viewport's lines exact and published; whether any has published
/// viewport lines its view has not synced yet (tick the views, then ask
/// again: a sync can ask for more).
pub fn settle() -> bool {
	let trackers: Vec<Arc<Shared>> = TRACKERS.with_borrow_mut(|trackers| {
		trackers.retain(|t| t.strong_count() > 0);
		trackers.iter().filter_map(Weak::upgrade).collect()
	});
	let _span = tracing::trace_span!("settle_trackers", trackers = trackers.len()).entered();
	let mut pending = false;
	for shared in &trackers {
		let mut g = shared.inner.lock();
		while !g.settled() {
			shared.progress.wait(&mut g);
		}
		if g.stop || g.paused || !matches!(g.lang, Resolved::Lang(_)) {
			continue;
		}
		// Lines the pass lexed while the viewport moved went unpublished:
		// the view's next sync asks for them.
		pending |= !g.shown || g.out.lines.iter().any(|p| g.rows.contains(&p.line));
	}
	pending
}

/// Re-resolves the grammar of every live tracker started on this thread
/// whose grammar resolved against a set older than the current one (see
/// [`super::refresh`]); pending ones resolve against the current set anyway.
pub fn refresh() {
	let now = generation();
	let trackers: Vec<Arc<Shared>> = TRACKERS.with_borrow_mut(|trackers| {
		trackers.retain(|t| t.strong_count() > 0);
		trackers.iter().filter_map(Weak::upgrade).collect()
	});
	for shared in trackers {
		{
			let mut g = shared.inner.lock();
			if g.lang.generation().is_none_or(|at| at == now) {
				continue;
			}
			g.regrammar();
		}
		shared.pre_epoch.fetch_add(1, Ordering::AcqRel);
		shared.poke();
	}
}

impl Tracker {
	/// Starts highlighting `text` with `grammar` (resolved on the worker;
	/// without one nothing gets spans). `wake` runs after each published
	/// batch, on the worker thread.
	pub fn start(
		grammar: Grammar,
		text: Arc<dyn Lines>,
		wake: impl Fn() + Send + Sync + 'static,
	) -> Self {
		let len = text.len();
		let shared = Arc::new(Shared {
			inner:                Mutex::new(Inner {
				grammar,
				lang: Resolved::Pending,
				grammars: 0,
				text,
				edits: 0,
				known: 0,
				front: None,
				reach: 0,
				ckpts: Vec::new(),
				dirty: Vec::new(),
				rows: 0..0,
				window: 0..0,
				exact: None,
				spec: None,
				out: Out::default(),
				paused: false,
				stop: false,
				busy: false,
				serving: false,
				shown: false,
				pre: None,
				pre_ids: 0,
			}),
			ready:                Condvar::new(),
			progress:             Condvar::new(),
			epoch:                AtomicU64::new(0),
			wake:                 Box::new(wake),
			pre_epoch:            AtomicU64::new(0),
			#[cfg(test)]
			lexed:                AtomicU64::new(0),
			#[cfg(test)]
			adopted:              AtomicU64::new(0),
		});
		TRACKERS.with_borrow_mut(|trackers| {
			trackers.retain(|t| t.strong_count() > 0);
			trackers.push(Arc::downgrade(&shared));
		});
		let worker = Arc::clone(&shared);
		// A dedicated thread: it parks between edits and while paused. The
		// user sees and types into what it lexes.
		let spawned =
			Builder::new("stencil-tracker", Qos::User).spawn(move || Worker::default().run(&worker));
		if let Err(e) = spawned {
			// Without the thread every line stays plain.
			tracing::warn!(error = %e, "cannot start the tracker thread");
			shared.inner.lock().stop = true;
		}
		Self {
			shared,
			win: Ring::default(),
			starts: Ring::default(),
			len,
			lang: Resolved::Pending,
			grammars: 0,
			spare: Out::default(),
			buf: String::new(),
			cols: None,
			asked_exact: None,
			asked_spec: None,
			next_id: 0,
			paused: false,
		}
	}

	/// Takes the next snapshot: the old text's lines `at..at + removed`
	/// became its lines `at..at + inserted`. The edited lines keep their
	/// spans (and later lines shift) until new ones arrive.
	pub fn edit(&mut self, text: Arc<dyn Lines>, at: usize, removed: usize, inserted: usize) {
		self.len = text.len();
		self
			.win
			.edit(at, removed, inserted, WINDOW, &mut Slot::reset);
		self
			.starts
			.edit(at, removed, inserted, WINDOW, &mut reset_start);
		let starts = self.starts.range();
		for line in starts.start.max(at + 1)..starts.end {
			if let Some(start) = self.starts.get_mut(line) {
				*start = None;
			}
		}
		self.asked_exact = None;
		self.asked_spec = None;
		{
			let mut g = self.shared.inner.lock();
			g.edit(text, at, removed, inserted);
			self.shared.pre_epoch.fetch_add(1, Ordering::AcqRel);
			g.window = self.win.range();
			g.rows = self.starts.range();
		}
		self.shared.poke();
	}

	/// Sets the viewport's rows (plus overscan): they are lexed first, their
	/// spans cached, and their start states with those of a band around them
	/// ([`STARTS_MARGIN`]). `cols` bounds the chars at a line's start it
	/// shows (its right edge, scrolled; `None`: whole lines, as when
	/// wrapping), which is all [`Self::lex_now`] needs exact.
	pub fn want(&mut self, rows: Range<usize>, cols: Option<usize>) {
		self.cols = cols;
		let len = self.len;
		let start = rows.start.min(len);
		let rows = start..rows.end.clamp(start, len).min(start + WINDOW);
		let win = self.win.range();
		let keep = win.start <= rows.start
			&& rows.end <= win.end
			&& (rows.start - win.start >= MARGIN || win.start == 0)
			&& (win.end - rows.end >= MARGIN || win.end == len);
		if !keep {
			let span = WINDOW.min(len);
			let pad = (span - rows.len()) / 2;
			let base = rows.start.saturating_sub(pad).min(len - span);
			self.win.realign(base..base + span, &mut Slot::reset);
		}
		// The band moves only once the viewport leaves it, so scrolling asks
		// for a re-lex every `STARTS_MARGIN` lines, not every line. Start
		// states only arrive for lines of the window.
		let win = self.win.range();
		let held = self.starts.range();
		let covers = held.start <= rows.start && rows.end <= held.end;
		if !covers || held.start < win.start || held.end > win.end {
			let band = rows.start.saturating_sub(STARTS_MARGIN).max(win.start)
				..(rows.end + STARTS_MARGIN).min(win.end);
			self.starts.realign(band, &mut reset_start);
		}
		self.ask();
	}

	/// Publishes the start-state band and window to the worker and asks for
	/// the band's lines that lack exact spans or start states: an exact
	/// re-lex below the frontier, a speculative lex far past it. Runs on
	/// every want and sync, so lines the worker passed while they were
	/// outside the window are asked for as soon as they are missed.
	fn ask(&mut self) {
		let rows = self.starts.range();
		let mut guard = self.shared.inner.lock();
		let g = &mut *guard;
		g.rows = rows.clone();
		g.window = self.win.range();
		if !matches!(g.lang, Resolved::Lang(_)) {
			return;
		}
		let known = g.known;
		let mut exact: Option<Range<usize>> = None;
		let mut spec: Option<Range<usize>> = None;
		let mut shown = true;
		for line in rows.clone() {
			let has = self.win.get(line).and_then(|s| s.has);
			if line < known {
				let started = self.starts.get(line).is_some_and(Option::is_some);
				if has != Some(Exact::Exact) || !started {
					grow(&mut exact, line);
					shown = false;
				}
			} else {
				shown = false;
				if rows.start > known + SPECULATE && has.is_none() {
					grow(&mut spec, line);
				}
			}
		}
		g.shown = shown;
		let mut poke = false;
		for (miss, asked, slot) in
			[(exact, &mut self.asked_exact, &mut g.exact), (spec, &mut self.asked_spec, &mut g.spec)]
		{
			let Some(miss) = miss else {
				continue;
			};
			if asked
				.as_ref()
				.is_some_and(|(_, r)| r.start <= miss.start && miss.end <= r.end)
			{
				continue;
			}
			self.next_id += 1;
			*asked = Some((self.next_id, miss.clone()));
			*slot = Some((self.next_id, miss));
			poke = true;
		}
		drop(guard);
		if poke {
			self.shared.poke();
		}
	}

	/// Pulls what the worker published: the lines whose spans changed since
	/// the last sync (`None`: none, or paused).
	pub fn sync(&mut self) -> Option<Range<usize>> {
		if self.paused {
			return None;
		}
		let (grammars, lang) = {
			let mut g = self.shared.inner.lock();
			std::mem::swap(&mut g.out, &mut self.spare);
			(g.grammars, g.lang.clone())
		};
		if grammars != self.grammars {
			// Regrammared by `refresh`: the start states are of the old
			// grammar (everything published since is of the new one).
			self.grammars = grammars;
			self.regrammar();
		}
		let mut changed: Option<Range<usize>> = None;
		if matches!(lang, Resolved::Plain(_)) && !matches!(self.lang, Resolved::Plain(_)) {
			for line in self.win.range() {
				if let Some(slot) = self.win.get_mut(line) {
					if !slot.runs.is_empty() {
						grow(&mut changed, line);
					}
					slot.reset();
				}
			}
		}
		self.lang = lang;
		let out = &mut self.spare;
		for (done, asked) in
			[(out.exact_done, &mut self.asked_exact), (out.spec_done, &mut self.asked_spec)]
		{
			if done.is_some() && asked.as_ref().map(|a| a.0) == done {
				*asked = None;
			}
		}
		for p in out.lines.drain(..) {
			if let Some(start) = p.start
				&& let Some(slot) = self.starts.get_mut(p.line)
			{
				*slot = Some(start);
			}
			let Some(slot) = self.win.get_mut(p.line) else {
				continue;
			};
			if (p.exact == Exact::Speculative && slot.has == Some(Exact::Exact))
				|| (p.stale && slot.has.is_none())
			{
				continue;
			}
			let runs = &out.runs[p.runs];
			if slot.runs != runs {
				slot.runs.clear();
				slot.runs.extend_from_slice(runs);
				grow(&mut changed, p.line);
			}
			slot.has = Some(p.exact);
		}
		out.clear();
		self.ask();
		changed
	}

	/// The spans of `line` and how exact they are (`None`: not lexed yet, or
	/// outside the window around the viewport).
	pub fn spans(&self, line: usize) -> Option<(&[Run], Exact)> {
		let slot = self.win.get(line)?;
		Some((&slot.runs, slot.has?))
	}

	/// Lexes line `line`, whose text is now `text`, on this thread, when its
	/// start state is cached and the part to lex is at most 1,000 chars;
	/// whether it did (the spans of its shown columns are then current).
	///
	/// A line longer than the viewport's columns (see [`Self::want`]) plus
	/// [`NOW_MARGIN`] lexes only that far: it keeps spans for the shown
	/// columns (the rest stays plain), is [`Exact::Speculative`] until the
	/// worker's exact re-lex, and leaves the next line's start state unknown.
	pub fn lex_now(&mut self, line: usize, text: &str) -> bool {
		if !matches!(self.lang, Resolved::Lang(_)) {
			return false;
		}
		// Byte ends of the shown part and of the part lexed.
		let (shown, lexed) = match self.cols {
			Some(cols) if text.len() > cols.saturating_add(NOW_MARGIN) => {
				let shown = char_end(text, cols);
				let lexed = shown + char_end(&text[shown..], NOW_MARGIN);
				if lexed == text.len() {
					(lexed, lexed)
				} else {
					(shown, lexed)
				}
			},
			_ => (text.len(), text.len()),
		};
		if lexed > NOW_CAP && text[..lexed].chars().count() > NOW_CAP {
			return false;
		}
		let Some(Some(start)) = self.starts.get(line) else {
			return false;
		};
		let Some(slot) = self.win.get_mut(line) else {
			return false;
		};
		let whole = lexed == text.len();
		let mut state = (**start).clone();
		self.buf.clear();
		self.buf.push_str(&text[..lexed]);
		self.buf.push('\n');
		slot.runs.clear();
		let runs = &mut slot.runs;
		state.0.scan(
			&self.buf,
			Some(&mut |token, range: Range<usize>| {
				if range.start < shown {
					push_merged(runs, token, narrow(range.start..range.end.min(shown)));
				}
			}),
		);
		if !whole {
			slot.has = Some(Exact::Speculative);
			return true;
		}
		slot.has = Some(Exact::Exact);
		if let Some(next) = self.starts.get_mut(line + 1) {
			match next {
				Some(next) => **next = state,
				None => *next = Some(Box::new(state)),
			}
		}
		true
	}

	/// Lines known exactly, of the text's lines.
	pub fn progress(&self) -> (usize, usize) {
		let g = self.shared.inner.lock();
		if matches!(g.lang, Resolved::Plain(_)) {
			return (self.len, self.len);
		}
		(g.known.min(self.len), self.len)
	}

	/// Switches the grammar: everything is lexed again; spans on screen
	/// stay until their replacements arrive.
	pub fn set_grammar(&mut self, grammar: Grammar) {
		{
			let mut g = self.shared.inner.lock();
			if g.grammar == grammar {
				return;
			}
			g.grammar = grammar;
			g.regrammar();
			self.grammars = g.grammars;
		}
		self.shared.pre_epoch.fetch_add(1, Ordering::AcqRel);
		self.shared.poke();
		self.regrammar();
	}

	/// The UI half of a grammar change: forgets the resolved grammar, its
	/// start states and the pending requests (spans stay).
	fn regrammar(&mut self) {
		self.lang = Resolved::Pending;
		let rows = self.starts.range();
		self.starts.realign(0..0, &mut reset_start);
		self.starts.realign(rows, &mut reset_start);
		self.asked_exact = None;
		self.asked_spec = None;
	}

	/// Defers publishing (and parks the worker) while `on`, such as during
	/// a window move; resuming wakes the view when batches are waiting.
	pub fn pause(&mut self, on: bool) {
		if self.paused == on {
			return;
		}
		self.paused = on;
		let waiting = {
			let mut g = self.shared.inner.lock();
			g.paused = on;
			!g.out.lines.is_empty()
		};
		self.shared.poke();
		if !on && waiting {
			(self.shared.wake)();
		}
	}

	/// Whether the worker has nothing left to do (tests).
	#[cfg(test)]
	fn idle(&self) -> bool {
		let g = self.shared.inner.lock();
		!g.busy
			&& g.lang != Resolved::Pending
			&& g.known >= self.len
			&& g.exact.is_none()
			&& g.spec.is_none()
			&& g.out.lines.is_empty()
	}
}

impl Drop for Tracker {
	fn drop(&mut self) {
		self.shared.inner.lock().stop = true;
		self.shared.pre_epoch.fetch_add(1, Ordering::AcqRel);
		self.shared.poke();
	}
}

impl Slot {
	/// Forgets its spans, keeping the buffer.
	fn reset(&mut self) {
		self.runs.clear();
		self.has = None;
	}
}

/// Forgets a start state.
fn reset_start(start: &mut Option<Box<State>>) {
	*start = None;
}

/// Grows `range` to cover `line` (lines arrive in order).
fn grow(range: &mut Option<Range<usize>>, line: usize) {
	match range {
		Some(r) => {
			r.start = r.start.min(line);
			r.end = r.end.max(line + 1);
		},
		None => *range = Some(line..line + 1),
	}
}

/// The byte end of `text`'s first `chars` chars (all of it when shorter).
fn char_end(text: &str, chars: usize) -> usize {
	if text.len() <= chars {
		return text.len();
	}
	text
		.char_indices()
		.nth(chars)
		.map_or(text.len(), |(i, _)| i)
}

/// A line-relative byte range as stored (lines are capped far below 4 GB).
fn narrow(range: Range<usize>) -> Range<u32> {
	let n = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
	n(range.start)..n(range.end)
}

/// Items for a contiguous range of lines, reusing dropped items' buffers.
struct Ring<T> {
	/// Line of the first item.
	base:  usize,
	/// One per line.
	items: VecDeque<T>,
	/// Reset items for reuse.
	spare: Vec<T>,
}

impl<T> Default for Ring<T> {
	fn default() -> Self {
		Self { base: 0, items: VecDeque::new(), spare: Vec::new() }
	}
}

impl<T: Default> Ring<T> {
	/// The lines covered.
	const fn range(&self) -> Range<usize> {
		self.base..self.base + self.items.len()
	}

	/// Line `line`'s item.
	fn get(&self, line: usize) -> Option<&T> {
		self.items.get(line.checked_sub(self.base)?)
	}

	/// Line `line`'s item, mutably.
	fn get_mut(&mut self, line: usize) -> Option<&mut T> {
		self.items.get_mut(line.checked_sub(self.base)?)
	}

	/// A reset item.
	fn take(&mut self) -> T {
		self.spare.pop().unwrap_or_default()
	}

	/// Keeps a dropped item for reuse.
	fn park(&mut self, mut item: T, reset: &mut impl FnMut(&mut T)) {
		reset(&mut item);
		self.spare.push(item);
	}

	/// Covers `to`: items of lines in both stay, others are reset.
	fn realign(&mut self, to: Range<usize>, reset: &mut impl FnMut(&mut T)) {
		let old = self.range();
		if old.start >= to.end || old.end <= to.start {
			while let Some(item) = self.items.pop_back() {
				self.park(item, reset);
			}
			self.base = to.start;
		} else {
			while self.base < to.start {
				if let Some(item) = self.items.pop_front() {
					self.park(item, reset);
				}
				self.base += 1;
			}
			while self.base + self.items.len() > to.end {
				if let Some(item) = self.items.pop_back() {
					self.park(item, reset);
				}
			}
		}
		while self.base > to.start {
			let item = self.take();
			self.items.push_front(item);
			self.base -= 1;
		}
		while self.base + self.items.len() < to.end {
			let item = self.take();
			self.items.push_back(item);
		}
	}

	/// Maps the items through an edit (lines `at..at + removed` became
	/// `at..at + inserted`), keeping at most `cap`: replaced lines keep
	/// their items pairwise, extra new lines get reset ones.
	fn edit(
		&mut self,
		at: usize,
		removed: usize,
		inserted: usize,
		cap: usize,
		reset: &mut impl FnMut(&mut T),
	) {
		let end = self.base + self.items.len();
		if at >= end {
			return;
		}
		if at + removed <= self.base {
			self.base = self.base - removed + inserted;
			return;
		}
		if at < self.base {
			while let Some(item) = self.items.pop_back() {
				self.park(item, reset);
			}
			self.base = at;
			return;
		}
		let keep = removed.min(inserted);
		let from = at - self.base + keep;
		if from >= self.items.len() {
			return;
		}
		for _ in 0..(removed - keep).min(self.items.len() - from) {
			if let Some(item) = self.items.remove(from) {
				self.park(item, reset);
			}
		}
		let add = inserted - keep;
		if self.items.len() + add > cap {
			while self.items.len() > from {
				if let Some(item) = self.items.pop_back() {
					self.park(item, reset);
				}
			}
			while self.items.len() < cap.min(from + add) {
				let item = self.take();
				self.items.push_back(item);
			}
		} else {
			for _ in 0..add {
				let item = self.take();
				self.items.insert(from, item);
			}
		}
	}
}

/// A task the worker took.
enum Task {
	/// Continue the exact pass from the frontier.
	Pass,
	/// Re-lex these lines exactly (request id).
	Exact(u64, Range<usize>),
	/// Lex these lines speculatively (request id).
	Spec(u64, Range<usize>),
}

/// The worker's reusable buffers.
#[derive(Default)]
struct Worker {
	/// The line being lexed.
	buf:  String,
	/// Its spans.
	line: Vec<(Token, Range<u32>)>,
	/// Lines lexed but not yet published.
	pubs: Vec<Pub>,
	/// Their spans.
	runs: Vec<Run>,
	/// Recently checkpointed distinct states, most recent first.
	seen: VecDeque<Arc<State>>,
}

/// Distinct states [`Worker::intern`] remembers.
const INTERN: usize = 32;

/// A task's snapshot and the generation in which it may read it. Both the
/// lexer and its lookbacks go through `line`: only a read already in flight
/// on this worker can cross cancellation.
struct TaskText<'a> {
	lines:      &'a dyn Lines,
	epoch:      &'a AtomicU64,
	generation: u64,
}

impl TaskText<'_> {
	fn line(&self, i: usize, buf: &mut String) -> Option<()> {
		if self.epoch.load(Ordering::Acquire) != self.generation {
			return None;
		}
		self.lines.line(i, buf);
		Some(())
	}
}

/// What a task saw of the shared state when it started or last committed.
struct View {
	/// The text.
	text:   Arc<dyn Lines>,
	/// Edits counter the work belongs to.
	edits:  u64,
	/// The UI's window.
	window: Range<usize>,
	/// The viewport rows.
	rows:   Range<usize>,
}

impl View {
	/// A view of `g`.
	fn of(g: &Inner) -> Self {
		Self {
			text:   Arc::clone(&g.text),
			edits:  g.edits,
			window: g.window.clone(),
			rows:   g.rows.clone(),
		}
	}
}

impl Worker {
	/// The worker loop: takes the most urgent task until stopped.
	fn run(&mut self, shared: &Arc<Shared>) {
		loop {
			let mut g = shared.inner.lock();
			if g.serving {
				g.serving = false;
				shared.progress.notify_all();
			}
			let lang = loop {
				if g.stop {
					return;
				}
				match &g.lang {
					Resolved::Pending => {
						let grammar = g.grammar.clone();
						let version = g.grammars;
						drop(g);
						let span = tracing::debug_span!("resolve_grammar").entered();
						let set = syntax::current();
						let lang = grammar.resolve_in(&set);
						if lang.is_none() {
							tracing::debug!(?grammar, "no grammar, the tracker stays plain");
						}
						drop(span);
						g = shared.inner.lock();
						// A set swapped in since resolves again: a `refresh`
						// that ran meanwhile saw this tracker pending.
						if g.grammars == version && set.generation() == generation() {
							let plain = lang.is_none();
							g.lang = lang.map_or(Resolved::Plain(set.generation()), Resolved::Lang);
							shared.progress.notify_all();
							if plain {
								drop(g);
								(shared.wake)();
								g = shared.inner.lock();
							}
						}
					},
					Resolved::Lang(lang)
						if !g.paused
							&& (g.exact.is_some() || g.spec.is_some() || g.known < g.text.len()) =>
					{
						break lang.clone();
					},
					_ => {
						g.busy = false;
						shared.ready.wait(&mut g);
					},
				}
			};
			g.busy = true;
			let epoch = shared.epoch.load(Ordering::Acquire);
			let task = if let Some((id, lines)) = g.exact.take() {
				Task::Exact(id, lines)
			} else if let Some((id, lines)) = g.spec.take() {
				Task::Spec(id, lines)
			} else {
				Task::Pass
			};
			g.serving = !matches!(task, Task::Pass);
			match task {
				Task::Pass => {
					let _span = tracing::trace_span!("highlight_pass", known = g.known).entered();
					self.pass(shared, g, lang, epoch);
				},
				Task::Exact(id, lines) => {
					let _span = tracing::trace_span!("highlight_relex", lines = lines.len()).entered();
					self.relex(shared, g, lang, epoch, id, lines);
				},
				Task::Spec(id, lines) => {
					let _span =
						tracing::trace_span!("highlight_speculate", lines = lines.len()).entered();
					self.speculate(shared, g, lang, epoch, id, lines);
				},
			}
		}
	}

	/// Lexes line `i`, already read into `buf`, advancing `state`; with
	/// `publish` its spans become a published line.
	fn lex(&mut self, i: usize, state: &mut State, publish: Option<(Exact, bool)>) {
		if self.buf.len() > LINE_CAP
			&& let Some((cut, _)) = self.buf.char_indices().nth(LINE_CAP)
		{
			self.buf.truncate(cut);
		}
		self.buf.push('\n');
		let start = publish.and_then(|(_, row)| row.then(|| Box::new(state.clone())));
		self.line.clear();
		let line = &mut self.line;
		let mut emit = |token, range| push_merged(line, token, narrow(range));
		let emit: Option<&mut dyn FnMut(Token, Range<usize>)> = if publish.is_some() {
			Some(&mut emit)
		} else {
			None
		};
		state.0.scan(&self.buf, emit);
		if let Some((exact, _)) = publish {
			let from = self.runs.len();
			self.runs.extend_from_slice(&self.line);
			self
				.pubs
				.push(Pub { line: i, exact, runs: from..self.runs.len(), start, stale: false });
		}
	}

	/// Moves the unpublished lines to the shared output; whether any were.
	fn flush(&mut self, out: &mut Out) -> bool {
		let offset = out.runs.len();
		out.runs.extend_from_slice(&self.runs);
		let any = !self.pubs.is_empty();
		out.lines.extend(self.pubs.drain(..).map(|mut p| {
			p.runs = p.runs.start + offset..p.runs.end + offset;
			p
		}));
		self.runs.clear();
		any
	}

	/// A shared copy of `state` for a checkpoint: one of the recently
	/// checkpointed states when equal to it, else a new one.
	fn intern(&mut self, state: &State) -> Arc<State> {
		if let Some(i) = self.seen.iter().position(|s| **s == *state) {
			let shared = Arc::clone(&self.seen[i]);
			if i > 0 {
				self.seen.remove(i);
				self.seen.push_front(Arc::clone(&shared));
			}
			return shared;
		}
		let shared = Arc::new(state.clone());
		if self.seen.len() == INTERN {
			self.seen.pop_back();
		}
		self.seen.push_front(Arc::clone(&shared));
		shared
	}

	/// Drops unpublished lines (their work went stale).
	fn discard(&mut self) {
		self.pubs.clear();
		self.runs.clear();
	}

	/// The exact pass from the frontier: checkpoints, convergence, fill.
	fn pass(&mut self, shared: &Arc<Shared>, mut g: MutexGuard<'_, Inner>, lang: Lang, epoch: u64) {
		let mut view = View::of(&g);
		let len = view.text.len();
		let text = TaskText { lines: &*view.text, epoch: &shared.epoch, generation: epoch };
		let known = g.known;
		let (mut line, mut state) = g.start_for(known, &lang);
		let mut last_ck = g.ckpt_before(line).map_or_default(|i| g.ckpts[i].0);
		// A (possibly stale) checkpoint at the frontier itself is compared
		// too: the pass may start from the frontier's own state.
		let mut next_ck = g
			.ckpts
			.get(g.ckpts.partition_point(|c| c.0 < known.max(line)))
			.map_or(usize::MAX, |c| c.0)
			.min(g.pre_after(known.max(line).saturating_sub(1)));
		pre_start(shared, &mut g, lang);
		drop(g);
		let mut batch = (Instant::now(), 0_usize);
		let mut woke = false;
		loop {
			let at_ck = line == next_ck || line >= last_ck + CHECKPOINT;
			let due = batch.1 >= BATCH_LINES || batch.0.elapsed() >= BATCH_TIME;
			if line >= known && (line >= len || at_ck || due) {
				let mut g = shared.inner.lock();
				if g.edits != view.edits {
					self.discard();
					return;
				}
				woke |= self.flush(&mut g.out);
				let passed = g.dirty.partition_point(|&d| d < line);
				g.dirty.drain(..passed);
				if line >= len {
					g.known = len;
					g.reach = len;
					g.dirty.clear();
					g.front = Some((len, Box::new(state)));
					finish(shared, g, woke);
					return;
				}
				if at_ck {
					let i = g.ckpts.partition_point(|c| c.0 < line);
					if g.ckpts.get(i).is_some_and(|c| c.0 == line) {
						// The checkpoint at the frontier may be one this pass
						// wrote before a pre-emption: equal to it proves
						// nothing about the stale data after it.
						if line > known && *g.ckpts[i].1 == state {
							// Converged: what the old pass derived from here
							// holds up to the next edit.
							let next = g.dirty.first().copied().unwrap_or(usize::MAX).min(g.reach);
							if next > line {
								g.known = next;
								g.front = None;
								finish(shared, g, woke);
								return;
							}
						} else {
							g.ckpts[i].1 = self.intern(&state);
						}
					} else {
						g.ckpts.insert(i, (line, self.intern(&state)));
					}
					if g.adopt(shared, i, &state) {
						finish(shared, g, woke);
						return;
					}
					last_ck = line;
					next_ck = g
						.ckpts
						.get(i + 1)
						.map_or(usize::MAX, |c| c.0)
						.min(g.pre_after(line));
					g.front = None;
				} else {
					g.front = Some((line, Box::new(state.clone())));
				}
				g.known = line;
				g.reach = g.reach.max(line);
				// Passed the pre-lexed lines without meeting them: they are
				// no help any more.
				if g.pre.as_ref().is_some_and(|p| p.done <= line) {
					g.cancel_pre(shared);
				}
				next_ck = next_ck.min(g.pre_after(line));
				view.window = g.window.clone();
				view.rows = g.rows.clone();
				if due {
					let paused = g.paused;
					drop(g);
					shared.progress.notify_all();
					if woke && !paused {
						(shared.wake)();
					}
					woke = false;
					batch = (Instant::now(), 0);
				}
			}
			if text.line(line, &mut self.buf).is_none() {
				let mut g = shared.inner.lock();
				if g.edits != view.edits {
					self.discard();
					return;
				}
				woke |= self.flush(&mut g.out);
				if line > g.known {
					let passed = g.dirty.partition_point(|&d| d < line);
					g.dirty.drain(..passed);
					g.known = line;
					g.reach = g.reach.max(line);
					g.front = Some((line, Box::new(state)));
				}
				finish(shared, g, woke);
				return;
			}
			let publish = (line >= known && view.window.contains(&line))
				.then(|| (Exact::Exact, view.rows.contains(&line)));
			self.lex(line, &mut state, publish);
			#[cfg(test)]
			shared.lexed.fetch_add(1, Ordering::Relaxed);
			line += 1;
			batch.1 += 1;
		}
	}

	/// Re-lexes `lines` (below the frontier) exactly, from the checkpoint
	/// above them.
	fn relex(
		&mut self,
		shared: &Shared,
		g: MutexGuard<'_, Inner>,
		lang: Lang,
		epoch: u64,
		id: u64,
		lines: Range<usize>,
	) {
		let view = View::of(&g);
		let lines = lines.start..lines.end.min(g.known).min(view.text.len());
		let text = TaskText { lines: &*view.text, epoch: &shared.epoch, generation: epoch };
		let (from, mut state) = g.start_for(lines.start, &lang);
		drop(g);
		for line in from..lines.end {
			if text.line(line, &mut self.buf).is_none() {
				self.discard();
				let mut g = shared.inner.lock();
				if g.edits == view.edits && g.exact.is_none() {
					g.exact = Some((id, lines));
				}
				return;
			}
			let publish = (lines.contains(&line) && view.window.contains(&line))
				.then(|| (Exact::Exact, view.rows.contains(&line)));
			self.lex(line, &mut state, publish);
			#[cfg(test)]
			shared.lexed.fetch_add(1, Ordering::Relaxed);
		}
		let mut g = shared.inner.lock();
		if g.edits != view.edits {
			self.discard();
			return;
		}
		self.flush(&mut g.out);
		g.out.exact_done = Some(id);
		finish(shared, g, true);
	}

	/// Lexes `lines` from a fresh state at a safe line above them.
	fn speculate(
		&mut self,
		shared: &Shared,
		g: MutexGuard<'_, Inner>,
		lang: Lang,
		epoch: u64,
		id: u64,
		lines: Range<usize>,
	) {
		let view = View::of(&g);
		drop(g);
		let lines = lines.start..lines.end.min(view.text.len());
		let text = TaskText { lines: &*view.text, epoch: &shared.epoch, generation: epoch };
		let from = safe_start(&text, lines.start, &mut self.buf);
		let done = from.is_some_and(|from| {
			let mut state = State::fresh(&lang);
			for line in from..lines.end {
				if text.line(line, &mut self.buf).is_none() {
					return false;
				}
				let publish = (lines.contains(&line) && view.window.contains(&line))
					.then_some((Exact::Speculative, false));
				self.lex(line, &mut state, publish);
				#[cfg(test)]
				shared.lexed.fetch_add(1, Ordering::Relaxed);
			}
			true
		});
		let mut g = shared.inner.lock();
		if !done || g.edits != view.edits {
			self.discard();
			if g.edits == view.edits && g.spec.is_none() {
				g.spec = Some((id, lines));
			}
			return;
		}
		self.flush(&mut g.out);
		g.out.spec_done = Some(id);
		finish(shared, g, true);
	}
}

/// Hands the far half of the never-lexed lines to a pre-lex helper job of
/// the user pool when that much is left and no helper runs: a long first
/// pass (a fresh 1M-line file) then runs on two cores, and the exact pass
/// takes the helper's work over when their states meet. One helper at a
/// time; it ends when its chunk ends or goes stale.
fn pre_start(shared: &Arc<Shared>, g: &mut Inner, lang: Lang) {
	let len = g.text.len();
	if g.pre.is_some() || len.saturating_sub(g.known) < PRE_MIN {
		return;
	}
	// Everything the helper lexes lies past what any pass lexed before, so
	// its states never have to be reconciled with stored checkpoints.
	let target = g.known.midpoint(len);
	if target < g.reach + SAFE_LOOK {
		return;
	}
	g.pre_ids += 1;
	let id = g.pre_ids;
	g.pre = Some(Pre { id, ckpts: Vec::new(), done: target, state: None });
	let text = Arc::clone(&g.text);
	let shared = Arc::clone(shared);
	let epoch = shared.pre_epoch.load(Ordering::Acquire);
	stencil_thread::pool(Qos::User).spawn(move || pre_lex(&shared, id, epoch, &*text, target, lang));
}

/// The helper: lexes from a fresh state at a safe line near `target` to the
/// end of `text`, publishing a candidate state every [`CHECKPOINT`] lines
/// in batches, until done or its chunk goes stale.
fn pre_lex(shared: &Shared, id: u64, epoch: u64, text: &dyn Lines, target: usize, lang: Lang) {
	let _span = tracing::trace_span!("pre_lex", target).entered();
	let mut worker = Worker::default();
	let len = text.len();
	let text = TaskText { lines: text, epoch: &shared.pre_epoch, generation: epoch };
	let Some(from) = safe_start(&text, target, &mut worker.buf) else {
		return;
	};
	let mut state = State::fresh(&lang);
	let mut found: Vec<(usize, Arc<State>)> = Vec::new();
	let mut line = from;
	loop {
		let end = line >= len;
		if end || found.len() * CHECKPOINT >= BATCH_LINES {
			let mut g = shared.inner.lock();
			let Some(pre) = g.pre.as_mut().filter(|p| p.id == id) else {
				return;
			};
			pre.ckpts.append(&mut found);
			pre.done = line;
			pre.state = Some(Box::new(state.clone()));
			if end {
				return;
			}
		}
		if text.line(line, &mut worker.buf).is_none() {
			return;
		}
		if line > from && (line - from).is_multiple_of(CHECKPOINT) {
			found.push((line, worker.intern(&state)));
		}
		worker.lex(line, &mut state, None);
		line += 1;
	}
}

/// Releases the lock and wakes the view when something was published.
fn finish(shared: &Shared, g: MutexGuard<'_, Inner>, published: bool) {
	let paused = g.paused;
	drop(g);
	shared.progress.notify_all();
	if published && !paused {
		(shared.wake)();
	}
}

/// The line speculation starts from for a viewport at `from`: the nearest
/// line at or above it (within [`SAFE_LOOK`]) that starts a construct at
/// column 0 and does not sit in an obvious string or block comment by a byte
/// scan of the lines above; else `from` itself. `None` on cancellation.
fn safe_start(text: &TaskText<'_>, from: usize, buf: &mut String) -> Option<usize> {
	let floor = from.saturating_sub(SAFE_LOOK);
	for i in (floor..=from).rev() {
		text.line(i, buf)?;
		let clean = buf
			.bytes()
			.next()
			.is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'#' | b'@' | b'}'));
		if !clean {
			continue;
		}
		if i == 0 {
			return Some(0);
		}
		text.line(i - 1, buf)?;
		let open_quote = buf.bytes().filter(|&b| b == b'"').count() % 2 == 1
			|| buf.bytes().filter(|&b| b == b'`').count() % 2 == 1
			|| buf.ends_with('\\');
		if !open_quote && !in_block_comment(text, i, buf)? {
			return Some(i);
		}
	}
	Some(from)
}

/// Whether the nearest block-comment delimiter within [`COMMENT_LOOK`]
/// lines above `line` opens one.
fn in_block_comment(text: &TaskText<'_>, line: usize, buf: &mut String) -> Option<bool> {
	for i in (line.saturating_sub(COMMENT_LOOK)..line).rev() {
		text.line(i, buf)?;
		match (buf.rfind("/*"), buf.rfind("*/")) {
			(Some(open), Some(close)) => return Some(open > close),
			(Some(_), None) => return Some(true),
			(None, Some(_)) => return Some(false),
			(None, None) => {},
		}
	}
	Some(false)
}

#[cfg(test)]
mod tests {
	use std::{sync::atomic::AtomicBool, thread::sleep};

	use flume::{Receiver, RecvTimeoutError, Sender, unbounded};

	use super::{super::HighlightStream, *};

	/// A text over owned lines.
	struct Text(Vec<String>);

	impl Lines for Text {
		fn len(&self) -> usize {
			self.0.len()
		}

		fn line(&self, i: usize, out: &mut String) {
			out.clear();
			out.push_str(&self.0[i]);
		}
	}

	/// A snapshot that holds the exact pass in its first read and the helper
	/// inside its block-comment lookback. Dropping the sender releases both.
	struct ReadProbe {
		reads: Sender<usize>,
		gate:  Receiver<()>,
	}

	impl Lines for ReadProbe {
		fn len(&self) -> usize {
			PRE_MIN
		}

		fn line(&self, i: usize, out: &mut String) {
			let _ = self.reads.send(i);
			if i == 0 || i == PRE_MIN / 2 - 2 {
				let _ = self.gate.recv();
			}
			out.clear();
			out.push_str("fn f() {}");
		}
	}

	/// A text whose reads of a gate's line wait until the test opens it: the
	/// worker lexing there stops, whatever else the machine is doing.
	struct Gated {
		lines: Vec<String>,
		gates: Vec<(usize, AtomicBool)>,
	}

	impl Gated {
		fn new(lines: Vec<String>, at: &[usize]) -> Self {
			Self { lines, gates: at.iter().map(|&l| (l, AtomicBool::new(false))).collect() }
		}

		/// Lets reads of gate `n`'s line through.
		fn open(&self, n: usize) {
			self.gates[n].1.store(true, Ordering::Release);
		}
	}

	impl Lines for Gated {
		fn len(&self) -> usize {
			self.lines.len()
		}

		fn line(&self, i: usize, out: &mut String) {
			for (at, open) in &self.gates {
				while *at == i && !open.load(Ordering::Acquire) {
					sleep(Duration::from_millis(1));
				}
			}
			out.clear();
			out.push_str(&self.lines[i]);
		}
	}

	/// Deterministic xorshift.
	struct Rng(u64);

	impl Rng {
		fn below(&mut self, n: usize) -> usize {
			self.0 ^= self.0 << 13;
			self.0 ^= self.0 >> 7;
			self.0 ^= self.0 << 17;
			usize::try_from(self.0 % n as u64).unwrap_or(0)
		}
	}

	/// A generated Rust file of about `n` lines.
	fn rust(n: usize) -> Vec<String> {
		let mut lines = Vec::with_capacity(n + 16);
		let mut k = 0;
		while lines.len() < n {
			for l in [
				format!("/// Doc for item {k}."),
				format!("pub fn item_{k}(x: u32, s: &str) -> Option<String> {{"),
				format!("\tlet name = \"value {k} with \\\"quotes\\\"\";"),
				String::from("\t// a line comment"),
				format!("\tif x > {k} {{ return None; }}"),
				String::from("\tlet v: Vec<u8> = s.bytes().map(|b| b.wrapping_add(1)).collect();"),
				String::from("\t/* block"),
				String::from("\t   comment */"),
				String::from("\tSome(format!(\"{name}: {}\", v.len()))"),
				String::from("}"),
				String::new(),
			] {
				lines.push(l);
			}
			k += 1;
		}
		lines
	}

	/// Spans of every line highlighted from scratch.
	fn scratch(lines: &[String]) -> Vec<Vec<Run>> {
		let mut text = String::new();
		for l in lines {
			text.push_str(l);
			text.push('\n');
		}
		HighlightStream::new(super::super::lookup("rust"))
			.push(&text)
			.into_iter()
			.map(|spans| spans.into_iter().map(|(t, r)| (t, narrow(r))).collect())
			.collect()
	}

	/// Syncs until the worker is done and `rows` are exact.
	fn settle(t: &mut Tracker, rows: Range<usize>) {
		let deadline = Instant::now() + Duration::from_secs(60);
		loop {
			t.sync();
			t.want(rows.clone(), None);
			if t.idle()
				&& rows
					.clone()
					.all(|l| matches!(t.spans(l), Some((_, Exact::Exact))))
			{
				return;
			}
			assert!(Instant::now() < deadline, "tracker never settled: {:?}", t.progress());
			sleep(Duration::from_millis(1));
		}
	}

	fn tracker(lines: Vec<String>) -> Tracker {
		Tracker::start(Grammar::Name(String::from("rust")), Arc::new(Text(lines)), || {})
	}

	#[test]
	fn switching_to_plain_text_clears_the_visible_highlighting() {
		let mut t = tracker(vec!["fn example() {}".into()]);
		settle(&mut t, 0..1);
		assert!(t.spans(0).is_some_and(|(runs, _)| !runs.is_empty()));

		t.set_grammar(Grammar::Path("untitled".into()));
		super::settle();
		assert_eq!(t.sync(), Some(0..1));
		assert!(t.spans(0).is_none());
		assert_eq!(t.sync(), None);

		t.set_grammar(Grammar::Name("rust".into()));
		settle(&mut t, 0..1);
		assert!(t.spans(0).is_some_and(|(runs, _)| !runs.is_empty()));
	}

	/// After a grammar set swap, `refresh` re-highlights a tracker on the old
	/// set with the new grammar; the old spans stay until then.
	#[test]
	fn refresh_moves_a_tracker_to_the_swapped_in_set() {
		let dir = tempfile::tempdir().expect("a temp dir");
		let file = dir.path().join("zed.sublime-syntax");
		let grammar = |scope: &str| {
			format!(
				"%YAML 1.2\n---\nname: ZedLive\nfile_extensions: [zedlive]\nscope: \
				 source.zedlive\ncontexts:\n  main:\n    - match: '\\bwidget\\b'\n      scope: \
				 {scope}\n"
			)
		};
		let tokens = |t: &Tracker| -> Vec<Token> {
			t.spans(0)
				.expect("spans")
				.0
				.iter()
				.map(|(token, _)| *token)
				.collect()
		};
		std::fs::write(&file, grammar("keyword.control.zedlive")).expect("a grammar");
		assert!(!crate::user_syntaxes(vec![file.clone()]));
		let lines = vec![String::from("a widget")];
		let mut t =
			Tracker::start(Grammar::Name(String::from("zedlive")), Arc::new(Text(lines)), || {});
		settle(&mut t, 0..1);
		assert_eq!(tokens(&t), [Token::Keyword]);
		std::fs::write(&file, grammar("comment.line.zedlive")).expect("a grammar");
		assert!(crate::user_syntaxes(vec![file]));
		assert_eq!(tokens(&t), [Token::Keyword], "spans stay until a refresh");
		let mut doc = stencil_ui::Document::new();
		crate::refresh(&mut doc);
		settle(&mut t, 0..1);
		assert_eq!(tokens(&t), [Token::Comment]);
		assert_eq!(t.lang.generation(), Some(1));
	}

	/// Every checkpoint holds the from-scratch state at its line: the same
	/// scope stack, and the same spans for the lines it starts. (Parse
	/// states holding regex captures never compare equal: Oniguruma regions
	/// compare by pointer.)
	fn assert_checkpoints(t: &Tracker, lines: &[String]) {
		let lang = super::super::lookup("rust").expect("rust");
		let g = t.shared.inner.lock();
		let mut state = State::fresh(&lang);
		let mut next = 0;
		let mut buf = String::new();
		for (i, line) in lines.iter().enumerate() {
			while g.ckpts.get(next).is_some_and(|c| c.0 < i) {
				next += 1;
			}
			if let Some((at, ck)) = g.ckpts.get(next)
				&& *at == i
			{
				let spans = |from: &State| {
					let mut from = from.clone();
					let mut runs = Vec::new();
					let mut buf = String::new();
					for line in &lines[i..(i + 4).min(lines.len())] {
						buf.clear();
						buf.push_str(line);
						buf.push('\n');
						from.0.scan(&buf, Some(&mut |t, r| runs.push((t, r))));
					}
					runs
				};
				assert!(
					ck.0.stack() == state.0.stack() && spans(ck) == spans(&state),
					"checkpoint at line {i} of {} is stale",
					lines.len()
				);
			}
			buf.clear();
			buf.push_str(line);
			buf.push('\n');
			state.0.scan(&buf, None);
		}
	}

	fn assert_rows(t: &Tracker, lines: &[String], rows: Range<usize>) {
		assert_checkpoints(t, lines);
		let want = scratch(lines);
		for l in rows {
			let (got, exact) = t.spans(l).expect("spans");
			assert_eq!(exact, Exact::Exact);
			assert_eq!(got, &want[l][..], "line {l}: {:?}", lines[l]);
		}
	}

	#[test]
	fn checkpoints_stay_exact_through_settled_edits() {
		const SNIPPETS: &[&str] =
			&["/*", "*/", "\"", "let x = 1;", "fn f() {", "}", "// c", "'a'", "r#\"", "\"#"];
		let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
		let mut lines = rust(96);
		let mut t = tracker(lines.clone());
		settle(&mut t, 0..lines.len());
		assert_checkpoints(&t, &lines);
		for _ in 0..20 {
			let at = rng.below(lines.len());
			let (removed, inserted) = match rng.below(3) {
				0 => {
					lines.insert(at, SNIPPETS[rng.below(SNIPPETS.len())].to_string());
					(0, 1)
				},
				1 => {
					lines.remove(at);
					(1, 0)
				},
				_ => {
					let s = SNIPPETS[rng.below(SNIPPETS.len())];
					lines[at].insert_str(0, s);
					(1, 1)
				},
			};
			t.edit(Arc::new(Text(lines.clone())), at, removed, inserted);
			settle(&mut t, 0..lines.len());
			assert_checkpoints(&t, &lines);
		}
	}

	#[test]
	fn random_edits_match_a_from_scratch_highlight() {
		const SNIPPETS: &[&str] =
			&["/*", "*/", "\"", "let x = 1;", "fn f() {", "}", "// c", "'a'", "r#\"", "\"#"];
		let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
		let mut lines = rust(1_200);
		let mut t = tracker(lines.clone());
		settle(&mut t, 0..60);
		for step in 0..40 {
			let at = rng.below(lines.len());
			let (removed, inserted) = match rng.below(4) {
				0 => {
					let n = 1 + rng.below(3);
					for j in 0..n {
						lines.insert(at, SNIPPETS[rng.below(SNIPPETS.len())].repeat(1 + j % 2));
					}
					(0, n)
				},
				1 => {
					let n = (1 + rng.below(3)).min(lines.len() - at);
					lines.drain(at..at + n);
					(n, 0)
				},
				_ => {
					let s = SNIPPETS[rng.below(SNIPPETS.len())];
					let col = rng.below(lines[at].len() + 1);
					let col = lines[at].floor_char_boundary(col);
					lines[at].insert_str(col, s);
					(1, 1)
				},
			};
			t.edit(Arc::new(Text(lines.clone())), at, removed, inserted);
			if inserted == 1 && removed == 1 && t.lex_now(at, &lines[at]) {
				let (got, _) = t.spans(at).expect("lexed now");
				let whole = scratch(&lines);
				assert_eq!(got, &whole[at][..], "lex_now line {at} step {step}");
			}
			if rng.below(3) == 0 {
				let top = rng.below(lines.len());
				t.sync();
				t.want(top..(top + 50).min(lines.len()), None);
			}
		}
		for top in [0, lines.len() / 2, lines.len() - 60] {
			let rows = top..top + 60;
			settle(&mut t, rows.clone());
			assert_rows(&t, &lines, rows);
		}
	}

	#[test]
	fn speculation_is_replaced_by_the_exact_pass() {
		// An unclosed raw string on line 0 turns the whole file into a
		// string, which a speculative lex far below cannot know.
		let mut lines = rust(60_000);
		lines.insert(0, String::from("const S: &str = r##\""));
		let rows = 55_000..55_040;
		// The pass holds at its first line until the viewport's speculation
		// is asked for (the grammar resolves first), and at line 10_000
		// (above where speculation and the pre-lex helper read) until the
		// speculative spans are seen: a starved test thread cannot let the
		// exact pass reach the rows first.
		let text = Arc::new(Gated::new(lines.clone(), &[0, 10_000]));
		let mut t = Tracker::start(Grammar::Name(String::from("rust")), text.clone(), || {});
		let deadline = Instant::now() + Duration::from_secs(30);
		while t.asked_spec.is_none() {
			t.want(rows.clone(), None);
			assert!(Instant::now() < deadline, "speculation never asked for");
			sleep(Duration::from_millis(1));
		}
		text.open(0);
		let mut seen = false;
		while !seen {
			t.want(rows.clone(), None);
			t.sync();
			seen = rows.clone().all(|l| t.spans(l).is_some());
			assert!(Instant::now() < deadline, "no speculative spans");
			sleep(Duration::from_millis(1));
		}
		assert!(
			rows
				.clone()
				.all(|l| t.spans(l).is_some_and(|(_, e)| e == Exact::Speculative))
		);
		assert!(
			rows.clone().any(|l| t
				.spans(l)
				.is_some_and(|(s, _)| s.iter().any(|(t, _)| *t != Token::String))),
			"speculation should not know about the string"
		);
		text.open(1);
		settle(&mut t, rows.clone());
		assert_rows(&t, &lines, rows.clone());
		assert!(rows.into_iter().all(|l| {
			t.spans(l)
				.is_some_and(|(s, _)| s.iter().all(|(t, _)| *t == Token::String))
		}));
	}

	#[test]
	fn an_edit_preempts_the_worker_within_one_line() {
		let (reads, started) = unbounded();
		let (release, gate) = unbounded();
		let old = Arc::new(ReadProbe { reads, gate });
		let mut t = Tracker::start(Grammar::Name(String::from("rust")), old, || {});
		let mut pass = false;
		let mut helper = false;
		let timeout = Duration::from_secs(30);
		while !pass || !helper {
			let i = started
				.recv_timeout(timeout)
				.expect("both workers must enter their reads");
			pass |= i == 0;
			helper |= i == PRE_MIN / 2 - 2;
		}
		t.edit(Arc::new(Text(Vec::new())), 0, PRE_MIN, 0);
		drop(release);
		// Both in-flight lines may finish; neither worker may start even one
		// more. Disconnection means both actually dropped their old snapshots.
		assert_eq!(started.recv_timeout(timeout), Err(RecvTimeoutError::Disconnected));
	}

	#[test]
	fn an_edit_inside_a_function_converges_quickly() {
		let mut lines = rust(512);
		let mut t = tracker(lines.clone());
		let rows = 126..146;
		settle(&mut t, rows.clone());
		// The `if x > k { return None; }` inside a function body.
		let at = 12 * 11 + 4;
		lines[at] = lines[at].replace("return None;", "return Some(String::new());");
		t.shared.lexed.store(0, Ordering::Relaxed);
		t.edit(Arc::new(Text(lines.clone())), at, 1, 1);
		settle(&mut t, rows.clone());
		let lexed = t.shared.lexed.load(Ordering::Relaxed);
		// ≤ 31 lines back to the checkpoint, ≤ 32 on to the next one, and the
		// start states of the viewport's band re-lexed.
		assert!(lexed <= 120, "{lexed} lines lexed for a one-line edit");
		assert_rows(&t, &lines, rows);
	}

	fn pre_lex_fixture() -> Vec<String> {
		let mut lines = vec![String::new(); PRE_MIN];
		lines[1] = String::from("fn first() {}");
		lines[PRE_MIN / 2] = String::from("fn middle() {}");
		lines[PRE_MIN - 8] = String::from("fn last() {}");
		lines
	}

	fn hold_first_pass_until_pre_lexed(lines: Vec<String>) -> (Tracker, Arc<Gated>) {
		let len = lines.len();
		let text = Arc::new(Gated::new(lines, &[0]));
		let t = Tracker::start(Grammar::Name(String::from("rust")), text.clone(), || {});
		let deadline = Instant::now() + Duration::from_secs(30);
		loop {
			if t
				.shared
				.inner
				.lock()
				.pre
				.as_ref()
				.is_some_and(|pre| pre.done == len)
			{
				return (t, text);
			}
			if Instant::now() >= deadline {
				text.open(0);
				panic!("the helper never finished while the exact pass was held");
			}
			sleep(Duration::from_millis(1));
		}
	}

	#[test]
	fn a_long_first_pass_takes_over_the_pre_lexed_half() {
		let lines = pre_lex_fixture();
		let (mut t, text) = hold_first_pass_until_pre_lexed(lines.clone());
		text.open(0);
		settle(&mut t, 0..40);
		assert!(
			t.shared.adopted.load(Ordering::Relaxed) >= 1,
			"the helper's work was never taken over"
		);
		assert_rows(&t, &lines, 0..40);
		let rows = PRE_MIN - 16..PRE_MIN;
		settle(&mut t, rows.clone());
		assert_rows(&t, &lines, rows);
	}

	#[test]
	fn a_pre_lexed_half_that_guessed_wrong_is_not_taken_over() {
		// A raw string opened before the helper's start and never closed:
		// the helper's guessed states never meet the exact ones.
		let mut lines = pre_lex_fixture();
		lines[0] = String::from("const S: &str = r##\"");
		let (mut t, text) = hold_first_pass_until_pre_lexed(lines.clone());
		text.open(0);
		let rows = PRE_MIN - 16..PRE_MIN;
		settle(&mut t, rows.clone());
		assert_eq!(t.shared.adopted.load(Ordering::Relaxed), 0);
		assert_rows(&t, &lines, rows);
	}

	#[test]
	fn an_edit_during_the_first_pass_drops_the_pre_lexed_half() {
		let mut lines = pre_lex_fixture();
		let (mut t, text) = hold_first_pass_until_pre_lexed(lines.clone());
		let before = t.shared.pre_epoch.load(Ordering::Relaxed);
		lines[10] = String::from("/*");
		t.edit(Arc::new(Text(lines.clone())), 10, 1, 1);
		let close = PRE_MIN - 12;
		lines[close] = String::from("*/");
		t.edit(Arc::new(Text(lines.clone())), close, 1, 1);
		text.open(0);
		assert!(t.shared.pre_epoch.load(Ordering::Relaxed) > before);
		let rows = close - 8..PRE_MIN;
		settle(&mut t, rows.clone());
		assert_rows(&t, &lines, rows);
	}

	#[test]
	fn settle_holds_until_the_synced_viewport_is_exact() {
		let lines = rust(2_000);
		let mut t = tracker(lines.clone());
		// Far past where the pass starts: the rows land only after it.
		let rows = 1_600..1_660;
		t.want(rows.clone(), None);
		let mut rounds = 0;
		while super::settle() {
			t.sync();
			rounds += 1;
			assert!(rounds <= 4, "each sync should leave less to pull");
		}
		assert!(rounds > 0, "the viewport's spans wait for a sync");
		assert_rows(&t, &lines, rows);
	}

	#[test]
	fn typing_colors_the_line_at_once() {
		let mut lines = rust(200);
		let mut t = tracker(lines.clone());
		settle(&mut t, 0..60);
		let at = 4;
		lines[at].push_str(" let s = \"typed");
		t.edit(Arc::new(Text(lines.clone())), at, 1, 1);
		assert!(t.lex_now(at, &lines[at]));
		assert_eq!(t.spans(at).map(|(s, _)| s.to_vec()), Some(scratch(&lines)[at].clone()));
		// A new line after it: its start state is the edited line's end.
		lines.insert(at + 1, String::from("\tunfinished\""));
		t.edit(Arc::new(Text(lines.clone())), at, 1, 2);
		assert!(t.lex_now(at, &lines[at]));
		assert!(t.lex_now(at + 1, &lines[at + 1]));
		assert_eq!(t.spans(at + 1).map(|(s, _)| s.to_vec()), Some(scratch(&lines)[at + 1].clone()));
	}

	#[test]
	fn typing_past_the_viewport_lexes_only_the_shown_columns() {
		let mut lines = rust(200);
		let mut t = tracker(lines.clone());
		settle(&mut t, 0..60);
		t.want(0..60, Some(20));
		let at = 4;
		let long = format!("\tlet v = [{}];", "x, ".repeat(40));
		lines[at].clone_from(&long);
		lines.insert(at + 1, String::from("\tlet y = 1;"));
		t.edit(Arc::new(Text(lines.clone())), at, 1, 2);
		assert!(t.lex_now(at, &lines[at]));
		let (got, exact) = t.spans(at).expect("lexed");
		let shown: Vec<Run> = scratch(&lines)[at]
			.iter()
			.filter(|(_, r)| r.start < 20)
			.map(|(k, r)| (*k, r.start..r.end.min(20)))
			.collect();
		assert_eq!((got, exact), (&shown[..], Exact::Speculative));
		// A partial lex has no end state for the next line.
		assert!(!t.lex_now(at + 1, &lines[at + 1]));
		// A line within the margin lexes whole, and exactly.
		lines[at] = String::from("\tlet v = [x, x];");
		t.edit(Arc::new(Text(lines.clone())), at, 1, 1);
		assert!(t.lex_now(at, &lines[at]));
		assert_eq!(t.spans(at), Some((&scratch(&lines)[at][..], Exact::Exact)));
		assert!(t.lex_now(at + 1, &lines[at + 1]));
		// The worker's re-lex replaces the partial spans.
		lines[at] = long;
		t.edit(Arc::new(Text(lines.clone())), at, 1, 1);
		assert!(t.lex_now(at, &lines[at]));
		settle(&mut t, 0..60);
		assert_eq!(t.spans(at), Some((&scratch(&lines)[at][..], Exact::Exact)));
	}

	#[test]
	fn scrolling_lexes_each_line_about_once() {
		let mut t = tracker(rust(2_000));
		settle(&mut t, 0..60);
		let before = t.shared.lexed.load(Ordering::Relaxed);
		// A line at a time, as a slow wheel scroll does, both ways. Every row
		// the viewport brings in needs a start state for typing there.
		let tops: Vec<usize> = (1..=1_000).chain((0..1_000).rev()).collect();
		for &top in &tops {
			settle(&mut t, top..top + 60);
			assert!(
				(top..top + 60).all(|l| t.starts.get(l).is_some_and(Option::is_some)),
				"rows {top}.. lack start states"
			);
		}
		let lexed = t.shared.lexed.load(Ordering::Relaxed) - before;
		let scrolled = u64::try_from(tops.len()).unwrap_or(u64::MAX);
		// Each line scrolled in costs a lex, plus a checkpoint's worth of
		// lead-in per re-lex: not a lead-in per scroll step.
		assert!(lexed <= 2 * scrolled, "{lexed} lines lexed scrolling {scrolled} rows");
	}

	#[test]
	fn ring_edits_keep_lines_aligned() {
		let mut ring: Ring<usize> = Ring::default();
		let mut reset = |v: &mut usize| *v = 0;
		ring.realign(10..20, &mut reset);
		for l in 10..20 {
			*ring.get_mut(l).expect("covered") = l;
		}
		// Two lines inserted after line 12 (line 12 edited): 13.. shift by 2.
		ring.edit(12, 1, 3, 100, &mut reset);
		assert_eq!(ring.range(), 10..22);
		assert_eq!(ring.get(12), Some(&12));
		assert_eq!(ring.get(13), Some(&0));
		assert_eq!(ring.get(15), Some(&13));
		// Lines 14..17 deleted.
		ring.edit(14, 3, 0, 100, &mut reset);
		assert_eq!(ring.get(14), Some(&15));
		// An edit above shifts; one past the end leaves it alone.
		ring.edit(0, 0, 5, 100, &mut reset);
		assert_eq!(ring.get(19), Some(&15));
		ring.edit(500, 3, 0, 100, &mut reset);
		assert_eq!(ring.get(19), Some(&15));
		// A capped insertion keeps lines before it.
		ring.edit(16, 0, 1000, 8, &mut reset);
		assert_eq!(ring.range(), 15..23);
		assert_eq!(ring.get(15), Some(&10));
		assert_eq!(ring.get(16), Some(&0));
	}
}
