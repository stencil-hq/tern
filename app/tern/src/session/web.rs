//! Browser blocks: panes showing web pages beside the terminals.
//!
//! The session keeps each browser block's pages as tabs
//! ([`Tabs`]: one until the user opens more), each a
//! [`Page`]: its address, what the window's web view last reported (title,
//! loading, history, a failure), the zoom a pinch gave it and the website
//! data store it keeps its cookies and storage in ([`super::webdata`]:
//! picked as the block opens, shared by its tabs, a page's new window
//! staying in its opener's). The pages themselves live in each window
//! ([`crate::view::browser`]): the daemons own terminals only, so a browser
//! block reaches them as nothing but its tabs' addresses, zooms and how many
//! times each was sent somewhere, the tab shown and the store, in the
//! published structure (`attach`), which restores it after a restart;
//! another attached window opens and closes the tabs another did, and
//! loads a tab's address only when it was sent somewhere since.

use stencil_kit::browser::{Page, TabEdit, Tabs, app_origin};
use stencil_math::Size;
#[cfg(native)]
use stencil_webview::WebProxy;
use stencil_webview::{WebEvent, WebProfile};

use super::{
	Pane, Session,
	file::Where,
	hosts::{self, HostId, LOCAL},
};
use crate::{
	daemon::client::Client,
	layout::{Corner, Dir},
};

/// A browser block's tabs and optional App Mode origin lock.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowserBlock {
	/// The block's pages as tabs.
	pub tabs:       Tabs,
	/// Canonical strict origin while App Mode is active (`None`: full browser
	/// chrome).
	pub app_origin: Option<String>,
}

impl BrowserBlock {
	/// A browser block in normal mode showing `tabs`.
	pub const fn new(tabs: Tabs) -> Self {
		Self { tabs, app_origin: None }
	}

	/// A browser block showing `tabs` with an optional locked App Mode origin.
	pub const fn with_app_origin(tabs: Tabs, app_origin: Option<String>) -> Self {
		Self { tabs, app_origin }
	}

	/// Exits App Mode if the shown tab's URL no longer strictly matches the
	/// locked origin. Returns whether App Mode exited.
	pub(super) fn enforce_origin(&mut self) -> bool {
		let Some(locked) = self.app_origin.as_deref() else {
			return false;
		};
		if app_origin(&self.tabs.shown().url).as_deref() == Some(locked) {
			return false;
		}
		self.app_origin = None;
		true
	}
}

/// Whether this build's windows run browser ops.
///
/// macOS, Linux and Windows windows do (`crate::view::automation` drives
/// pages); other builds answer every op `unsupported`. Every desktop window
/// tells this machine's daemon it takes ops as it attaches
/// ([`offer_browsers`]), so scripts get that answer rather than
/// `no_window`.
pub const DRIVES_PAGES: bool = cfg!(any(target_os = "macos", target_os = "linux", windows));

/// Where [`Session::open_browser_by`] puts a browser block by another block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dock {
	/// A split on this side of the block, half and half.
	Side(Dir),
	/// The block's slot, the block parked (its program running) until the
	/// browser closes and gives the slot back ([`Where::Over`]).
	Over,
}

/// Where a browser op's answer goes: the daemon connection it came over
/// ([`Session::answer_browser`]).
#[derive(Clone, Debug)]
pub struct Caller {
	/// The host whose daemon relayed it.
	host:   HostId,
	/// The daemon's call id.
	call:   u64,
	/// The connection's id at the daemon when the op came.
	conn:   u64,
	/// The connection.
	client: Client,
}

impl Caller {
	/// The host whose daemon relayed the op.
	pub const fn host(&self) -> HostId {
		self.host
	}
}

