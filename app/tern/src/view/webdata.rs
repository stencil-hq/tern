//! Browser blocks' website data profiles in the window: the profile chip in
//! each block's address bar and its menu, and the profiles the user makes.
//!
//! The chip names the block's store ([`chip_label`]: "Shared", its
//! repository's folder, its session's name, a profile's name, "Private",
//! or a script's store's raw name); a press opens the menu at it
//! ([`menu`]): Shared · the repository (when the block is in one) · the
//! block's session · each profile the user made · Agents (the store agents'
//! pages keep their data in, when that is their own) · Private, the block's one
//! checked; New profile… asks for a name ([`super::menus::new_profile`]),
//! adds it and moves the block there; Clear website data… (not for
//! Private) asks first ([`super::ask::clear_web_data`]), then erases the
//! store, and every page keeping its data there reloads. Picking another
//! store moves the block's page there in every window: the page loads
//! again in it. Settings › General › Browser picks the store new blocks
//! and agents' pages start in, imports Chrome's cookies into a store (macOS
//! and Linux: [`import_chrome`] reads Chrome's active profile on a worker
//! and sets its cookies on a hidden page in that store), and deletes
//! profiles ([`delete_profile`]).
//!
//! Only macOS and Linux keep pages in stores of their choosing
//! ([`STORES`]); elsewhere the chip stays hidden.

use stencil_i18n::tr;
use stencil_kit::MenuItem;
use stencil_ui::NodeId;
use stencil_webview::{WebDocument as _, WebProfile};
use tern_icons::Icon;

use super::{Tern, ask, menus};
use crate::{
	session::{
		Session,
		hosts::host_of,
		webdata::{AGENT, Store, profile_name},
	},
	settings::BrowserData,
};

/// Whether this build's browser blocks keep their pages in website data
/// stores of their choosing (the chip, its menu, Settings › General ›
/// Browser).
pub const STORES: bool = cfg!(any(target_os = "macos", target_os = "linux"));

/// What browser block `id`'s profile chip says; `None` hides it (a build
/// without stores, the peek's page, no browser block).
pub fn chip_label(session: &Session, id: u64) -> Option<String> {
	if !STORES || id == super::quicklook::BLOCK {
		return None;
	}
	session
		.page_store(id)
		.map(|store| session.store_label(&store))
}

/// The stores browser block `id`'s menu offers, in order: Shared, its
/// repository (on this machine only when its directory is in one), its
/// session, the profiles the user made, the agents' own (while agents'
/// pages start there and no profile of the user's is so named), the store
/// it keeps a script's name in, Private.
fn choices(session: &Session, id: u64, current: &Store) -> Vec<Store> {
	let mut stores = vec![Store::Shared];
	if let Some(pane) = session.pane(id) {
		let folder = session.folder_store(&pane.dir.path, host_of(id));
		let in_repo = match &folder {
			Store::Repository { host: None, root } => root.join(".git").exists(),
			_ => true,
		};
		if in_repo {
			stores.push(folder);
		}
	}
	let space = session
		.pane_space(id)
		.and_then(|s| session.space_of(s))
		.unwrap_or_else(|| session.current_space());
	stores.push(Store::Session(space.key.clone()));
	stores.extend(
		session
			.settings
			.browser_profiles
			.iter()
			.cloned()
			.map(Store::Named),
	);
	let settings = &session.settings;
	if settings.browser_agent_data.is_none() && !settings.browser_profiles.iter().any(|n| n == AGENT)
	{
		stores.push(Store::Agent);
	}
	if !stores.contains(current) && *current != Store::Private {
		stores.push(current.clone());
	}
	stores.push(Store::Private);
	stores
}

/// The icon of `store`'s row in the menu.
const fn icon(store: &Store) -> Icon {
	match store {
		Store::Shared => Icon::Globe,
		Store::Repository { .. } => Icon::Folder,
		Store::Session(_) => Icon::Layers,
		Store::Named(_) | Store::Other(_) => Icon::User,
		Store::Agent => Icon::Sparkle,
		Store::Private => Icon::EyeOff,
	}
}

/// What `store`'s row says beside its name, if anything.
const fn kind(store: &Store) -> &'static str {
	match store {
		Store::Repository { .. } => "Repository",
		Store::Session(_) => "Session",
		Store::Other(_) => "Script",
		Store::Shared | Store::Named(_) | Store::Agent | Store::Private => "",
	}
}

