//! What windows that pull their screens ([`wire::PULL_LEVEL`]) got of a pane,
//! kept so that one coming back resumes its mirror from the last output it
//! applied ([`wire::Request::Sync`]) instead of taking the whole screen
//! again.
//!
//! Every frame is tagged with the pane's output count when it went out. A
//! [`wire::Reply::Output`] raises the count before it is logged, so it is
//! tagged with its own `seq`, and what follows it up to the next output
//! (the blobs and images that output carries come before it) is tagged the
//! same: the frames after output `have` are exactly those tagged `have` or
//! later, but outputs up to `have`.
//!
//! A mirror keeps where its scrollback paging stands (absolute line numbers,
//! `stencil_term::Screen::save_history_page`), which a renumbering of the
//! pane's scrollback (a rewrap, a fold) makes wrong: a replay leaves that
//! place as it was, so none spans one ([`Replay::numbered`]).

use std::collections::VecDeque;

#[cfg(doc)]
use crate::daemon::wire;
use crate::daemon::{
	outbox::SharedFrame,
	sync::{self, ResumePlan},
};

/// The most bytes of frames a pane keeps. A replay this long already costs
/// about what the largest screens do (an agent's chat, ~1 MiB before
/// compression), and the costlier of the two is never sent, so more would
/// only hold memory for replays that never happen; output past it in one
/// absence means the window takes the screen.
pub(super) const REPLAY_CAP: usize = 1 << 20;

/// One frame sent.
#[derive(Debug)]
struct Entry {
	/// The pane's output count when it went out.
	seq:    u64,
	/// It is the output that raised the count to `seq`.
	output: bool,
	/// The frame, as encoded.
	frame:  SharedFrame,
}

/// A pane's frames, oldest first, at most [`REPLAY_CAP`] bytes.
#[derive(Debug, Default)]
pub(super) struct Replay {
	/// The kept frames.
	entries:    VecDeque<Entry>,
	/// Bytes in `entries`.
	size:       usize,
	/// The oldest `have` a replay can resume from: frames sent after an
	/// older output were dropped.
	complete:   u64,
	/// The pane's scrollback numbering last seen
	/// (`stencil_term::Screen::history_generation`).
	numbering:  u64,
	/// The output count when that numbering was first seen, if it ever
	/// changed: a mirror of an output before it, or of that very output
	/// (the change may have come right after), pages by numbers gone.
	renumbered: Option<u64>,
}

impl Replay {
	/// Keeps `frame`, sent when the pane's output count was `seq` (an
	/// `output`: the output with that `seq`), dropping the oldest frames
	/// past [`REPLAY_CAP`].
	pub(super) fn log(&mut self, seq: u64, output: bool, frame: SharedFrame) {
		let len = frame.len();
		if len > REPLAY_CAP {
			self.gap(seq, output);
			return;
		}
		self.size += len;
		self.entries.push_back(Entry { seq, output, frame });
		while self.size > REPLAY_CAP {
			let old = self.entries.pop_front().expect("replay over capacity");
			self.size -= old.frame.len();
			self.dropped(old.seq, old.output);
		}
	}

	/// A frame too large to retain acts exactly like appending it and
	/// evicting everything through it.
	pub(super) fn gap(&mut self, seq: u64, output: bool) {
		self.entries.clear();
		self.size = 0;
		self.dropped(seq, output);
	}

	/// Clears retained frames and advances the completeness floor to `seq` so
	/// any mirror with an older cursor gets a fresh checkpoint instead of an
	/// empty delta replay.
	pub(super) fn invalidate(&mut self, seq: u64) {
		self.entries.clear();
		self.size = 0;
		self.complete = self.complete.max(seq);
	}

	fn dropped(&mut self, seq: u64, output: bool) {
		// Dropping output `n` leaves everything after it; dropping what
		// followed output `n` leaves only what follows output `n + 1`.
		self.complete = self.complete.max(if output { seq } else { seq + 1 });
	}

	/// The pane's scrollback numbering is `generation` now, with its output
	/// count at `seq`.
	pub(super) const fn numbered(&mut self, seq: u64, generation: u64) {
		if generation != self.numbering {
			self.numbering = generation;
			self.renumbered = Some(seq);
		}
	}

	/// Marks a pane dimension change at output count `seq` (with current
	/// scrollback `generation`): no replay may span a geometry change, even
	/// on the alternate screen or height-only resizes that leave `generation`
	/// unchanged.
	pub(super) const fn resized(&mut self, seq: u64, generation: u64) {
		self.numbering = generation;
		self.renumbered = Some(seq);
	}

