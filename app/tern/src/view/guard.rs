//! Guards on closing: what ⌘W, ⌥⌘W, Close session, a middle-click on a tab
//! and the window's close button go through before they end programs.
//!
//! On desktop, ⌘W closes the window when it closes the last tab's last
//! pane ([`close_focused`]). ⌘W and ⌥⌘W also close an already empty window.
//!
//! A locked session ([`crate::session::Space::locked`], Lock session in the
//! palette and the session menus) refuses to close it or the tabs and
//! blocks it held when locked, with a toast. Otherwise
//! [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
//! says whether a dialog ([`super::ask::close`]) asks first: never,
//! when a program other than an idle shell is busy, when any program is
//! alive, or always. Closing a
//! window while others stay open ends its programs, unless someone views
//! them in a window elsewhere (the dialog says which), and it does not come
//! back ([`super::windows::close`]), so a locked session refuses it too;
//! closing the last window quits the app, whose programs keep running in
//! the daemon for the next launch, so the lock leaves it alone. Turning off
//! [`Settings::confirm_quit`](crate::settings::Settings::confirm_quit) skips
//! the program question only for a desktop quit (including closing the last
//! window) backed by the daemon. SQLite blocks with unwritten changes (or
//! in-memory data) ask Write / Discard / Cancel before any of these, the window
//! and quitting included
//! (`super::sqlite::guard_close`); notebooks with unsaved changes ask Save
//! / Don't Save / Cancel the same way (`super::notebook::guard_close`).
//! Files edited inside a git block ask the same way
//! (`super::git::editor::guard_close`), and the window's unsaved conflict
//! resolutions ask before they go (`super::git::dialog::guard_conflicts`).
//! Quitting asks about those of every window ([`super::windows::quit`]).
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
use crate::{layout::Node, limits::Limits, session::Pane, settings::ConfirmClose};

/// What is being closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
	/// Block `id`.
	Pane(u64),
	/// Block `id`, then the window if this closes its final tab.
	PaneThenWindow(u64),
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
	/// Closing was accepted without another question.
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
	// Git inline editors with unsaved changes ask Save / Don't Save / Cancel
	// first.
	if super::git::editor::guard_close(app, target) {
		return Closing::Asking;
	}
	// The window holds what was picked in conflicts not saved yet; closing a
	// block or tab keeps it.
	if matches!(target, Target::Window | Target::PaneThenWindow(_))
		&& super::git::dialog::guard_conflicts(
			app,
			super::git::dialog::AfterUnsaved::CloseTarget(target),
		) {
		return Closing::Asking;
	}
	let quitting = target == Target::Window && !super::windows::close_ends_sessions(app);
	if let Some(running) = confirmation(app, target, quitting) {
		super::ask::close(app, vec![target], &running);
		Closing::Asking
	} else if perform(app, target) {
		Closing::Closed
	} else {
		Closing::Asking
	}
}

/// Closes the focused pane, taking the desktop window with its final tab.
/// The quick terminal instead hides with a fresh shell (`super::quick`).
pub(super) fn close_focused(app: &mut Tern) {
	let s = &app.session;
	let target = s.focus_id().map(|id| {
		if cfg!(desktop)
			&& !app.is_quick()
			&& let [tab] = s.tabs.as_slice()
			&& tab.root == Node::Leaf(id)
			&& tab.sheets.is_empty()
		{
			Target::PaneThenWindow(id)
		} else {
			Target::Pane(id)
		}
	});
	close_or_window(app, target);
}