/// Opens browser block `id`'s profile menu under its chip `chip`.
pub fn menu(app: &mut Tern, id: u64, chip: NodeId) {
	if !STORES {
		return;
	}
	let Some(current) = app.session.page_store(id) else {
		return;
	};
	let mut items: Vec<MenuItem> = Vec::new();
	for store in choices(&app.session, id, &current) {
		if store == Store::Private {
			items.push(MenuItem::separator());
		}
		let mut item = MenuItem::new(app.session.store_label(&store))
			.lead(icon(&store))
			.radio(store == current);
		let sub = kind(&store);
		if !sub.is_empty() {
			item = item.sub(sub);
		}
		let profile = store.profile();
		items.push(item.on_click(move |doc| {
			let profile = profile.clone();
			super::defer(doc, move |app| switch(app, id, profile));
		}));
	}
	items.push(MenuItem::separator());
	items.push(
		MenuItem::new(tr!("stage.webdata.new_profile"))
			.lead(Icon::Plus)
			.on_click(move |doc| super::defer(doc, move |app| menus::new_profile(app, id, chip))),
	);
	if current != Store::Private {
		let (profile, label) = (current.profile(), app.session.store_label(&current));
		items.push(
			MenuItem::new(tr!("stage.webdata.clear_website_data"))
				.lead(Icon::Trash)
				.danger()
				.on_click(move |doc| {
					let (profile, label) = (profile.clone(), label.clone());
					super::defer(doc, move |app| ask::clear_web_data(app, profile, &label));
				}),
		);
	}
	menus::toggle_below(app, chip, items);
}

/// A Chrome cookie import in flight: the browser its cookies came from, how
/// many the import asked to set, how many answers are still due, and how many
/// WebKit refused.
#[derive(Debug)]
pub(super) struct CookieImport {
	/// The browser the cookies came from ("Google Chrome" or "Chromium").
	pub browser:   String,
	/// The website data store the cookies belong in.
	pub profile:   WebProfile,
	/// Cookies left to set (excluding Chrome's skipped ones).
	pub total:     usize,
	/// Cookies Chrome held that the import skipped.
	pub skipped:   usize,
	/// `SetCookie` answers still waited for.
	pub remaining: usize,
	/// `SetCookie` calls WebKit refused.
	pub failed:    usize,
}

/// The hidden pages a Chrome cookie import still waits to open, by element.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Default)]
struct ImportState {
	/// Pending imports, by their hidden page element.
	pending: stencil_hash::HashMap<NodeId, PendingImport>,
}

/// A Chrome cookie import waiting for its hidden page's view to open.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct PendingImport {
	/// The browser the cookies came from ("Google Chrome" or "Chromium").
	browser: String,
	/// The website data store the cookies belong in.
	profile: WebProfile,
	/// Cookies to set in the store.
	cookies: Vec<stencil_webview::call::WebCookie>,
	/// Cookies Chrome held that the import skipped.
	skipped: usize,
}

/// Reads Chrome's cookies on a worker thread and sets them in the website
/// data store `profile` names (Settings › General › Browser).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn import_chrome(app: &mut Tern, profile: WebProfile) {
	use stencil_thread::{Builder, Qos};

	let (tx, rx) = flume::bounded(1);
	let wake = app.worker_wake(app.stage.root(), move |app| {
		while let Ok(result) = rx.try_recv() {
			chrome_cookies_read(app, &profile, result);
		}
	});
	let spawned = Builder::new("tern-chrome-cookies", Qos::Utility).spawn(move || {
		let _span = tracing::debug_span!("chrome_cookies_import").entered();
		if tx.send(crate::chrome_cookies::import()).is_ok() {
			wake.wake();
		}
	});
	if let Err(error) = spawned {
		tracing::warn!(%error, "cannot start the Chrome cookie worker");
		show_toast(
			app,
			stencil_kit::ToastLevel::Error,
			&tr!("stage.webdata.import_failed"),
			&error.to_string(),
		);
	}
}

