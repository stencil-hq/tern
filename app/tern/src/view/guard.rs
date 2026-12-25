//! Guards on closing: what ⌘W, ⌥⌘W, Close session, a middle-click on a tab
//! and the window's close button go through before they end programs.
//!
//! ⌘W and ⌥⌘W with no tab open close the window ([`close_or_window`]).
//!
//! A locked session ([`crate::session::Space::locked`], Lock session in the
//! palette and the session menus) refuses to close it or the tabs and
//! blocks it held when locked, with a toast. Otherwise
//! [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
//! says whether a dialog ([`super::ask::close`]) asks first: never,
//! when a program other than an idle shell would end, or always. Closing a
//! window while others stay open ends its programs, unless someone views
//! them in a window elsewhere (the dialog says which), and it does not come
//! back ([`super::windows::close`]), so a locked session refuses it too;
//! closing the last window quits the app, whose programs keep running in
//! the daemon for the next launch, so the lock leaves it alone. The
//! confirmation applies either way, to quitting (⌘Q, Quit Tern) too
//! ([`quit`]). SQLite blocks with
//! unwritten changes (or in-memory data) ask Write / Discard / Cancel before
//! any of these, the window and quitting included
//! (`super::sqlite::guard_close`); notebooks with unsaved changes ask Save
//! / Don't Save / Cancel the same way (`super::notebook::guard_close`).
//! File blocks with unsaved text the close would lose ask Save / Don't Save
//! / Cancel last, once nothing else stops it ([`perform`]): a block alone
//! (`super::file::close_pane`), or all of a tab's or session's together
//! (`super::file::guard_close`). Window close and quitting keep that text
//! as hot exit instead.
//!
//! New resource limits for a tab restart its programs ([`limit`]): the same
//! setting decides whether a message box ([`super::ask::limit`]) asks first
//! when busy programs would end.

use stencil_i18n::tr;
use stencil_kit::ToastLevel;

use super::Tern;
use crate::{limits::Limits, session::Pane, settings::ConfirmClose};

/// What is being closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
	/// Block `id`.
	Pane(u64),
	/// The tab with id `id`.
	Tab(u64),
	/// Session (space) `id`.
	Space(u64),
	/// The window.
	Window,
}

/// The immediate outcome of a guarded close request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
	/// The target closed immediately.
	Closed,
	/// A confirmation or unsaved-data question is open.
	Asking,
	/// Closing was refused.
	Refused,
}

impl Closing {
	/// The plugin API's outcome string.
	pub const fn key(self) -> &'static str {
		match self {
			Self::Closed => "closed",
			Self::Asking => "asking",
			Self::Refused => "refused",
		}
	}
}

/// What closing `target` closes: a Workplane closes with its tab, and what
/// lies on its plane with it, so it is asked about as that tab is.
fn whole(app: &Tern, target: Target) -> Target {
	match target {
		Target::Pane(id) if app.session.pane(id).is_some_and(Pane::is_workplane) => app
			.session
			.tab_of(id)
			.map_or(target, |at| Target::Tab(app.session.tabs[at].id)),
		_ => target,
	}
}

/// Closes `target`, refusing in a locked session and asking first as
/// [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
/// says.
pub fn close(app: &mut Tern, target: Target) -> Closing {
	let target = whole(app, target);
	if let Some(space) = locked(app, target) {
		refuse_locked(app, space);
		return Closing::Refused;
	}
	// Databases with unwritten changes (or in-memory data) ask Write /
	// Discard / Cancel first; the answer comes back here.
	if super::sqlite::guard_close(app, target) {
		return Closing::Asking;
	}
	// Notebooks with unsaved changes ask Save / Don't Save / Cancel first.
	if super::notebook::guard_close(app, target) {
		return Closing::Asking;
	}
	let running = running(app, target);
	if asks(app.session.settings.confirm_close, running.len()) {
		super::ask::close(app, vec![target], &running);
		Closing::Asking
	} else if perform(app, target) {
		Closing::Closed
	} else {
		Closing::Asking
	}
}

/// Closes `target`, else the window (the last one quits the app): ⌘W and
/// ⌥⌘W with no tab open. The web client and iOS have no window to close.
pub fn close_or_window(app: &mut Tern, target: Option<Target>) {
	let window = cfg!(any(target_os = "macos", target_os = "linux", windows));
	if let Some(target) = target.or_else(|| window.then_some(Target::Window)) {
		close(app, target);
	}
}