/// A browser automation op a host's daemon relayed to this window
/// ([`crate::daemon::client::Update::BrowserCall`]); the view runs it
/// (`crate::view::automation`) and answers through
/// [`Session::answer_browser`].
#[derive(Clone, Debug)]
pub struct BrowserCall {
	/// Where its answer goes.
	pub caller: Caller,
	/// The op (JSON).
	pub json:   String,
}

/// Tells host `host`'s daemon (at protocol level `level`), as it
/// attaches through `client`, that this window runs its scripts'
/// browser ops ([`Client::offer_browsers`]).
///
/// This machine's: every desktop window does, those that drive no pages
/// answering `unsupported` rather than leave the daemon with no window
/// to answer at all (`no_window`). Another host's, from
/// [`wire::REMOTE_BROWSERS_LEVEL`] on: a window that drives pages, while
/// that host's service forwards its pages for this login (its access
/// policy's `forward`), so what its scripts load comes through the host
/// and reaches what the host reaches, not this machine's network
/// ([`Session::pages_through`] decides again for each op). Its daemon
/// relays them here only while no window of its own runs them.
///
/// [`wire::REMOTE_BROWSERS_LEVEL`]: crate::daemon::wire::REMOTE_BROWSERS_LEVEL
pub(super) fn offer_browsers(host: HostId, client: &Client, level: u32) {
	let offers = if host == LOCAL {
		cfg!(desktop)
	} else {
		DRIVES_PAGES
			&& level >= crate::daemon::wire::REMOTE_BROWSERS_LEVEL
			&& client.service().is_some_and(|service| service.forward)
	};
	if offers {
		client.offer_browsers();
	}
}

impl Session {
	/// Whether host `host`'s browser blocks load their pages through it
	/// ([`Session::page_route`]): the condition for its scripts to drive
	/// them from this window (`crate::view::automation`). Never this
	/// machine's, whose scripts need none.
	#[cfg_attr(wasm, expect(clippy::missing_const_for_fn, reason = "native asks the host's link"))]
	pub fn pages_through(&self, host: HostId) -> bool {
		#[cfg(native)]
		{
			host != LOCAL
				&& self
					.host(host)
					.and_then(|h| h.link.client.as_ref())
					.is_some_and(|client| client.page_proxy(self.settings.remote_localhost).is_some())
		}
		#[cfg(not(native))]
		{
			let _ = host;
			false
		}
	}

	/// Queues browser op `json`, call `call` of host `host`'s daemon over
	/// `client` (its id there `conn`), for the view.
	pub(super) fn queue_browser_call(
		&mut self,
		host: HostId,
		client: &Client,
		(call, conn): (u64, u64),
		json: String,
	) {
		let caller = Caller { host, call, conn, client: client.clone() };
		self.out.browser_calls.push(BrowserCall { caller, json });
	}

	/// Answers the browser op `to` describes with `json`, over the
	/// connection it came over while that is still the host's: a daemon
	/// that went away failed its ops already, and a new connection's daemon
	/// numbers its calls afresh.
	pub fn answer_browser(&self, to: &Caller, json: String) {
		let current = self
			.host(to.host)
			.and_then(|h| h.link.client.as_ref())
			.is_some_and(|client| client.same(&to.client) && client.conn_id() == to.conn);
		if current {
			to.client.answer_browser(to.call, json);
		}
	}

	/// Opens a browser block on `url` (blank while empty) where `how` places
	/// a new block, on the focused pane's host (its pages load from there,
	/// [`Session::page_route`]), in its directory and the website data store
	/// new blocks start in there ([`Session::new_page_profile`]); it takes
	/// focus. Returns its id.
	pub fn new_browser(&mut self, url: &str, how: Where) -> u64 {
		let cwd = self.start_dir();
		let host = self
			.focus_id()
			.map_or_else(|| self.current_host(), super::hosts::host_of);
		let profile = self.new_page_profile(&cwd, host);
		self.open_browser(Page { profile, ..Page::new(url.to_owned()) }, how, host)
	}