/// The worker's [`crate::chrome_cookies::import`] result for store `profile`:
/// reports an error or opens a hidden page in that store to set its cookies.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn chrome_cookies_read(
	app: &mut Tern,
	profile: &WebProfile,
	result: Result<crate::chrome_cookies::Imported, crate::chrome_cookies::Error>,
) {
	use crate::chrome_cookies::{Error, Imported};
	let imported = match result {
		Ok(imported) => imported,
		Err(Error::NoChrome) => {
			show_toast(
				app,
				stencil_kit::ToastLevel::Error,
				&tr!("stage.webdata.import_no_chrome"),
				"",
			);
			return;
		},
		Err(Error::NoKey) => {
			show_toast(app, stencil_kit::ToastLevel::Error, &tr!("stage.webdata.import_no_key"), "");
			return;
		},
		Err(Error::Failed(detail)) => {
			show_toast(
				app,
				stencil_kit::ToastLevel::Error,
				&tr!("stage.webdata.import_failed"),
				&detail,
			);
			return;
		},
	};
	let Imported { browser, cookies, skipped } = imported;
	if cookies.is_empty() {
		let sub = if skipped > 0 {
			tr!("stage.webdata.import_skipped", count = skipped)
		} else {
			String::new()
		};
		show_toast(app, stencil_kit::ToastLevel::Info, &tr!("stage.webdata.import_no_cookies"), &sub);
		return;
	}
	let node = app.ui.create(stencil_ui::Tag::Div);
	app.ui.set_style(node, "display:none");
	app.ui.append(app.stage.root(), node);
	app.ui.set_web_profile(node, profile);
	app.ui.embed_web(node, "about:blank");
	app.ui
		.set_web_offstage(node, Some(stencil_ui::gfx::Size::new(1.0, 1.0)));
	app.ui
		.ext::<ImportState>()
		.pending
		.insert(node, PendingImport {
			browser: browser.to_owned(),
			profile: profile.clone(),
			cookies,
			skipped,
		});
	app.render();
}

/// Hidden import page `node`'s view opened: queues its store's cookies on it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn import_opened(app: &mut Tern, node: NodeId) {
	let Some(PendingImport { browser, profile, cookies, skipped }) =
		app.ui.ext::<ImportState>().pending.remove(&node)
	else {
		return;
	};
	let total = cookies.len();
	let batch = std::rc::Rc::new(std::cell::RefCell::new(CookieImport {
		browser,
		profile,
		total,
		skipped,
		remaining: total,
		failed: 0,
	}));
	for cookie in cookies {
		super::automation::import_cookie(app, node, cookie, std::rc::Rc::clone(&batch));
	}
	app.render();
}

/// A cookie import on hidden page `node` set its last cookie: removes the
/// page and reports what was set, what Chrome skipped or WebKit refused.
pub(super) fn import_answered(app: &mut Tern, node: NodeId, import: &CookieImport) {
	let set = import.total.saturating_sub(import.failed);
	let level = if import.failed == 0 {
		stencil_kit::ToastLevel::Success
	} else {
		stencil_kit::ToastLevel::Warning
	};
	let text = tr!("stage.webdata.imported_cookies", count = set, browser = &import.browser);
	let sub = if import.failed > 0 {
		tr!("stage.webdata.import_failed_count", count = import.failed)
	} else if import.skipped > 0 {
		tr!("stage.webdata.import_skipped", count = import.skipped)
	} else {
		String::new()
	};
	app.ui.remove(node);
	let blocks: Vec<u64> = if set > 0 {
		app.stage
			.registered_entries::<stencil_kit::browser::Browser>()
			.map(|(block, _)| block)
			.collect()
	} else {
		Vec::new()
	};
	for block in blocks {
		let same = app
			.session
			.pane(block)
			.and_then(|pane| pane.page())
			.is_some_and(|page| page.profile == import.profile);
		if !same {
			continue;
		}
		let page = app
			.stage
			.registered::<stencil_kit::browser::Browser>(block)
			.and_then(|web| web.page(&app.ui));
		if let Some(page) = page {
			app.ui.web_nav(page, stencil_webview::WebNav::Reload);
		}
	}
	show_toast(app, level, &text, &sub);
	app.render();
}

/// Shows a toast in the window.
fn show_toast(app: &mut Tern, level: stencil_kit::ToastLevel, text: &str, sub: &str) {
	stencil_kit::toast_level(&mut app.ui, level, text, sub);
}

/// Moves browser block `id`'s page to `profile`'s store: every window's
/// web view of it is made again there, loading its address afresh.
pub fn switch(app: &mut Tern, id: u64, profile: WebProfile) {
	if app.session.set_page_profile(id, profile) {
		tracing::debug!(id, "browser block moved to another website data store");
		app.render();
	}
}

/// Makes the profile the user named `input` (or picks it, when it exists)
/// and moves browser block `id` there; a blank name does nothing, one
/// holding `:` says it cannot be a name in a toast.
pub fn new_profile(app: &mut Tern, id: u64, input: &str) {
	if input.trim().is_empty() {
		return;
	}
	let Some(name) = profile_name(input) else {
		stencil_kit::toast_level(
			&mut app.ui,
			stencil_kit::ToastLevel::Error,
			&tr!("stage.webdata.not_a_profile_name"),
			&tr!("stage.webdata.profile_names_can_t_hold"),
		);
		return;
	};
	let profiles = &mut app.session.settings.browser_profiles;
	if !profiles.contains(&name) {
		profiles.push(name.clone());
		save(app);
	}
	switch(app, id, WebProfile::Named(name));
}

