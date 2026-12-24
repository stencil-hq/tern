//! `tern open` from the programs this window runs itself (a headless session, a
//! window without its daemon), and from its daemons' panes, relayed by the
//! daemon; see [`crate::daemon::open`].
//!
//! The window opens the files as its own open would, plugins' routes first
//! ([`file::open_from`]) and, for
//! `--wait`, answers again once every block closed, telling the command about
//! unsaved changes on the way (so a window closing mid-wait still says whether
//! they were discarded).
//!
//! `tern download` and `tern upload` in a remote host's pane come the same
//! way and go to [`super::transfer`], which answers once the files are in
//! place; the files of this machine's own panes are here already.

use stencil_i18n::tr;
use stencil_ui::NodeId;

use super::{
	Tern, file,
	reactive::{self, Change, Phase, Reaction},
	services::Capability,
};
use crate::{
	daemon::open::{Incoming, Place, Replier, Reply, Request, Transfer, Watch},
	plugins::Origin,
	session::{
		Pane,
		file::{FileRef, Open, Where},
		hosts::{self, HostId},
	},
};

/// The `tern open --wait` commands waiting on this window.
#[derive(Default)]
pub struct Opens {
	/// Each command's blocks.
	waits: Vec<Wait>,
}

/// One `tern open --wait`.
struct Wait {
	/// Its connection.
	reply:     Replier,
	/// The blocks still open.
	watches:   Vec<Watch>,
	/// One had unsaved changes, as last told.
	dirty:     bool,
	/// One closed with its changes discarded.
	discarded: bool,
}

/// The installer the shell calls once, after the mounts and before the
/// first frame: the reaction that follows the blocks `tern open --wait`
/// waits on, and the subscription that opens what an Open wake asks for.
pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.ui.body();
	reactive::install::<OpenView>(&mut app.ui, owner, ());
	app.subscribe(owner, &[Capability::Open], poll);
}

/// The body's render-phase view ([`sync`]): it mounts nothing itself, and
/// the commands it answers hang off the panes.
struct OpenView;

impl Reaction for OpenView {
	type Props = ();

	const PHASE: Phase = Phase::Dialogs;

	fn react(app: &mut Tern, _owner: NodeId, _props: &(), _change: Change) {
		sync(app);
	}
}

/// Opens what `tern open` asked since the last call (on the window's
/// wake): through this window's socket, then relayed by its daemons.
pub fn poll(app: &mut Tern) {
	let own = app
		.session
		.take_opens()
		.into_iter()
		.map(|i| (hosts::LOCAL, i));
	let relayed = app.session.out.take_relayed_opens();
	for (host, incoming) in own.chain(relayed).collect::<Vec<_>>() {
		answer(app, host, incoming);
	}
}

/// Answers one `tern open` from a pane of host `host`: the blocks it
/// opened (none for files a plugin's route handled), then with `--wait`
/// their closing; or why nothing opened.
fn answer(app: &mut Tern, host: HostId, Incoming { request, mut reply }: Incoming) {
	if let Some(transfer) = request.transfer {
		start_transfer(app, host, transfer, reply);
		return;
	}
	let watches = match open(app, &request, host) {
		Ok(watches) => watches,
		Err(error) => {
			tracing::warn!(error = %error, "cannot open requested files");
			reply.send(&Reply::Failed { error });
			return;
		},
	};
	// A preview leaves the focus where it is, and another machine's token
	// means nothing to this one's compositor. With no block shown, a route
	// took the files: whether a URL it chose opened in this window or in the
	// browser is not known here, so the window stays where it is.
	if let Some(token) = request.activation_token
		&& request.place != Place::Preview
		&& !watches.is_empty()
		&& hosts::on_this_machine(host)
	{
		// A hidden quick terminal shows by its own means, keyboard included.
		#[cfg(target_os = "linux")]
		super::quick::reveal(app);
		app.system.activate_app_with_token(token);
	}
	let blocks = watches.iter().map(|w| w.block).collect();
	if !reply.send(&Reply::Opened { blocks }) || !request.wait {
		return;
	}
	// Routes took every file: no block to wait on.
	if watches.is_empty() {
		reply.send(&Reply::Closed { discarded: false });
		return;
	}
	app.opens
		.waits
		.push(Wait { reply, watches, dirty: false, discarded: false });
}