	/// Opens a browser block on `url` beside block `beside` (beside its
	/// owner when it floats), on its host and keeping its page in
	/// `profile`'s store: a page's new window, which stays in its opener's
	/// store and loads from where it does. It takes focus. Returns its id.
	pub fn new_browser_beside(&mut self, beside: u64, url: &str, profile: WebProfile) -> u64 {
		let host = super::hosts::host_of(beside);
		let beside = self.pip(beside).map_or(beside, |p| p.owner);
		self.focus(beside);
		self.open_browser(Page { profile, ..Page::new(url.to_owned()) }, Where::Beside, host)
	}

	/// Opens a browser block showing `page` docked by block `by` (its owner
	/// when `by` floats) as `dock` says, in that block's directory; it takes
	/// focus. Its id, or `None` when `by` is in no tab.
	pub fn open_browser_by(&mut self, by: u64, page: Page, dock: Dock) -> Option<u64> {
		let by = self.pip(by).map_or(by, |p| p.owner);
		self.tab_of(by)?;
		let cwd = self
			.pane(by)
			.map_or_else(|| self.start_dir(), |p| p.dir.path.clone());
		let focus = self.focus_id();
		let id = self.id_on(super::hosts::host_of(by));
		self.push_pane(Pane::browser(id, cwd, Tabs::new(page)));
		let how = match dock {
			Dock::Side(dir) => Where::Split(by, dir),
			Dock::Over => Where::Over(by),
		};
		self.put(focus, id, how);
		Some(id)
	}

	/// Opens a browser block on host `host` showing `page` where `how`
	/// places a new block, in the focused pane's directory; it takes focus.
	/// Returns its id.
	fn open_browser(&mut self, page: Page, how: Where, host: HostId) -> u64 {
		tracing::debug!(kind = "browser", "browser block requested");
		let cwd = self.start_dir();
		let focus = self.focus_id();
		let id = self.id_on(host);
		self.push_pane(Pane::browser(id, cwd, Tabs::new(page)));
		self.put(focus, id, how);
		id
	}

	/// The browser block in a tab showing `url`, if any.
	pub fn browser_showing(&self, url: &str) -> Option<u64> {
		self.tabs.iter().flat_map(super::Tab::blocks).find(|&id| {
			self
				.pane(id)
				.and_then(Pane::page)
				.is_some_and(|page| page.url == url)
		})
	}

	/// Opens a browser block on `url` (blank while empty) floating over the
	/// focused pane (a focused `PiP`'s owner) in the bottom-right corner, or
	/// hanging off the focused sheet of a Workplane ([`Tab::float_owner`]),
	/// in its directory and the website data store new blocks start in
	/// there; it takes focus. Its id, or `None` without a tab or over a
	/// block that has its tab to itself.
	pub fn new_browser_pip(&mut self, url: &str) -> Option<u64> {
		let owner = self.tab()?.float_owner();
		let cwd = self
			.pane(owner)
			.map_or_else(|| self.start_dir(), |p| p.dir.path.clone());
		let host = super::hosts::host_of(owner);
		let page = Page { profile: self.new_page_profile(&cwd, host), ..Page::new(url.to_owned()) };
		let id = self.id_on(host);
		let id = self.new_pip(Pane::browser(id, cwd, Tabs::new(page)), owner, None)?;
		self.created(id);
		self.focus(id);
		Some(id)
	}

	/// Opens a browser block showing `page` floating over block `over` (a
	/// `PiP`'s owner when `over` floats) in `corner`, laying the page out at
	/// `natural` CSS px, in the owner's directory; the focus stays where it
	/// is. Its id, or `None` when `over` is in no tab.
	pub fn open_browser_pip(
		&mut self,
		over: u64,
		page: Page,
		corner: Corner,
		natural: Size,
	) -> Option<u64> {
		let owner = self.pip(over).map_or(over, |p| p.owner);
		let cwd = self
			.pane(owner)
			.map_or_else(|| self.start_dir(), |p| p.dir.path.clone());
		let id = self.id_on(super::hosts::host_of(owner));
		let id = self.new_pip(Pane::browser(id, cwd, Tabs::new(page)), owner, Some(corner))?;
		self.created(id);
		self.set_pip_natural(id, natural);
		Some(id)
	}