/// Deletes the profile the user made named `name`: its website data is
/// erased and it leaves the list; blocks still keeping their pages there
/// keep the name. New blocks that started there start in the shared store
/// again, agents' pages in their own.
pub fn delete_profile(app: &mut Tern, name: &str) {
	app.ui.clear_web_data(&WebProfile::Named(name.to_owned()));
	let settings = &mut app.session.settings;
	settings.browser_profiles.retain(|n| n != name);
	let deleted = |data: &BrowserData| matches!(data, BrowserData::Profile(n) if n == name);
	if deleted(&settings.browser_data) {
		settings.browser_data = BrowserData::Shared;
	}
	if settings.browser_agent_data.as_ref().is_some_and(deleted) {
		settings.browser_agent_data = None;
	}
	save(app);
}

/// Saves the settings and rebuilds Settings' page, which lists the
/// profiles.
fn save(app: &mut Tern) {
	app.session.save_settings();
	super::prefs::refresh(app);
	app.render();
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{session::file::Where, settings::Settings};

	fn app() -> Tern {
		let settings = Settings { shell: String::from("/bin/sh"), ..Default::default() };
		Tern::new(Session::new(settings, std::env::temp_dir(), true))
	}

	#[test]
	fn a_page_opening_a_window_opens_it_in_its_own_store() {
		let mut app = app();
		let opener = app.session.new_browser("https://example.com/", Where::Tab);
		for profile in [WebProfile::Private, WebProfile::Named(String::from("Work"))] {
			switch(&mut app, opener, profile.clone());
			crate::view::browser::new_window(&mut app, opener, 0, "https://example.com/popup");
			let popup = app.session.focus_id().expect("the popup takes focus");
			assert_ne!(popup, opener);
			let page = app
				.session
				.pane(popup)
				.and_then(|p| p.page())
				.expect("a browser block");
			assert_eq!(page.url, "https://example.com/popup");
			assert_eq!(page.profile, profile);
		}
	}

	#[test]
	fn new_blocks_start_where_the_setting_says_and_the_chip_names_it() {
		let mut app = app();
		let shared = app.session.new_browser("", Where::Tab);
		assert_eq!(
			app.session
				.pane(shared)
				.and_then(|p| p.page())
				.map(|p| &p.profile),
			Some(&WebProfile::Default)
		);
		app.session.settings.browser_data = crate::settings::BrowserData::Session;
		let mine = app.session.new_browser("", Where::Tab);
		let key = app.session.current_space().key.clone();
		assert_eq!(app.session.page_store(mine), Some(Store::Session(key)));
		if STORES {
			let name = app.session.current_space().name.clone();
			assert_eq!(chip_label(&app.session, mine), Some(name));
			assert_eq!(chip_label(&app.session, shared).as_deref(), Some("Shared"));
		}
		new_profile(&mut app, mine, "  Work ");
		assert_eq!(app.session.settings.browser_profiles, ["Work"]);
		assert_eq!(app.session.page_store(mine), Some(Store::Named(String::from("Work"))));
		new_profile(&mut app, mine, "a:b");
		assert_eq!(app.session.settings.browser_profiles, ["Work"], "a bad name adds none");
		app.session.settings.browser_data = BrowserData::Profile(String::from("Work"));
		let work = app.session.new_browser("", Where::Tab);
		assert_eq!(app.session.page_store(work), Some(Store::Named(String::from("Work"))));
		app.session.settings.browser_agent_data = Some(BrowserData::Profile(String::from("Work")));
		assert_eq!(app.session.agent_page_profile(work), WebProfile::Named("Work".into()));
		// Deleting the profile sends new blocks back to the shared store and
		// agents' pages to their own.
		delete_profile(&mut app, "Work");
		assert_eq!(app.session.settings.browser_data, BrowserData::Shared);
		assert_eq!(app.session.settings.browser_agent_data, None);
		assert_eq!(app.session.agent_page_profile(work), WebProfile::Named(AGENT.into()));
	}

	#[test]
	fn the_agents_store_is_offered_while_agents_pages_start_there() {
		let mut app = app();
		let id = app.session.new_browser("", Where::Tab);
		let offered = |app: &Tern| choices(&app.session, id, &Store::Shared).contains(&Store::Agent);
		assert!(offered(&app));
		app.session.settings.browser_agent_data = Some(BrowserData::Shared);
		assert!(!offered(&app), "agents' pages keep their data elsewhere");
		app.session.settings.browser_agent_data = None;
		app.session
			.settings
			.browser_profiles
			.push(String::from(AGENT));
		assert!(!offered(&app), "the user's own profile named so stands for it");
	}
}
