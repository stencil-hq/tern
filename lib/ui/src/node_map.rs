//! Values by node, packed. A [`slotmap::SecondaryMap`] keeps a value's room
//! for every slot of the node arena and grows by doubling; [`NodeMap`] keeps
//! four bytes per slot and packs the values it holds in chunks.

use slotmap::Key as _;

use crate::NodeId;

/// Node slots one page of the index covers.
const PAGE: usize = 256;

/// Entries one chunk holds.
const CHUNK: usize = 512;

/// A slot without an entry.
const NONE: u32 = u32::MAX;

/// Values by node. The map allocates on its first insert, so an empty one
/// costs nothing, and by chunks after that, so it holds little room it does
/// not use. Removals keep the room until [`NodeMap::shrink_to`].
pub struct NodeMap<T> {
	/// By node slot, the position of its entry ([`NONE`] without one), a page
	/// at a time.
	index:  Vec<Option<Box<[u32; PAGE]>>>,
	/// The entries by position, [`CHUNK`] to a chunk; `None` where removed.
	chunks: Vec<Vec<Option<(NodeId, T)>>>,
	/// Positions handed out.
	len:    usize,
	/// Positions of removed entries.
	free:   Vec<u32>,
}

impl<T> Default for NodeMap<T> {
	fn default() -> Self {
		Self { index: Vec::new(), chunks: Vec::new(), len: 0, free: Vec::new() }
	}
}

/// The slot of the node arena `node` lies in.
fn slot(node: NodeId) -> usize {
	// The low half of the key is its slot, the high half its version.
	node.data().as_ffi() as u32 as usize
}

impl<T> NodeMap<T> {
	/// The position of the entry of `node`'s slot, whichever node's it is.
	fn at_slot(&self, node: NodeId) -> Option<usize> {
		let slot = slot(node);
		let at = self.index.get(slot / PAGE)?.as_ref()?[slot % PAGE];
		(at != NONE).then_some(at as usize)
	}

	/// The value recorded for `node`.
	pub fn get(&self, node: NodeId) -> Option<&T> {
		let at = self.at_slot(node)?;
		match &self.chunks[at / CHUNK][at % CHUNK] {
			Some((n, value)) if *n == node => Some(value),
			_ => None,
		}
	}

	/// The value recorded for `node`, to change.
	pub fn get_mut(&mut self, node: NodeId) -> Option<&mut T> {
		let at = self.at_slot(node)?;
		match &mut self.chunks[at / CHUNK][at % CHUNK] {
			Some((n, value)) if *n == node => Some(value),
			_ => None,
		}
	}

	/// Records `value` for `node`, in place of what its slot held, which it
	/// returns: the node's own value, or one left by a node destroyed since.
	pub fn insert(&mut self, node: NodeId, value: T) -> Option<(NodeId, T)> {
		if let Some(at) = self.at_slot(node) {
			return self.chunks[at / CHUNK][at % CHUNK].replace((node, value));
		}
		let at = if let Some(at) = self.free.pop() {
			let at = at as usize;
			self.chunks[at / CHUNK][at % CHUNK] = Some((node, value));
			at
		} else {
			let at = self.len;
			if at / CHUNK == self.chunks.len() {
				// The first chunk grows with what it holds: most maps are small.
				self.chunks.push(if at == 0 {
					Vec::new()
				} else {
					Vec::with_capacity(CHUNK)
				});
			}
			self.chunks[at / CHUNK].push(Some((node, value)));
			self.len += 1;
			at
		};
		let slot = slot(node);
		if slot / PAGE >= self.index.len() {
			self.index.resize_with(slot / PAGE + 1, || None);
		}
		let page = self.index[slot / PAGE].get_or_insert_with(|| Box::new([NONE; PAGE]));
		page[slot % PAGE] = u32::try_from(at).expect("node maps fit u32 positions");
		None
	}

	/// The value recorded for `node`, recording the default without one.
	pub fn get_or_default(&mut self, node: NodeId) -> &mut T
	where
		T: Default,
	{
		if self.get(node).is_none() {
			self.insert(node, T::default());
		}
		self.get_mut(node).expect("recorded above")
	}

	/// Every node with its value.
	pub fn iter(&self) -> impl Iterator<Item = (NodeId, &T)> {
		self
			.chunks
			.iter()
			.flatten()
			.filter_map(|entry| entry.as_ref().map(|(node, value)| (*node, value)))
	}

	/// Every node with its value, taken out of the map.
	pub fn into_entries(self) -> impl Iterator<Item = (NodeId, T)> {
		self.chunks.into_iter().flatten().flatten()
	}