/// The window's close button was pressed: whether to keep it open, asking
/// first as [`close`] does (the answer closes it on the next sync).
pub fn window_requested(app: &mut Tern) -> bool {
	if let Some(space) = locked(app, Target::Window) {
		refuse_locked(app, space);
		return true;
	}
	// Closing the window closes its database connections.
	if super::sqlite::guard_close(app, Target::Window) {
		return true;
	}
	// Closing the window ends its notebooks' kernels.
	if super::notebook::guard_close(app, Target::Window) {
		return true;
	}
	let running = running(app, Target::Window);
	if !asks(app.session.settings.confirm_close, running.len()) {
		if app.session.disposable_window() && super::file::guard_close(app, Target::Window) {
			return true;
		}
		super::windows::close(app);
		return false;
	}
	super::ask::close(app, vec![Target::Window], &running);
	true
}

/// Closes tabs `ids` together (the tabs picked together): a locked session
/// refuses them all; a tab with unsaved databases or notebooks asks about
/// those on its own, and the rest ask once for all of them, as
/// [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
/// says, rather than each question replacing the one before.
pub fn close_tabs(app: &mut Tern, ids: &[u64]) -> Closing {
	let targets: Vec<Target> = ids.iter().map(|&id| Target::Tab(id)).collect();
	if let Some(space) = targets.iter().find_map(|&t| locked(app, t)) {
		refuse_locked(app, space);
		return Closing::Refused;
	}
	let targets: Vec<Target> = targets
		.into_iter()
		.filter(|&t| !super::sqlite::guard_close(app, t) && !super::notebook::guard_close(app, t))
		.collect();
	if targets.is_empty() {
		return Closing::Asking;
	}
	let running: Vec<String> = targets.iter().flat_map(|&t| running(app, t)).collect();
	if asks(app.session.settings.confirm_close, running.len()) {
		super::ask::close(app, targets, &running);
		return Closing::Asking;
	}
	let mut closed = true;
	for target in targets {
		closed &= perform(app, target);
	}
	if closed {
		Closing::Closed
	} else {
		Closing::Asking
	}
}

/// Refuses quitting when this process owns local programs in-process (e.g.
/// an `--ephemeral` or unattached window) and a local session is locked.
///
/// Ordinary daemon-attached multi-window quits preserve every window's
/// sessions in the daemon, so locks never block application-wide Quit there.
pub fn refuse_locked_quit(app: &mut Tern) -> bool {
	if let Some(space) = locked_local_programs(app) {
		refuse_locked(app, space);
		return true;
	}
	false
}

/// Whether a message box asks before quitting.
///
/// Quitting (⌘Q, Quit Tern in the menus and the palette) was asked, its
/// locked-session check and unsaved databases/notebooks settled; the box asks
/// first, as closing the last window does ([`window_requested`]), per
/// [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
/// and the window's busy programs. Its answer quits
/// ([`super::ask::quit_tern`]).
pub fn quit(app: &mut Tern) -> bool {
	let running = running(app, Target::Window);
	if asks(app.session.settings.confirm_close, running.len()) {
		super::ask::quit_tern(app, &running);
		return true;
	}
	app.session.disposable_window() && super::file::guard_quit(app)
}

/// Completes a confirmed Quit after any running-program confirmation, settling
/// dirty files first in disposable windows (which keep no hot-exit journals).
pub(super) fn finish_quit(app: &mut Tern) {
	if app.session.disposable_window() && super::file::guard_quit(app) {
		return;
	}
	app.quit = true;
}

/// Gives tab `tab` resource limits `limits`, which restarts its programs
/// in a sandbox held to them: first asking, when busy programs would end
/// and [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
/// asks about them.
pub fn limit(app: &mut Tern, tab: u64, limits: Limits) {
	let running = running(app, Target::Tab(tab));
	if !running.is_empty() && asks(app.session.settings.confirm_close, running.len()) {
		super::ask::limit(app, tab, limits, &running);
	} else {
		app.session.limit_tab(tab, limits);
		app.render();
	}
}

/// Says that locked session `space` refuses to close.
fn refuse_locked(app: &mut Tern, space: u64) {
	let name = app
		.session
		.space_of(space)
		.map_or_default(|s| s.name.clone());
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("stage.guard.is_locked", name = AsRef::<str>::as_ref(&name)),
		&tr!("stage.guard.unlock_the_session_to_close_it_its"),
	);
	app.render();
}

