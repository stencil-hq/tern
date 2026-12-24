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
//! when a program other than an idle shell would end, or always. Closing
//! a window and quitting detach from the daemon. Only an explicit
//! [`Target::WindowEnd`] ends sessions not shown in another window, so a
//! lock refuses that command but not a detach. The confirmation applies
//! either way, to quitting (⌘Q, Quit Tern) too ([`quit`]). SQLite blocks with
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
	/// The window (detaches and keeps sessions alive in the daemon).
	Window,
	/// Close the window and end sessions not shown in another window.
	WindowEnd,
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

/// The window's close button was pressed: whether to keep it open.
///
/// When attached to the session daemon, closing a window detaches cleanly
/// and keeps every program and agent running mid-turn, so running-program
/// prompts are skipped (while `ConfirmClose::Always` and unsaved
/// SQLite/notebook checks are still honored).
pub fn window_requested(app: &mut Tern) -> bool {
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
		super::windows::close(app, false);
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

/// Whether a message box asks before quitting.
///
/// When attached to the session daemon, quitting detaches cleanly and leaves
/// all live programs and agents running mid-turn, so running-program prompts
/// are skipped while `ConfirmClose::Always` is still honored.
pub fn quit(app: &mut Tern) -> bool {
	let running = running(app, Target::Window);
	if !asks(app.session.settings.confirm_close, running.len()) {
		return false;
	}
	super::ask::quit_tern(app, &running);
	true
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
		Target::Window | Target::WindowEnd => {
			super::windows::close(app, target == Target::WindowEnd);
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

/// The locked session `target` belongs to, if it does: for
/// [`Target::WindowEnd`], any locked session in the window; a normal
/// [`Target::Window`] close only detaches, so locks do not block it.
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
		Target::WindowEnd => {
			return s.spaces.iter().map(|sp| sp.id).find(|&id| s.is_locked(id));
		},
		Target::Window => return None,
	};
	s.is_locked(space).then_some(space)
}

/// The busy programs a close could end. Detaching leaves them all running;
/// [`ConfirmClose::Always`] still asks even with an empty list.
pub(super) fn running(app: &Tern, target: Target) -> Vec<String> {
	let s = &app.session;
	if target == Target::Window && s.attached() {
		return Vec::new();
	}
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
		Target::Window | Target::WindowEnd => s.tabs.iter().flat_map(|t| t.blocks()).collect(),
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

	/// Closing a daemon-backed secondary window detaches its live PTY so a
	/// subsequent attach finds it still running, honors `ConfirmClose::Always`
	/// while skipping running-program prompts on detach, and lets explicit
	/// `Target::WindowEnd` refuse when locked and remove the session when
	/// unlocked.
	#[test]
	#[cfg(all(unix, desktop))]
	fn daemon_secondary_window_detaches_on_close_and_ends_on_window_end() {
		use std::{
			thread,
			time::{Duration, Instant},
		};

		use crate::daemon::{client::Client, wire::ClientKind};

		let dir = tempfile::tempdir().expect("tmp");
		let socket = crate::daemon::private_socket(dir.path());
		let served = socket.clone();
		stencil_thread::Builder::new("tern-guard-daemon", stencil_thread::Qos::User)
			.spawn(move || crate::daemon::serve(&served))
			.expect("daemon thread");

		let connect = |kind, key: &str| {
			let deadline = Instant::now() + Duration::from_secs(5);
			loop {
				match Client::connect_as(&socket, kind, key) {
					Ok(attached) => break attached,
					Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
				}
				thread::sleep(Duration::from_millis(5));
			}
		};

		let (script, _) = connect(ClientKind::Cli, "2");
		let attach_window = |key: &str, confirm_close: ConfirmClose| {
			let (client, welcome) = connect(ClientKind::Window, key);
			let conn = client.conn_id();
			let settings =
				Settings { shell: String::from("/bin/sh"), confirm_close, ..Default::default() };
			let mut session = Session::new(settings, dir.path().to_path_buf(), true);
			session.set_window_key(String::from(key));
			session.attach(client, welcome);
			session.set_wake(stencil_thread::Wake::Noop);
			(Tern::new(session), conn)
		};

		let wait_detached = |conn: u64| {
			let deadline = Instant::now() + Duration::from_secs(5);
			while script
				.inspect()
				.expect("inspect")
				.clients
				.iter()
				.any(|c| c.conn == conn)
			{
				assert!(Instant::now() < deadline, "window {conn} stayed attached");
				thread::sleep(Duration::from_millis(10));
			}
		};

		let (mut primary, _) = attach_window("", ConfirmClose::RunningPrograms);
		let (mut secondary, conn1) = attach_window("2", ConfirmClose::Always);
		let pane_id = secondary.session.new_agent_block(String::from("sleep 60"));
		assert!(
			secondary
				.session
				.pane(pane_id)
				.expect("live pane")
				.runs_program()
		);

		// `ConfirmClose::Always` is still honored on normal window close and
		// quit.
		assert!(window_requested(&mut secondary), "Always prompts on window close");
		assert!(quit(&mut secondary), "Always prompts on quit");
		assert_eq!(close(&mut secondary, Target::Window), Closing::Asking);

		// Under `RunningPrograms`, normal close detaches without prompting and
		// keeps the secondary window's live PTY alive in the daemon.
		secondary.session.settings.confirm_close = ConfirmClose::RunningPrograms;
		assert!(!quit(&mut secondary), "RunningPrograms skips quit prompt when attached");
		assert!(!window_requested(&mut secondary), "RunningPrograms detaches without prompting");
		wait_detached(conn1);

		let inspect = script.inspect().expect("inspect after detach");
		assert!(
			inspect
				.panes
				.iter()
				.any(|p| p.pane == pane_id && p.exited.is_none() && !p.hibernated),
			"detached secondary window kept its live PTY in the daemon"
		);

		// Reattaching to key "2" picks up the same live PTY.
		let (mut reattached, conn2) = attach_window("2", ConfirmClose::Never);
		assert_eq!(
			reattached.session.focus_id(),
			Some(pane_id),
			"reattached window resumed the surviving pane"
		);

		// Locked session blocks `Target::WindowEnd` but never blocks detach.
		let space = reattached.session.space;
		reattached.session.set_locked(space, true);
		assert_eq!(locked(&reattached, Target::Window), None);
		assert_eq!(close(&mut reattached, Target::WindowEnd), Closing::Refused);

		// Unlocking allows `Target::WindowEnd` to close the window and end its
		// PTY.
		reattached.session.set_locked(space, false);
		assert_eq!(close(&mut reattached, Target::WindowEnd), Closing::Closed);
		wait_detached(conn2);

		let deadline = Instant::now() + Duration::from_secs(5);
		while script
			.inspect()
			.expect("inspect after WindowEnd")
			.panes
			.iter()
			.any(|p| p.pane == pane_id)
		{
			assert!(Instant::now() < deadline, "WindowEnd did not end secondary window's PTY");
			thread::sleep(Duration::from_millis(10));
		}
		primary.session.close_window();
		script.shutdown(true).expect("stop private daemon");
	}
}