/// Starts `tern download` or `tern upload` from a pane of host `host`;
/// `reply` hears where the files went, or why not.
fn start_transfer(app: &mut Tern, host: HostId, transfer: Transfer, mut reply: Replier) {
	if hosts::on_this_machine(host) {
		let error = tr!(
			"stage.open.the_pane_s_files_are_on_already",
			hosts_this_machine = hosts::this_machine().as_ref(),
		);
		reply.send(&Reply::Failed { error });
		return;
	}
	#[cfg(hosts)]
	match transfer {
		Transfer::Download { files } => super::transfer::download(app, host, files, Some(reply)),
		Transfer::Upload { dir } => super::transfer::pick_upload(app, host, dir, Some(reply)),
	}
	#[cfg(not(hosts))]
	{
		let _ = (app, transfer);
		let error = tr!("stage.open.tern_on_a_phone_or_tablet_can").into_owned();
		reply.send(&Reply::Failed { error });
	}
}

/// Opens `request`'s files on host `host`: the first beside the pane that
/// asked (a file already open is focused instead, unless a split or tab is
/// asked for), the rest stacked after it; the first takes focus unless it
/// is a preview. A plugin route may open a plugin block instead, or handle
/// a file itself (no block shows it then). The blocks, each with its file.
fn open(app: &mut Tern, request: &Request, host: HostId) -> Result<Vec<Watch>, String> {
	let _span = tracing::debug_span!("open_request", count = request.files.len()).entered();
	if let Some(why) = &request.crash {
		let pane = request
			.pane
			.ok_or_else(|| tr!("stage.open.crash_pane_needs_a_pane").into_owned())?;
		super::stage::crash_pane(app, pane, why)?;
		// It shows no file; `tern debug crash-pane` never waits.
		return Ok(vec![Watch::new(pane, "")]);
	}
	// `tern db`: a database with its command-line startup.
	if let Some(db) = &request.database {
		if let Some(beside) = request.pane.filter(|&p| app.session.pane(p).is_some()) {
			app.session.focus(beside);
		}
		let how = match request.place {
			Place::Tab => Where::Tab,
			Place::Down => Where::Below,
			Place::Right => Where::Beside,
			Place::Default | Place::Preview => Where::Default,
		};
		return super::sqlite::open_with(
			app,
			std::path::Path::new(&db.path),
			db.read_only,
			Some(db.startup.clone()),
			how,
		)
		.map(|id| vec![Watch::new(id, &db.path)])
		.ok_or_else(|| {
			tr!(
				"stage.open.cannot_open_in_a_sqlite_block",
				db_path = stencil_i18n::Arg::display(&db.path),
			)
		});
	}
	if request.place == Place::Preview && request.files.len() > 1 {
		return Err(tr!("stage.open.a_preview_shows_one_file").into_owned());
	}
	if request.place == Place::Preview && request.has_urls() {
		return Err(String::from("--preview only supports files, not URLs"));
	}
	let near = request.pane.filter(|&p| app.session.pane(p).is_some());
	// A preview keeps the focus where the user has it: the asking pane is
	// focused only to place the block beside it, in its own tab and session.
	let kept = (request.place == Place::Preview)
		.then(|| app.session.focus_id())
		.flatten();
	let mut blocks: Vec<Watch> = Vec::with_capacity(request.files.len());
	for target in &request.files {
		if let Some(raw_url) = target.url() {
			let beside = blocks.last().map(|w| w.block).or(near);
			if let Some(watch) =
				open_url_target(app, host, raw_url, request.place, near, beside, blocks.len())?
			{
				blocks.push(watch);
			}
			continue;
		}
		let file = FileRef { host, path: target.path.clone().into() };
		let how = match (request.place, blocks.len()) {
			(Place::Preview, _) => Where::Preview,
			(Place::Default, _) if !app.session.blocks_showing(&file).is_empty() => Where::Default,
			(Place::Tab, 0) => Where::Tab,
			(Place::Down, 0) => Where::Below,
			(Place::Default | Place::Right, 0) | (Place::Down, _) => Where::Beside,
			_ => Where::Below,
		};
		// Beside the pane that asked, then after the block before.
		if let Some(beside) = blocks.last().map(|w| w.block).or(near) {
			app.session.focus(beside);
		}
		let open = Open { file, line: target.line, col: target.col, how };
		match file::open_from(app, open, Origin::Cli) {
			file::Opened::Block(id) => blocks.push(Watch::new(id, &target.path)),
			// A plugin's route took it: nothing more for Tern to open.
			file::Opened::Routed => {},
			file::Opened::Failed => {
				return Err(tr!(
					"stage.open.cannot_open_in_a_file_block",
					target_path = stencil_i18n::Arg::display(&target.path),
				));
			},
		}
	}
	if request.place != Place::Preview
		&& let Some(first) = blocks.first()
	{
		app.session.focus(first.block);
		app.render();
	} else if let Some(kept) = kept
		&& app.session.focus_id() != Some(kept)
	{
		app.session.focus(kept);
		app.render();
	}
	Ok(blocks)
}