/// Closes `target`, else the window (the last one quits the app): ⌘W and
/// ⌥⌘W with no tab open. The web client and iOS have no window to close.
pub fn close_or_window(app: &mut Tern, target: Option<Target>) {
	let window = cfg!(any(target_os = "macos", target_os = "linux", windows));
	if let Some(target) = target.or_else(|| window.then_some(Target::Window)) {
		close(app, target);
	}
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
		.filter(|&t| {
			!super::sqlite::guard_close(app, t)
				&& !super::notebook::guard_close(app, t)
				&& !super::git::editor::guard_close(app, t)
		})
		.collect();
	if targets.is_empty() {
		return Closing::Asking;
	}
	let policy = app.session.settings.confirm_close;
	let running: Vec<String> = targets.iter().flat_map(|&t| running(app, t)).collect();
	let any_program = !running.is_empty()
		|| (policy == ConfirmClose::AnyProgram && targets.iter().any(|&t| has_program(app, t)));
	if asks(policy, running.len(), any_program) {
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

/// Programs to ask about. Quit leaves every window in the daemon, even
/// when closing just the requesting window would end its sessions.
fn confirmation(app: &Tern, target: Target, quitting: bool) -> Option<Vec<String>> {
	let policy = app.session.settings.confirm_close;
	if policy == ConfirmClose::Never {
		return None;
	}
	// Only quitting guarantees the daemon keeps the programs. When closing
	// one of several windows, even the last mirror can leave before the
	// daemon handles the close.
	if cfg!(desktop) && quitting && app.session.attached() && !app.session.settings.confirm_quit {
		return None;
	}
	let running = running(app, target);
	let any_program =
		!running.is_empty() || (policy == ConfirmClose::AnyProgram && has_program(app, target));
	asks(policy, running.len(), any_program).then_some(running)
}

/// Whether Quit asks about busy programs, after the unsaved databases
/// and notebooks have been settled.
pub fn quit(app: &mut Tern) -> bool {
	let Some(running) = confirmation(app, Target::Window, true) else {
		return false;
	};
	super::ask::quit_tern(app, &running);
	true
}

/// Gives tab `tab` resource limits `limits`, which restarts its programs
/// in a sandbox held to them: first asking, when busy programs would end
/// and [`Settings::confirm_close`](crate::settings::Settings::confirm_close)
/// asks about them.
pub fn limit(app: &mut Tern, tab: u64, limits: Limits) {
	// The restart leaves what its blocks were opened over alone.
	let running = app
		.session
		.tab_by_id(tab)
		.map_or_default(|tab| busy(app, blocks_in_tab(tab)));
	if !running.is_empty()
		&& asks(app.session.settings.confirm_close, running.len(), !running.is_empty())
	{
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
		Target::PaneThenWindow(_) | Target::Tab(_) | Target::Space(_)
			if super::file::guard_close(app, target) =>
		{
			return false;
		},
		Target::PaneThenWindow(id) => {
			let in_tab = app.session.tab_of(id).is_some();
			super::file::close_now(app, id);
			// A covered pane can return, a PiP can land, or a tab can have
			// opened while the close question was up. A deleted note or canvas
			// keeps the window while its toast offers Undo.
			if in_tab
				&& app.session.tabs.is_empty()
				&& !super::file::note_undo_pending(app)
				&& !super::canvas::undo_pending(app)
			{
				if !app.session.panes.is_empty() {
					// Parked panes can still be running.
					close(app, Target::Window);
				} else if let Some(space) = locked(app, Target::Window) {
					refuse_locked(app, space);
				} else {
					// The confirmation already covered everything that closed.
					perform(app, Target::Window);
				}
			}
			return true;
		},
		Target::Tab(id) => {
			let s = &mut app.session;
			if let Some(index) = s.tab_index(id) {
				s.close_tab(index);
			}
		},
		Target::Space(id) => app.session.close_space(id),
		Target::Window => {
			if super::windows::quit::instead_of_closing(app) {
				app.render();
				return false;
			}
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
/// programs or `any_program` live program (busy or idle).
const fn asks(policy: ConfirmClose, running: usize, any_program: bool) -> bool {
	match policy {
		ConfirmClose::Never => false,
		ConfirmClose::RunningPrograms => running > 0,
		ConfirmClose::AnyProgram => any_program,
		ConfirmClose::Always => true,
	}
}

/// The locked session `target` belongs to, if it does: for the window, a
/// locked session of its own when closing it ends its sessions
/// ([`super::windows::close_ends_sessions`]).
fn locked(app: &Tern, target: Target) -> Option<u64> {
	let s = &app.session;
	let space = match target {
		Target::Pane(id) | Target::PaneThenWindow(id) => {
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
		Target::Window => return None,
	};
	s.is_locked(space).then_some(space)
}

/// The labels of the busy programs ([`Pane::runs_program`]) closing
/// `target` would end (for the last window, and one viewed elsewhere: that
/// it would leave running).
pub(super) fn running(app: &Tern, target: Target) -> Vec<String> {
	busy(app, blocks(app, target))
}

/// The labels of the busy programs of `blocks`.
fn busy(app: &Tern, blocks: Vec<u64>) -> Vec<String> {
	blocks
		.into_iter()
		.filter_map(|id| app.session.pane(id))
		.filter(|p| p.runs_program())
		.map(Pane::label)
		.collect()
}

/// Whether closing `target` would end any live program (busy or idle).
fn has_program(app: &Tern, target: Target) -> bool {
	let s = &app.session;
	blocks(app, target)
		.into_iter()
		.filter_map(|id| s.pane(id))
		.any(Pane::has_process)
}

/// The blocks closing `target` closes (for the window: all of them).
pub(super) fn blocks(app: &Tern, target: Target) -> Vec<u64> {
	let s = &app.session;
	match target {
		// A tab's only block takes the tab, and the shell hidden in it, along.
		Target::Pane(id) | Target::PaneThenWindow(id) => s
			.tabs
			.iter()
			.find(|t| t.root == Node::Leaf(id) && t.pips.is_empty())
			.and_then(|t| t.terminal_glimpse)
			.map_or_else(|| vec![id], |shell| vec![id, shell]),
		Target::Tab(id) => s.tab_by_id(id).map_or_default(|tab| {
			let mut blocks = blocks_in_tab(tab);
			// The parked blocks its own were opened over close with it.
			blocks.extend(tab.root.leaves().into_iter().flat_map(|leaf| {
				let under = |&id: &u64| s.covered(id).filter(|&under| s.parked(under));
				std::iter::successors(Some(leaf), under).skip(1)
			}));
			blocks
		}),
		Target::Space(id) => s
			.tabs
			.iter()
			.filter(|t| t.space == id)
			.flat_map(blocks_in_tab)
			.chain(
				s.space_of(id)
					.into_iter()
					.flat_map(|space| space.park.cards()),
			)
			.collect(),
		// Parked blocks too: no tab holds those.
		Target::Window => s.panes.iter().map(|p| p.id).collect(),
	}
}

/// Closing the whole tab also ends its shell, even while the Glimpse is hidden.
fn blocks_in_tab(tab: &crate::session::Tab) -> Vec<u64> {
	let mut blocks = tab.blocks();
	blocks.extend(tab.terminal_glimpse);
	blocks
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		session::Session,
		settings::{ConfirmClose, Settings},
		view::commands::Command,
	};

	/// A window under `policy`.
	fn app_with(policy: ConfirmClose) -> Tern {
		let settings =
			Settings { shell: String::from("/bin/sh"), confirm_close: policy, ..Default::default() };
		Tern::new(Session::new(settings, std::env::temp_dir(), true))
	}

	/// A window closing without asking ([`ConfirmClose::Never`]).
	fn app() -> Tern {
		app_with(ConfirmClose::Never)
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
			Command::CloseTab.run(&mut app);
			assert!(app.session.tabs.is_empty());
			assert!(!app.close_window, "explicitly closing a tab leaves the empty state");
			command.run(&mut app);
			assert_eq!(
				app.close_window,
				window,
				"{}: with no tab open, the window closes",
				command.id()
			);
		}
	}

	/// A closed note's Undo never runs out in a window that closed.
	#[test]
	fn closing_the_window_deletes_a_note_closed_within_its_undo() {
		let mut app = app();
		let note = super::super::file::seeded_note(&mut app, String::from("groceries"))
			.expect("this machine is attached");
		assert_eq!(close(&mut app, Target::Pane(note)), Closing::Closed);
		assert!(super::super::file::note_undo_pending(&app), "the note waits out its Undo");
		super::super::windows::close(&mut app);
		assert!(!super::super::file::note_undo_pending(&app), "the note went with the window");
	}

	#[test]
	fn any_program_closes_a_browser_block_at_once() {
		let mut app = app_with(ConfirmClose::AnyProgram);
		let page = app
			.session
			.new_browser("https://example.com/", crate::view::file::Where::Tab);
		assert_eq!(close(&mut app, Target::Pane(page)), Closing::Closed);
		assert!(app.session.pane(page).is_none());

		let page = app
			.session
			.new_browser("https://example.org/", crate::view::file::Where::Tab);
		let tab = app.session.tabs[app.session.tab_of(page).expect("browser tab")].id;
		assert_eq!(close_tabs(&mut app, &[tab]), Closing::Closed);
		assert!(app.session.tab_by_id(tab).is_none());
	}

	#[test]
	fn any_program_asks_for_an_idle_shell_and_an_idle_agent() {
		let mut app = app_with(ConfirmClose::AnyProgram);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let shell = app.session.focus_id().expect("initial shell");
		assert!(!app.session.pane(shell).expect("shell").runs_program());
		assert_eq!(close(&mut app, Target::Pane(shell)), Closing::Asking);
		assert!(app.session.pane(shell).is_some(), "idle shell stays until confirmed");
		let layer = app.ui.query_all(".mdl-layer").expect("dialog selector")[0];
		let text = app.ui.text_content(layer);
		let shells_end = tr!("stage.ask.shells_end");
		assert!(text.contains(&*shells_end), "expected idle detail, got {text:?}");
		assert!(!text.contains("is running"), "idle shell must not claim to be running: {text:?}");

		let mut agent_app = app_with(ConfirmClose::AnyProgram);
		let agent = agent_app.session.focus_id().expect("initial block");
		let pane = agent_app.session.pane_mut(agent).expect("agent pane");
		pane.agent.command = Some(String::from("omp"));
		pane.commands.running = Some(crate::session::Running {
			line:    String::from("omp"),
			started: web_time::Instant::now(),
		});
		assert!(!pane.runs_program(), "omp between turns is idle");
		assert_eq!(close(&mut agent_app, Target::Pane(agent)), Closing::Asking);
		assert!(agent_app.session.pane(agent).is_some());
		let layer = agent_app
			.ui
			.query_all(".mdl-layer")
			.expect("dialog selector")[0];
		let text = agent_app.ui.text_content(layer);
		assert!(text.contains(&*tr!("stage.ask.agents_end")), "the agent ends too: {text:?}");
		assert!(!text.contains("is running"), "an idle agent is not busy: {text:?}");
	}

	#[test]
	fn any_program_asks_for_a_sessions_parked_shell() {
		let mut app = app_with(ConfirmClose::AnyProgram);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let space = app.session.space;
		let shell = app.session.focus_id().expect("initial shell");
		assert!(app.session.park_pane(shell));
		assert!(app.session.tabs.is_empty());
		assert_eq!(close(&mut app, Target::Space(space)), Closing::Asking);
		let press = |app: &mut Tern, button: &str| {
			let button = *app
				.ui
				.query_all(button)
				.expect("selector")
				.last()
				.expect("button");
			assert!(app.ui.click(button));
			app.drain_deferred();
		};
		press(&mut app, ".mdl-cancel");
		assert!(app.session.parked(shell), "Cancel keeps it");
		assert_eq!(close(&mut app, Target::Space(space)), Closing::Asking);
		press(&mut app, ".mdl-go");
		assert!(app.session.pane(shell).is_none(), "Close ends it");
	}

	#[test]
	fn any_program_asks_for_the_shell_under_a_tabs_block() {
		let mut app = app_with(ConfirmClose::AnyProgram);
		let shell = app.session.focus_id().expect("initial shell");
		let page = app
			.session
			.new_browser("https://example.com/", crate::view::file::Where::Over(shell));
		assert!(app.session.parked(shell));
		let tab = app.session.tab().expect("its tab").id;
		assert_eq!(close(&mut app, Target::Tab(tab)), Closing::Asking);
		assert_eq!(close(&mut app, Target::Pane(page)), Closing::Closed);
		assert_eq!(app.session.focus_id(), Some(shell), "the page alone gives its slot back");
	}

	#[test]
	fn any_program_asks_for_a_tab_with_a_page_beside_a_shell() {
		let mut app = app_with(ConfirmClose::AnyProgram);
		let shell = app.session.focus_id().expect("initial shell");
		let page = app
			.session
			.new_browser("https://example.com/", crate::view::file::Where::Beside);
		let tab = app.session.tab().expect("shared tab").id;
		assert_eq!(close(&mut app, Target::Tab(tab)), Closing::Asking);
		assert!(app.session.tab_by_id(tab).is_some());
		assert_eq!(close_tabs(&mut app, &[tab]), Closing::Asking);
		assert_eq!(close(&mut app, Target::Pane(page)), Closing::Closed);
		assert!(app.session.pane(page).is_none());
		assert!(app.session.pane(shell).is_some());
	}

	#[test]
	fn any_program_closes_an_exited_program_at_once() {
		let mut app = app_with(ConfirmClose::AnyProgram);
		let shell = app.session.focus_id().expect("initial shell");
		app.session.pane_mut(shell).expect("shell").exited = Some(0);
		assert_eq!(close(&mut app, Target::Pane(shell)), Closing::Closed);
		assert!(app.session.pane(shell).is_none());
	}
}