	/// Every value, to change.
	pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
		self
			.chunks
			.iter_mut()
			.flatten()
			.filter_map(|entry| entry.as_mut().map(|(_, value)| value))
	}

	/// Forgets `node`'s value and returns it.
	pub fn remove(&mut self, node: NodeId) -> Option<T> {
		self.get(node)?;
		let slot = slot(node);
		let page = self.index.get_mut(slot / PAGE)?.as_mut()?;
		let at = std::mem::replace(&mut page[slot % PAGE], NONE);
		self.free.push(at);
		let at = at as usize;
		self.chunks[at / CHUNK][at % CHUNK]
			.take()
			.map(|(_, value)| value)
	}

	/// Forgets the nodes `keep` turns down.
	pub fn retain(&mut self, mut keep: impl FnMut(NodeId) -> bool) {
		for at in 0..self.len {
			if let Some((node, _)) = self.chunks[at / CHUNK][at % CHUNK]
				&& !keep(node)
			{
				self.remove(node);
			}
		}
	}

	/// Whether no node has a value.
	pub const fn is_empty(&self) -> bool {
		self.len == self.free.len()
	}

	/// How many nodes have a value.
	pub const fn len(&self) -> usize {
		self.len - self.free.len()
	}

	/// How many values the chunks have room for.
	pub fn capacity(&self) -> usize {
		self.chunks.iter().map(Vec::capacity).sum()
	}

	/// Forgets every node, keeping the capacity.
	pub fn clear(&mut self) {
		// Slot by slot: a few entries after many must not pay for the many.
		for chunk in &mut self.chunks {
			for (node, _) in chunk.drain(..).flatten() {
				let slot = slot(node);
				if let Some(page) = &mut self.index[slot / PAGE] {
					page[slot % PAGE] = NONE;
				}
			}
		}
		self.len = 0;
		self.free.clear();
	}

	/// Packs the entries and gives back the room beyond `room` of them (or
	/// those it holds, if more).
	pub fn shrink_to(&mut self, room: usize) {
		let live = self.len();
		let mut hole = 0;
		for at in live..self.len {
			let Some((node, value)) = self.chunks[at / CHUNK][at % CHUNK].take() else {
				continue;
			};
			while self.chunks[hole / CHUNK][hole % CHUNK].is_some() {
				hole += 1;
			}
			self.chunks[hole / CHUNK][hole % CHUNK] = Some((node, value));
			let slot = slot(node);
			let page = self.index[slot / PAGE].as_mut().expect("indexed entry");
			page[slot % PAGE] = u32::try_from(hole).expect("node maps fit u32 positions");
		}
		self.len = live;
		self.free = Vec::new();
		self.chunks.truncate(room.max(live).div_ceil(CHUNK));
		for (i, chunk) in self.chunks.iter_mut().enumerate() {
			chunk.truncate(live.saturating_sub(i * CHUNK));
		}
		// The first chunk grew with what it held.
		if let Some(first) = self.chunks.first_mut() {
			first.shrink_to(room.min(CHUNK));
		}
		self.chunks.shrink_to_fit();
		for page in &mut self.index {
			if page
				.as_ref()
				.is_some_and(|p| p.iter().all(|&at| at == NONE))
			{
				*page = None;
			}
		}
		let pages = self
			.index
			.iter()
			.rposition(Option::is_some)
			.map_or(0, |i| i + 1);
		self.index.truncate(pages);
		self.index.shrink_to_fit();
	}
}

#[cfg(test)]
mod tests {
	use slotmap::SlotMap;

	use super::*;

	#[test]
	fn entries_follow_their_node_across_reused_slots() {
		let mut nodes = SlotMap::<NodeId, ()>::with_key();
		let keys: Vec<_> = (0..3 * CHUNK).map(|_| nodes.insert(())).collect();
		let mut map = NodeMap::default();
		for (i, &key) in keys.iter().enumerate() {
			map.insert(key, i);
		}
		for &key in keys.iter().step_by(2) {
			assert!(map.remove(key).is_some());
			assert!(map.remove(key).is_none());
			nodes.remove(key);
		}
		assert_eq!(map.len(), keys.len() / 2);
		let new = nodes.insert(());
		assert!(map.get(new).is_none(), "a reused slot starts without a value");
		map.insert(new, usize::MAX);
		// A node destroyed without telling the map gives its entry to the
		// next node in its slot.
		nodes.remove(keys[1]);
		let next = nodes.insert(());
		assert!(map.get(next).is_none());
		map.insert(next, 7);
		assert_eq!(map.get(keys[1]), None);
		assert_eq!(map.get(next), Some(&7));
		assert_eq!(map.get(new), Some(&usize::MAX));
		assert_eq!(map.get(keys[3]), Some(&3));
		assert_eq!(map.iter().count(), map.len());
		map.clear();
		assert!(map.is_empty() && map.get(next).is_none());
		map.insert(next, 8);
		assert_eq!(map.get(next), Some(&8));
	}

	#[test]
	fn shrinking_packs_the_entries_left_after_a_peak() {
		let mut nodes = SlotMap::<NodeId, ()>::with_key();
		let keys: Vec<_> = (0..8 * CHUNK).map(|_| nodes.insert(())).collect();
		let mut map = NodeMap::default();
		for (i, &key) in keys.iter().enumerate() {
			map.insert(key, i);
		}
		let kept: Vec<_> = keys.iter().copied().step_by(7).collect();
		map.retain(|node| kept.binary_search(&node).is_ok());
		map.shrink_to(0);
		assert!(map.capacity() <= 2 * CHUNK.max(kept.len()), "{}", map.capacity());
		assert_eq!(map.iter().count(), kept.len());
		for &key in &kept {
			assert_eq!(map.get(key).map(|&i| keys[i]), Some(key));
		}
		assert!(map.get(keys[1]).is_none());
		for &key in &keys {
			map.insert(key, 0);
		}
		assert_eq!(map.len(), keys.len());
		map.retain(|_| false);
		map.shrink_to(0);
		assert_eq!(map.capacity(), 0);
		map.insert(keys[5], 5);
		assert_eq!(map.get(keys[5]), Some(&5));
	}
}