	/// Where browser block `id`'s page loads from when not this machine: the
	/// name of the remote host the block belongs to (a link followed from a
	/// pane there opens one there, as does every block of a session there)
	/// and the proxy carrying its pages through that host
	/// ([`Client::page_proxy`], the host's address naming the stores its
	/// pages keep their data in). `None`, loaded from this machine: a block
	/// of this machine's, a host not attached, or one whose service
	/// forwards nothing (its access policy, or a Tern before forwarding).
	#[cfg(native)]
	pub fn page_route(&self, id: u64) -> Option<(String, WebProxy)> {
		let host = super::hosts::host_of(id);
		if super::hosts::on_this_machine(host) {
			return None;
		}
		let host = self.host(host)?;
		let proxy = host
			.link
			.client
			.as_ref()?
			.page_proxy(self.settings.remote_localhost)?;
		let realm = host.address().to_owned();
		let proxy = WebProxy { realm, port: proxy.port, user: proxy.user, password: proxy.password };
		Some((host.name.clone(), proxy))
	}

	/// Whether browser block `id` is eligible to enter or leave App Mode
	/// (local, non-`PiP` browser block with a strict origin or already active).
	pub fn can_app_mode(&self, id: u64) -> bool {
		if self.is_pip(id) || !hosts::on_this_machine(hosts::host_of(id)) {
			return false;
		}
		self
			.pane(id)
			.and_then(Pane::browser_block)
			.is_some_and(|block| {
				block.app_origin.is_some() || app_origin(&block.tabs.shown().url).is_some()
			})
	}

	/// Whether browser block `id` is currently in App Mode (always false on
	/// `PiP` and remote-host blocks).
	pub fn is_app_mode(&self, id: u64) -> bool {
		if self.is_pip(id) || !hosts::on_this_machine(hosts::host_of(id)) {
			return false;
		}
		self
			.pane(id)
			.and_then(Pane::browser_block)
			.is_some_and(|block| block.app_origin.is_some())
	}

	/// Enables or disables App Mode on browser block `id`.
	///
	/// Fails closed (returns `false`) on non-browser blocks, `PiP` blocks,
	/// remote-host blocks, or pages without a strict origin. Returns whether
	/// the mode changed.
	pub fn set_app_mode(&mut self, id: u64, on: bool) -> bool {
		if !on {
			let changed = self
				.pane_mut(id)
				.and_then(Pane::browser_block_mut)
				.is_some_and(|block| block.app_origin.take().is_some());
			if changed {
				self.touch();
			}
			return changed;
		}
		if self.is_pip(id) || !hosts::on_this_machine(hosts::host_of(id)) {
			return false;
		}
		let Some(block) = self.pane_mut(id).and_then(Pane::browser_block_mut) else {
			return false;
		};
		let Some(origin) = app_origin(&block.tabs.shown().url) else {
			return false;
		};
		if block.app_origin.as_deref() == Some(origin.as_str()) {
			return false;
		}
		block.app_origin = Some(origin);
		self.touch();
		true
	}

	/// Points browser block `id`'s shown tab at `url`: every window's web
	/// view of it loads it. Exits App Mode if `url` leaves the locked origin.
	pub fn navigate(&mut self, id: u64, url: &str) {
		let Some(block) = self.pane_mut(id).and_then(Pane::browser_block_mut) else {
			return;
		};
		block.tabs.shown_mut().navigate(url);
		block.enforce_origin();
		self.touch();
	}

