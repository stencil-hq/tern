//! The session daemon in the window: replacing a stale one, restarting an
//! outdated one or, on macOS, one under a stale code identity.
//!
//! Only a daemon from before protocol 12 hangs up on the window's hello
//! ([`Session::stale_daemon`]): [`ask`] opens a native dialog and
//! [`dialog`] answers it. Replace stops the old daemon and starts this
//! build's, which restores its sessions ([`Session::replace_daemon`]); Keep
//! runs the window's panes in the window ([`Session::keep_stale_daemon`]).
//! A Tern that Restart to Update started replaces it without asking: its
//! user already chose to update.
//!
//! A daemon of another build, or of an older protocol level, serves the
//! window and keeps its programs running ([`Session::daemon_outdated`]), but
//! starts new panes with its own build's code: its shell integration, its
//! `TERM_PROGRAM_VERSION`. [`offer`] has a packaged window upgrade it as
//! soon as it attaches when nothing is lost by it
//! ([`Session::restart_probe`]: from protocol 13 on Unix the
//! daemon becomes this build in place, and from protocol 67 on macOS it
//! hands everything to a new daemon process of this build; either way every
//! program keeps running), the way an update finishes. Otherwise an older
//! daemon stops and this build's
//! restores what it saved, as does on Windows any daemon, and on macOS one a
//! Tern spawned itself, which Tern's launch agent replaces (else the app
//! stays "Running in Background" in the Dock after it quits): a Tern that
//! Restart to Update started restarts it all the same when no program would
//! end, else a dialog asks at
//! every launch until it is restarted (a development build offers it once
//! per window in a persistent card instead). The
//! palette's Restart session daemon (listed whenever the daemon can become
//! this build, [`restartable`], outdated or not) runs [`restart`]
//! ([`Session::restart_daemon`]), which asks first when programs would end
//! and something would be lost. New Window stays shut beside an outdated
//! daemon ([`refuse_window`] offers the restart instead).
//!
//! A restart ends programs only with its user's word or when nothing is
//! lost ([`Programs`]): one that promised, or did not say, that everything
//! keeps running only ever upgrades in place. A daemon that can't (its
//! handoff failed, it timed out) runs on unchanged with the window
//! attached; a toast says why, and a dialog offers the restart that ends
//! its programs.
//!
//! On macOS a daemon process keeps the code identity it started with, even
//! once it became this build in place, and macOS privacy (TCC) holds it
//! against every program it starts: after an update replaced Tern, they are
//! refused Documents and other folders. `renew` shows a card at the foot
//! of the banner stack while the attached daemon runs under another
//! identity than this window (`Session::daemon_other_identity`): its
//! Restart stops it and starts this build's, asking first when programs
//! would end; Later puts it away in this window. Handing the programs to a
//! new process would not do: a program answers to macOS privacy as the
//! process that started it, so the old one would stay behind for them
//! under the identity refused.
//!
//! [`Session::stale_daemon`]: crate::session::Session::stale_daemon
//! [`Session::replace_daemon`]: crate::session::Session::replace_daemon
//! [`Session::keep_stale_daemon`]: crate::session::Session::keep_stale_daemon
//! [`Session::daemon_outdated`]: crate::session::Session::daemon_outdated
//! [`Session::restart_probe`]: crate::session::Session::restart_probe
//! [`Session::restart_daemon`]: crate::session::Session::restart_daemon

use std::sync::atomic::{AtomicBool, Ordering};

use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_ui::{NodeId, ui};
use stencil_window::system::{DialogResult, MessageBox, MessageKind};
use tern_icons::Icon;

use super::Tern;
use crate::daemon::client::Programs;

/// Asks once whether to replace the older daemon
/// [`Session::stale_daemon`](crate::session::Session::stale_daemon) names;
/// after Restart to Update, replaces it at once.
pub fn ask(app: &mut Tern) {
	super::file::open_held(app);
	#[cfg(desktop)]
	super::session_link::open_held(app);
	if let Some(why) = app.session.take_kept()
		&& restartable(app)
		&& (!app.daemon_ux.fallback_update || outdated(app))
	{
		let intent = if app.daemon_ux.fallback_update {
			Intent::Update
		} else {
			Intent::Restart
		};
		ask_ending(app, intent, Some(&why));
	}
	poll_probe(app);
	if app.daemon_ux.asking {
		return;
	}
	if app.session.daemon.stale.is_none() {
		return;
	}
	#[cfg(hosts)]
	if crate::update::restarted() {
		app.session.replace_daemon();
		app.render();
		return;
	}
	let detail = String::from(
		"It is from an older Tern that cannot read this window's hello, so they cannot talk. \
		 Replacing it restarts every program it runs: omp sessions resume, agents and editors start \
		 again, other panes come back as shells with their scrollback. Keeping it runs this \
		 window's programs in the window, and they end when it closes.",
	);
	app.daemon_ux.asking = true;
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.replace_the_session_daemon_from_an_older").into_owned(),
		detail:   Some(detail),
		buttons:  vec![
			tr!("stage.daemon.replace").into_owned(),
			tr!("stage.daemon.keep").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	crate::view::ask::message_box_then(app, question, |app: &mut Tern, result| {
		app.daemon_ux.asking = false;
		match result {
			DialogResult::Message { button: 0, .. } => app.session.replace_daemon(),
			_ => app.session.keep_stale_daemon(),
		}
		app.render();
	});
}

/// Whether to offer restarting this machine's daemon: it is another build
/// than this window's, and this window is the build installed (a window an
/// update left behind would downgrade it).
pub fn outdated(app: &Tern) -> bool {
	#[cfg(hosts)]
	if super::update::behind(app) {
		return false;
	}
	app.session.daemon_outdated()
}

/// Whether the palette offers [`restart`].
///
/// It does when this machine's daemon can become
/// this build ([`Session::daemon_restartable`]), and this window is the build
/// installed. Unlike [`outdated`], also when it already runs this build.
///
/// [`Session::daemon_restartable`]: crate::session::Session::daemon_restartable
pub fn restartable(app: &Tern) -> bool {
	#[cfg(hosts)]
	if super::update::behind(app) {
		return false;
	}
	app.daemon_ux.probe.is_none() && app.session.daemon_restartable()
}

/// The process asked [`offer`]'s question already: its windows ask once per
/// launch.
static ASKED: AtomicBool = AtomicBool::new(false);

/// What a window does about an outdated daemon ([`upgrade`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upgrade {
	/// Restarts it at once, doing to its programs only this.
	Now(Programs),
	/// Asks whether to restart it, in a dialog at every launch.
	Ask,
	/// Offers to restart it in a persistent card.
	Offer,
}

/// What a window does about an outdated daemon.
///
/// A packaged window (`packaged`) restarts it at once when every program
/// keeps running (`keeps_programs`), the way an update finishes, keeping
/// them ([`Programs::Keep`]), or after Restart to Update (`restarted`: its
/// user chose to update) when the restart loses nothing it runs
/// (`loses_nothing`, which asks the daemon: called only then), which may
/// end them ([`Programs::MayEnd`]). Otherwise it asks. A development build
/// only offers it in a card: its executable is a checkout's, which the
/// daemon should not come to run unasked, and one attaching to an installed
/// Tern's daemon is routine.
fn upgrade(
	packaged: bool,
	keeps_programs: bool,
	restarted: bool,
	loses_nothing: impl FnOnce() -> bool,
) -> Upgrade {
	if !packaged {
		Upgrade::Offer
	} else if keeps_programs {
		Upgrade::Now(Programs::Keep)
	} else if restarted && loses_nothing() {
		Upgrade::Now(Programs::MayEnd)
	} else {
		Upgrade::Ask
	}
}