	/// The frames sent after output `have`, oldest first; `None` when some
	/// were dropped, or the scrollback was renumbered since. The caller
	/// checks `have` is no later than the pane's count.
	#[cfg(test)]
	pub(super) fn since(&self, have: u64) -> Option<Vec<SharedFrame>> {
		self
			.since_for(0, u64::MAX, 0, Some(have))
			.map(|frames| frames.cloned().collect())
	}

	/// Frames sent after output `have`, oldest first, or `None` if the mirror
	/// needs a snapshot ([`sync::plan_resume`]).
	pub(super) fn since_for(
		&self,
		current_epoch: u64,
		current_seq: u64,
		have_epoch: u64,
		have: Option<u64>,
	) -> Option<impl ExactSizeIterator<Item = &SharedFrame> + Clone> {
		match (
			sync::plan_resume(
				current_epoch,
				current_seq,
				have_epoch,
				have,
				self.complete,
				self.renumbered,
			),
			have,
		) {
			(ResumePlan::Replay, Some(have)) => {
				// At a given seq the output itself comes first; all other
				// frames at that seq follow it and still need replaying.
				let start = self
					.entries
					.partition_point(|e| e.seq < have || (e.seq == have && e.output));
				Some(self.entries.range(start..).map(|entry| &entry.frame))
			},
			_ => None,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A frame of `len` bytes reading `tag`.
	fn frame(tag: u8, len: usize) -> SharedFrame {
		bytes::Bytes::from(vec![tag; len]).into()
	}

	#[test]
	fn a_replay_starts_right_after_the_output_it_resumes_from() {
		let mut log = Replay::default();
		// A blob for output 1, output 1, a state frame, output 2.
		log.log(0, false, frame(b'b', 1));
		log.log(1, true, frame(b'1', 1));
		log.log(1, false, frame(b's', 1));
		log.log(2, true, frame(b'2', 1));
		let tags = |have| {
			log.since(have)
				.map(|f| f.into_iter().map(|f| f.into_bytes()[0]).collect::<Vec<_>>())
		};
		assert_eq!(tags(0), Some(b"b1s2".to_vec()));
		assert_eq!(tags(1), Some(b"s2".to_vec()));
		assert_eq!(tags(2), Some(Vec::new()));
	}

	#[test]
	fn no_replay_spans_a_renumbering_of_the_scrollback() {
		let mut log = Replay::default();
		for seq in 1..=3 {
			log.log(seq, true, frame(b'o', 1));
			log.numbered(seq, 0);
		}
		assert_eq!(log.since(1).map(|f| f.len()), Some(2), "numbering unchanged");
		// Renumbered while the count stood at 3 (a resize after output 3).
		log.numbered(3, 1);
		log.log(4, true, frame(b'4', 1));
		log.numbered(4, 1);
		assert_eq!(log.since(2), None);
		assert_eq!(log.since(3), None, "maybe right after output 3");
		assert_eq!(log.since(4).map(|f| f.len()), Some(0));
	}

	#[test]
	fn dropping_old_frames_ends_replays_from_before_them() {
		let mut log = Replay::default();
		let big = REPLAY_CAP / 2;
		log.log(1, true, frame(b'1', big));
		log.log(1, false, frame(b's', big));
		log.log(2, true, frame(b'2', 1));
		// Output 1 went: what followed it is still there.
		assert_eq!(log.since(0), None);
		assert_eq!(log.since(1).map(|f| f.len()), Some(2));
		log.log(3, true, frame(b'3', big));
		// What followed output 1 went too.
		assert_eq!(log.since(1), None);
		assert_eq!(log.since(2).map(|f| f.len()), Some(1));
	}

	#[test]
	fn an_unretained_frame_leaves_the_same_boundary_as_eviction() {
		let mut log = Replay::default();
		log.log(3, true, frame(b'3', 1));
		log.gap(3, false); // Image before output 4.
		log.log(4, true, frame(b'4', 1));
		assert_eq!(log.since(3), None);
		assert_eq!(log.since(4), Some(vec![]));

		log.log(5, true, frame(b'5', REPLAY_CAP + 1)); // Live, but too large to retain.
		log.log(5, false, frame(b's', 1));
		assert_eq!(log.since(4), None);
		assert_eq!(log.since(5), Some(vec![frame(b's', 1)]));
	}

	#[test]
	fn since_for_enforces_epoch_and_sequence_bounds() {
		let mut log = Replay::default();
		log.log(1, true, frame(b'1', 1));
		log.log(1, false, frame(b's', 1));
		log.log(2, true, frame(b'2', 1));
		assert!(log.since_for(7, 2, 8, Some(1)).is_none(), "epoch mismatch");
		assert!(log.since_for(7, 2, 7, Some(3)).is_none(), "have beyond current seq");
		assert!(log.since_for(7, 2, 7, None).is_none(), "no cursor");
		assert_eq!(log.since_for(7, 2, 7, Some(1)).map(|f| f.len()), Some(2));
	}
}