	/// Sets the page zoom of browser block `id`'s shown tab (on top of the
	/// font size's, which the view multiplies in); whether it changed.
	pub fn set_page_zoom(&mut self, id: u64, zoom: f32) -> bool {
		let Some(page) = self.pane_mut(id).and_then(Pane::page_mut) else {
			return false;
		};
		if page.zoom == zoom {
			return false;
		}
		page.zoom = zoom;
		self.touch();
		true
	}

	/// Applies what the web view of browser block `id`'s tab `tab` reported;
	/// whether anything shown changed. Exits App Mode immediately when the
	/// shown tab lands on a different origin.
	pub fn web_event(&mut self, id: u64, tab: u64, event: &WebEvent) -> bool {
		let Some(block) = self.pane_mut(id).and_then(Pane::browser_block_mut) else {
			return false;
		};
		let changed = block
			.tabs
			.get_mut(tab)
			.is_some_and(|page| page.apply(event))
			| (tab == block.tabs.shown_key() && block.enforce_origin());
		if changed {
			self.touch();
		}
		changed
	}

	/// Moves a tab to another block, returning its new key and whether
	/// its live page can follow it there.
	pub fn transfer_tab(&mut self, from: u64, key: u64, to: u64, at: usize) -> Option<(u64, bool)> {
		let index = |id| self.panes.iter().position(|pane| pane.id == id);
		let indices = [index(from)?, index(to)?];
		let [src, dst] = self.panes.get_disjoint_mut(indices).ok()?;
		let same_host = super::hosts::host_of(from) == super::hosts::host_of(to);
		let moved = src
			.tabs_mut()?
			.transfer(key, dst.tabs_mut()?, at, same_host)?;
		if let Some(block) = src.browser_block_mut() {
			block.enforce_origin();
		}
		if let Some(block) = dst.browser_block_mut() {
			block.enforce_origin();
		}
		self.touch();
		Some(moved)
	}

	/// Applies what the user did to browser block `id`'s tabs (every window
	/// follows); whether they changed.
	pub fn edit_tabs(&mut self, id: u64, edit: TabEdit) -> bool {
		let Some(block) = self.pane_mut(id).and_then(Pane::browser_block_mut) else {
			return false;
		};
		let changed = block.tabs.edit(edit) | block.enforce_origin();
		if changed {
			self.touch();
		}
		changed
	}

