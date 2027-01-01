//! Identity across reads: a board read again after another program changed
//! its file takes the ids its cards and lanes had in the read before, as an
//! editor maps its carets and viewport through an outside edit.

use std::collections::BTreeMap;

use stencil_diff::try_myers_diff;

use crate::{Board, CardId, LaneId};

impl Board {
	/// Gives the cards and lanes of this board, a fresh read of the file,
	/// the ids they had in `old`, an earlier read, wherever they are still
	/// here: a view following the file keeps its mounted cards (and so its
	/// scroll position), selection and folds on them.
	///
	/// Cards pair up in file order by text, then the edited ones in the
	/// places they held (a card retitled or ticked keeps its id); lanes pair
	/// up by title the same way. For edits beyond the diff budget, only
	/// equal texts and titles keep their ids. The rest get ids neither board
	/// used.
	pub fn keep_ids(&mut self, old: &Self) {
		let lanes = pair(&titles(old), &titles(self));
		let cards = pair(&texts(old), &texts(self));
		self.next = self.next.max(old.next);
		let old_lanes: Vec<LaneId> = old.lanes.iter().map(|l| l.id).collect();
		for (lane, from) in self.lanes.iter_mut().zip(lanes) {
			lane.id = from.map_or_else(|| LaneId(fresh(&mut self.next)), |at| old_lanes[at]);
		}
		let old_cards: Vec<CardId> = old
			.lanes
			.iter()
			.flat_map(|l| &l.cards)
			.map(|c| c.id)
			.collect();
		let new_cards = self.lanes.iter_mut().flat_map(|l| &mut l.cards);
		for (card, from) in new_cards.zip(cards) {
			card.id = from.map_or_else(|| CardId(fresh(&mut self.next)), |at| old_cards[at]);
		}
	}
}

/// Each lane's title, in file order.
fn titles(board: &Board) -> Vec<Option<&str>> {
	board.lanes.iter().map(|l| l.title.as_deref()).collect()
}

/// Each card's text, in file order.
fn texts(board: &Board) -> Vec<&str> {
	board
		.lanes
		.iter()
		.flat_map(|l| &l.cards)
		.map(|c| c.text.as_str())
		.collect()
}

/// Takes the next unused id.
const fn fresh(next: &mut u64) -> u64 {
	let id = *next;
	*next += 1;
	id
}

/// For each item of `new`, the index of the item of `old` it continues:
/// equal items in a longest common order, then within each changed stretch
/// the removed and added items in order (an edited item keeps its place).
fn pair<T: Ord>(old: &[T], new: &[T]) -> Vec<Option<usize>> {
	let Some(runs) = try_myers_diff(old, new) else {
		// A coarse replacement has no reliable positional matches. Keep
		// equal items in occurrence order, even when they changed places.
		let mut by_text = BTreeMap::<&T, Vec<usize>>::new();
		for (i, token) in old.iter().enumerate().rev() {
			by_text.entry(token).or_default().push(i);
		}
		return new
			.iter()
			.map(|token| by_text.get_mut(token).and_then(Vec::pop))
			.collect();
	};
	let mut paired = vec![None; new.len()];
	let (mut o, mut n, mut i) = (0, 0, 0);
	while let Some(run) = runs.get(i) {
		if !run.added && !run.removed {
			let count = run.count as usize;
			for k in 0..count {
				paired[n + k] = Some(o + k);
			}
			(o, n, i) = (o + count, n + count, i + 1);
			continue;
		}
		let (mut removed, mut added) = (0, 0);
		while let Some(run) = runs.get(i).filter(|r| r.added || r.removed) {
			if run.removed {
				removed += run.count as usize;
			} else {
				added += run.count as usize;
			}
			i += 1;
		}
		for k in 0..removed.min(added) {
			paired[n + k] = Some(o + k);
		}
		(o, n) = (o + removed, n + added);
	}
	paired
}