/// Opens an `http(s)` URL target from `tern open`: plugins' `tern.route.open`
/// handlers see it first, else Tern's undriven browser open path opens (or
/// reuses a matching pane for) it on `host`.
fn open_url_target(
	app: &mut Tern,
	host: HostId,
	raw_url: &str,
	place: Place,
	near: Option<u64>,
	beside: Option<u64>,
	index: usize,
) -> Result<Option<Watch>, String> {
	let url = crate::session::normalize_http_url(raw_url)?;
	let reuse = place == Place::Default;
	let profile = app.session.page_profile_for(host, near);
	let existing = reuse
		.then(|| {
			app.session
				.browser_matching(host, &profile, &url, |id| !app.automation.drives(id))
		})
		.flatten();
	let how = match (place, index) {
		(Place::Default, _) if existing.is_some() => Where::Default,
		(Place::Tab, 0) => Where::Tab,
		(Place::Down, 0) => Where::Below,
		(Place::Default | Place::Right, 0) | (Place::Down, _) => Where::Beside,
		_ => Where::Below,
	};
	let request = crate::plugins::OpenRequest {
		path:   url.clone(),
		line:   None,
		col:    None,
		host:   app.session.host(host).map_or_default(|h| h.name.clone()),
		how:    String::from(file::how_name(how)),
		origin: Origin::Cli,
	};
	match crate::plugins::route_open(app, &request) {
		None => {},
		Some(crate::plugins::Decision::Handled) => return Ok(None),
		Some(crate::plugins::Decision::Block { kind, args }) => {
			if let Some(pane) = beside.filter(|&p| hosts::host_of(p) == host) {
				app.session.focus(pane);
			}
			let dir = near
				.and_then(|p| app.session.pane(p))
				.map(|p| p.dir.path.clone());
			let Some(id) = app.session.routed_plugin_block(host, &kind, args, dir, how) else {
				return Err(String::from("cannot open URL in a plugin block"));
			};
			app.render();
			return Ok(Some(Watch::new(id, &url)));
		},
		Some(crate::plugins::Decision::Url(rewritten)) => {
			if crate::session::has_http_scheme(&rewritten) {
				let target_url = crate::session::normalize_http_url(&rewritten)?;
				let Some(id) =
					super::browser::open_for_host(app, host, &target_url, near, beside, how, reuse)
				else {
					return Err(String::from("cannot open URL in a browser block"));
				};
				return Ok(Some(Watch::new(id, &target_url)));
			}
			let focus = beside
				.or_else(|| app.session.focus_id())
				.unwrap_or_default();
			if !super::routed_link(app, focus, &rewritten, stencil_ui::Modifiers::default()) {
				super::follow_link(app, focus, &rewritten, stencil_ui::Modifiers::default(), false);
			}
			return Ok(None);
		},
		Some(crate::plugins::Decision::Path { path, how: named }) => {
			if let Some(pane) = beside.filter(|&p| hosts::host_of(p) == host) {
				app.session.focus(pane);
			}
			let file_ref = FileRef { host, path: std::path::PathBuf::from(&path) };
			let how = named
				.and_then(|h| crate::plugins::how(&h, app.session.focus_id()))
				.unwrap_or(how);
			return match file::open(app, Open { file: file_ref, line: None, col: None, how }) {
				Some(id) => Ok(Some(Watch::new(id, &path))),
				None => Err(tr!(
					"stage.open.cannot_open_in_a_file_block",
					target_path = stencil_i18n::Arg::display(&path),
				)),
			};
		},
	}
	let Some(id) = super::browser::open_for_host(app, host, &url, near, beside, how, reuse) else {
		return Err(String::from("cannot open URL in a browser block"));
	};
	Ok(Some(Watch::new(id, &url)))
}

