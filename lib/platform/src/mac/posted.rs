//! Which of the app's notifications is the newest under each id.
//!
//! A newer notification replaces the one with its id, but the system may
//! deliver a click on the replaced one later. So every post has a name of its
//! own, which its clicks bring back, and only a click on the newest ends it.

use std::collections::HashMap;

/// The newest post under each id, with the window (`W`) it came from.
#[derive(Debug)]
pub struct Posted<W> {
	/// Its window and its name, by id.
	newest: HashMap<String, (W, String)>,
	/// Posts so far.
	count:  u64,
}

impl<W> Posted<W> {
	/// Nothing posted yet.
	pub fn new() -> Self {
		Self { newest: HashMap::new(), count: 0 }
	}

	/// `window` posts under `id`, in place of any before: the post's name,
	/// which no other post of process `process` has.
	pub fn post(&mut self, id: &str, window: W, process: &str) -> String {
		self.count += 1;
		let name = format!("{process}/{}", self.count);
		self.newest.insert(id.to_owned(), (window, name.clone()));
		name
	}

	/// Whether `post` is the newest under `id`.
	pub fn is_newest(&self, id: &str, post: &str) -> bool {
		self.newest.get(id).is_some_and(|(_, name)| name == post)
	}

	/// Whether this process has a notification under `id`.
	#[cfg_attr(target_os = "macos", allow(dead_code, reason = "only iOS puts one back"))]
	pub fn has(&self, id: &str) -> bool {
		self.newest.contains_key(id)
	}

	/// A click on post `post` of `id`: the window that posts under the id, if
	/// any. The post is over once clicked, but one that replaced it stays.
	pub fn clicked(&mut self, id: &str, post: Option<&str>) -> Option<W>
	where
		W: Clone,
	{
		if post.is_some_and(|post| self.is_newest(id, post)) {
			return self.remove(id);
		}
		self.newest.get(id).map(|(window, _)| window.clone())
	}

	/// Forgets what was posted under `id`: the window it came from.
	pub fn remove(&mut self, id: &str) -> Option<W> {
		self.newest.remove(id).map(|(window, _)| window)
	}

	/// Forgets what the windows `gone` picks posted: the ids.
	pub fn remove_of(&mut self, gone: impl Fn(&W) -> bool) -> Vec<String> {
		self
			.newest
			.extract_if(|_, (window, _)| gone(window))
			.map(|(id, _)| id)
			.collect()
	}
}

/// The process that named post `post`.
#[cfg_attr(target_os = "macos", allow(dead_code, reason = "only iOS puts one back"))]
pub fn process(post: &str) -> &str {
	post.rsplit_once('/').map_or("", |(process, _)| process)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_late_click_on_a_replaced_notification_leaves_the_newer_one_its_own() {
		let mut posted = Posted::new();
		let old = posted.post("pane:1", 'a', "7.1");
		let new = posted.post("pane:1", 'b', "7.1");
		assert_eq!(posted.clicked("pane:1", Some(&old)), Some('b'), "it still reaches the app");
		assert_eq!(posted.clicked("pane:1", Some(&new)), Some('b'), "and so does the newer one's");
		assert_eq!(posted.clicked("pane:1", Some(&new)), None, "which ends it");
	}

	#[test]
	fn a_click_from_an_earlier_process_or_a_push_ends_nothing() {
		let mut earlier = Posted::new();
		let old = earlier.post("pane:1", (), "7.1");
		let mut posted = Posted::new();
		let new = posted.post("pane:1", (), "9.2");
		posted.clicked("pane:1", Some(&old));
		posted.clicked("pane:1", None);
		assert!(posted.is_newest("pane:1", &new));
		assert_eq!((process(&old), process(&new)), ("7.1", "9.2"));
	}
}