/// Closes `target`, confirmed or needing no confirmation; only unsaved file
/// text it would lose asks first (Save / Don't Save / Cancel), its answer
/// going on with the close. Returns whether it closed now.
pub fn perform(app: &mut Tern, target: Target) -> bool {
	match target {
		Target::Pane(id) => return super::file::close_pane(app, id),
		Target::Tab(_) | Target::Space(_) if super::file::guard_close(app, target) => return false,
		Target::Tab(id) => {
			let s = &mut app.session;
			if let Some(index) = s.tab_index(id) {
				s.close_tab(index);
			}
		},
		Target::Space(id) => app.session.close_space(id),
		Target::Window
			if app.session.disposable_window() && super::file::guard_close(app, target) =>
		{
			return false;
		},
		Target::Window => {
			super::windows::close(app);
			app.close_window = true;
		},
	}
	app.render();
	true
}

/// Toggles the lock on the current session.
pub fn toggle_lock(app: &mut Tern) {
	let space = app.session.space;
	let locked = app.session.is_locked(space);
	app.session.set_locked(space, !locked);
	app.render();
}

/// Whether `policy` asks before closing something with `running` busy
/// programs.
const fn asks(policy: ConfirmClose, running: usize) -> bool {
	match policy {
		ConfirmClose::Never => false,
		ConfirmClose::RunningPrograms => running > 0,
		ConfirmClose::Always => true,
	}
}

/// A locked local session that would be destroyed when this process ends
/// (only when this process owns its local programs in-process).
fn locked_local_programs(app: &Tern) -> Option<u64> {
	let s = &app.session;
	if !s.local_programs_in_process() {
		return None;
	}
	s.spaces
		.iter()
		.filter(|sp| crate::session::hosts::on_this_machine(crate::session::hosts::host_of(sp.id)))
		.map(|sp| sp.id)
		.find(|&id| s.is_locked(id))
}

/// The locked session `target` belongs to, if it does: for the window, a
/// locked session of its own when closing it ends its sessions
/// ([`super::windows::close_ends_sessions`]) or when this process owns its
/// local programs in-process.
fn locked(app: &Tern, target: Target) -> Option<u64> {
	let s = &app.session;
	let space = match target {
		Target::Pane(id) => {
			let space = s.space_of(s.pane_space(id)?)?;
			return (space.locked && space.protected.contains(&id)).then_some(space.id);
		},
		Target::Tab(id) => {
			let tab = s.tab_by_id(id)?;
			let space = s.space_of(tab.space)?;
			// A tab opened later can still hold an original block moved into it.
			return (space.locked && space.protected.iter().any(|&p| p == id || tab.holds(p)))
				.then_some(space.id);
		},
		Target::Space(id) => id,
		Target::Window if super::windows::close_ends_sessions(app) => {
			return s.spaces.iter().map(|sp| sp.id).find(|&id| s.is_locked(id));
		},
		Target::Window => return locked_local_programs(app),
	};
	s.is_locked(space).then_some(space)
}

/// The labels of the busy programs ([`Pane::runs_program`]) closing
/// `target` would end (for the last window, and one viewed elsewhere: that
/// it would leave running).
pub(super) fn running(app: &Tern, target: Target) -> Vec<String> {
	let s = &app.session;
	blocks(app, target)
		.into_iter()
		.filter_map(|id| s.pane(id))
		.filter(|p| p.runs_program())
		.map(Pane::label)
		.collect()
}