/// Follows the blocks waited on (each render): says when one turns dirty
/// or clean, and answers once all closed. A command that went away is
/// forgotten.
pub fn sync(app: &mut Tern) {
	let Tern { opens, session, .. } = app;
	opens.waits.retain_mut(|wait| {
		let discarded = &mut wait.discarded;
		wait.watches.retain_mut(|w| {
			let pane = session.pane(w.block);
			// A plugin block a route opened instead, or a browser block opened
			// for a URL, is waited on until it closes.
			if pane.is_some_and(|p| p.plugin.is_some())
				|| (w.path.to_str().is_some_and(crate::session::has_http_scheme)
					&& pane.is_some_and(|p| p.page().is_some()))
			{
				return true;
			}
			let shown = pane.and_then(Pane::file).filter(|b| w.shows(&b.file.path));
			if let Some(block) = shown {
				w.saw(block.dirty);
				true
			} else {
				*discarded |= w.discarded();
				false
			}
		});
		if wait.watches.is_empty() {
			wait
				.reply
				.send(&Reply::Closed { discarded: wait.discarded });
			return false;
		}
		let dirty = wait.watches.iter().any(Watch::dirty);
		if dirty == wait.dirty {
			return true;
		}
		wait.dirty = dirty;
		wait.reply.send(&Reply::Dirty { dirty })
	});
}

#[cfg(test)]
mod tests {
	use std::{
		io,
		path::PathBuf,
		time::{Duration, Instant},
	};

	use super::*;
	use crate::{
		daemon::open::{self as cli, Database, Listener, Opened, Target},
		session::Session,
		settings::Settings,
	};

	/// The reporter's route: `tern open` of a `…route-test` file is the
	/// plugin's alone.
	const ROUTE: &str = r#"
		local tern = require("tern")
		tern.route.open(function(req)
			if req.origin == "cli" and string.find(req.path, "route%-test$") then
				return { handled = true }
			end
			return nil
		end)
	"#;

	/// A window with the route, its two files (one the route takes), and
	/// the directories holding them.
	fn window() -> (Tern, PathBuf, PathBuf, [tempfile::TempDir; 2]) {
		let files = tempfile::tempdir().expect("tmp");
		let plugin = tempfile::tempdir().expect("tmp");
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, files.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		crate::plugins::load_entry(&mut app, plugin.path(), "router", ROUTE);
		// Opens resolve this machine's paths to canonical ones (macOS's
		// `/var` is `/private/var`).
		let dir = files.path().canonicalize().expect("dir");
		let (routed, plain) = (dir.join("route-test"), dir.join("plain.txt"));
		std::fs::write(&routed, "hi\n").expect("write");
		std::fs::write(&plain, "plain\n").expect("write");
		(app, routed, plain, [files, plugin])
	}

	/// `tern open` of `paths` through the window's own socket, as the
	/// command runs it, the window answering; what the command gets.
	fn tern_open(app: &mut Tern, paths: &[&PathBuf], wait: bool) -> io::Result<Opened> {
		send(app, request(paths, wait))
	}

	/// The request `tern open` makes for `paths`, without a token.
	fn request(paths: &[&PathBuf], wait: bool) -> Request {
		Request {
			files: paths
				.iter()
				.map(|p| Target { path: p.to_string_lossy().into_owned(), line: None, col: None })
				.collect(),
			place: Place::Default,
			pane: None,
			wait,
			database: None,
			crash: None,
			transfer: None,
			activation_token: None,
		}
	}

	/// Sends `request` through the window's own socket, the window answering.
	fn send(app: &mut Tern, request: Request) -> io::Result<Opened> {
		send_for_host(app, hosts::LOCAL, request)
	}