/// What a restart whose user was told whether programs keep running
/// (`keeps_programs`, what the dialog said) may do to them.
const fn told(keeps_programs: bool) -> Programs {
	if keeps_programs {
		Programs::Keep
	} else {
		Programs::MayEnd
	}
}

/// What a restart whose user was told nothing about its programs may do
/// to them ([`restart`]): keep them where the daemon becomes this build in
/// place (`keeps_programs`), else end them when that loses nothing
/// (`loses_nothing`, which asks the daemon: called only then). `None`: its
/// user is asked first.
fn untold(keeps_programs: bool, loses_nothing: impl FnOnce() -> bool) -> Option<Programs> {
	if keeps_programs {
		Some(Programs::Keep)
	} else if loses_nothing() {
		Some(Programs::MayEnd)
	} else {
		None
	}
}

/// Upgrades or offers to restart an outdated daemon, once it is outdated
/// (`upgrade` decides which).
///
/// A packaged build's question is a dialog, asked
/// by the first window to get here at every launch until the daemon runs
/// this build; Later leaves the palette's Restart session daemon. A
/// development build's windows offer [`restart`] in a card instead.
pub fn offer(app: &mut Tern) {
	// A restart or redial temporarily makes even the old daemon ineligible.
	// Keep the offer and any pending Restart until we know what came back.
	let waiting = app.session.restarting_daemon() || app.session.redialling_daemon();
	let refresh = stale_notice(app);
	if let Some(notice) = app.daemon_ux.notice {
		app.ui.set_attr(notice.slot, "hidden", waiting || refresh);
	}
	if waiting {
		return;
	}
	let outdated = outdated(app);
	if !outdated {
		dismiss_offer(app);
	}
	if app.daemon_ux.probe.is_some() {
		return;
	}
	let offered = std::mem::replace(&mut app.daemon_ux.offered, outdated);
	if !outdated || (offered && !refresh) {
		return;
	}
	#[cfg(hosts)]
	let restarted = crate::update::restarted();
	#[cfg(not(hosts))]
	let restarted = false;
	probe(app, Intent::Upgrade { restarted });
}

/// The question to answer after inspecting the running daemon.
#[derive(Clone, Copy)]
enum Intent {
	Upgrade {
		restarted: bool,
	},
	Restart,
	/// Restart requested to finish an update, only while still outdated.
	Update,
	#[cfg(target_os = "macos")]
	Renew,
}

/// While redialling, retain only what the user asked to do.
pub struct Probe {
	intent:     Intent,
	inspection: Option<Inspection>,
}

/// A question about one connection only: never apply permission to stop
/// programs to a different daemon than the one the worker inspected.
struct Inspection {
	incarnation: u64,
	phase:       Phase,
	/// Preserve the command generations from the offer through both phases.
	idle_panes:  Option<Vec<(u64, u64)>>,
}

enum Phase {
	/// The launch window can attach before its first screens arrive.
	Mirrors {
		until: f64,
	},
	Worker(flume::Receiver<(bool, bool)>),
}

/// A missing screen must not hold up the question or other windows forever.
const MIRROR_WAIT_MS: f64 = 5_000.0;

/// A shell can be busy without a foreground child (e.g. a PowerShell
/// built-in). One such pane rules out an unattended stop, even if nothing
/// changes during the daemon's inspection.
fn idle_panes(session: &crate::session::Session) -> impl Iterator<Item = Option<(u64, u64)>> {
	use crate::session::hosts;
	session
		.panes
		.iter()
		.filter(|pane| hosts::host_of(pane.id) == hosts::LOCAL)
		.map(|pane| {
			// A shell-launched omp may publish its session before its
			// first status. Only the daemon can confirm a quiet, resumable
			// foreground agent; it also rejects a shell running a built-in.
			let inspectable = !pane.busy() || (!pane.working() && pane.omp_session().is_some());
			(!pane.waking && !pane.handing_over() && inspectable && !pane.agent.pending)
				.then_some((pane.id, pane.commands.generation))
		})
}

/// Losing the link clears the running command. Until the new screen is
/// applied, an idle-looking shell may still be executing a built-in.
/// An off-screen sleeping pane deliberately has no mirror.
fn pending_mirrors(session: &crate::session::Session) -> bool {
	use crate::session::hosts;
	let Some(client) = session
		.host(hosts::LOCAL)
		.and_then(|host| host.link.client())
	else {
		return false;
	};
	session.panes.iter().any(|pane| {
		hosts::host_of(pane.id) == hosts::LOCAL
			&& pane.body.is_program()
			&& !session.waiting_for_remote(pane.id)
			&& !pane.hibernated
			&& pane.exited.is_none()
			&& (pane.error.is_none() || pane.program_lost || pane.term.is_some())
			&& {
				let id = hosts::native(pane.id);
				!client.in_sync(id) || client.screen_waits(id)
			}
	})
}

/// The daemon checks one pane after another. Its answer holds only if
/// every local pane is still idle and no new command or pane appeared.
fn unchanged(session: &crate::session::Session, began: Option<&[(u64, u64)]>) -> bool {
	began.is_some_and(|panes| idle_panes(session).eq(panes.iter().copied().map(Some)))
}

fn still_idle(session: &crate::session::Session, began: Option<&[(u64, u64)]>) -> bool {
	unchanged(session, began) && !pending_mirrors(session)
}

fn incarnation(app: &Tern) -> Option<u64> {
	app.session
		.host(crate::session::hosts::LOCAL)
		.map(|local| local.link.incarnation)
}

fn probe(app: &mut Tern, intent: Intent) {
	let check_idle = match intent {
		Intent::Upgrade { restarted } => {
			restarted && crate::commit().is_some() && app.session.restart_checks_idle(false)
		},
		_ => true,
	};
	start_probe(app, intent, check_idle);
}

fn start_probe(app: &mut Tern, intent: Intent, check_idle: bool) {
	if !restartable(app) {
		return;
	}
	let Some(incarnation) = incarnation(app) else {
		return;
	};
	let mut idle_panes = if check_idle && !super::windows::restoring(app) {
		idle_panes(&app.session).collect::<Option<Vec<_>>>()
	} else {
		None
	};
	if idle_panes.is_some() && pending_mirrors(&app.session) {
		// Only Restart to Update waits. An explicit request still asks
		// before stopping a program whose state we can't yet establish.
		if matches!(intent, Intent::Upgrade { restarted: true }) {
			let until = app.ui.now + MIRROR_WAIT_MS;
			app.ui.wake_at(until);
			let phase = Phase::Mirrors { until };
			let inspection = Some(Inspection { incarnation, phase, idle_panes });
			app.daemon_ux.probe = Some(Probe { intent, inspection });
			return;
		}
		idle_panes = None;
	}
	inspect(app, intent, incarnation, idle_panes);
}

fn inspect(app: &mut Tern, intent: Intent, incarnation: u64, idle_panes: Option<Vec<(u64, u64)>>) {
	let wake = app.session.waker();
	let (tx, rx) = flume::bounded(1);
	#[cfg(target_os = "macos")]
	let end = matches!(intent, Intent::Renew);
	#[cfg(not(target_os = "macos"))]
	let end = false;
	let inspect = app.session.restart_probe(idle_panes.is_some(), end);
	let started = stencil_thread::Builder::new("tern-daemon-probe", stencil_thread::Qos::User)
		.spawn(move || {
			if tx.send(inspect()).is_ok() {
				wake.wake();
			}
		});
	match started {
		Ok(_) => {
			let inspection = Some(Inspection { incarnation, phase: Phase::Worker(rx), idle_panes });
			app.daemon_ux.probe = Some(Probe { intent, inspection });
		},
		Err(error) => {
			tracing::warn!(%error, "cannot inspect the session daemon");
			// Unknown means ask, never an unattended stop.
			decide(app, intent, false, false);
		},
	}
}