/// The blocks closing `target` closes (for the window: all of them).
pub(super) fn blocks(app: &Tern, target: Target) -> Vec<u64> {
	let s = &app.session;
	match target {
		Target::Pane(id) => vec![id],
		Target::Tab(id) => s.tab_by_id(id).map_or_default(|t| t.blocks()),
		Target::Space(id) => s
			.tabs
			.iter()
			.filter(|t| t.space == id)
			.flat_map(|t| t.blocks())
			.collect(),
		Target::Window => s.tabs.iter().flat_map(|t| t.blocks()).collect(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		session::Session,
		settings::{ConfirmClose, Settings},
		view::commands::Command,
	};

	/// A window closing without asking ([`ConfirmClose::Never`]).
	fn app() -> Tern {
		let settings = Settings {
			shell: String::from("/bin/sh"),
			confirm_close: ConfirmClose::Never,
			..Default::default()
		};
		Tern::new(Session::new(settings, std::env::temp_dir(), true))
	}

	#[test]
	fn session_lock_protects_existing_tabs_and_blocks_but_not_new_ones() {
		let mut app = app();
		let space = app.session.space;
		let tab = app.session.tab().expect("initial tab").id;
		let pane = app.session.focus_id().expect("initial block");
		app.session.set_locked(space, true);
		Command::SplitRight.run(&mut app);
		let split = app.session.focus_id().expect("new block");
		assert_ne!(split, pane);
		assert_eq!(close(&mut app, Target::Pane(split)), Closing::Closed);
		app.session.new_tab();
		let extra = app.session.tab().expect("new tab").id;
		assert_eq!(close_tabs(&mut app, &[extra, tab]), Closing::Refused);
		assert_eq!(close(&mut app, Target::Tab(extra)), Closing::Closed);
		assert_eq!(close(&mut app, Target::Pane(pane)), Closing::Refused);
		assert_eq!(close(&mut app, Target::Space(space)), Closing::Refused);
		app.session.set_locked(space, false);
		assert_eq!(close(&mut app, Target::Tab(tab)), Closing::Closed);
	}

	#[test]
	fn closing_with_no_tab_open_closes_the_window() {
		// The web client and iOS have no window to close.
		let window = cfg!(any(target_os = "macos", target_os = "linux", windows));
		for command in [Command::ClosePane, Command::CloseTab] {
			let mut app = app();
			command.run(&mut app);
			assert!(app.session.tabs.is_empty(), "{}", command.id());
			assert!(!app.close_window, "{}: the last tab leaves the empty state", command.id());
			command.run(&mut app);
			assert_eq!(
				app.close_window,
				window,
				"{}: with no tab open, the window closes",
				command.id()
			);
		}
	}

	/// A closed note's Undo never runs out in a window that closed: ⌘W with
	/// no tab open and the close button delete it as quitting does.
	#[test]
	fn closing_the_window_deletes_a_note_closed_within_its_undo() {
		let shuts: [fn(&mut Tern); 2] = [
			|app| assert!(perform(app, Target::Window), "the window closes at once"),
			|app| assert!(!window_requested(app), "the close button closes it"),
		];
		for shut in shuts {
			let mut app = app();
			let note = super::super::file::seeded_note(&mut app, String::from("groceries"))
				.expect("this machine is attached");
			assert_eq!(close(&mut app, Target::Pane(note)), Closing::Closed);
			assert!(super::super::file::note_undo_pending(&app), "the note waits out its Undo");
			shut(&mut app);
			assert!(!super::super::file::note_undo_pending(&app), "the note went with the window");
		}
	}

	/// A disposable `--ephemeral` window keeps no hot-exit journals, so
	/// closing the window or quitting while a file block has unsaved edits
	/// must ask Save / Don't Save / Cancel instead of discarding them.
	#[test]
	fn disposable_window_close_and_quit_guard_dirty_files() {
		use stencil_window::system::DialogResult;

		let open_dirty = || {
			let dir = tempfile::tempdir().expect("tmp");
			let file = dir.path().join("notes.txt");
			std::fs::write(&file, "original\n").expect("write");
			let settings = Settings {
				shell: String::from("/bin/sh"),
				confirm_close: ConfirmClose::Never,
				..Default::default()
			};
			let mut app = Tern::new(Session::new_ephemeral(settings, dir.path().to_path_buf()));
			let opened = app
				.session
				.open_file(&crate::session::file::Open::new(
					crate::session::file::FileRef::local(file),
					crate::session::file::Where::Tab,
				))
				.expect("file block opens");
			app.session
				.pane_mut(opened.id)
				.and_then(Pane::file_mut)
				.expect("file block")
				.dirty = true;
			(app, dir)
		};

		// Window close button: asks first, Cancel keeps open, Don't Save closes.
		let (mut app, _dir) = open_dirty();
		assert!(window_requested(&mut app), "dirty file holds the window open");
		let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected Save / Don't Save / Cancel dialog on window close");
		};
		stencil_window::system::answer_dialog(&mut app, id, DialogResult::Message {
			button:  2,
			checked: false,
		});
		assert!(!app.close_window, "Cancel keeps the disposable window open");

		assert!(window_requested(&mut app));
		let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected second dialog on window close");
		};
		stencil_window::system::answer_dialog(&mut app, id, DialogResult::Message {
			button:  1,
			checked: false,
		});
		assert!(app.close_window, "Don't Save proceeds with closing the window");

		// Command::Quit: asks first, Cancel keeps open, Don't Save quits.
		let (mut app, _dir) = open_dirty();
		Command::Quit.run(&mut app);
		assert!(!app.quit, "dirty file holds Quit");
		let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected Save / Don't Save / Cancel dialog on Quit");
		};
		stencil_window::system::answer_dialog(&mut app, id, DialogResult::Message {
			button:  2,
			checked: false,
		});
		assert!(!app.quit, "Cancel stops Quit");

		Command::Quit.run(&mut app);
		let [id] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected second dialog on Quit");
		};
		stencil_window::system::answer_dialog(&mut app, id, DialogResult::Message {
			button:  1,
			checked: false,
		});
		assert!(app.quit, "Don't Save proceeds with Quit");

		// Busy program + dirty file: running-program confirmation runs BEFORE
		// settling dirty files, so cancelling Quit leaves edits untouched and
		// confirming Quit then asks Save / Don't Save / Cancel.
		let (mut app, _dir) = open_dirty();
		app.session.settings.confirm_close = ConfirmClose::RunningPrograms;
		let shell = app
			.session
			.panes
			.iter()
			.find(|p| p.file().is_none())
			.expect("shell pane")
			.id;
		app.session
			.pane_mut(shell)
			.expect("shell pane")
			.commands
			.running = Some(crate::session::Running {
			line:    String::from("sleep 300"),
			started: web_time::Instant::now(),
		});
		Command::Quit.run(&mut app);
		assert!(!app.quit);
		let [quit_dialog] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected running-program Quit confirmation first");
		};
		// Cancel quitting -> file guard never ran and file stays dirty.
		stencil_window::system::answer_dialog(&mut app, quit_dialog, DialogResult::Message {
			button:  1,
			checked: false,
		});
		assert!(!app.quit);
		assert!(
			app.session
				.panes
				.iter()
				.any(|p| p.file().is_some_and(|f| f.dirty)),
			"cancelling Quit must not revert dirty files"
		);

		// Confirm quitting -> file guard opens next, and Don't Save finishes
		// Quit.
		Command::Quit.run(&mut app);
		let [quit_dialog] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected running-program Quit confirmation");
		};
		stencil_window::system::answer_dialog(&mut app, quit_dialog, DialogResult::Message {
			button:  0,
			checked: false,
		});
		assert!(!app.quit, "file guard must hold Quit after program confirmation");
		let [file_dialog] = app.system.dialogs().collect::<Vec<_>>()[..] else {
			panic!("expected Save / Don't Save / Cancel dialog after Quit confirmation");
		};
		stencil_window::system::answer_dialog(&mut app, file_dialog, DialogResult::Message {
			button:  1,
			checked: false,
		});
		assert!(app.quit, "Don't Save finishes confirmed Quit");

		// Locked local session refuses Quit on a disposable window.
		let (mut locked, _dir) = open_dirty();
		let space = locked.session.space;
		locked.session.set_locked(space, true);
		Command::Quit.run(&mut locked);
		assert!(!locked.quit, "locked local session must refuse Quit in disposable window");
		assert_eq!(locked.system.dialogs().count(), 0);
	}

	/// In an ordinary daemon-attached multi-window Tern, Quit preserves every
	/// window's sessions in the daemon, so a locked session in window A must
	/// NOT block ⌘Q even while window B is also open.
	#[cfg(desktop)]
	#[test]
	fn ordinary_multi_window_quit_is_not_blocked_by_a_locked_session() {
		use stencil_thread::Wake;

		use crate::daemon::{
			client::{self, Welcome},
			identity::Identity,
			wire,
		};

		let mut first = app();
		let (client, _sent) = client::recording(wire::VERSION, None);
		first.session.attach(client, Welcome {
			ids:      1,
			layout:   None,
			identity: Identity::local(),
			conn:     1,
			build:    None,
			version:  wire::VERSION,
			plugins:  None,
			window:   Some(String::new()),
		});
		let space = first.session.space;
		first.session.set_locked(space, true);

		let mut beside = app();
		crate::view::windows::attach(&mut first, Wake::Noop);
		crate::view::windows::attach(&mut beside, Wake::Noop);
		assert!(
			super::super::windows::close_ends_sessions(&first),
			"closing window A alone would end its sessions while B is open"
		);
		assert_eq!(
			close(&mut first, Target::Window),
			Closing::Refused,
			"closing window A alone is still refused because its session is locked"
		);

		Command::Quit.run(&mut first);
		assert!(
			first.quit,
			"application-wide Quit keeps daemon sessions alive and must not be refused"
		);
	}
}