	/// Sends `request` through the window's own socket for `host`, the window
	/// answering.
	fn send_for_host(app: &mut Tern, host: HostId, request: Request) -> io::Result<Opened> {
		let listener = Listener::start(stencil_thread::Wake::Noop).expect("listener");
		let socket = listener.socket().to_path_buf();
		let command = stencil_thread::Builder::new("test-tern-open", stencil_thread::Qos::User)
			.spawn(move || cli::in_window(&socket, &request))
			.expect("spawn");
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			let taken = listener.take();
			if !taken.is_empty() {
				for incoming in taken {
					answer(app, host, incoming);
				}
				break;
			}
			assert!(Instant::now() < deadline, "the request reaches the window");
			std::thread::sleep(Duration::from_millis(5));
		}
		command.join().expect("the command")
	}

	/// `tern open` of `targets` through the window's own socket for `host`, as
	/// the command runs it, the window answering; what the command gets.
	fn tern_open_request(
		app: &mut Tern,
		host: HostId,
		targets: Vec<Target>,
		place: Place,
		pane: Option<u64>,
		wait: bool,
	) -> io::Result<Opened> {
		let request = Request {
			files: targets,
			place,
			pane,
			wait,
			database: None,
			crash: None,
			transfer: None,
			activation_token: None,
		};
		send_for_host(app, host, request)
	}

	/// `tern open` of a single URL on `host` with `place`.
	fn tern_open_url(app: &mut Tern, host: HostId, url: &str, place: Place) -> io::Result<Opened> {
		let target = Target::parse(url, std::path::Path::new("/")).expect("valid URL target");
		tern_open_request(app, host, vec![target], place, None, false)
	}

	/// Count of browser blocks currently in tabs on `host`.
	fn browser_blocks_on(app: &Tern, host: HostId) -> Vec<u64> {
		app.session
			.tabs
			.iter()
			.flat_map(crate::session::Tab::blocks)
			.filter(|&id| {
				hosts::host_of(id) == host && app.session.pane(id).and_then(Pane::page).is_some()
			})
			.collect()
	}

	/// A `tern open` a plugin's route handles opens nothing more and
	/// succeeds (the command exits 0); with other files those still open,
	/// and `--wait` on routed files alone returns at once.
	#[test]
	fn a_cli_open_a_route_handled_succeeds_and_opens_nothing_more() {
		let (mut app, routed, plain, _dirs) = window();

		let opened = tern_open(&mut app, &[&routed], false).expect("a handled open succeeds");
		assert_eq!(opened, Opened { blocks: Vec::new(), discarded: false });
		assert!(
			app.session
				.blocks_showing(&FileRef::local(&routed))
				.is_empty(),
			"the built-in open did not run for the handled file"
		);

		let opened = tern_open(&mut app, &[&routed, &plain], false).expect("a mixed open succeeds");
		assert_eq!(opened.blocks.len(), 1, "only the unhandled file opened");
		assert_eq!(app.session.blocks_showing(&FileRef::local(&plain)), opened.blocks);
		assert!(
			app.session
				.blocks_showing(&FileRef::local(&routed))
				.is_empty()
		);

		let waited = tern_open(&mut app, &[&routed], true).expect("a handled --wait returns");
		assert_eq!(waited, Opened { blocks: Vec::new(), discarded: false });
	}

	/// Explicit `tern open <url>` opens an undriven browser block even when
	/// `LinkTarget::Browser` is set, and reuses + focuses a matching pane on
	/// the same `(host, profile, normalized url)` across tabs.
	#[test]
	fn cli_open_url_creates_undriven_browser_under_link_target_browser_and_reuses_matching_pane() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings = Settings {
			shell: String::from("/bin/sh"),
			link_target: crate::settings::LinkTarget::Browser,
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();

		let first = tern_open_url(&mut app, hosts::LOCAL, "https://example.com", Place::Default)
			.expect("URL open succeeds even with LinkTarget::Browser");
		assert_eq!(first.blocks.len(), 1);
		let id = first.blocks[0];
		assert!(!app.automation.drives(id), "must be undriven, not automation-driven");
		assert_eq!(
			app.session
				.pane(id)
				.and_then(Pane::page)
				.map(|p| p.url.as_str()),
			Some("https://example.com/")
		);
		assert_eq!(app.session.focus_id(), Some(id));
		let browser_tab = app.session.tab_of(id).expect("browser pane in a tab");

		// Switch to a different tab so reuse must switch tabs and refocus.
		app.session.new_tab();
		app.render();
		assert_ne!(app.session.nav.active, browser_tab);
		assert_ne!(app.session.focus_id(), Some(id));

		// Equivalent unnormalized URL reuses the existing pane and activates its
		// tab.
		let second = tern_open_url(&mut app, hosts::LOCAL, "HTTPS://EXAMPLE.COM:443", Place::Default)
			.expect("second open reuses existing pane");
		assert_eq!(second.blocks, vec![id]);
		assert_eq!(browser_blocks_on(&app, hosts::LOCAL), vec![id]);
		assert_eq!(app.session.nav.active, browser_tab);
		assert_eq!(app.session.focus_id(), Some(id));
		assert!(!app.automation.drives(id));

		// Explicit `--tab` creates a new undriven browser block instead of
		// reusing.
		let explicit_tab = tern_open_url(&mut app, hosts::LOCAL, "https://example.com/", Place::Tab)
			.expect("--tab opens a fresh browser block");
		assert_eq!(explicit_tab.blocks.len(), 1);
		assert_ne!(explicit_tab.blocks[0], id);
		assert!(!app.automation.drives(explicit_tab.blocks[0]));
		assert_eq!(browser_blocks_on(&app, hosts::LOCAL).len(), 2);
	}

	/// Scoped reuse refuses to reuse panes when URL, website-data profile, or
	/// host differs, and leaves parked browser panes untouched.
	#[test]
	fn cli_open_url_does_not_reuse_across_different_url_profile_host_or_parked_pane() {
		let dir = tempfile::tempdir().expect("tmp");
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();

		let first = tern_open_url(&mut app, hosts::LOCAL, "http://localhost:3000", Place::Default)
			.expect("first open");
		let local_id = first.blocks[0];

		// 1. Different URL -> new block.
		let other_url =
			tern_open_url(&mut app, hosts::LOCAL, "http://localhost:3000/other", Place::Default)
				.expect("different URL");
		assert_ne!(other_url.blocks[0], local_id);

		// 2. Different website-data profile -> new block (never leaks
		//    cookies/sessions).
		assert!(
			app.session
				.set_page_profile(local_id, stencil_webview::WebProfile::Named(String::from("Work")))
		);
		let diff_profile =
			tern_open_url(&mut app, hosts::LOCAL, "http://localhost:3000", Place::Default)
				.expect("different profile");
		let shared_id = diff_profile.blocks[0];
		assert_ne!(shared_id, local_id, "must not reuse pane with a different profile");
		assert_eq!(
			app.session
				.pane(shared_id)
				.and_then(Pane::page)
				.map(|p| &p.profile),
			Some(&stencil_webview::WebProfile::Default)
		);

		// 3. Different host -> new block (never hijacks local/remote localhost).
		let remote = app.session.stage_host("me@remote").expect("remote host");
		app.session
			.new_space_on(remote, Some(String::from("remote")));
		app.render();
		let remote_open = tern_open_url(&mut app, remote, "http://localhost:3000", Place::Default)
			.expect("remote host open");
		let remote_id = remote_open.blocks[0];
		assert_ne!(remote_id, shared_id);
		assert_eq!(hosts::host_of(remote_id), remote);
		assert_eq!(
			tern_open_url(&mut app, remote, "http://localhost:3000/", Place::Default)
				.expect("remote reuse")
				.blocks,
			vec![remote_id],
			"second open on the same remote host reuses the remote pane"
		);
		assert_eq!(
			tern_open_url(&mut app, hosts::LOCAL, "http://localhost:3000/", Place::Default)
				.expect("local reuse")
				.blocks,
			vec![shared_id],
			"local open still reuses the local pane, never the remote one"
		);

		// 4. Parked browser pane stays parked and is never hijacked.
		assert!(app.session.park_pane(shared_id));
		let after_park =
			tern_open_url(&mut app, hosts::LOCAL, "http://localhost:3000", Place::Default)
				.expect("open after park");
		assert_ne!(after_park.blocks[0], shared_id);
		assert!(app.session.parked(shared_id), "parked pane must stay parked");
	}

	/// `tern.route.open` hooks see `tern open <url>` with `origin == "cli"`
	/// and can claim it without opening a browser block.
	#[test]
	fn cli_open_url_invokes_route_open_plugin_hooks() {
		let dir = tempfile::tempdir().expect("tmp");
		let plugin = tempfile::tempdir().expect("tmp");
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		const URL_ROUTE: &str = r#"
			local tern = require("tern")
			tern.route.open(function(req)
				if req.origin == "cli" and req.path == "https://handled.example/" then
					return { handled = true }
				end
				return nil
			end)
		"#;
		crate::plugins::load_entry(&mut app, plugin.path(), "url-router", URL_ROUTE);

		let handled =
			tern_open_url(&mut app, hosts::LOCAL, "https://handled.example", Place::Default)
				.expect("plugin-handled URL succeeds");
		assert_eq!(handled, Opened { blocks: Vec::new(), discarded: false });
		assert!(browser_blocks_on(&app, hosts::LOCAL).is_empty());

		let normal = tern_open_url(&mut app, hosts::LOCAL, "https://normal.example", Place::Default)
			.expect("unhandled URL opens browser block");
		assert_eq!(normal.blocks.len(), 1);
		assert_eq!(browser_blocks_on(&app, hosts::LOCAL), normal.blocks);
	}

	/// Which activations the window asked the system for, each by whether it
	/// carried a launcher's token.
	fn activations(app: &Tern) -> Vec<bool> {
		app.system.json()["log"]
			.as_array()
			.expect("a log")
			.iter()
			.filter(|entry| entry["op"] == "activate-app")
			.map(|entry| entry["token"] == true)
			.collect()
	}

	/// The window raises itself only for an open that carries a token and
	/// showed a file: never without one, for a preview, or when nothing
	/// opened, and a failed open leaves no token for a later one.
	#[test]
	fn only_an_open_with_a_token_that_shows_a_file_raises_the_window() {
		let (mut app, _routed, plain, [files, _plugin]) = window();
		let with_token = |request: Request| Request {
			activation_token: Some(String::from("launcher-token")),
			..request
		};

		let broken = Database {
			path: files
				.path()
				.join("missing.sqbpro")
				.to_string_lossy()
				.into_owned(),
			..Database::default()
		};
		let failed = Request { database: Some(broken), ..request(&[], false) };
		send(&mut app, with_token(failed)).expect_err("nothing to open");
		tern_open(&mut app, &[&plain], false).expect("opens");
		let preview = Request { place: Place::Preview, ..request(&[&plain], false) };
		send(&mut app, with_token(preview)).expect("previews");
		assert_eq!(activations(&app), Vec::<bool>::new());

		send(&mut app, with_token(request(&[&plain], false))).expect("opens");
		assert_eq!(activations(&app), [true]);
	}

	#[test]
	fn preview_rejects_url_targets_and_session_profile_follows_host_last_active_space() {
		let dir = tempfile::tempdir().expect("tmp");
		let mut settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		settings.browser_data = crate::settings::BrowserData::Session;
		let mut app = Tern::new(Session::new(settings, dir.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();

		// --preview rejects URL targets.
		let err = tern_open_url(&mut app, hosts::LOCAL, "https://example.com", Place::Preview)
			.expect_err("preview must reject URL");
		assert!(err.to_string().contains("--preview"), "unexpected error: {err}");

		// On a background host with two sessions, page_profile_for must match
		// the host's last active session (which open_browser_on switches to),
		// not the host's first session.
		let remote = app.session.add_host("remote-box").expect("remote host");
		let first_space = app
			.session
			.new_space_on(remote, Some(String::from("first")));
		let second_space = app
			.session
			.new_space_on(remote, Some(String::from("second")));
		assert_ne!(first_space, second_space);
		let second_key = app
			.session
			.space_of(second_space)
			.expect("second space")
			.key
			.clone();
		// Leave remote while second_space is its active space, switching back to
		// LOCAL.
		app.session.switch_host(hosts::LOCAL);
		assert_eq!(app.session.current_host(), hosts::LOCAL);

		let opened = tern_open_url(&mut app, remote, "https://session.example", Place::Default)
			.expect("remote URL opens");
		let id = opened.blocks[0];
		assert_eq!(app.session.pane_space(id), Some(second_space));
		let profile = app
			.session
			.pane(id)
			.and_then(Pane::page)
			.expect("browser page")
			.profile
			.clone();
		assert_eq!(
			profile,
			crate::session::webdata::Store::Session(second_key).profile(),
			"opened browser profile must belong to the destination session"
		);
	}
}
