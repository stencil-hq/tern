//! OSC 8 hyperlinks: the pool of ids cells refer to.
//!
//! A printed cell stores only a numeric id ([`crate::cell::Cell::link`], the
//! [`crate::Run::link`] the renderer sees); this module maps it back to the
//! URL. Ids are never reused while a cell may still reference them: the pool
//! only grows, and when it reaches kitty's ceiling the whole pool is compacted
//! and every surviving cell is renumbered.

use std::collections::HashMap;

use super::Screen;
use crate::cell::Line;

/// Longest identifier kept from `id=` in the OSC 8 parameters, in bytes.
const MAX_ID_LEN: usize = 256;

/// Longest pool key (`<id>:<url>`) kept, in bytes: 2048 including the
/// terminating NUL, so the key itself is at most 2046 bytes.
const MAX_KEY_LEN: usize = 2046;

/// The pool never holds more ids than fit in a `u16`.
const MAX_HYPERLINKS: usize = u16::MAX as usize;

/// How many ids may be added before a compaction is forced.
const ADDS_BEFORE_GC: u32 = 8192;

/// One pooled hyperlink: the deduplication key (`<id>:<url>`, truncated) and
/// the URL cells report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Entry {
	/// `<id>:<url>`, both truncated to the limits above; the lookup key.
	key: Vec<u8>,
	/// The URL part of `key`, decoded as UTF-8 (lossily, as the key is
	/// truncated by bytes).
	url: String,
}

/// The hyperlinks printed on a screen, indexed by id.
///
/// Id 0 means "no hyperlink" and is never allocated; the first real id is 1,
/// as in kitty.
#[derive(Clone, Debug)]
pub(crate) struct HyperlinkPool {
	/// Entries by id; index 0 is the "no hyperlink" placeholder.
	entries:       Vec<Entry>,
	/// Truncated key → id.
	map:           HashMap<Vec<u8>, u32>,
	/// Ids added since the last compaction.
	adds_since_gc: u32,
}

impl HyperlinkPool {
	/// An empty pool (`id 0` is already taken).
	pub(super) fn new() -> Self {
		Self {
			entries:       vec![Entry::default()],
			map:           HashMap::new(),
			adds_since_gc: 0,
		}
	}

	/// Every pooled key, in id order from id 1 (snapshots).
	pub(super) fn keys(&self) -> impl Iterator<Item = &[u8]> {
		self.entries.iter().skip(1).map(|e| e.key.as_slice())
	}

	/// A pool holding `keys` as ids 1, 2, … (from [`HyperlinkPool::keys`]), as
	/// far as it has room.
	pub(super) fn from_keys(keys: Vec<Vec<u8>>) -> Self {
		let mut pool = Self::new();
		for key in keys.into_iter().take(MAX_HYPERLINKS - 1) {
			let id = u32::try_from(pool.entries.len()).unwrap_or(u32::MAX);
			let url = String::from_utf8_lossy(url_part(&key)).into_owned();
			pool.map.insert(key.clone(), id);
			pool.entries.push(Entry { key, url });
		}
		pool
	}

	/// Whether the pool holds no real hyperlink.
	const fn is_empty(&self) -> bool {
		self.entries.len() <= 1
	}

	/// The URL of `id`, if it is still known.
	fn url(&self, id: u32) -> Option<&str> {
		self.entries.get(id as usize).map(|e| e.url.as_str())
	}

	/// The URL of `id`, or the empty string when it is gone.
	fn raw_url(&self, id: u32) -> &str {
		self
			.entries
			.get(id as usize)
			.map_or_default(|e| e.url.as_str())
	}

	/// The id for (`id`, `url`), adding it to the pool if new. `None` when
	/// the pool is full even after discarding scrollback hyperlinks.
	fn id_for(&mut self, id: &[u8], url: &[u8]) -> Option<u32> {
		let key = pool_key(id, url);
		if let Some(&found) = self.map.get(&key) {
			return Some(found);
		}
		if self.entries.len() >= MAX_HYPERLINKS {
			return None;
		}
		let new_id = self.entries.len() as u32;
		let decoded = String::from_utf8_lossy(url_part(&key)).into_owned();
		self.entries.push(Entry { key: key.clone(), url: decoded });
		self.map.insert(key, new_id);
		self.adds_since_gc += 1;
		Some(new_id)
	}

	/// Whether the pool is close to full, or enough hyperlinks were added
	/// that a compaction is worth doing (kitty collects every 8192
	/// additions).
	const fn needs_collection(&self) -> bool {
		self.entries.len() >= MAX_HYPERLINKS - 1 || self.adds_since_gc > ADDS_BEFORE_GC
	}