/// A reconnect invalidates the inspection and any permission to end
/// programs, not the request. Inspect the current daemon from scratch.
fn reconsider(app: &mut Tern, intent: Intent) {
	if app.session.redialling_daemon() {
		app.daemon_ux.probe = Some(Probe { intent, inspection: None });
		return;
	}
	match intent {
		Intent::Upgrade { .. } | Intent::Update if !outdated(app) => return,
		#[cfg(target_os = "macos")]
		Intent::Renew if !app.session.daemon_other_identity() => return,
		_ => {},
	}
	// Reattaching may already have started an automatic upgrade check.
	// An explicit Restart takes precedence over that once-per-launch offer.
	if app
		.daemon_ux
		.probe
		.as_ref()
		.is_some_and(|p| matches!(p.intent, Intent::Upgrade { .. }))
	{
		app.daemon_ux.probe = None;
	}
	// A sibling window may still be disconnected. Its programs are
	// invisible to this connection, so recheck handoff only and ask
	// again before any restart that would stop programs.
	start_probe(app, intent, false);
}

fn poll_probe(app: &mut Tern) {
	if let Some(probe) = &mut app.daemon_ux.probe
		&& app.session.redialling_daemon()
	{
		probe.inspection = None;
		return;
	}
	let Some(mut probe) = app.daemon_ux.probe.take() else {
		return;
	};
	let intent = probe.intent;
	let Some(check) = probe
		.inspection
		.as_mut()
		.filter(|check| incarnation(app) == Some(check.incarnation))
	else {
		reconsider(app, intent);
		return;
	};
	if !restartable(app)
		|| (matches!(intent, Intent::Upgrade { .. } | Intent::Update) && !outdated(app))
	{
		return;
	}
	let (keeps, idle) = match &check.phase {
		Phase::Mirrors { until } => {
			// Never wait out a command or grant permission based on a
			// fresh baseline after the original panes changed.
			let eligible = app.ui.now < *until
				&& !super::windows::restoring(app)
				&& unchanged(&app.session, check.idle_panes.as_deref());
			if eligible && pending_mirrors(&app.session) {
				app.daemon_ux.probe = Some(probe);
				return;
			}
			let panes = check.idle_panes.take().filter(|_| eligible);
			inspect(app, intent, check.incarnation, panes);
			return;
		},
		Phase::Worker(rx) => match rx.try_recv() {
			Ok(answer) => answer,
			Err(flume::TryRecvError::Empty) => {
				app.daemon_ux.probe = Some(probe);
				return;
			},
			Err(flume::TryRecvError::Disconnected) => (false, false),
		},
	};
	let idle = idle && still_idle(&app.session, check.idle_panes.as_deref());
	decide(app, intent, keeps, idle);
}

fn decide(app: &mut Tern, intent: Intent, keeps: bool, idle: bool) {
	match intent {
		Intent::Upgrade { restarted } => {
			match upgrade(crate::commit().is_some(), keeps, restarted, || idle) {
				Upgrade::Now(programs) => {
					tracing::info!(?programs, restarted, "restarting the outdated session daemon");
					restart_with(app, programs, Intent::Update);
				},
				Upgrade::Ask if !ASKED.swap(true, Ordering::Relaxed) => ask_restart(app, keeps),
				Upgrade::Ask => {},
				Upgrade::Offer => offer_restart(app, keeps),
			}
		},
		Intent::Restart | Intent::Update => {
			// A pending click may have supplied the first inspection of
			// a replacement daemon. Keep its offer true even after Cancel.
			if stale_notice(app) && outdated(app) {
				offer_restart(app, keeps);
			}
			match untold(keeps, || idle) {
				Some(programs) => restart_with(app, programs, intent),
				None => ask_ending(app, intent, None),
			}
		},
		#[cfg(target_os = "macos")]
		Intent::Renew if idle => renew_now(app),
		#[cfg(target_os = "macos")]
		Intent::Renew => ask_renew(app),
	}
}

/// The card and dialog both explain how to restart after choosing Later.
fn restart_detail(keeps_programs: bool) -> String {
	let ends = if keeps_programs {
		tr!("stage.daemon.keeps_everything")
	} else {
		tr!("stage.daemon.restarts_shells")
	};
	let command = tr!("core.commands.restart_session_daemon");
	tr!("stage.daemon.restart_detail", ends = &ends, command = &command)
}

/// The update card and what it promised about running programs.
#[derive(Clone, Copy)]
pub struct UpdateNotice {
	slot:           NodeId,
	incarnation:    Option<u64>,
	keeps_programs: bool,
}

fn stale_notice(app: &Tern) -> bool {
	app.daemon_ux
		.notice
		.is_some_and(|notice| notice.incarnation != incarnation(app))
}

/// Patch only mounted cards, without starting a new probe or undoing Later.
pub(super) fn locale_changed(app: &mut Tern) {
	if let Some(notice) = app.daemon_ux.notice
		&& notice.incarnation == incarnation(app)
	{
		offer_restart(app, notice.keeps_programs);
	}
}

/// Keep the action available without a timer. The user may have started
/// programs since the offer: honor a promise to keep them, otherwise
/// check again and ask before ending anything.
fn offer_restart(app: &mut Tern, keeps_programs: bool) {
	let slot = mount_notice(app, &restart_detail(keeps_programs), dismiss_offer, move |app| {
		if outdated(app) {
			if keeps_programs && !stale_notice(app) {
				restart_with(app, Programs::Keep, Intent::Update);
			} else {
				probe(app, Intent::Update);
			}
		}
	});
	app.ui.add_class(slot, "tn-daemon-update");
	app.ui.set_attr(
		slot,
		"hidden",
		app.session.restarting_daemon() || app.session.redialling_daemon(),
	);
	app.daemon_ux.notice =
		Some(UpdateNotice { slot, incarnation: incarnation(app), keeps_programs });
}

fn dismiss_offer(app: &mut Tern) {
	if app
		.daemon_ux
		.probe
		.as_ref()
		.is_some_and(|p| matches!(p.intent, Intent::Update | Intent::Upgrade { .. }))
	{
		app.daemon_ux.probe = None;
	}
	if let Some(notice) = app.daemon_ux.notice.take()
		&& app.ui.contains(notice.slot)
	{
		release_focus(app, notice.slot);
		app.ui.remove(notice.slot);
	}
}

/// A notice that leaves or yields its place must also give back the keys.
pub(super) fn release_focus(app: &mut Tern, slot: NodeId) {
	if app.ui.matches(slot, ":focus-within") {
		super::tabbar::escape_chrome(app);
	}
}

/// A different window may replace the daemon while the question is open.
/// Permission to end programs applies only to the connection we asked about.
fn confirm_restart(
	app: &mut Tern,
	question: MessageBox,
	intent: Intent,
	then: impl FnOnce(&mut Tern, bool) + 'static,
) {
	let target = incarnation(app);
	crate::view::ask::message_box_then(app, question, move |app, result| {
		let restart = matches!(result, DialogResult::Message { button: 0, .. });
		let current = target.is_some() && incarnation(app) == target;
		then(app, restart && current);
		if restart && !current {
			reconsider(app, intent);
		}
	});
}

