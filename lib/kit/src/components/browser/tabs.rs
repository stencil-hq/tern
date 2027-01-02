//! A browser view's tabs ([`Tabs`]) and what the user does to them
//! ([`TabEdit`]).

use super::Page;

/// The pages a browser view holds as tabs, in order, and the one it shows
/// ([`super::BrowserView::show`]); never empty.
///
/// Each tab has a key, unique among the tabs and kept while the tab is
/// open: what the view's page areas, the host's reports
/// ([`super::BrowserAction::Page`]) and hosts showing the same tabs in
/// several windows match them by.
///
/// ```ignore
/// let mut tabs = Tabs::new(Page::new(String::from("https://a.dev/")));
/// let b = tabs.open(Page::new(String::from("https://b.dev/")), None);
/// assert_eq!((tabs.len(), tabs.shown_key()), (2, b));
/// tabs.edit(TabEdit::Close(b));
/// assert_eq!(tabs.shown().url, "https://a.dev/");
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Tabs {
	/// Each tab's key and page, in order.
	list:  Vec<(u64, Page)>,
	/// The key of the tab shown.
	shown: u64,
	/// Don't recycle a closed tab's key while events for it can still arrive.
	next:  u64,
}

/// What the user did to a browser view's tabs (its strip, its + button),
/// for its host to apply ([`super::BrowserAction::EditTabs`], [`Tabs::edit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabEdit {
	/// A blank tab opens at the end, in the shown tab's website data store,
	/// and shows.
	New,
	/// Tab `key` shows.
	Select(u64),
	/// Tab `key` closes (its ×, a middle click); the last tab stays.
	Close(u64),
	/// Tab `key` moves to position `to` (dragged along the strip).
	Move(u64, usize),
}

impl Tabs {
	/// One tab showing `page`, keyed 0.
	pub fn new(page: Page) -> Self {
		Self { list: vec![(0, page)], shown: 0, next: 1 }
	}

	/// Tabs showing `list`'s pages in order, the one keyed `shown` shown
	/// (the first when none is); `None` when `list` is empty or repeats a
	/// key.
	pub fn from_list(list: Vec<(u64, Page)>, shown: u64) -> Option<Self> {
		let (&(first, _), rest) = list.split_first()?;
		if rest
			.iter()
			.enumerate()
			.any(|(i, (key, _))| *key == first || rest[..i].iter().any(|(k, _)| k == key))
		{
			return None;
		}
		let shown = if list.iter().any(|(key, _)| *key == shown) {
			shown
		} else {
			first
		};
		let next = rest
			.iter()
			.fold(first, |max, (key, _)| max.max(*key))
			.wrapping_add(1);
		Some(Self { list, shown, next })
	}

	/// Follows another window's tab list without recycling keys that
	/// pending commands in this window may still refer to.
	pub fn follow(&mut self, mut tabs: Self) {
		tabs.next = tabs.next.max(self.next);
		*self = tabs;
	}

	/// How many tabs there are (at least one).
	#[expect(clippy::len_without_is_empty, reason = "never empty")]
	pub const fn len(&self) -> usize {
		self.list.len()
	}

	/// The page shown.
	pub fn shown(&self) -> &Page {
		&self.list[self.shown_index()].1
	}

	/// The page shown, mutably.
	pub fn shown_mut(&mut self) -> &mut Page {
		let at = self.shown_index();
		&mut self.list[at].1
	}

	/// The shown tab's key.
	pub const fn shown_key(&self) -> u64 {
		self.shown
	}

	/// The shown tab's position.
	pub fn shown_index(&self) -> usize {
		self.index(self.shown).unwrap_or_default()
	}

	/// Tab `key`'s position, if it is open.
	pub fn index(&self, key: u64) -> Option<usize> {
		self.list.iter().position(|(k, _)| *k == key)
	}

	/// Tab `key`'s page, if it is open.
	pub fn get(&self, key: u64) -> Option<&Page> {
		self
			.list
			.iter()
			.find(|(k, _)| *k == key)
			.map(|(_, page)| page)
	}