	/// Replaces the pool with the compacted one built by the caller.
	fn replace(&mut self, entries: Vec<Entry>, map: HashMap<Vec<u8>, u32>) {
		self.entries = entries;
		self.map = map;
		self.adds_since_gc = 0;
	}
}

/// The pool key: the identifier truncated to [`MAX_ID_LEN`] bytes, a
/// colon, the URL, the whole thing truncated to [`MAX_KEY_LEN`] bytes.
fn pool_key(id: &[u8], url: &[u8]) -> Vec<u8> {
	let id = &id[..id.len().min(MAX_ID_LEN)];
	let mut key = Vec::with_capacity(id.len() + 1 + url.len());
	key.extend_from_slice(id);
	key.push(b':');
	key.extend_from_slice(url);
	key.truncate(MAX_KEY_LEN);
	key
}

/// The URL part of a pool key (everything after the first colon).
fn url_part(key: &[u8]) -> &[u8] {
	match key.iter().position(|&b| b == b':') {
		Some(i) => &key[i + 1..],
		None => key,
	}
}

impl Screen {
	/// The URL of hyperlink `id` (a [`crate::Run::link`]), if it is still
	/// known.
	#[must_use]
	pub fn hyperlink(&self, id: u32) -> Option<&str> {
		self.vt.links.url(id)
	}

	/// The hyperlink printed cells take (0 = none), for tests and the
	/// embedder's own bookkeeping.
	#[must_use]
	pub const fn active_hyperlink(&self) -> u32 {
		self.vt.active_link
	}

	/// OSC 8: makes (`id`, `url`) the hyperlink printed cells take. An empty
	/// `url`, or hyperlinks being disallowed by the config, clears it, as in
	/// kitty.
	pub(super) fn activate_hyperlink(&mut self, id: Option<&[u8]>, url: &[u8]) {
		if !self.config.allow_hyperlinks || url.is_empty() {
			self.vt.active_link = 0;
			return;
		}
		let id = id.unwrap_or_default();
		if self.vt.links.needs_collection() {
			self.compact_hyperlinks(true, true);
		}
		self.vt.active_link = if let Some(new_id) = self.vt.links.id_for(id, url) {
			new_id
		} else {
			// Still full: drop the scrollback's hyperlinks (kitty does the
			// same) and try once more.
			self.compact_hyperlinks(false, true);
			self.vt.links.id_for(id, url).unwrap_or(0)
		};
	}

	/// Compacts the hyperlink pool, keeping the hyperlinks of the scrollback.
	///
	/// Ids are renumbered: read them from the cells again after calling this.
	pub fn garbage_collect_hyperlinks(&mut self) {
		self.touch();
		self.compact_hyperlinks(true, false);
	}

	/// Compacts the hyperlink pool: renumbers the ids the live grid (and,
	/// when `preserve_history`, the scrollback) still references, drops the
	/// rest, and zeroes `active_link` when `clear_active` (the caller is about
	/// to set it, and a compaction cannot know it yet).
	fn compact_hyperlinks(&mut self, preserve_history: bool, clear_active: bool) {
		if self.vt.links.is_empty() {
			self.vt.links.adds_since_gc = 0;
			return;
		}
		if clear_active {
			self.vt.active_link = 0;
		}
		let mut map: HashMap<u32, u32> = HashMap::new();
		let mut entries = vec![Entry::default()];
		let mut keys: HashMap<Vec<u8>, u32> = HashMap::new();
		// A hyperlink set but not yet printed is not referenced by any cell,
		// so it would be dropped and `active_link` left dangling; keep it.
		if self.vt.active_link != 0 {
			let old = self.vt.active_link;
			let key = self
				.vt
				.links
				.entries
				.get(old as usize)
				.map(|entry| entry.key.clone());
			match key {
				Some(key) => {
					let url = self.vt.links.raw_url(old).to_owned();
					let new = entries.len() as u32;
					keys.insert(key.clone(), new);
					entries.push(Entry { key, url });
					map.insert(old, new);
					self.vt.active_link = new;
				},
				None => self.vt.active_link = 0,
			}
		}
		if preserve_history {
			let links = &self.vt.links;
			self
				.scroll
				.history
				.for_each_mut(|line| remap_line(line, links, &mut map, &mut entries, &mut keys));
			// Folded and over-budget lines come back into the scrollback.
			self
				.shell
				.elided
				.for_each_mut(&mut |line| remap_line(line, links, &mut map, &mut entries, &mut keys));
		} else {
			// Not preserving them would otherwise leave the scrollback's ids
			// pointing at unrelated hyperlinks of the new pool; kitty leaves
			// them dangling, we clear them.
			let mut clear = |line: &mut Line| {
				let mut had = false;
				for cell in line.cells_mut() {
					had |= cell.link() != 0;
					cell.set_link(0);
				}
				had
			};
			self.scroll.history.for_each_mut(&mut clear);
			self.shell.elided.for_each_mut(&mut clear);
		}
		if let Some(main) = &mut self.scroll.main_stash {
			for line in main.iter_mut() {
				remap_line(line, &self.vt.links, &mut map, &mut entries, &mut keys);
			}
		}
		for line in &mut self.grid {
			remap_line(line, &self.vt.links, &mut map, &mut entries, &mut keys);
		}
		self.vt.links.replace(entries, keys);
	}
}