/// Asks whether to restart the outdated daemon (`keeps_programs`: its
/// programs keep running, as it says).
fn ask_restart(app: &mut Tern, keeps_programs: bool) {
	let detail = restart_detail(keeps_programs);
	let question = MessageBox {
		kind:     MessageKind::Info,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.restart_the_session_daemon_to_finish_updating").into_owned(),
		detail:   Some(detail),
		buttons:  vec![
			tr!("stage.daemon.restart").into_owned(),
			tr!("stage.daemon.later").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	confirm_restart(app, question, Intent::Update, move |app, restart| {
		if restart {
			restart_with(app, told(keeps_programs), Intent::Update);
		}
	});
}

/// Asks whether to restart the daemon and end its programs, which it
/// can't become this build without (`kept`: why keeping them just failed);
/// Restart does it ([`Programs::MayEnd`]).
fn ask_ending(app: &mut Tern, intent: Intent, kept: Option<&str>) {
	let ends = tr!("stage.daemon.restarts_shells");
	let detail = if let Some(why) = kept {
		format!(
			"It couldn't switch to this build and keep them ({why}), so it kept running as it was. \
			 {ends}"
		)
	} else {
		tr!("stage.daemon.it_can_t_switch_to_this_build", ENDS = ends,)
	};
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.restart_the_session_daemon_and_end_its").into_owned(),
		detail:   Some(detail),
		buttons:  vec![
			tr!("stage.daemon.restart").into_owned(),
			tr!("stage.daemon.cancel").into_owned(),
		],
		// Cancel: the Return that chose the restart can't also end them.
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	confirm_restart(app, question, intent, move |app, restart| {
		if restart {
			restart_with(app, Programs::MayEnd, intent);
		}
	});
}

/// Says New Window can't open beside the outdated daemon (it would not keep
/// the window's sessions apart) and offers [`restart`] in a toast, standing
/// in for [`offer`]'s question.
pub fn refuse_window(app: &mut Tern) {
	app.daemon_ux.offered = true;
	stencil_kit::toast_action(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("stage.daemon.couldn_t_open_a_new_window"),
		&tr!("stage.daemon.the_session_daemon_runs_an_older_tern_2"),
		&tr!("stage.daemon.restart"),
		"",
		|doc| super::defer(doc, restart),
	);
}

/// Restarts the daemon as this build's, its user told nothing about its
/// programs.
///
/// The palette's Restart session daemon, [`refuse_window`]'s and other
/// toasts: in place keeping them, else ending them only when that loses
/// nothing ([`untold`]), else asking first ([`ask_ending`]).
pub fn restart(app: &mut Tern) {
	probe(app, Intent::Restart);
}

/// Restarts the daemon as this build's, doing to its programs only what
/// `programs` allows; when it could only keep them and the daemon could
/// not become this build in place, offers the restart that ends them
/// ([`ask_ending`]).
fn restart_with(app: &mut Tern, programs: Programs, intent: Intent) {
	if restartable(app) {
		app.daemon_ux.fallback_update = matches!(intent, Intent::Update);
		app.session.restart_daemon(programs);
		app.render();
	}
}

/// The card offering to restart a daemon whose code identity macOS privacy
/// holds against its programs ([`renew`]).
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub struct Renew {
	/// The card's slot at the foot of the banner stack, while it shows.
	slot:   Option<NodeId>,
	/// Later: it stays away in this window.
	later:  bool,
	/// The question whether to end the programs is open.
	asking: bool,
}

/// Shows or takes down the card saying this machine's daemon runs under
/// another code identity than this window, so macOS privacy refuses its
/// programs Documents and other folders.
///
/// A packaged window of the build installed shows it while
/// [`Session::daemon_other_identity`] holds and Later was not chosen; a
/// restart that stops the daemon takes it down. Post-layout placement keeps
/// it under Carly with the banners ([`super::banners::place`]).
///
/// [`Session::daemon_other_identity`]: crate::session::Session::daemon_other_identity
#[cfg(target_os = "macos")]
pub fn renew(app: &mut Tern) {
	let shows = !app.daemon_ux.renew.later
		&& crate::commit().is_some()
		&& !super::update::behind(app)
		&& app.session.daemon_other_identity();
	match app.daemon_ux.renew.slot {
		None if shows => {
			app.daemon_ux.renew.slot = Some(mount_renew(app));
		},
		Some(slot) if !shows => {
			app.daemon_ux.renew.slot = None;
			if app.ui.contains(slot) {
				app.ui.remove(slot);
			}
		},
		Some(_) | None => {},
	}
}

/// Mounts the card at the foot of the banner stack (the banners arrive
/// above it): what is wrong, what a restart does to the daemon's programs
/// (they start again), Later and Restart. Its slot.
#[cfg(target_os = "macos")]
fn mount_renew(app: &mut Tern) -> NodeId {
	let programs = tr!("stage.daemon.renew_restarts_shells");
	let body = tr!("stage.daemon.renew_detail", programs = &programs);
	mount_notice(app, &body, later, renew_daemon)
}

/// Only the development update offer yields to other alerts.
pub(super) fn notice_slot(app: &Tern) -> Option<NodeId> {
	app.daemon_ux.notice.map(|notice| notice.slot)
}

/// A daemon notice below incoming banners, with Later and Restart.
fn mount_notice(
	app: &mut Tern,
	body: &str,
	later: fn(&mut Tern),
	restart: impl Fn(&mut Tern) + Copy + 'static,
) -> NodeId {
	let stack = super::banners::root(app);
	let ui = &mut app.ui;
	let mut card = NodeId::default();
	let root = ui!(retain ui, stack =>
		<div class="tn-bn tn-renew">
			<div class="tn-bn-in">
				<div ref={&mut card} class="tn-bn-card" role="alert" aria-label={tr!("stage.daemon.restart_the_session_daemon")}>
					<span class="tn-bn-ic tn-renew-ic" aria-hidden="true"><i:warn/></span>
					<div class="tn-bn-tx">
						<div class="tn-renew-b">
							<div class="tn-bn-hd">
								<span class="tn-bn-t">{tr!("stage.daemon.restart_the_session_daemon")}</span>
							</div>
							<div>{body}</div>
						</div>
						<div class="tn-renew-do">
							<button class="btn sm quiet" on:click={move |doc, _| super::defer(doc, later)}>{tr!("stage.daemon.later")}</button>
							<button class="btn sm accent" on:click={move |doc, _| super::defer(doc, restart)}>{tr!("stage.daemon.restart")}</button>
						</div>
					</div>
				</div>
			</div>
		</div>
	);
	ui.set_native_hole(card, true);
	root
}

/// Later: the card goes for the rest of this window's life.
#[cfg(target_os = "macos")]
fn later(app: &mut Tern) {
	if app
		.daemon_ux
		.probe
		.as_ref()
		.is_some_and(|p| matches!(p.intent, Intent::Renew))
	{
		app.daemon_ux.probe = None;
	}
	app.daemon_ux.renew.later = true;
	app.render();
}

/// The card's Restart: stops the daemon and starts this build's
/// ([`renew_now`]), asking first unless nothing would be lost.
#[cfg(target_os = "macos")]
fn renew_daemon(app: &mut Tern) {
	if app.daemon_ux.renew.asking {
		return;
	}
	probe(app, Intent::Renew);
}

#[cfg(target_os = "macos")]
fn ask_renew(app: &mut Tern) {
	const ENDS: &str = "Programs are running in it, in this window or others. Restarting it ends \
	                    them: omp sessions resume, agents and editors start again, other panes \
	                    come back as shells with their scrollback.";
	app.daemon_ux.renew.asking = true;
	let question = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("stage.daemon.session_daemon").into_owned()),
		message:  tr!("stage.daemon.restart_the_session_daemon_and_end_its").into_owned(),
		detail:   Some(String::from(ENDS)),
		buttons:  vec![
			tr!("stage.daemon.restart").into_owned(),
			tr!("stage.daemon.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	confirm_restart(app, question, Intent::Renew, |app, restart| {
		app.daemon_ux.renew.asking = false;
		if restart {
			renew_now(app);
		}
	});
}

/// Stops the daemon and starts this build's, which takes the identity of
/// this window's executable (never in place: that keeps the old one).
#[cfg(target_os = "macos")]
fn renew_now(app: &mut Tern) {
	tracing::info!("restarting the session daemon under this build's code identity");
	restart_with(app, Programs::End, Intent::Renew);
}

#[cfg(test)]
mod tests {
	use std::cell::Cell;

	use super::*;
	use crate::{
		daemon::{
			client::{Client, Welcome},
			identity::Identity,
			wire,
		},
		session::{Alert, Session},
		settings::Settings,
	};

	fn old_daemon() -> (Client, Welcome) {
		let version = wire::HANDOFF - 1;
		(Client::replaying(version), Welcome {
			ids: 1 << 20,
			layout: None,
			identity: Identity::local(),
			conn: 1,
			build: None,
			version,
			plugins: None,
			window: Some(String::from("1")),
		})
	}

	fn attach_old(app: &mut Tern) -> Client {
		let (client, welcome) = old_daemon();
		app.session.attach(client.clone(), welcome);
		app.daemon_ux.offered = true;
		client
	}

	fn offered() -> Tern {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(1024.0, 768.0, 1.0);
		attach_old(&mut app);
		app.render();
		offer_restart(&mut app, false);
		app.ui.update(0.0);
		app.ui.update(1000.0);
		app
	}

	fn finish_probe(app: &mut Tern) {
		use std::time::{Duration, Instant};

		let wake = app
			.wakes
			.bus
			.listen(&[crate::view::services::Capability::Session]);
		let deadline = Instant::now() + Duration::from_secs(5);
		poll_probe(app);
		while app.daemon_ux.probe.is_some() {
			wake.recv_deadline(deadline).expect("fresh inspection");
			poll_probe(app);
		}
		assert!(!app.session.restarting_daemon());
	}

	fn expect_new_question(app: &mut Tern) {
		finish_probe(app);
		assert!(app.system.dialogs().next().is_some(), "ask before ending the current programs");
	}

	#[test]
	fn a_replacement_refreshes_the_visible_restart_promise_without_undoing_later() {
		let mut app = offered();
		offer_restart(&mut app, true);
		let slot = notice_slot(&app).unwrap();
		assert!(app.ui.text_content(slot).contains(&restart_detail(true)));

		let client = attach_old(&mut app);
		app.render();
		finish_probe(&mut app);
		app.ui.update(2000.0);
		assert!(app.ui.rendered(slot));
		assert!(app.ui.text_content(slot).contains(&restart_detail(false)));
		let [later, restart] = app.ui.query_all(".tn-renew-do button").unwrap()[..] else {
			panic!("both choices available");
		};
		client.replay(wire::Reply::Quit);
		assert!(app.ui.click(restart));
		app.drain_deferred();
		expect_new_question(&mut app);
		let question = app.system.dialogs().next().unwrap();
		stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
			button:  1,
			checked: false,
		});
		assert!(app.ui.click(later));
		app.drain_deferred();
		attach_old(&mut app);
		app.render();
		finish_probe(&mut app);
		assert!(notice_slot(&app).is_none());
	}

	#[test]
	fn a_replacement_daemon_requires_a_new_confirmation() {
		let mut app = offered();
		ask_ending(&mut app, Intent::Restart, None);
		let question = app.system.dialogs().next().expect("confirmation");
		let replacement = attach_old(&mut app);
		// Even a regression must not try to launch a real daemon in this test.
		replacement.replay(wire::Reply::Quit);
		assert!(restartable(&app));
		stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
			button:  0,
			checked: false,
		});
		expect_new_question(&mut app);
	}

	#[cfg(desktop)]
	#[test]
	fn restarting_after_reconnecting_to_the_same_daemon_checks_again_but_later_does_not() {
		for button in [0, 1] {
			let mut app = offered();
			let client = attach_old(&mut app);
			ask_restart(&mut app, false);
			let question = app
				.system
				.dialogs()
				.next()
				.expect("packaged update question");
			client.relink(false);
			client.relink(true);
			app.session.poll();
			client.replay(wire::Reply::Quit);
			stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
				button,
				checked: false,
			});
			if button == 0 {
				expect_new_question(&mut app);
			} else {
				assert!(restartable(&app));
				assert!(app.system.dialogs().next().is_none());
			}
		}
	}

	#[test]
	fn redial_keeps_the_restart_request_but_not_permission_to_end_programs() {
		for dialog in [true, false] {
			let mut app = offered();
			if dialog {
				ask_restart(&mut app, false);
			} else {
				let button = app.ui.query_all(".tn-renew-do .accent").unwrap()[0];
				assert!(app.ui.click(button));
				app.drain_deferred();
			}
			app.stage.reclaim_terms(&mut app.session);
			let redial = app.session.stage_redial();
			app.render();
			if dialog {
				let question = app.system.dialogs().next().expect("update question");
				stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
					button:  0,
					checked: false,
				});
			}
			poll_probe(&mut app);
			assert!(app.system.dialogs().next().is_none());
			assert!(!app.session.restarting_daemon());

			let (client, welcome) = old_daemon();
			redial.send((client.clone(), welcome)).unwrap();
			app.stage.reclaim_terms(&mut app.session);
			app.session.poll();
			client.replay(wire::Reply::Quit);
			app.render();
			expect_new_question(&mut app);
		}
	}

	#[test]
	fn an_update_completed_elsewhere_needs_no_second_restart_after_redial() {
		let mut app = offered();
		ask_restart(&mut app, false);
		let question = app.system.dialogs().next().expect("update question");
		app.stage.reclaim_terms(&mut app.session);
		let redial = app.session.stage_redial();
		stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
			button:  0,
			checked: false,
		});
		let (_, mut welcome) = old_daemon();
		welcome.version = wire::VERSION;
		let client = Client::replaying(wire::VERSION);
		redial.send((client.clone(), welcome)).unwrap();
		app.session.poll();
		client.replay(wire::Reply::Quit);
		assert!(!outdated(&app));
		finish_probe(&mut app);
		assert!(app.system.dialogs().next().is_none());
	}

	#[test]
	fn a_replacement_during_a_restart_probe_rechecks_instead_of_losing_the_click() {
		let mut app = offered();
		restart(&mut app);
		attach_old(&mut app).replay(wire::Reply::Quit);
		poll_probe(&mut app);
		expect_new_question(&mut app);
	}

	#[test]
	fn later_cancels_only_the_cards_own_restart() {
		for card in [true, false] {
			let mut app = offered();
			let [later, button] = app.ui.query_all(".tn-renew-do button").unwrap()[..] else {
				panic!("both choices available");
			};
			if card {
				assert!(app.ui.click(button));
				app.drain_deferred();
			} else {
				restart(&mut app);
			}
			assert!(!restartable(&app), "a restart probe is pending");
			assert!(app.ui.click(later));
			app.drain_deferred();
			assert_eq!(restartable(&app), card);
			assert!(app.ui.query_all(".tn-renew").unwrap().is_empty());
		}
	}

	#[test]
	fn terminal_output_does_not_steal_enter_from_the_focused_later_button() {
		use stencil_ui::{InputEvent, Key};
		use stencil_window::Doc;

		let mut app = offered();
		let pane = app.session.focus_id().unwrap();
		app.stage.reclaim_terms(&mut app.session);
		let (feed, written) = crate::session::tests::heard_pane(&mut app.session, pane);
		app.render();
		let later = app.ui.query_all(".tn-renew-do .quiet").unwrap()[0];
		stencil_kit::focus::focus(&mut app.ui, later);
		app.stage.reclaim_terms(&mut app.session);
		feed.push(b"Working...");
		app.session.poll();
		app.render();
		assert_eq!(app.ui.focused(), Some(later));
		app.ui().handle_input(InputEvent::KeyDown {
			key:      Key::Enter,
			mods:     Default::default(),
			physical: Default::default(),
			repeat:   false,
		});
		app.stage.reclaim_terms(&mut app.session);
		app.drain_deferred();
		assert!(notice_slot(&app).is_none());
		assert_eq!(crate::view::composer::focused_grid(&app), Some(pane));
		assert!(!written.lock().contains(&b'\r'));
	}

	#[test]
	fn changing_language_translates_the_pending_offer_and_preserves_later() {
		use stencil_i18n::{Locale, with_locale};

		let mut app = with_locale(Locale::EN, offered);
		let slot = notice_slot(&app).unwrap();
		let [later, restart] = app.ui.query_all(".tn-renew-do button").unwrap()[..] else {
			panic!("both choices available");
		};
		assert!(app.ui.click(restart));
		app.drain_deferred();
		with_locale(Locale::parse("fi").unwrap(), || {
			locale_changed(&mut app);
			assert!(app.ui.text_content(slot).contains(&restart_detail(false)));
			assert!(
				app.ui
					.text_content(slot)
					.contains(tr!("core.commands.restart_session_daemon").as_ref())
			);
			assert_eq!(app.ui.text_content(later), tr!("stage.daemon.later"));
			assert_eq!(app.ui.text_content(restart), tr!("stage.daemon.restart"));
			assert!(!restartable(&app), "the original inspection is still pending");
			assert!(app.ui.click(later));
			app.drain_deferred();
		});
		locale_changed(&mut app);
		assert!(restartable(&app));
		assert!(app.ui.query_all(".tn-renew").unwrap().is_empty());
	}

	fn failed_update_handover() -> Tern {
		use std::time::{Duration, Instant};

		let mut app = offered();
		let (woke, wake) = flume::unbounded();
		app.wakes.bus.set_wake(stencil_thread::Wake::Channel(woke));
		// The replayed daemon predates handover. Keep cannot stop it.
		offer_restart(&mut app, true);
		let restart = app.ui.query_all(".tn-renew-do .accent").unwrap()[0];
		assert!(app.ui.click(restart));
		app.drain_deferred();
		assert!(app.session.restarting_daemon());
		let deadline = Instant::now() + Duration::from_secs(5);
		while app.session.restarting_daemon() {
			wake.recv_deadline(deadline).expect("restart result");
			app.session.poll();
		}
		ask(&mut app);
		app
	}

	#[test]
	fn a_failed_handover_needs_no_fallback_after_another_window_updates() {
		let mut app = failed_update_handover();
		let question = app.system.dialogs().next().expect("fallback");
		let (_, mut welcome) = old_daemon();
		welcome.version = wire::VERSION;
		let client = Client::replaying(wire::VERSION);
		app.session.attach(client.clone(), welcome);
		client.replay(wire::Reply::Quit);
		assert!(!outdated(&app));
		stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
			button:  0,
			checked: false,
		});
		assert!(restartable(&app), "the completed update should stop here");
		assert!(app.system.dialogs().next().is_none());
	}

	#[test]
	fn a_failed_handover_and_canceled_fallback_leave_the_restart_offer_available() {
		let mut app = failed_update_handover();
		let question = app.system.dialogs().next().expect("fallback");
		stencil_window::system::answer_dialog(&mut app, question, DialogResult::Message {
			button:  1,
			checked: false,
		});
		app.render();
		app.ui.update(2000.0);
		assert!(restartable(&app), "no automatic retry");
		let button = app.ui.query_all(".tn-renew-do .accent").unwrap()[0];
		assert!(app.ui.click(button), "the offer can be retried");
	}

	fn max_zoom_offer() -> Tern {
		let settings = Settings {
			layout: crate::settings::Layout::Float,
			ui_font_size: Some(32),
			..Settings::default()
		};
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.ui.set_viewport(720.0, 440.0, 1.0);
		attach_old(&mut app);
		app.render();
		offer_restart(&mut app, false);
		app
	}

	fn fit_banners(app: &mut Tern) {
		app.ui.begin_layout_batch();
		stencil_ui::finish_layout_with(
			app,
			|app| &mut app.ui,
			|app| {
				crate::view::banners::place(app);
				crate::view::needs::place(app);
			},
		);
	}

	#[test]
	fn a_pending_approval_gets_the_height_back_without_dismissing_the_restart_offer() {
		use stencil_term::{Inbox, Screen, Terminal};

		use crate::view::needs;

		let mut app = max_zoom_offer();
		let pane = app.session.focus_id().expect("local pane");
		let feed = Inbox::new();
		app.stage.reclaim_terms(&mut app.session);
		app.session.pane_mut(pane).unwrap().term =
			Some(Terminal::remote(Screen::new(80, 24), crate::session::tests::Played, &feed));
		let notice = notice_slot(&app).unwrap();
		feed.push(b"\x1b]7501;state=blocked:kind=permission:msg=UnVuIGxzPw==\x07");
		app.session.poll();
		app.render();
		app.ui.update(0.0);
		fit_banners(&mut app);
		app.ui.update(1000.0);
		fit_banners(&mut app);
		assert!(needs::focus(&mut app));
		let approval = app.ui.query_all("#needs .tn-nd-card.sel").unwrap()[0];
		let r = app.ui.rect_now(approval).raw();
		assert!(r.h > 0.0 && r.y >= 0.0 && r.max().y <= 440.0, "{r:?}");
		assert!(!app.ui.rendered(notice));

		app.stage.reclaim_terms(&mut app.session);
		feed.push(b"\x1b]7501;state=working\x07");
		app.session.poll();
		app.render();
		app.ui.update(2000.0);
		fit_banners(&mut app);
		app.ui.update(3000.0);
		fit_banners(&mut app);
		assert!(app.ui.rendered(notice));
		let restart = app.ui.query_all(".tn-renew-do .accent").unwrap()[0];
		assert!(app.ui.click(restart));
	}

	#[test]
	fn a_failure_banner_stays_if_it_fits_when_the_notice_yields_to_needs_you() {
		use crate::view::banners;

		let mut app = max_zoom_offer();
		let pane = app.session.focus_id().expect("local pane");
		app.session.new_tab(); // Only an out-of-sight agent failure goes on stage.
		app.ui.set_viewport(720.0, 490.0, 1.0);
		app.session
			.record(pane, Alert::Failed, String::from("Agent stopped"));
		app.session
			.record(pane, Alert::Done(1), String::from("make"));
		app.render();
		app.ui.update(0.0);
		app.ui.update(1000.0);
		let alert = app
			.ui
			.query_all(".tn-bn:not(.tn-renew) .tn-bn-card")
			.unwrap()[0];
		fit_banners(&mut app);
		assert!(!app.ui.rendered(notice_slot(&app).unwrap()));
		let banner = app.ui.rect_now(alert).raw();
		let stage = app.ui.query_all("#needs .tn-nd-card").unwrap()[0];
		let card = app.ui.rect_now(stage).raw();
		assert!(banner.max().y <= card.y && card.max().y <= 490.0, "{banner:?}, {card:?}");
		assert!(banners::shows(&app, pane), "the failure fits once the notice yields");

		// At the limit, repeating the failure enlarges the banner just
		// for its nudge animation. Its resting footprint still fits.
		app.ui.set_viewport(720.0, card.max().y.ceil(), 1.0);
		app.session
			.record(pane, Alert::Done(1), String::from("make"));
		app.render();
		app.ui.update(1170.0);
		fit_banners(&mut app);
		assert!(
			banners::shows(&app, pane),
			"a nudge is not an overflow: stage {card:?} now {:?}, banner {banner:?} now {:?}",
			app.ui.rect_now(stage).raw(),
			app.ui.rect_now(alert).raw()
		);
	}

	#[test]
	fn a_departing_banner_does_not_evict_a_failure_that_will_fit() {
		use crate::view::banners;

		let mut app = offered();
		let first = app.session.focus_id().unwrap();
		app.session.new_tab();
		let second = app.session.focus_id().unwrap();
		app.session.new_tab();
		let third = app.session.focus_id().unwrap();
		for pane in [first, second] {
			app.session
				.record(pane, Alert::Done(1), String::from("make"));
		}
		app.render();
		app.ui.update(2000.0);
		app.ui.update(3000.0);
		let stack = app.ui.rect_now(banners::root(&app)).raw();
		app.ui.set_viewport(1024.0, stack.max().y.ceil(), 1.0);
		app.session.clear_alert(second);
		app.session
			.record(third, Alert::Done(1), String::from("make"));
		app.render();
		app.ui.update(3000.0);
		app.ui.update(3150.0);
		let overlap = app.ui.rect_now(banners::root(&app)).raw();
		assert!(overlap.h > stack.h, "the exits overlap: {stack:?} -> {overlap:?}");
		fit_banners(&mut app);
		assert!(banners::shows(&app, first) && banners::shows(&app, third));
	}

	#[cfg(target_os = "macos")]
	#[test]
	fn the_privacy_card_stays_whole_at_the_foot_of_the_stack() {
		let mut app = max_zoom_offer();
		dismiss_offer(&mut app);
		let pane = app.session.focus_id().unwrap();
		app.session
			.record(pane, Alert::Done(1), String::from("make"));
		app.render();
		let privacy = mount_renew(&mut app);
		app.daemon_ux.renew.slot = Some(privacy);
		app.ui.update(0.0);
		app.ui.update(1000.0);
		fit_banners(&mut app);
		let alert = app
			.ui
			.query_all(".tn-bn:not(.tn-renew) .tn-bn-card")
			.unwrap()[0];
		let body = app.ui.query_all(".tn-renew-b").unwrap()[0];
		let banner = app.ui.rect_now(alert).raw();
		let card = app.ui.rect_now(privacy).raw();
		assert!(app.ui.rendered(privacy) && card.y >= banner.max().y, "{card:?}, {banner:?}");
		assert_eq!(app.ui.max_scroll(body)[1], 0.0);
	}

	#[test]
	fn a_failed_command_keeps_its_place_until_the_update_offer_can_fit_again() {
		use crate::view::banners;

		let mut app = max_zoom_offer();
		let pane = app.session.focus_id().expect("local pane");
		app.session
			.record(pane, Alert::Done(1), String::from("make"));
		app.render();
		app.ui.update(0.0);
		app.ui.update(1000.0);
		fit_banners(&mut app);
		let slot = notice_slot(&app).unwrap();
		let alert = app
			.ui
			.query_all(".tn-bn:not(.tn-renew) .tn-bn-card")
			.unwrap()[0];
		let banner = app.ui.rect_now(alert).raw();
		assert!(banner.h > 0.0 && banner.max().y <= 440.0, "{banner:?}");
		assert!(banners::shows(&app, pane));
		assert!(!app.ui.rendered(slot), "the banner keeps its place: {banner:?}");
		app.session.clear_alert(pane);
		app.render();
		app.ui.update(2000.0);
		app.ui.run_callbacks();
		app.ui.update(3000.0);
		app.ui.run_callbacks();
		fit_banners(&mut app);
		app.ui.update(4000.0);
		fit_banners(&mut app);
		assert!(app.ui.rendered(slot), "restored after the failure was cleared");
		let body = app.ui.query_all(".tn-renew-b").unwrap()[0];
		assert!(app.ui.client_size(body).h > 0.0 && app.ui.max_scroll(body)[1] > 0.0);
		let [later, restart] = app.ui.query_all(".tn-renew-do button").unwrap()[..] else {
			panic!("both choices available");
		};
		for button in [later, restart] {
			let r = app.ui.rect_now(button).raw();
			assert!(r.h > 0.0 && r.y >= 0.0 && r.max().y <= 440.0 && r.max().x <= 720.0, "{r:?}");
		}
		let root = app.ui.body();
		app.ui.add_class(root, "tn-perf-on");
		app.ui.update(5000.0);
		fit_banners(&mut app);
		let r = app.ui.rect_now(restart).raw();
		assert!(r.h > 0.0 && r.max().y <= 440.0, "profiling: {r:?}");
		let text = app.ui.rect_now(body).raw();
		assert!(text.h >= 17.0 * app.ui.node(body).style().computed.zoom(), "{text:?}");
		assert!(app.ui.max_scroll(body)[1] > 0.0);
	}

	#[test]
	fn the_restart_card_waits_for_later_and_clears_when_no_longer_relevant() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(414.0, 896.0, 1.0);
		app.render();
		offer_restart(&mut app, false);
		app.ui.update(0.0);
		app.ui.update(30_000.0);
		let [later, restart] = app.ui.query_all(".tn-renew-do button").unwrap()[..] else {
			panic!("both choices still available");
		};
		for button in [later, restart] {
			let r = app.ui.rect_now(button).raw();
			assert!(r.w > 0.0 && r.h > 0.0 && r.x >= 0.0 && r.max().x <= 414.0, "{r:?}");
		}
		assert!(app.ui.click(later));
		app.drain_deferred();
		assert!(app.ui.query_all(".tn-renew").unwrap().is_empty());
		assert!(!app.session.restarting_daemon());

		offer_restart(&mut app, true);
		// No daemon attached: the old offer must disappear without a click.
		offer(&mut app);
		assert!(app.ui.query_all(".tn-renew").unwrap().is_empty());
	}

	#[test]
	fn an_update_restarts_the_daemon_only_when_nothing_ends() {
		let asked = Cell::new(0);
		let loses = |answer: bool| {
			let asked = &asked;
			move || {
				asked.update(|n| n + 1);
				answer
			}
		};
		// An upgrade in place keeps everything: no need to ask the daemon,
		// and it may only keep them, even after Restart to Update.
		assert_eq!(upgrade(true, true, false, loses(false)), Upgrade::Now(Programs::Keep));
		assert_eq!(upgrade(true, true, true, loses(true)), Upgrade::Now(Programs::Keep));
		assert_eq!(asked.get(), 0);
		// After Restart to Update, a restart that ends nothing goes ahead
		// and may end what rests.
		assert_eq!(upgrade(true, false, true, loses(true)), Upgrade::Now(Programs::MayEnd));
		assert_eq!(upgrade(true, false, true, loses(false)), Upgrade::Ask);
		assert_eq!(asked.get(), 2);
		// Without an update the user decides, whatever runs.
		assert_eq!(upgrade(true, false, false, loses(true)), Upgrade::Ask);
		// A development build never restarts the daemon into its checkout,
		// and only offers it in a card.
		assert_eq!(upgrade(false, true, true, loses(true)), Upgrade::Offer);
		assert_eq!(upgrade(false, false, false, loses(true)), Upgrade::Offer);
		assert_eq!(asked.get(), 2);
	}

	#[test]
	fn a_restart_ends_programs_only_when_its_user_was_told_or_nothing_is_lost() {
		// The dialog: what its text said.
		assert_eq!(told(true), Programs::Keep);
		assert_eq!(told(false), Programs::MayEnd);
		// The palette says nothing about programs.
		let asked = Cell::new(false);
		let loses = |answer: bool| {
			let asked = &asked;
			move || {
				asked.set(true);
				answer
			}
		};
		assert_eq!(untold(true, loses(false)), Some(Programs::Keep));
		assert!(!asked.get(), "keeping them needs no question to the daemon");
		assert_eq!(untold(false, loses(true)), Some(Programs::MayEnd));
		assert_eq!(untold(false, loses(false)), None, "its user is asked first");
	}

	fn restore_shell(client: &Client, id: u64, bytes: &[u8]) {
		let mut screen = stencil_term::Screen::new(80, 24);
		screen.feed(bytes);
		client.replay(wire::Reply::Snapshot {
			pane:       id,
			cols:       80,
			rows:       24,
			exited:     None,
			keep_open:  true,
			screen:     screen.save().into(),
			instance:   1,
			restart_id: 0,
		});
	}

	#[test]
	fn restart_to_update_waits_for_the_restored_shell_without_waiting_out_commands() {
		use crate::session::hosts;

		for (bytes, intervening, expected) in [
			(b"\x1b]133;A\x07".as_slice(), false, Upgrade::Now(Programs::MayEnd)),
			(b"\x1b]133;C;cmdline=Start-Sleep 60\x07", false, Upgrade::Ask),
			(b"\x1b]133;A\x07", true, Upgrade::Ask),
		] {
			let mut app = offered();
			app.stage.reclaim_terms(&mut app.session);
			let client = attach_old(&mut app);
			let pane = app.session.focus_id().expect("local pane");
			// Request the packaged Windows path even in a development build.
			start_probe(&mut app, Intent::Upgrade { restarted: true }, true);
			poll_probe(&mut app);
			restore_shell(&client, hosts::native(pane), bytes);
			poll_probe(&mut app);
			assert!(app.system.dialogs().next().is_none(), "not applied yet");

			app.session.poll();
			if intervening {
				app.session.pane_mut(pane).unwrap().commands.generation += 1;
			}
			poll_probe(&mut app);
			let probe = app.daemon_ux.probe.as_ref().expect("daemon inspection");
			let Intent::Upgrade { restarted } = probe.intent else {
				panic!("lost update intent");
			};
			let check = probe.inspection.as_ref().unwrap();
			assert!(matches!(check.phase, Phase::Worker(_)));
			// Even if the daemon sees only the shell, the window must agree.
			let idle = still_idle(&app.session, check.idle_panes.as_deref());
			assert_eq!(upgrade(true, false, restarted, || idle), expected);
		}
	}

	#[test]
	fn a_missing_screen_cannot_block_the_update_or_authorize_a_late_stop() {
		let mut app = offered();
		app.stage.reclaim_terms(&mut app.session);
		let client = attach_old(&mut app);
		let pane = app.session.focus_id().expect("local pane");
		start_probe(&mut app, Intent::Upgrade { restarted: true }, true);
		app.ui.set_time(app.ui.now + MIRROR_WAIT_MS);
		poll_probe(&mut app);
		// The screen arrives after the deadline but before the worker's answer.
		restore_shell(&client, crate::session::hosts::native(pane), b"\x1b]133;A\x07");
		app.session.poll();
		let probe = app.daemon_ux.probe.as_ref().expect("daemon inspection");
		let check = probe.inspection.as_ref().unwrap();
		assert!(matches!(check.phase, Phase::Worker(_)));
		assert!(!still_idle(&app.session, check.idle_panes.as_deref()));
	}

	#[test]
	fn a_reconnecting_shell_needs_its_current_commands_activity() {
		let locally_idle = |session: &Session| {
			let began = idle_panes(session).collect::<Option<Vec<_>>>();
			still_idle(session, began.as_deref())
		};
		for (bytes, idle) in [
			// The shell started a command but did not name it.
			(b"\x1b]133;C\x07".as_slice(), false),
			// The previous program's outcome survives at the next prompt.
			(b"\x1b]7501;state=done\x07\x1b]133;A\x07\x1b]133;C;cmdline=Start-Sleep 60\x07", false),
			// An agent between turns may resume if the daemon confirms it.
			(b"\x1b]133;C;cmdline=omp\x07\x1b]7501;state=done:app=omp\x07", true),
		] {
			let mut app = offered();
			app.stage.reclaim_terms(&mut app.session);
			let client = attach_old(&mut app);
			let pane = app.session.focus_id().expect("local pane");
			let id = crate::session::hosts::native(pane);
			assert!(!locally_idle(&app.session));
			restore_shell(&client, id, bytes);
			assert!(!locally_idle(&app.session));
			app.session.poll();
			assert!(client.in_sync(id) && !client.screen_waits(id));
			assert_eq!(locally_idle(&app.session), idle);
		}
	}

	#[test]
	fn an_evicted_sleeping_pane_does_not_block_idle_inspection_until_it_wakes() {
		let mut app = offered();
		let pane = app.session.focus_id().expect("local pane");
		app.session.pane_mut(pane).unwrap().hibernated = true;
		app.session.evict_hibernated_pane(pane);
		let began = idle_panes(&app.session).collect::<Option<Vec<_>>>();
		assert!(still_idle(&app.session, began.as_deref()));
		app.session.pane_mut(pane).unwrap().waking = true;
		assert!(!still_idle(&app.session, began.as_deref()));
	}

	#[test]
	fn a_shell_launched_agent_can_be_inspected_before_its_first_status() {
		let mut session = Session::new(Settings::default(), std::env::temp_dir(), true);
		let id = session.focus_id().unwrap();
		let pane = session.pane_mut(id).unwrap();
		pane.commands.running = Some(crate::session::Running {
			line:    String::from("omp"),
			started: stencil_time::clock::instant(),
		});
		pane.agent.listed_omp_session = Some(String::from("/chat.jsonl"));
		let began = idle_panes(&session).collect::<Option<Vec<_>>>();
		assert!(still_idle(&session, began.as_deref()));
		session.pane_mut(id).unwrap().agent.pending = true;
		assert!(!still_idle(&session, began.as_deref()));
	}

	#[test]
	fn a_failed_start_has_no_screen_to_wait_for_but_a_lost_program_is_unknown() {
		let mut app = offered();
		let id = app.session.focus_id().unwrap();
		let pane = app.session.pane_mut(id).unwrap();
		pane.term = None;
		pane.error = Some(String::from("failed to start"));
		assert!(!pending_mirrors(&app.session));
		app.session.pane_mut(id).unwrap().program_lost = true;
		assert!(pending_mirrors(&app.session));
	}

	#[test]
	fn an_unchanged_busy_shell_still_needs_confirmation_to_end_it() {
		let mut session = Session::new(Settings::default(), std::env::temp_dir(), true);
		let pane = session.focus_id().expect("local pane");
		session.pane_mut(pane).unwrap().commands.running = Some(crate::session::Running {
			line:    String::from("Start-Sleep 60"),
			started: stencil_time::clock::instant(),
		});
		let began = idle_panes(&session).collect::<Option<Vec<_>>>();
		assert_eq!(untold(false, || still_idle(&session, began.as_deref())), None);
	}

	/// The worker's answer that a restart loses nothing goes stale once a
	/// local pane starts a command, starts working or appears meanwhile.
	#[test]
	fn a_pane_that_changed_during_the_inspection_makes_its_answer_unknown() {
		let mut session = crate::session::Session::new(
			crate::settings::Settings::default(),
			std::env::temp_dir(),
			true,
		);
		let id = session.focus_id().expect("a pane");
		let began = idle_panes(&session).collect::<Option<Vec<_>>>();
		assert!(still_idle(&session, began.as_deref()), "nothing happened meanwhile");
		session.pane_mut(id).expect("pane").commands.generation += 1;
		assert!(!still_idle(&session, began.as_deref()), "a command started in an inspected shell");
		let began = idle_panes(&session).collect::<Option<Vec<_>>>();
		session.pane_mut(id).expect("pane").agent.pending = true;
		assert!(!still_idle(&session, began.as_deref()), "an agent took a prompt");
		session.pane_mut(id).expect("pane").agent.pending = false;
		session.new_tab();
		assert!(!still_idle(&session, began.as_deref()), "a pane the worker never saw");
	}
}