	/// Tab `key`'s page mutably, if it is open.
	pub fn get_mut(&mut self, key: u64) -> Option<&mut Page> {
		self
			.list
			.iter_mut()
			.find(|(k, _)| *k == key)
			.map(|(_, page)| page)
	}

	/// Each tab's key and page, in order.
	pub fn iter(&self) -> impl Iterator<Item = (u64, &Page)> {
		self.list.iter().map(|(key, page)| (*key, page))
	}

	/// Every tab's page mutably, in order (moving them all to another
	/// website data store, say).
	pub fn pages_mut(&mut self) -> impl Iterator<Item = &mut Page> {
		self.list.iter_mut().map(|(_, page)| page)
	}

	/// Opens a tab showing `page` right after tab `after` (at the end when
	/// `None` or no such tab is open) and shows it; its key.
	pub fn open(&mut self, page: Page, after: Option<u64>) -> u64 {
		let mut key = self.next;
		while self.index(key).is_some() {
			key = key.wrapping_add(1);
		}
		self.next = key.wrapping_add(1);
		let at = after
			.and_then(|after| self.index(after))
			.map_or(self.list.len(), |i| i + 1);
		self.list.insert(at, (key, page));
		self.shown = key;
		key
	}

	/// Moves tab `key` into `other` at gap `at` (0 through its length),
	/// shown there under a fresh key; a last tab leaves a blank one in its
	/// store behind (tabs are never empty). Its page goes whole (history
	/// flags, title, icon) when it stays in the same store along the same
	/// route (`same_route`), so the host may move its live web view too;
	/// else only its address goes, into `other`'s store. The new key and
	/// whether the page went whole; `None` when `key` is not open.
	pub fn transfer(
		&mut self,
		key: u64,
		other: &mut Self,
		at: usize,
		same_route: bool,
	) -> Option<(u64, bool)> {
		let from = self.index(key)?;
		if self.len() == 1 {
			self.edit(TabEdit::New);
		}
		let (_, mut page) = self.list.remove(from);
		if self.shown == key {
			self.shown = self.list[from.min(self.len() - 1)].0;
		}
		let profile = &other.shown().profile;
		let live = same_route && page.profile == *profile;
		if !live {
			page = Page { profile: profile.clone(), ..Page::new(page.url) };
		}
		let new = other.open(page, None);
		other.edit(TabEdit::Move(new, at));
		Some((new, live))
	}

	/// Applies what the user did; whether the tabs changed.
	pub fn edit(&mut self, edit: TabEdit) -> bool {
		match edit {
			TabEdit::New => {
				let profile = self.shown().profile.clone();
				self.open(Page { profile, ..Page::default() }, None);
				true
			},
			TabEdit::Select(key) => {
				let open = self.index(key).is_some() && key != self.shown;
				if open {
					self.shown = key;
				}
				open
			},
			TabEdit::Close(key) => self.close(key),
			TabEdit::Move(key, to) => {
				let Some(from) = self.index(key) else {
					return false;
				};
				let to = to.min(self.list.len() - 1);
				if from == to {
					return false;
				}
				let tab = self.list.remove(from);
				self.list.insert(to, tab);
				true
			},
		}
	}