/// Renumbers the hyperlink of every cell of `line`, adding the old ids it
/// meets to the new pool as `1, 2, …` in visit order (as kitty does); true
/// when an id changed.
fn remap_line(
	line: &mut Line,
	pool: &HyperlinkPool,
	map: &mut HashMap<u32, u32>,
	entries: &mut Vec<Entry>,
	keys: &mut HashMap<Vec<u8>, u32>,
) -> bool {
	let mut changed = false;
	for cell in line.cells_mut() {
		let old = cell.link();
		if old == 0 {
			continue;
		}
		if let Some(&new) = map.get(&old) {
			changed |= new != old;
			cell.set_link(new);
			continue;
		}
		changed = true;
		if entries.len() >= MAX_HYPERLINKS {
			cell.set_link(0);
			map.insert(old, 0);
			continue;
		}
		let key = pool
			.entries
			.get(old as usize)
			.map_or_default(|e| e.key.clone());
		let url = pool.raw_url(old).to_owned();
		let new = entries.len() as u32;
		keys.insert(key.clone(), new);
		entries.push(Entry { key, url });
		map.insert(old, new);
		cell.set_link(new);
	}
	changed
}

#[cfg(test)]
mod tests {
	use super::Screen;
	use crate::config::Config;

	/// Sets the active hyperlink with an OSC 8 escape code (`id` may be
	/// absent, `url` empty to clear it).
	fn set_link(screen: &mut Screen, url: &str, id: Option<&str>) {
		let mut sequence = format!("\x1b]8;id={};{url}", id.unwrap_or(""));
		sequence.push('\u{7}');
		screen.feed(sequence.as_bytes());
	}

	/// The hyperlink ids of one grid row.
	fn ids(screen: &Screen, row: usize) -> Vec<u32> {
		screen.grid[row]
			.cells()
			.iter()
			.map(|cell| cell.link())
			.collect()
	}

	#[test]
	fn printed_cells_carry_the_active_hyperlink() {
		let mut screen = Screen::new(5, 2);
		assert_eq!(ids(&screen, 0), [0, 0, 0, 0, 0]);
		// A wide character takes two cells, both linked.
		set_link(&mut screen, "wide-chars", Some("XX"));
		screen.feed("状".as_bytes());
		assert_eq!(ids(&screen, 0), [1, 1, 0, 0, 0]);
		assert_eq!(screen.hyperlink(1), Some("wide-chars"));
		// A different id and url is a different hyperlink; setting the same
		// pair again finds the same one, not a new id.
		set_link(&mut screen, "url-a", Some("a"));
		screen.feed(b"ab");
		set_link(&mut screen, "url-a", Some("a"));
		screen.feed(b"c");
		assert_eq!(screen.active_hyperlink(), 2);
		assert_eq!(screen.hyperlink(2), Some("url-a"));
		assert_eq!(ids(&screen, 0), [1, 1, 2, 2, 2]);
		// Clearing the link leaves the cells that already carry one alone.
		set_link(&mut screen, "", None);
		screen.feed(b"d");
		assert_eq!(ids(&screen, 0), [1, 1, 2, 2, 2]);
		assert_eq!(ids(&screen, 1), [0, 0, 0, 0, 0]);
		// The public runs carry the id, which is how a renderer finds the
		// link.
		let runs = screen.runs(0);
		assert!(runs.iter().any(|run| run.link == 1 && run.text == "状"), "{runs:?}");
		assert!(runs.iter().any(|run| run.link == 2 && run.text == "abc"), "{runs:?}");
	}