	/// Opens a tab on `url` in browser block `id`, right after its tab
	/// `after`, keeping its data in the block's store, and shows it: a page's
	/// new window in a block with tabs. Whether the block is there.
	pub fn open_web_tab(&mut self, id: u64, url: &str, after: u64) -> bool {
		let Some(block) = self.pane_mut(id).and_then(Pane::browser_block_mut) else {
			return false;
		};
		let profile = block.tabs.shown().profile.clone();
		block
			.tabs
			.open(Page { profile, ..Page::new(url.to_owned()) }, Some(after));
		block.enforce_origin();
		self.touch();
		true
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn browser_blocks_open_beside_the_focused_pane_and_never_start_a_program() {
		let mut s = Session::new(crate::settings::Settings::default(), std::env::temp_dir(), true);
		let shell = s.focus_id().expect("the first tab has a pane");
		let web = s.new_browser("https://example.com", Where::Beside);
		let tab = s.tab().expect("a tab is active");
		assert_eq!(tab.root.leaves(), [shell, web]);
		assert_eq!(tab.focus, web);
		let pane = s.pane(web).expect("the block exists");
		assert!(pane.term.is_none() && pane.alive());
		assert_eq!(pane.label(), "example.com");
		s.restart(web);
		assert!(s.pane(web).is_some_and(|p| p.term.is_none()));
	}

	#[test]
	fn a_page_docked_by_a_block_splits_it_or_covers_it_until_it_closes() {
		let mut s = Session::new(crate::settings::Settings::default(), std::env::temp_dir(), true);
		let shell = s.focus_id().expect("the first tab has a pane");
		let other = s.new_browser("", Where::Beside);
		let page = || Page::new(String::from("https://example.com"));
		let leaves = |s: &Session| s.tab().expect("a tab is active").root.leaves();

		// By the block named, not the focused one, and focused.
		let below = s
			.open_browser_by(shell, page(), Dock::Side(Dir::Down))
			.expect("the shell is in a tab");
		assert_eq!(leaves(&s), [shell, below, other]);
		assert_eq!(s.focus_id(), Some(below));

		// Over: the page takes the shell's slot, the shell parked until the
		// page closes and gives it back.
		let over = s
			.open_browser_by(shell, page(), Dock::Over)
			.expect("the shell is in a tab");
		assert_eq!(leaves(&s), [over, below, other]);
		assert!(s.parked(shell));
		assert_eq!(s.focus_id(), Some(over));
		s.close_pane(over);
		assert_eq!(leaves(&s), [shell, below, other]);
		assert!(!s.parked(shell));
		assert_eq!(s.focus_id(), Some(shell));

		assert_eq!(s.open_browser_by(999_999, page(), Dock::Over), None, "no such block");
	}

	#[test]
	fn blocks_opened_from_the_new_tab_strip_get_a_tab_of_their_own() {
		let mut s = Session::new(crate::settings::Settings::default(), std::env::temp_dir(), true);
		let shell = s.focus_id().expect("the first tab has a pane");
		let tabs = s.tabs.len();
		s.nav.landing = crate::session::Landing::Tab;
		let web = s.new_browser("", Where::Beside);
		s.nav.landing = crate::session::Landing::Beside;
		assert_eq!(s.tabs.len(), tabs + 1);
		assert_eq!(s.tab().expect("a tab is active").root.leaves(), [web]);
		assert!(s.tabs.iter().any(|t| t.root.leaves() == [shell]), "the shell stays unsplit");
	}

	#[test]
	fn every_new_browser_block_tells_plugins_it_was_created() {
		let mut s = Session::new(crate::settings::Settings::default(), std::env::temp_dir(), true);
		let shell = s.focus_id().expect("the first tab has a pane");
		let created = |s: &Session| -> Vec<u64> {
			s.plugin
				.events
				.iter()
				.filter_map(|event| match event {
					crate::plugins::Event::PaneCreated { pane } => Some(*pane),
					_ => None,
				})
				.collect()
		};
		let before = created(&s).len();
		let beside = s.new_browser("https://example.com", Where::Beside);
		let pip = s.new_browser_pip("").expect("a tab is active");
		let page = Page::new(String::from("about:blank"));
		let driven = s
			.open_browser_pip(shell, page, Corner::TopLeft, Size::new(800.0, 600.0))
			.expect("the shell is in a tab");
		assert_eq!(created(&s)[before..], [beside, pip, driven]);
	}

	#[test]
	fn a_page_opened_hidden_goes_to_the_deck_and_leaves_the_tab_and_focus_alone() {
		let mut s = Session::new(crate::settings::Settings::default(), std::env::temp_dir(), true);
		let shell = s.focus_id().expect("the first tab has a pane");
		let tabs = s.tabs.len();
		// What `open` with `show: false` does before the block first mounts.
		let page = Page::new(String::from("https://example.com"));
		let hidden = s
			.open_browser_pip(shell, page, Corner::BottomRight, Size::new(1280.0, 800.0))
			.expect("the shell is in a tab");
		assert!(s.park_pane(hidden));
		let tab = s.tab().expect("a tab is active");
		assert_eq!(s.tabs.len(), tabs);
		assert_eq!(tab.root.leaves(), [shell]);
		assert!(tab.pips.is_empty(), "nothing floats over the shell");
		assert_eq!(s.focus_id(), Some(shell));
		assert!(s.parked(hidden));
		assert!(s.pane(hidden).and_then(Pane::page).is_some(), "the page lives on");
	}
}