	/// Closes tab `key` unless it is the last; a shown tab closing shows
	/// the one after it, else the one before, as browsers do. Whether it
	/// closed.
	fn close(&mut self, key: u64) -> bool {
		let Some(at) = self.index(key).filter(|_| self.list.len() > 1) else {
			return false;
		};
		self.list.remove(at);
		if self.shown == key {
			self.shown = self.list[at.min(self.list.len() - 1)].0;
		}
		true
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn page(url: &str) -> Page {
		Page::new(url.to_owned())
	}

	fn urls(tabs: &Tabs) -> Vec<&str> {
		tabs.iter().map(|(_, p)| p.url.as_str()).collect()
	}

	#[test]
	fn closing_the_shown_tab_shows_its_right_neighbour_else_its_left() {
		let mut tabs = Tabs::new(page("a"));
		let b = tabs.open(page("b"), None);
		let c = tabs.open(page("c"), None);
		assert!(tabs.edit(TabEdit::Select(b)));
		assert!(tabs.edit(TabEdit::Close(b)));
		assert_eq!(tabs.shown().url, "c");
		assert!(tabs.edit(TabEdit::Close(c)));
		assert_eq!(tabs.shown().url, "a");
		assert!(!tabs.edit(TabEdit::Close(0)), "the last tab stays");
		assert_eq!(urls(&tabs), ["a"]);
	}

	#[test]
	fn a_tab_opened_after_another_lands_beside_it_with_a_fresh_key() {
		let mut tabs = Tabs::new(page("a"));
		tabs.open(page("c"), None);
		let b = tabs.open(page("b"), Some(0));
		assert_eq!(urls(&tabs), ["a", "b", "c"]);
		assert_eq!((b, tabs.shown_key()), (2, 2));
		// Keys never come back while a higher one is open.
		tabs.edit(TabEdit::Close(1));
		assert_eq!(tabs.open(page("d"), Some(99)), 3, "an unknown tab opens at the end");
		assert_eq!(urls(&tabs), ["a", "b", "d"]);
	}

	#[test]
	fn a_new_tab_is_blank_in_the_shown_tabs_store() {
		let profile = stencil_webview::WebProfile::Named(String::from("work"));
		let mut tabs = Tabs::new(Page { profile: profile.clone(), ..page("a") });
		assert!(tabs.edit(TabEdit::New));
		assert_eq!(tabs.shown().url, "");
		assert_eq!(tabs.shown().profile, profile);
	}

	#[test]
	fn moving_a_tab_clamps_to_the_strip_and_keeps_the_shown_one() {
		let mut tabs = Tabs::new(page("a"));
		let b = tabs.open(page("b"), None);
		tabs.open(page("c"), None);
		assert!(tabs.edit(TabEdit::Move(0, 9)));
		assert_eq!(urls(&tabs), ["b", "c", "a"]);
		assert!(!tabs.edit(TabEdit::Move(b, 0)), "already there");
		assert!(!tabs.edit(TabEdit::Move(42, 0)), "no such tab");
		assert_eq!(tabs.shown().url, "c");
	}

	#[test]
	fn transferring_a_tab_rekeys_it_and_selects_its_neighbour() {
		let mut src = Tabs::new(page("a"));
		let b = src.open(Page { back: true, ..page("b") }, None);
		src.open(page("c"), None);
		src.edit(TabEdit::Select(b));
		let mut dst = Tabs::new(page("d"));
		dst.open(page("f"), None);
		assert_eq!(src.transfer(b, &mut dst, 1, true), Some((2, true)));
		assert_eq!(urls(&src), ["a", "c"]);
		assert_eq!(src.shown().url, "c");
		assert_eq!(urls(&dst), ["d", "b", "f"]);
		assert!(dst.shown().back);
		assert_eq!(src.transfer(b, &mut dst, 1, true), None);
	}

	#[test]
	fn transferring_the_last_tab_across_stores_moves_only_its_address() {
		let private = stencil_webview::WebProfile::Private;
		let mut src = Tabs::new(Page { profile: private.clone(), back: true, ..page("a") });
		let mut dst = Tabs::new(page("b"));
		assert_eq!(src.transfer(0, &mut dst, 0, true), Some((1, false)));
		assert_eq!(urls(&src), [""]);
		assert_eq!(src.shown().profile, private);
		assert_eq!(urls(&dst), ["a", "b"]);
		assert_eq!(dst.shown(), &page("a"));
	}

	#[test]
	fn lists_with_no_tab_or_a_repeated_key_make_no_tabs() {
		assert_eq!(Tabs::from_list(Vec::new(), 0), None);
		assert_eq!(Tabs::from_list(vec![(1, page("a")), (2, page("b")), (1, page("c"))], 1), None);
		let tabs = Tabs::from_list(vec![(4, page("a")), (7, page("b"))], 9).expect("two tabs");
		assert_eq!(tabs.shown_key(), 4, "an unknown shown tab falls back to the first");
	}
}