	#[test]
	fn malformed_osc8_is_ignored() {
		let mut screen = Screen::new(3, 2);
		// No `;` at all.
		screen.feed(b"\x1b]8moo\x07");
		assert_eq!(screen.active_hyperlink(), 0);
		screen.feed(b"\x1b]8;moo\x07");
		assert_eq!(screen.active_hyperlink(), 0);
		// The parameters are everything before the first `;` of the payload,
		// so the url may itself contain `;`; the first non-empty `id=` wins.
		screen.feed(b"\x1b]8;moo:x=z:id=xyz:id=abc;http://yay;.com\x07");
		screen.feed(b"a");
		// The same id and url is the same hyperlink.
		screen.feed(b"\x1b]8;id=xyz;http://yay;.com\x07");
		screen.feed(b"b");
		assert_eq!(ids(&screen, 0), [1, 1, 0]);
		assert_eq!(screen.hyperlink(1), Some("http://yay;.com"));
		// `id=` with an empty identifier counts as no id at all.
		screen.feed(b"\x1b[1;3H\x1b]8;id=;http://yay;.com\x07");
		screen.feed(b"c");
		assert_eq!(ids(&screen, 0), [1, 1, 2]);
	}

	#[test]
	fn identifiers_and_urls_are_truncated_like_kitty() {
		// The pool key is `<id truncated to 256 bytes>:<url>`, 2046 bytes
		// long at most.
		let mut screen = Screen::new(3, 2);
		let long = "u".repeat(2048);
		set_link(&mut screen, &long, None);
		screen.feed(b"a");
		assert_eq!(screen.hyperlink(1), Some("u".repeat(2045).as_str()));

		let mut screen = Screen::new(3, 2);
		set_link(&mut screen, &long, Some(&"i".repeat(300)));
		screen.feed(b"a");
		assert_eq!(screen.hyperlink(1), Some("u".repeat(2045 - 256).as_str()));
	}

	#[test]
	fn hyperlinks_can_be_disabled() {
		let config = Config { allow_hyperlinks: false, ..Config::default() };
		let mut screen = Screen::with_config(3, 2, config);
		set_link(&mut screen, "url", Some("id"));
		screen.feed(b"a");
		assert_eq!(screen.active_hyperlink(), 0);
		assert_eq!(ids(&screen, 0), [0, 0, 0]);
	}

	#[test]
	fn garbage_collection_renumbers_live_hyperlinks() {
		let mut screen = Screen::new(5, 3);
		set_link(&mut screen, "1", None);
		screen.feed(b"1");
		set_link(&mut screen, "2", None);
		screen.feed(b"2");
		set_link(&mut screen, "3", None);
		screen.feed(b"3");
		assert_eq!(ids(&screen, 0), [1, 2, 3, 0, 0]);
		// Overwrite the second cell with an unlinked character.
		screen.feed(b"\x1b[1;2H");
		set_link(&mut screen, "", None);
		screen.feed(b"X");
		assert_eq!(ids(&screen, 0), [1, 0, 3, 0, 0]);
		screen.garbage_collect_hyperlinks();
		// The used ids are renumbered in visit order, the dropped one is
		// gone.
		assert_eq!(ids(&screen, 0), [1, 0, 2, 0, 0]);
		assert_eq!(screen.hyperlink(1), Some("1"));
		assert_eq!(screen.hyperlink(2), Some("3"));
		assert_eq!(screen.hyperlink(3), None);
	}

	#[test]
	fn garbage_collection_drops_links_that_left_the_screen() {
		let config = Config { scrollback_lines: 1, ..Config::default() };
		let mut screen = Screen::with_config(5, 3, config);
		set_link(&mut screen, "gone", None);
		screen.feed(b"a");
		set_link(&mut screen, "", None);
		// Scroll the line with the link out of the scrollback.
		for _ in 0..6 {
			screen.feed(b"\r\n");
		}
		screen.garbage_collect_hyperlinks();
		assert_eq!(screen.hyperlink(1), None);
		assert_eq!(screen.hyperlink(2), None);
		// A hyperlink still on the screen survives, renumbered, and the
		// active one is kept alive.
		set_link(&mut screen, "kept", None);
		screen.feed(b"b");
		screen.garbage_collect_hyperlinks();
		assert_eq!(screen.active_hyperlink(), 1);
		assert_eq!(screen.hyperlink(1), Some("kept"));
		assert_eq!(ids(&screen, 2), [1, 0, 0, 0, 0]);
	}
}
