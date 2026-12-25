//! Tern's windows in one process. The session daemon keeps each window's
//! sessions apart by its window key ([`crate::daemon`]).
//!
//! New Window (⌘N) opens one with sessions of its own, the first window reopens
//! at launch the windows whose sessions the daemon still keeps (a restart's
//! replacement too, the empty key's among them when the windows that
//! restarted showed other keys; `tern reopen KEY` and the tray's Reopen
//! Window open one any time), and ⌘Q in any
//! window has every window run its quit before the app quits. A window opens
//! only once this machine's daemon took it: a daemon from before windows of
//! their own hangs up on its hello, and a toast offers to restart it.
//!
//! The first window has the empty key, unless that window was closed for
//! good: then the daemon gives it the lowest kept window's instead of an
//! empty session. The others are numbered from 2,
//! never reusing a key this process opened or the daemon reported, and the
//! daemon gives a fresh window another when one of another Tern process
//! shows its key (as it does for a `tern` typed on macOS while Tern runs:
//! every new window has sessions of its own; on Windows and Linux such a
//! launch goes to the running Tern, `world::hand_over`, which on Linux opens
//! it in a window of its own, `launch`). Quitting keeps
//! every window's sessions in the daemon for the next launch, each window
//! leaving it as it quits rather than as the process exits
//! (`leave_daemon`), as does
//! closing the last window, which
//! quits the app. Closing a window while others stay open closes it for
//! good ([`close`]): its programs end and it does not come back. Windows
//! share the Stencil account. One carries the updater: the first, and once it
//! closed the first of those still open ([`inherit`]). Each window's
//! title is its session's name, so Mission Control and the Window menu tell
//! them apart.
//!
//! The global hotkey ([`Settings::global_hotkey`], Settings › Keyboard ›
//! Global hotkeys › Show and hide Tern) brings Tern to the front from any
//! app, or hides it while one of its windows has focus (iTerm2's hotkey);
//! the quick terminal's
//! ([`Settings::quick_hotkey`]) shows or hides the quick terminal, a window
//! of its own ([`super::quick`]) the process opens on its first press
//! ([`ask_quick`]) and keeps open, hidden, from then on. The process
//! registers both once, from its first open window other than the quick
//! terminal ([`sync_global`]); the window whose settings last named them
//! decides which keys they are, and the next window takes them over when
//! the first closes. Of several Tern processes (a `tern` typed on macOS
//! while Tern runs, a restart's Tern) only the one holding the lease
//! registers them ([`lease`]): the others take them over as it quits. Where
//! the system refuses one (another app holds the key; Linux, which has no
//! global shortcuts) a toast says so. The quick
//! terminal's style and whether it hides on losing the focus are the
//! process's alike, so the quick window follows a change made in another
//! window's Settings.
//!
//! The quick terminal counts for none of the rules above about the last
//! window: closing the last other window quits the app, closing the quick
//! window with it and keeping its sessions. A program pane it hands over
//! ([`hand_over`]) opens as a tab in the main window focused last.
//!
//! [`Settings::global_hotkey`]: crate::settings::Settings::global_hotkey
//! [`Settings::quick_hotkey`]: crate::settings::Settings::quick_hotkey

use std::{
	cell::RefCell,
	collections::{BTreeMap, BTreeSet},
};

use stencil_i18n::tr;
use stencil_kit::ToastLevel;
use stencil_platform::Host;
use stencil_window::Accelerator;

use super::Tern;
#[cfg(desktop)]
use crate::session::hosts;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use crate::{
	daemon::{
		client::{Attach, Client, ConnectError, Welcome},
		remote,
	},
	session::{
		attach::{Dial, DialMode},
		hosts::Route,
	},
};
use crate::{
	session::{Handoff, Stays},
	settings::QuickStyle,
};

#[cfg(any(target_os = "macos", windows))]
mod lease;

/// The control protocol's `target` name of the windows after the first
/// (`main`): it reaches the earliest of them still open.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
const TARGET: &str = "window";

/// The process's windows.
#[derive(Default)]
struct Registry {
	/// The window keys of this process's open windows, of those opening and
	/// of those the daemon reported for reopening, so a new window never
	/// takes one: a window's key leaves with it ([`Registry::closed`]), for
	/// the next new window to take again (the daemon still gives that one
	/// another key while it keeps sessions under it).
	keys:       BTreeSet<String>,
	/// The open windows' slots and wakes.
	open:       Vec<(u64, stencil_thread::Wake)>,
	/// Each window's nonzero count of panes with unread agent activity.
	#[cfg(any(target_os = "macos", test))]
	unread:     BTreeMap<u64, usize>,
	/// The count last sent to the process-wide Dock tile; zero clears it.
	#[cfg(any(target_os = "macos", test))]
	badged:     usize,
	/// The persistent session key of each live slot.
	open_keys:  BTreeMap<u64, String>,
	/// The last slot given.
	next:       u64,
	/// A quit under way.
	quitting:   Option<Quitting>,
	/// The settings every window follows, as the window that last changed
	/// one has them ([`sync_global`]).
	global:     Common,
	/// The global hotkeys the process registers (from [`Registry::global`]).
	hotkeys:    Hotkeys,
	/// The window with focus.
	focused:    Option<u64>,
	/// The window other than the quick terminal that had the focus last:
	/// panes the quick terminal hands over open there.
	main:       Option<u64>,
	/// The quick terminal.
	quick:      Quick,
	/// Panes on their way to another window ([`hand_over`], [`move_to`]),
	/// each with the slot of the window to open them.
	handoffs:   Vec<(u64, Handoff)>,
	/// Panes on their way to a new window still opening, by its key: they
	/// go to its slot once it registers ([`attach`]).
	arriving:   Vec<(String, Handoff)>,
	/// Panes on their way whose window closed or lost their host before it
	/// took them ([`Registry::strand`]): the first window connected to that
	/// host takes them as it syncs.
	stranded:   Vec<Handoff>,
	/// Each open window's title, as it last set it ([`sync`]): what Move
	/// pane to window… lists.
	titles:     BTreeMap<u64, String>,
	/// The remote hosts each open window is connected to, as it last synced
	/// ([`sync`]): each one's address, with the key the window has there.
	/// They can take the panes of those hosts ([`takers`]).
	#[cfg(desktop)]
	remotes:    BTreeMap<u64, Vec<(String, String)>>,
	/// New windows opened to take panes moved to them ([`move_to`]): the
	/// tab each opened with gives way to those panes.
	opened_for: BTreeSet<u64>,
	/// The window that carries the updater and the
	/// tool managers, once one does ([`Registry::inherits`]).
	carrier:    Option<u64>,
	/// What the carrier left under way as it closed, for the window that
	/// takes over ([`leave_pending`]).
	#[cfg(desktop)]
	pending:    Pending,
}

/// What the window carrying the updater and the tool managers still did
/// for its user as it closed: the window that takes over starts them
/// afresh, and has them go on with it.
#[cfg(desktop)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pending {
	/// The updater kept asking for a build whose patch a check found
	/// pending ([`super::update::following`]).
	update: bool,
	/// The tool managers holding a Check for updates as still standing
	/// ([`super::managed::asked`]).
	tools:  [bool; crate::managed::COUNT],
}

/// The process-wide settings ([`sync_global`]), each `None` until a window
/// first decided it.
#[derive(Default)]
struct Common {
	/// [`Settings::global_hotkey`](crate::settings::Settings::global_hotkey).
	global_hotkey:  Option<String>,
	/// [`Settings::quick_hotkey`](crate::settings::Settings::quick_hotkey).
	quick_hotkey:   Option<String>,
	/// [`Settings::quick_style`](crate::settings::Settings::quick_style).
	quick_style:    Option<QuickStyle>,
	/// [`Settings::quick_autohide`](crate::settings::Settings::quick_autohide).
	quick_autohide: Option<bool>,
}

/// The global hotkeys as accelerators, `None` while unset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Hotkeys {
	/// Show and hide Tern.
	show:  Option<Accelerator>,
	/// Show and hide the quick terminal.
	quick: Option<Accelerator>,
}

/// Where the process's quick terminal stands ([`super::quick`]).
#[derive(Default)]
struct Quick {
	/// Its window.
	window:  QuickWindow,
	/// A press of its hotkey (or `tern quick`) it has yet to act on.
	asked:   bool,
	/// The last other window closed: it closes too, keeping its sessions.
	closing: bool,
}

/// The quick terminal's window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum QuickWindow {
	/// None is open.
	#[default]
	Closed,
	/// A window opens it on its next sync.
	Opening,
	/// Open (shown or hidden), in this slot.
	Open(u64),
}

/// A quit under way: the window that asked runs its quit (and the
/// update's install or relaunch) last, after every other window ran its
/// own.
struct Quitting {
	/// The window that asked (`None` once it ran its quit, or closed).
	asker:    Option<u64>,
	/// The other windows that have not run their quit yet.
	due:      Vec<u64>,
	/// The last quit ran: the app quits.
	finished: bool,
}

thread_local! {
	/// This process's windows (they all run on the main thread).
	static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

/// This window among the process's windows (a [`Tern`] field).
#[derive(Default)]
pub struct Window {
	/// One hello at a time, preserving the order of restored windows.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	opening:  Option<Opening>,
	/// ⌘N asked for a new window; [`sync`] opens it.
	new:      bool,
	/// Panes moved to the new window [`sync`] opens next ([`move_to`]).
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	carried:  Vec<Handoff>,
	/// Panes of remote hosts moving to a new window ([`move_to`]), while
	/// that window's connection to their host comes up: they show here until
	/// it opens.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	reaching: Vec<Reaching>,
	/// Those whose connection came up; [`sync`] opens their windows.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	reached:  Vec<Reached>,
	/// Launches handed over to this Tern that open windows of their own
	/// ([`launch`]); [`sync`] opens them.
	#[cfg(target_os = "linux")]
	launches: Vec<Launched>,
	/// Window keys the tray asked to reopen ([`tray_asked`]); [`sync`]
	/// opens them.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	reopens:  Vec<String>,
	/// The quick terminal's hotkey asked for it while none was open:
	/// [`sync`] opens it.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	quick:    bool,
	/// Its entry among the open windows, once it can be woken.
	slot:     Option<Slot>,
	/// The process-wide settings as this window last saw them.
	seen:     Common,
	/// The process's window saves of settings as this window last counted
	/// them ([`follow_saves`]).
	saves:    u64,
	/// The global hotkeys this window holds for the process.
	held:     Hotkeys,
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
struct Opening {
	key:    String,
	action: Open,
	dial:   Dial,
}

/// A new window's connection to the remote host whose panes move to it, on
/// its way.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
struct Reaching {
	/// What moves there.
	moving: Moving,
	/// Their host.
	route:  Route,
	/// The key asked for there, no other window's meanwhile.
	key:    String,
	dial:   Dial<(), remote::ConnectError>,
}

/// A new window's connection to the remote host whose panes move to it
/// ([`Reaching`]).
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
struct Reached {
	/// What moves there.
	moving:  Moving,
	/// Their host.
	route:   Route,
	client:  Client,
	welcome: Welcome,
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
enum Open {
	Restore,
	Quick,
	New {
		dir:     std::path::PathBuf,
		carried: Vec<Handoff>,
	},
	/// A new window for panes of a remote host, connected to it.
	Move {
		dir:     std::path::PathBuf,
		reached: Box<Reached>,
	},
	#[cfg(target_os = "linux")]
	Launch(Launched),
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
impl Drop for Window {
	fn drop(&mut self) {
		let opening = self.opening.take();
		// The Quick Terminal it was yet to open: no window opens it now.
		let quick = std::mem::take(&mut self.quick);
		if opening.is_none() && !quick && self.reaching.is_empty() {
			return;
		}
		let _ = REGISTRY.try_with(|registry| {
			let mut r = registry.borrow_mut();
			if let Some(opening) = &opening {
				r.release(&opening.key, &opening.action);
			}
			for reaching in &self.reaching {
				r.keys.remove(&reaching.key);
			}
			if quick {
				r.quick_abandoned();
			}
		});
	}
}

/// A window a launch handed over to this Tern opens (Linux,
/// `world::second_launch`): what that launch's own window would have shown.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
pub struct Launched {
	/// Where its first tab starts.
	pub dir:     std::path::PathBuf,
	/// The launch named `dir` for a tab (a folder argument, a typed `tern`),
	/// not only for a fresh session (`--dir`).
	pub asked:   bool,
	/// What its first tab runs (`tern -e COMMAND`).
	pub command: Option<String>,
	/// `tern FILE[:LINE[:COL]]`: the file, opened in a tab of its own.
	pub file:    Option<(std::path::PathBuf, Option<u32>, Option<u32>)>,
}

/// A window's entry among the open windows, gone with the window.
struct Slot(u64);

impl Drop for Slot {
	fn drop(&mut self) {
		let id = self.0;
		// The registry may already be gone as the process exits.
		let wakes = REGISTRY
			.try_with(|registry| {
				let mut r = registry.borrow_mut();
				let held = r.holder() == Some(id);
				r.closed(id);
				if r.focused == Some(id) {
					r.focused = None;
				}
				if r.main == Some(id) {
					r.main = None;
				}
				if r.quick.window == QuickWindow::Open(id) {
					r.quick.window = QuickWindow::Closed;
					r.quick.closing = false;
				}
				let mut takeover: Vec<stencil_thread::Wake> = Vec::new();
				#[cfg(any(target_os = "macos", test))]
				if r.unread.remove(&id).is_some() && r.badged != 0 {
					takeover.extend(r.open.first().map(|(_, wake)| wake.clone()));
				}
				// The window after it takes the updater over:
				// the first still open, even when the one woken before it
				// closed before it did.
				if r.orphaned() {
					takeover.extend(r.holder().and_then(|slot| r.wake_of(slot)));
				}
				// The window after it takes the global hotkeys over.
				if held && r.hotkeys != Hotkeys::default() {
					takeover.extend(r.holder().and_then(|slot| r.wake_of(slot)));
				}
				// Panes on their way to it open in another window: a remote
				// host's in one connected to that host.
				let remote: Vec<Handoff> = r
					.handoffs
					.extract_if(.., |(slot, handoff)| *slot == id && !handoff.is_local())
					.map(|(_, handoff)| handoff)
					.collect();
				for handoff in remote {
					takeover.extend(r.strand(handoff));
				}
				if let Some(to) = r.main_window()
					&& r.handoffs.iter().any(|(slot, _)| *slot == id)
				{
					for (slot, _) in &mut r.handoffs {
						if *slot == id {
							*slot = to;
						}
					}
					takeover.extend(r.wake_of(to));
				}
				let Some(q) = &mut r.quitting else {
					return takeover;
				};
				q.due.retain(|&slot| slot != id);
				if q.asker == Some(id) {
					q.asker = None;
				}
				if !q.due.is_empty() || q.finished {
					return Vec::new();
				}
				// It was the one left to quit: whoever is left finishes.
				r.open.iter().map(|(_, wake)| wake.clone()).collect()
			})
			.unwrap_or_default();
		for wake in wakes {
			wake.wake();
		}
	}
}

/// What a window does about quitting as it syncs ([`quitting`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quit {
	/// Nothing.
	No,
	/// Runs its own quit; another window quits the app later.
	Own,
	/// Runs its own quit, then quits the app.
	Last,
	/// Quits the app (its own quit ran already).
	App,
}

impl Registry {
	/// An opening failed or its owner closed.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn release(&mut self, key: &str, action: &Open) {
		self.keys.remove(key);
		if matches!(action, Open::Quick) {
			self.quick_abandoned();
		}
	}

	/// The Quick Terminal's window will not open: its next hotkey press
	/// opens it again.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	const fn quick_abandoned(&mut self) {
		self.quick.window = QuickWindow::Closed;
		self.quick.asked = false;
	}

	/// Window `slot` is gone: it leaves the open windows, and its key is
	/// free again unless another open window shows it.
	fn closed(&mut self, slot: u64) {
		self.open.retain(|(open, _)| *open != slot);
		self.titles.remove(&slot);
		#[cfg(desktop)]
		self.remotes.remove(&slot);
		self.opened_for.remove(&slot);
		if let Some(key) = self.open_keys.remove(&slot)
			&& !self.open_keys.values().any(|open| *open == key)
		{
			self.keys.remove(&key);
		}
	}

	/// The quick terminal's slot, while its window is open.
	const fn quick_slot(&self) -> Option<u64> {
		match self.quick.window {
			QuickWindow::Open(slot) => Some(slot),
			QuickWindow::Closed | QuickWindow::Opening => None,
		}
	}

	/// The window that registers the global hotkeys: the first open one
	/// other than the quick terminal.
	fn holder(&self) -> Option<u64> {
		let quick = self.quick_slot();
		self
			.open
			.iter()
			.map(|(slot, _)| *slot)
			.find(|&slot| Some(slot) != quick)
	}

	/// Whether window `slot` starts carrying the
	/// updater now; `carries`: it does already (a launch's first window),
	/// which makes it the carrier. Another takes over once the carrier
	/// closed, the first open one other than the quick terminal; a process
	/// no window of which ever carried them (a headless run) has no heir.
	#[cfg(desktop)]
	fn inherits(&mut self, slot: u64, carries: bool) -> bool {
		if carries {
			self.carrier.get_or_insert(slot);
			return false;
		}
		let heir = self.orphaned() && self.holder() == Some(slot);
		if heir {
			self.carrier = Some(slot);
		}
		heir
	}

	/// Whether the window that carried the updater
	/// closed and no window took them over yet.
	fn orphaned(&self) -> bool {
		self
			.carrier
			.is_some_and(|carrier| !self.open.iter().any(|(open, _)| *open == carrier))
	}

	/// The window a pane the quick terminal hands over opens in: the one
	/// other than the quick terminal that had the focus last, else the
	/// [`Registry::holder`].
	fn main_window(&self) -> Option<u64> {
		self
			.main
			.filter(|main| self.open.iter().any(|(slot, _)| slot == main))
			.or_else(|| self.holder())
	}

	/// Keeps `handoff`, which the window it was for can't take, for the
	/// first window that can; returns the wakes of those to ask.
	#[must_use = "the windows look for stranded panes as they sync"]
	fn strand(&mut self, handoff: Handoff) -> Vec<stencil_thread::Wake> {
		tracing::info!("panes handed over wait for a window connected to their host");
		self.stranded.push(handoff);
		self.open.iter().map(|(_, wake)| wake.clone()).collect()
	}

	/// The wake of open window `slot`.
	fn wake_of(&self, slot: u64) -> Option<stencil_thread::Wake> {
		self
			.open
			.iter()
			.find(|(open, _)| *open == slot)
			.map(|(_, wake)| wake.clone())
	}
}

/// Registers the window `app`, woken by `wake`, among the open windows
/// (once it can be woken): its key is taken from now on.
pub fn attach(app: &mut Tern, wake: stencil_thread::Wake) {
	let key = app.session.window_key().to_owned();
	let quick = app.is_quick();
	let id = REGISTRY.with_borrow_mut(|r| {
		r.keys.insert(key.clone());
		r.next += 1;
		let id = r.next;
		// Panes moved to this window as it opened open here.
		let arrived: Vec<Handoff> = r
			.arriving
			.extract_if(.., |(to, _)| *to == key)
			.map(|(_, handoff)| handoff)
			.collect();
		if !arrived.is_empty() {
			r.opened_for.insert(id);
		}
		r.handoffs
			.extend(arrived.into_iter().map(|handoff| (id, handoff)));
		r.open_keys.insert(id, key);
		r.open.push((id, wake));
		if quick {
			r.quick.window = QuickWindow::Open(id);
		}
		id
	});
	app.windows.slot = Some(Slot(id));
}

/// The slot of window `app`, once it can be woken.
fn slot_of(app: &Tern) -> Option<u64> {
	app.windows.slot.as_ref().map(|slot| slot.0)
}

/// Has window `app` carry the updater and the tool
/// managers once the window that did closed while this one stayed open:
/// else the process would check for no update until Tern starts again.
/// They start afresh, and go on with what that window left under way
/// ([`leave_pending`]).
#[cfg(desktop)]
fn inherit(app: &mut Tern) {
	inherit_with(app, |app, pending| {
		super::account::launch(app);
		super::managed::launch(app);
		carry(app);
		if pending.update {
			super::update::resume(app);
		}
		super::managed::resume(app, pending.tools);
	});
}

/// [`inherit`], starting what the window carries with `carry`, given what
/// the window before it left under way.
#[cfg(desktop)]
fn inherit_with(app: &mut Tern, carry: impl FnOnce(&mut Tern, Pending)) {
	let Some(slot) = slot_of(app) else {
		return;
	};
	let carries = super::account::carries_services(app);
	let pending = REGISTRY.with_borrow_mut(|r| {
		r.inherits(slot, carries)
			.then(|| std::mem::take(&mut r.pending))
	});
	if let Some(pending) = pending {
		carry(app, pending);
	}
}

/// Window `app`, closing while another stays open, leaves what its updater
/// and tool managers still did for its user to the window that takes over
/// from it ([`inherit`]), when it carries them.
#[cfg(desktop)]
fn leave_pending(app: &Tern) {
	let Some(slot) = slot_of(app) else {
		return;
	};
	let pending =
		Pending { update: super::update::following(app), tools: super::managed::asked(app) };
	REGISTRY.with_borrow_mut(|r| {
		if r.carrier == Some(slot) {
			r.pending = pending;
		}
	});
}

/// Starts what one window carries: the updater, the report senders
/// and the tool managers. The first window of a launch
/// does once it can be woken, and the window that takes over from it
/// ([`inherit`]).
#[cfg(desktop)]
pub(super) fn carry(app: &mut Tern) {
	use super::services::Capability;

	if !super::account::carries_services(app) {
		return;
	}
	let bus = app.wakes.bus.clone();
	super::account::attach(app, bus.waker(Capability::Account));
	super::update::start(app, bus.waker(Capability::Update));
	if let Some(access) = super::account::access(app) {
		crate::report::start(access.clone());
		crate::crash::start(access);
	}
	super::managed::start(app, &bus.waker(Capability::Managed));
}

/// Brings window `app` in step with the settings another window of the
/// process saved, and wakes the others after a save of its own so each
/// does. Every window keeps its own copy of the settings and saves it
/// whole: one that missed another's change would undo it with its next
/// save (the widget bar a window set up gone after a restart).
fn follow_saves(app: &mut Tern) {
	let saves = crate::settings::saves();
	if app.windows.saves == saves {
		return;
	}
	app.windows.saves = saves;
	let Some(old) = app.session.follow_saved() else {
		wake_all();
		return;
	};
	let new = &app.session.settings;
	if old.keymap != new.keymap || old.keybinds != new.keybinds {
		super::keys::apply(app);
	}
	app.render();
}

/// Updates this window's contribution and returns a changed Dock badge.
/// Counts are per pane, not per entry or repeat; ordinary OSC notifications
/// are not requests for input.
#[cfg(any(target_os = "macos", test))]
fn dock_badge(app: &Tern) -> Option<usize> {
	use crate::inbox::Kind;

	let id = slot_of(app)?;
	let enabled = app.session.settings.agents.dock_badge;
	let mut panes = smallvec::SmallVec::<[u64; 8]>::new();
	if enabled {
		panes.extend(app.session.inbox.entries().iter().filter_map(|entry| {
			matches!(entry.kind(), Kind::StatusWait | Kind::Finished | Kind::Failed)
				.then_some(entry.pane)
		}));
		panes.sort_unstable();
		panes.dedup();
	}
	REGISTRY.with_borrow_mut(|r| {
		if panes.is_empty() {
			r.unread.remove(&id);
		} else {
			r.unread.insert(id, panes.len());
		}
		let count = if enabled { r.unread.values().sum() } else { 0 };
		if r.badged == count {
			return None;
		}
		r.badged = count;
		Some(count)
	})
}

/// Brings window `app` in step with the process-wide settings
/// ([`Registry::global`]). A change of one it sees in its own settings
/// decides it for the process and wakes every window, which takes it on (so
/// a later save of theirs keeps it); a window opening takes on what the
/// process has. A global hotkey decided anew is parsed in the window that
/// decided it (a toast there says why a spelling names no key), and the
/// [`Registry::holder`] registers the hotkeys through its
/// [`stencil_window::system::System`].
fn sync_global(app: &mut Tern) {
	let s = &mut app.session.settings;
	let seen = &mut app.windows.seen;
	let (show, quick, decided) = REGISTRY.with_borrow_mut(|r| {
		let process = &mut r.global;
		let show = follow(&mut seen.global_hotkey, &mut process.global_hotkey, &mut s.global_hotkey);
		let quick = follow(&mut seen.quick_hotkey, &mut process.quick_hotkey, &mut s.quick_hotkey);
		let style = follow(&mut seen.quick_style, &mut process.quick_style, &mut s.quick_style);
		let autohide =
			follow(&mut seen.quick_autohide, &mut process.quick_autohide, &mut s.quick_autohide);
		(show, quick, show || quick || style || autohide)
	});
	if show {
		let spelled = app.session.settings.global_hotkey.clone();
		let accelerator = accelerator(app, &spelled);
		REGISTRY.with_borrow_mut(|r| r.hotkeys.show = accelerator);
	}
	if quick {
		let spelled = app.session.settings.quick_hotkey.clone();
		let accelerator = accelerator(app, &spelled);
		REGISTRY.with_borrow_mut(|r| r.hotkeys.quick = accelerator);
	}
	if decided {
		wake_all();
	}
	let slot = slot_of(app);
	let holder = REGISTRY.with_borrow(|r| {
		slot
			.is_none_or(|id| r.holder() == Some(id))
			.then(|| (r.hotkeys, slot.and_then(|id| r.wake_of(id)).unwrap_or_default()))
	});
	let wanted = match holder {
		Some((hotkeys, ref wake)) if may_register(app, hotkeys, wake) => hotkeys,
		_ => Hotkeys::default(),
	};
	let held = app.windows.held;
	for (old, new) in [(held.show, wanted.show), (held.quick, wanted.quick)] {
		if old == new {
			continue;
		}
		if let Some(old) = old {
			app.system.unregister_global_shortcut(old);
		}
		if let Some(new) = new {
			app.system.register_global_shortcut(new);
		}
	}
	app.windows.held = wanted;
}

/// Whether window `app`, which registers the global hotkeys for the process,
/// may register `hotkeys` now: only while this Tern holds the [`lease`],
/// asked for or given up here (`wake` wakes `app` once a Tern that held it
/// quit). Headless runs register with no system, so they need none.
#[cfg(any(target_os = "macos", windows))]
fn may_register(app: &Tern, hotkeys: Hotkeys, wake: &stencil_thread::Wake) -> bool {
	app.session.ephemeral() || lease::leased(hotkeys != Hotkeys::default(), wake)
}

/// Always elsewhere: no other Tern process competes for hotkeys there.
#[cfg(not(any(target_os = "macos", windows)))]
const fn may_register(_: &Tern, _: Hotkeys, _: &stencil_thread::Wake) -> bool {
	true
}

/// One process-wide setting in step ([`sync_global`]): this window's value
/// `mine`, which it last saw as `seen`, decides for the process (`process`)
/// when it changed here or no window decided yet; else the window takes the
/// process's on. Returns whether it decided.
fn follow<T: Clone + PartialEq>(
	seen: &mut Option<T>,
	process: &mut Option<T>,
	mine: &mut T,
) -> bool {
	let opening = seen.is_none() && process.is_some();
	let decided = seen.as_ref() != Some(mine) && !opening && process.as_ref() != Some(mine);
	if decided {
		*process = Some(mine.clone());
	} else if let Some(value) = process.as_ref() {
		mine.clone_from(value);
	}
	*seen = Some(mine.clone());
	decided
}

/// The accelerator global hotkey setting `spelled` names for the system,
/// `None` while unset; a toast in window `app` says why a spelling names
/// none.
fn accelerator(app: &mut Tern, spelled: &str) -> Option<Accelerator> {
	let parsed = super::keymap::hotkey(&app.session.settings, spelled)?.and_then(|chord| {
		chord
			.to_string()
			.parse::<Accelerator>()
			.map_err(|e| e.to_string())
	});
	parsed
		.inspect_err(|why| {
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("stage.windows.no_global_hotkey"),
				why,
			);
		})
		.ok()
}

/// Wakes every open window, so each syncs with process-wide state that
/// changed (the global hotkeys, the quick terminal, the desktop pet).
pub fn wake_all() {
	let wakes: Vec<stencil_thread::Wake> =
		REGISTRY.with_borrow(|r| r.open.iter().map(|(_, wake)| wake.clone()).collect());
	for wake in wakes {
		wake.wake();
	}
}

/// Window `app` gained or lost focus (the global hotkey hides Tern while
/// one of its windows has it; a pane the quick terminal hands over opens
/// in the other window focused last).
pub fn focus(app: &mut Tern, focused: bool) {
	let Some(id) = slot_of(app) else {
		return;
	};
	REGISTRY.with_borrow_mut(|r| {
		if focused {
			r.focused = Some(id);
			if r.quick_slot() != Some(id) {
				r.main = Some(id);
			}
		} else if r.focused == Some(id) {
			r.focused = None;
		}
	});
}

/// Global shortcut `accelerator` was pressed: false for a shortcut window
/// `app` does not hold.
///
/// Show and hide Tern hides Tern while one of its windows has focus, else
/// brings it to the front; the quick terminal's shows or hides that
/// ([`ask_quick`]).
pub fn hotkey_pressed(app: &mut Tern, accelerator: Accelerator) -> bool {
	let held = app.windows.held;
	if held.show == Some(accelerator) {
		toggle(app);
	} else if held.quick == Some(accelerator) {
		ask_quick(app);
	} else {
		return false;
	}
	true
}

/// Shows the quick terminal, or hides it while it has focus: its hotkey,
/// `tern quick`.
///
/// Its window does so as it next syncs ([`super::quick::sync`]); with none
/// open, window `app` opens it first ([`sync`]), or a toast says why it
/// can't.
pub fn ask_quick(app: &mut Tern) {
	let window = REGISTRY.with_borrow_mut(|r| {
		r.quick.asked = true;
		r.quick.window
	});
	let wake = match window {
		QuickWindow::Open(slot) => slot,
		QuickWindow::Opening => return,
		QuickWindow::Closed if can_open(app) => {
			REGISTRY.with_borrow_mut(|r| r.quick.window = QuickWindow::Opening);
			#[cfg(any(target_os = "macos", target_os = "linux", windows))]
			{
				app.windows.quick = true;
			}
			let Some(slot) = slot_of(app) else {
				return;
			};
			slot
		},
		QuickWindow::Closed => {
			REGISTRY.with_borrow_mut(|r| r.quick.asked = false);
			refuse(app);
			return;
		},
	};
	let wake = REGISTRY.with_borrow(|r| r.wake_of(wake));
	if let Some(wake) = wake {
		wake.wake();
	}
}

/// Whether window `app`, the quick terminal, was asked to show or hide
/// ([`ask_quick`]) since it last looked.
pub fn take_quick_asked(app: &Tern) -> bool {
	let Some(id) = slot_of(app) else {
		return false;
	};
	REGISTRY.with_borrow_mut(|r| {
		r.quick.window == QuickWindow::Open(id) && std::mem::take(&mut r.quick.asked)
	})
}

/// Whether window `app`, the quick terminal, closes because the last other
/// window closed ([`close`]): it keeps its sessions.
pub fn take_quick_closing(app: &Tern) -> bool {
	let Some(id) = slot_of(app) else {
		return false;
	};
	REGISTRY.with_borrow_mut(|r| {
		r.quick.window == QuickWindow::Open(id) && std::mem::take(&mut r.quick.closing)
	})
}

/// Whether another window than the quick terminal is open to take a pane
/// it hands over ([`hand_over`]).
pub fn has_main() -> bool {
	REGISTRY.with_borrow(|r| r.main_window().is_some())
}

/// Hands `handoff`, a pane the quick terminal let go, to another window.
///
/// The window other than the quick terminal focused last takes it: it
/// opens it as a tab and comes to the front as it syncs ([`sync`]). Gives
/// `handoff` back while no such window is open ([`has_main`]).
pub fn hand_over(handoff: Handoff) -> Option<Handoff> {
	let Some((to, wake)) = REGISTRY.with_borrow(|r| r.main_window().map(|to| (to, r.wake_of(to))))
	else {
		return Some(handoff);
	};
	REGISTRY.with_borrow_mut(|r| r.handoffs.push((to, handoff)));
	if let Some(wake) = wake {
		wake.wake();
	}
	None
}

/// Shows `handoff`, which was to leave window `app`, there again; with its
/// daemon gone from there meanwhile, in the first window connected to it.
pub fn bring_back(app: &mut Tern, handoff: Handoff) {
	if let Some(handoff) = app.session.adopt_pane(handoff) {
		let wakes = REGISTRY.with_borrow_mut(|r| r.strand(handoff));
		for wake in wakes {
			wake.wake();
		}
	}
}

/// What to call the window of window key `key`: `Window 1` for the first
/// (the empty key), `Window N` for key `N`, the quick terminal by its
/// name, another key as it is.
pub fn name(key: &str) -> String {
	if key.is_empty() {
		tr!("stage.windows.window_1").into_owned()
	} else if key == crate::daemon::QUICK_WINDOW {
		tr!("stage.windows.quick_terminal").into_owned()
	} else if key.bytes().all(|b| b.is_ascii_digit()) {
		tr!("stage.windows.window", key = AsRef::<str>::as_ref(&key))
	} else {
		key.to_owned()
	}
}

/// Another of the process's open windows, as Move pane to window… lists
/// it ([`others`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Other {
	/// Its slot ([`Target::Open`]).
	pub slot:  u64,
	/// Its window key (empty: the first window).
	pub key:   String,
	/// Its title.
	pub title: String,
}

/// The process's open windows other than window `app` and the quick
/// terminal, in the order they opened.
pub fn others(app: &Tern) -> Vec<Other> {
	let id = slot_of(app);
	REGISTRY.with_borrow(|r| {
		let quick = r.quick_slot();
		r.open_keys
			.iter()
			.filter(|&(&slot, _)| Some(slot) != id && Some(slot) != quick)
			.map(|(&slot, key)| Other {
				slot,
				key: key.clone(),
				title: r.titles.get(&slot).cloned().unwrap_or_default(),
			})
			.collect()
	})
}

/// The windows of [`others`] that can take `moving`: all of them for what
/// runs on this machine, for a remote host's those connected to it as
/// another window there (one of the same key shows it already).
pub fn takers(app: &Tern, moving: Moving) -> Vec<Other> {
	#[cfg_attr(not(desktop), expect(unused_mut, reason = "only desktop windows have others"))]
	let mut others = others(app);
	#[cfg(not(desktop))]
	let _ = moving;
	#[cfg(desktop)]
	if let Some(host) = app.session.remote_host_of(moving.id()) {
		let key = app.session.host_window(host.id);
		REGISTRY.with_borrow(|r| {
			others.retain(|other| {
				r.remotes.get(&other.slot).is_some_and(|remotes| {
					remotes
						.iter()
						.any(|(address, theirs)| address == host.address() && theirs != key)
				})
			});
		});
	}
	others
}

/// Where [`move_to`] moves panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
	/// The open window of this slot ([`others`]).
	Open(u64),
	/// A new window.
	New,
}

/// Whether window `app` can move panes to another window: one is open
/// besides it, or it can open one ([`can_open`]).
pub fn can_move(app: &Tern) -> bool {
	!others(app).is_empty() || can_open(app)
}

/// What moves to another window ([`move_to`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moving {
	/// This pane (tagged id).
	Pane(u64),
	/// This tab (id), whole.
	Tab(u64),
}

impl Moving {
	/// Its id, tagged with its host.
	#[cfg(desktop)]
	const fn id(self) -> u64 {
		match self {
			Self::Pane(id) | Self::Tab(id) => id,
		}
	}

	/// Why session `s` can't let it go to another window; `None`: it can.
	fn stays(self, s: &crate::session::Session) -> Option<Stays> {
		match self {
			Self::Pane(pane) => s.pane_stays(pane),
			Self::Tab(tab) => s.tab_stays(tab),
		}
	}

	/// Takes it out of session `s` for another window.
	fn release(self, s: &mut crate::session::Session) -> Option<Handoff> {
		match self {
			Self::Pane(pane) => s.release_pane(pane),
			Self::Tab(tab) => s.release_tab(tab),
		}
	}
}

/// Moves `moving` out of window `app` into window `to`, its programs
/// running on.
///
/// The panes leave this window
/// ([`Session::release_pane`](crate::session::Session::release_pane),
/// [`Session::release_tab`](crate::session::Session::release_tab)) and the
/// other window shows them in a tab of their own, focused, coming to the
/// front as it syncs ([`sync`]). A new window opens first, as New Window
/// does, and takes them as it opens; one that can't open gives them back
/// here. For a remote host's panes it first connects to that host, and they
/// leave this window only once it did. A toast says why when nothing can
/// move.
pub fn move_to(app: &mut Tern, moving: Moving, to: Target) {
	let open = match to {
		Target::Open(slot) => REGISTRY.with_borrow(|r| r.wake_of(slot)).map(Some),
		Target::New => can_open(app).then_some(None),
	};
	let Some(wake) = open else {
		if to == Target::New {
			refuse(app);
		}
		return;
	};
	if let Some(why) = moving.stays(&app.session) {
		stays(app, moving, why);
		return;
	}
	// The window picked may have lost the host since it was offered.
	#[cfg(desktop)]
	if let Target::Open(slot) = to
		&& let Some(host) = app.session.remote_host_of(moving.id())
		&& !takers(app, moving).iter().any(|other| other.slot == slot)
	{
		let why = tr!("stage.windows.that_window_isn_t_connected_to", name = host.name.as_str());
		couldnt_move(app, &why);
		return;
	}
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	if to == Target::New
		&& let Some(route) = app.session.route_to(hosts::host_of(moving.id()))
	{
		reach(app, moving, route);
		return;
	}
	let Some(handoff) = moving.release(&mut app.session) else {
		stays(app, moving, Stays::Kind);
		return;
	};
	match (to, wake) {
		(Target::Open(slot), Some(wake)) => {
			REGISTRY.with_borrow_mut(|r| r.handoffs.push((slot, handoff)));
			wake.wake();
		},
		#[cfg(any(target_os = "macos", target_os = "linux", windows))]
		_ => {
			app.windows.carried.push(handoff);
			app.windows.new = true;
		},
		#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
		_ => bring_back(app, handoff),
	}
	app.render();
}

/// Says in window `app` that `moving` can't leave it, and `why`.
fn stays(app: &mut Tern, moving: Moving, why: Stays) {
	let what = match why {
		Stays::Kind => match moving {
			Moving::Pane(_) => tr!("stage.windows.only_a_running_terminal"),
			Moving::Tab(_) => tr!("stage.windows.only_a_tab_of_running_terminals"),
		},
		Stays::Unreachable(id) => {
			if let Some(host) = app.session.host(id).filter(|h| !h.is_local()) {
				tr!("stage.transfer.isn_t_connected", name = host.name.as_str()).into()
			} else {
				tr!("stage.windows.a_window_s_sessions_need_this_machine")
			}
		},
		Stays::Outdated(id) => {
			if let Some(host) = app.session.host(id).filter(|h| !h.is_local()) {
				tr!("stage.hosts.runs_an_older_tern", name = host.name.as_str()).into()
			} else {
				tr!("stage.windows.this_machine_s_session_daemon_runs_another")
			}
		},
	};
	couldnt_move(app, &what);
}

/// Says in window `app` that what was to move to another window stays, and
/// `why`.
fn couldnt_move(app: &mut Tern, why: &str) {
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("stage.windows.couldn_t_move_it"),
		why,
	);
}

/// Starts connecting a new window for `moving` to its host, by `route`;
/// [`open_windows`] opens it once connected. Nothing for what is on its way
/// already.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn reach(app: &mut Tern, moving: Moving, route: Route) {
	let under_way = app.windows.reaching.iter().any(|r| r.moving == moving)
		|| app.windows.reached.iter().any(|r| r.moving == moving)
		|| matches!(
			&app.windows.opening,
			Some(Opening { action: Open::Move { reached, .. }, .. }) if reached.moving == moving
		);
	if under_way {
		return;
	}
	let key = REGISTRY.with_borrow(|r| lowest_free(&r.keys));
	match app.session.dial_route(&route, key.clone()) {
		Ok(dial) => {
			REGISTRY.with_borrow_mut(|r| r.keys.insert(key.clone()));
			app.windows
				.reaching
				.push(Reaching { moving, route, key, dial });
		},
		Err(error) => {
			failed(app, &tr!("stage.windows.couldn_t_open_a_new_window"), &error);
		},
	}
}

/// Takes the connections of new windows to remote hosts ([`reach`]) that
/// came up, or says why one didn't: what was to move stays.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn poll_reaching(app: &mut Tern) {
	let mut at = 0;
	while let Some(reaching) = app.windows.reaching.get(at) {
		let Some(result) = reaching.dial.take() else {
			at += 1;
			continue;
		};
		let Reaching { moving, route, key, .. } = app.windows.reaching.remove(at);
		REGISTRY.with_borrow_mut(|r| r.keys.remove(&key));
		match result {
			Ok((client, welcome, ())) => {
				app.windows
					.reached
					.push(Reached { moving, route, client, welcome });
			},
			Err(error) => {
				failed(app, &tr!("stage.windows.couldn_t_open_a_new_window"), &error);
			},
		}
	}
}

/// Whether one of the process's windows other than the quick terminal has
/// focus: what Show and hide Tern goes by.
fn main_focused(app: &Tern) -> bool {
	(!app.is_quick() && app.ui.window_focused())
		|| (app.windows.slot.is_some()
			&& REGISTRY.with_borrow(|r| r.focused.is_some_and(|f| Some(f) != r.quick_slot())))
}

/// Hides Tern while one of its windows other than the quick terminal has
/// focus, else brings it to the front: the global hotkey, and a click on
/// the tray icon.
fn toggle(app: &mut Tern) {
	if main_focused(app) {
		app.system.hide_app();
	} else {
		app.system.activate_app();
	}
	app.render();
}

/// The tray asked window `app` to show `what` (the session daemon picked
/// it among this machine's windows: `daemon::wire::Request::Show`).
///
/// Open Tern and a waiting pane do what a click on a notification does
/// ([`super::notices::bring_forward`]); a click on the icon what the
/// global hotkey does; the rest run their commands with Tern brought
/// forward: New Window, Settings, Connect from mobile, and a kept window
/// reopens as the first window reopens it at launch ([`sync`]); asked of
/// the window showing that key (`tern reopen` of an open window), it comes
/// forward.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub fn tray_asked(app: &mut Tern, what: crate::daemon::wire::Show) {
	use crate::{daemon::wire::Show, session::hosts};

	match what {
		Show::Front => super::notices::bring_forward(app, None),
		Show::Pane(pane) => {
			super::notices::bring_forward(app, Some(hosts::tagged(hosts::LOCAL, pane)));
		},
		Show::Toggle => toggle(app),
		Show::Quick => ask_quick(app),
		Show::NewWindow => {
			app.system.activate_app();
			super::commands::Command::NewWindow.run(app);
		},
		// The daemon asks a window that shows the key, when one does, to
		// come forward.
		Show::Window(key) if app.session.window_key() == key => {
			super::notices::bring_forward(app, None);
		},
		Show::Window(key) => {
			app.system.activate_app();
			// One of this process's windows may show it since the tray
			// listed it.
			if !is_open_key(&key) {
				if can_open(app) {
					app.windows.reopens.push(key);
				} else {
					refuse(app);
				}
			}
			app.render();
		},
		Show::Settings => {
			super::notices::bring_forward(app, None);
			super::prefs::open(app, None);
		},
		Show::Pairing => {
			super::notices::bring_forward(app, None);
			super::commands::Command::ConnectMobile.run(app);
		},
	}
}

/// Whether one of the process's windows has focus: whether Tern is the
/// active app.
///
/// Window `app`'s own focus comes from its document, which hears every focus
/// change (one before the window registers, a headless one); the others'
/// from the registry.
pub fn any_focused(app: &Tern) -> bool {
	app.ui.window_focused()
		|| (app.windows.slot.is_some() && REGISTRY.with_borrow(|r| r.focused.is_some()))
}

/// Opens `launched` in a window of its own on [`sync`] (window `app`
/// [`can_open`]).
#[cfg(target_os = "linux")]
pub fn launch(app: &mut Tern, launched: Launched) {
	app.windows.launches.push(launched);
}

/// Whether a persistent owner window is currently attached.
pub fn is_open_key(key: &str) -> bool {
	REGISTRY.with_borrow(|r| r.open_keys.values().any(|open| open == key))
}

/// The window keys of the process's open windows, in the order they opened
/// (a restart's replacement shows them: [`crate::update::relaunch`]); not
/// the quick terminal's, which opens again on its hotkey.
pub fn open_keys() -> Vec<String> {
	REGISTRY.with_borrow(|r| {
		r.open_keys
			.values()
			.filter(|key| *key != crate::daemon::QUICK_WINDOW)
			.cloned()
			.collect()
	})
}

/// Whether closing window `app` now ends its sessions.
///
/// It does while another of the process's windows than the quick terminal
/// stays open and no quit is under way. Closing the last window quits the
/// app, which keeps them for the next launch.
pub fn close_ends_sessions(app: &Tern) -> bool {
	let Some(id) = slot_of(app) else {
		return false;
	};
	REGISTRY.with_borrow(|r| {
		let quick = r.quick_slot();
		r.quitting.is_none()
			&& r
				.open
				.iter()
				.any(|(slot, _)| *slot != id && Some(*slot) != quick)
	})
}

/// Window `app` closes now, running its side of quitting first.
///
/// Closed notes within their Undo go, unsaved text and queued settings
/// saves are written, as for ⌘Q. It closes for good
/// ([`Session::close_window`]: its sessions end and no launch reopens it)
/// when [`close_ends_sessions`], else keeping them (`leave_daemon`). The
/// last open window quits the app with it, so it also installs a
/// downloaded build.
///
/// [`Session::close_window`]: crate::session::Session::close_window
pub fn close(app: &mut Tern) {
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	take_back(app);
	let ends = close_ends_sessions(app);
	let last = alone(app);
	super::window::quit(app, last);
	if ends {
		app.session.close_window();
	}
	#[cfg(desktop)]
	if !ends {
		leave_daemon(app);
	}
	#[cfg(desktop)]
	if !last {
		leave_pending(app);
	}
	// The quick terminal goes with the last other window, keeping its
	// sessions: its window would keep the app running.
	if last && !app.is_quick() {
		let wake = REGISTRY.with_borrow_mut(|r| {
			let slot = r.quick_slot()?;
			r.quick.closing = true;
			r.wake_of(slot)
		});
		if let Some(wake) = wake {
			wake.wake();
		}
	}
}

/// Window `app` quits with the app, keeping its sessions: it leaves this
/// machine's daemon now ([`Session::leave_daemon`]), so a launch while
/// the process tears down finds its key free and its sessions kept, not
/// shown. Not when the quit starts Tern again: the Tern that follows takes
/// the keys as they are, and `tern restart` ends a window still attached
/// once its wait passed, which is how it ends a process hanging in its
/// teardown.
///
/// [`Session::leave_daemon`]: crate::session::Session::leave_daemon
#[cfg(desktop)]
pub(super) fn leave_daemon(app: &mut Tern) {
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	take_back(app);
	if !super::update::relaunches(app) {
		app.session.leave_daemon();
	}
}

/// Panes moving to a new window still to open come back to window `app` as
/// it closes or quits: the daemon moves them only once that window
/// publishes, so they would end with this window's sessions or run on out
/// of every window. The window they were for no longer opens. A remote
/// host's panes never left: the connections of their new windows go.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn take_back(app: &mut Tern) {
	let reaching = std::mem::take(&mut app.windows.reaching);
	REGISTRY.with_borrow_mut(|r| {
		for reaching in &reaching {
			r.keys.remove(&reaching.key);
		}
	});
	for reached in app.windows.reached.drain(..) {
		reached.client.detach();
	}
	if matches!(&app.windows.opening, Some(Opening { action: Open::Move { .. }, .. }))
		&& let Some(Opening { key, action, .. }) = app.windows.opening.take()
	{
		REGISTRY.with_borrow_mut(|r| r.release(&key, &action));
		if let Open::Move { reached, .. } = action {
			reached.client.detach();
		}
	}
	let mut carried = Vec::new();
	if matches!(
		&app.windows.opening,
		Some(Opening { action: Open::New { carried, .. }, .. }) if !carried.is_empty()
	) && let Some(Opening { key, action, .. }) = app.windows.opening.take()
	{
		REGISTRY.with_borrow_mut(|r| r.release(&key, &action));
		if let Open::New { carried: moving, .. } = action {
			carried = moving;
		}
	}
	if !app.windows.carried.is_empty() {
		app.windows.new = false;
		carried.append(&mut app.windows.carried);
	}
	for handoff in carried {
		bring_back(app, handoff);
	}
}

/// Whether window `app` is the process's only open window, the quick
/// terminal aside unless it is that (one that can't be woken is on its own).
fn alone(app: &Tern) -> bool {
	let Some(id) = slot_of(app) else {
		return true;
	};
	REGISTRY.with_borrow(|r| {
		let quick = r.quick_slot().filter(|&quick| quick != id);
		r.open
			.iter()
			.all(|(slot, _)| *slot == id || Some(*slot) == quick)
	})
}

/// Whether window `app` can open another.
///
/// On the desktop, attached to this machine's daemon of this build (it keeps
/// the windows' sessions apart; an older build's may not read the new window's
/// hello), with the sign-in card closed.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub fn can_open(app: &Tern) -> bool {
	app.session.attached()
		&& !app.session.restarting_daemon()
		&& !app.session.daemon_outdated()
		&& !super::account::is_shown(app)
}

/// Whether window `app` can open another: never in a browser tab or on iOS.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub const fn can_open(_: &Tern) -> bool {
	false
}

/// New Window (⌘N): [`sync`] opens it, or a toast says why it can't.
pub fn request(app: &mut Tern) {
	if can_open(app) {
		app.windows.new = true;
	} else {
		refuse(app);
	}
}

/// Says why window `app` can't open another ([`can_open`]).
fn refuse(app: &mut Tern) {
	#[cfg(native)]
	if super::daemon::outdated(app) {
		super::daemon::refuse_window(app);
		return;
	}
	let why = if app.session.attached() {
		tr!("stage.windows.this_machine_s_session_daemon_runs_another")
	} else {
		tr!("stage.windows.a_window_s_sessions_need_this_machine")
	};
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Info,
		&tr!("stage.windows.couldn_t_open_a_new_window"),
		&why,
	);
}

/// The lowest window key from 2 up that `taken` lacks.
#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn lowest_free(taken: &BTreeSet<String>) -> String {
	let mut n = 2u64;
	loop {
		let key = n.to_string();
		if !taken.contains(&key) {
			return key;
		}
		n += 1;
	}
}

/// Opens what window `app` queued: the windows the daemon keeps sessions for
/// that no window shows (the first window, once it attached at launch), then
/// the one ⌘N asked for.
///
/// Titles the window after its session.
pub fn sync(app: &mut Tern, host: &mut Host) {
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	{
		// The first window registers before its welcome now. A launch may
		// get a different key (including one of the keys to reopen).
		if let Some(slot) = slot_of(app) {
			let key = app.session.window_key();
			REGISTRY.with_borrow_mut(|r| {
				if let Some(known) = r.open_keys.get_mut(&slot)
					&& known != key
				{
					r.keys.remove(known);
					key.clone_into(known);
					r.keys.insert(known.clone());
				}
			});
		}
		open_windows(app, host);
		// Panes another window handed over open here, in front.
		let (handed, opened) = handed_to(app);
		if take(app, handed, opened) {
			host.window().show(true);
			app.render();
		}
	}
	#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
	let _ = host;
	#[cfg(desktop)]
	inherit(app);
	follow_saves(app);
	sync_global(app);
	#[cfg(target_os = "macos")]
	if let Some(count) = dock_badge(app) {
		// AppKit has one tile for the whole process, not one per document.
		let mut label = std::fmt::NumBuffer::new();
		host.set_badge(if count == 0 {
			None
		} else {
			Some(count.format_into(&mut label))
		});
	}
	let session = &app.session;
	let titled = app
		.plugins
		.formatters()
		.window
		.then(|| {
			app.plugins
				.window_title(&crate::plugins::WinInput::of(session))
		})
		.flatten();
	let title = titled.as_deref().unwrap_or_else(|| {
		session
			.spaces
			.iter()
			.find(|s| s.id == session.space)
			.map_or("Tern", |s| s.name.as_str())
	});
	if !app.is_embed() {
		app.system.set_title(title);
	}
	if let Some(id) = app.windows.slot.as_ref().map(|slot| slot.0) {
		REGISTRY.with_borrow_mut(|r| {
			if r.titles.get(&id).is_none_or(|known| known != title) {
				r.titles.insert(id, title.to_owned());
			}
		});
	}
	#[cfg(desktop)]
	note_remotes(app);
}

/// Notes the remote hosts window `app` is connected to, for the others to
/// offer it ([`takers`]). It runs on every sync: nothing is copied while
/// they stay the same.
#[cfg(desktop)]
fn note_remotes(app: &Tern) {
	let Some(id) = slot_of(app) else {
		return;
	};
	REGISTRY.with_borrow_mut(|r| {
		let known = r.remotes.entry(id).or_default();
		let same = known
			.iter()
			.map(|(address, key)| (address.as_str(), key.as_str()))
			.eq(remotes_of(&app.session));
		if !same {
			*known = remotes_of(&app.session)
				.map(|(address, key)| (address.to_owned(), key.to_owned()))
				.collect();
		}
	});
}

/// Takes from the registry the panes window `app` is to show now: those
/// moved to it, with whether it opened for them, and those no other window
/// could take, when it can.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn handed_to(app: &Tern) -> (Vec<Handoff>, bool) {
	let Some(id) = slot_of(app) else {
		return (Vec::new(), false);
	};
	REGISTRY.with_borrow_mut(|r| {
		let mut handed: Vec<Handoff> = r
			.handoffs
			.extract_if(.., |(to, _)| *to == id)
			.map(|(_, handoff)| handoff)
			.collect();
		let opened = !handed.is_empty() && r.opened_for.remove(&id);
		if r.quick_slot() != Some(id) {
			handed.extend(r.stranded.extract_if(.., |h| app.session.can_adopt(h)));
		}
		(handed, opened)
	})
}

/// Shows the panes `handed` to window `app` there; `opened`: it opened to
/// take them, and has nothing else to show, so the tab it opened with gives
/// way. Panes of a host it lost meanwhile go to a window that has it.
/// Returns whether it took any.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn take(app: &mut Tern, handed: Vec<Handoff>, opened: bool) -> bool {
	if handed.is_empty() {
		return false;
	}
	let surplus = if opened {
		opened_with(&app.session)
	} else {
		Vec::new()
	};
	let mut took = false;
	for handoff in handed {
		if app.session.can_adopt(&handoff) {
			took = true;
		}
		bring_back(app, handoff);
	}
	if took {
		give_way(&mut app.session, &surplus);
	}
	took
}

/// The remote hosts window `s` is connected to, each one's address with
/// the key the window has there.
#[cfg(desktop)]
fn remotes_of(s: &crate::session::Session) -> impl Iterator<Item = (&str, &str)> {
	s.hosts()
		.iter()
		.filter(|h| !h.is_local() && h.link.state == hosts::HostState::Connected)
		.map(|h| (h.address(), s.host_window(h.id)))
}

/// The tabs a window opened to take panes started with: this machine's,
/// and those of a host that kept nothing for it (what a host kept is no
/// new window's to close).
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn opened_with(s: &crate::session::Session) -> Vec<u64> {
	s.tabs
		.iter()
		.map(|t| t.id)
		.filter(|&id| {
			s.host(hosts::host_of(id))
				.is_some_and(|h| h.is_local() || h.new_session)
		})
		.collect()
}

/// Closes `surplus`, the tabs a window opened with ([`opened_with`]), now
/// that it shows the panes it opened for, and this machine's session with
/// them when those panes are a remote host's.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn give_way(s: &mut crate::session::Session, surplus: &[u64]) {
	for &tab in surplus {
		if let Some(at) = s.tab_index(tab) {
			s.close_tab(at);
		}
	}
	if s.current_host() == hosts::LOCAL {
		return;
	}
	let bare: Vec<u64> = s
		.host_spaces(hosts::LOCAL)
		.iter()
		.map(|space| space.id)
		.filter(|&space| s.space_tabs(space).is_empty())
		.collect();
	for space in bare {
		s.close_space(space);
	}
}

/// Says in window `app` that a window couldn't open (`title`) and why.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn failed(app: &mut Tern, title: &str, error: &impl std::fmt::Display) {
	tracing::warn!(error = %error, "cannot open window");
	let why = error.to_string();
	stencil_kit::toast_level(&mut app.ui, ToastLevel::Error, title, &why);
}

/// Until a sibling's hello arrives it might not appear in an inspection.
#[cfg(native)]
pub(super) const fn restoring(app: &Tern) -> bool {
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	{
		!app.windows.reopens.is_empty()
			|| matches!(&app.windows.opening, Some(Opening { action: Open::Restore, .. }))
	}
	#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
	{
		let _ = app;
		false
	}
}

/// Reserve each key before its hello and build the document only after
/// the daemon accepted it. Don't race the launch window's own upgrade.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn open_windows(app: &mut Tern, host: &mut Host) {
	if super::update::recovering(app) {
		return;
	}
	poll_reaching(app);
	if let Some(opening) = &app.windows.opening {
		let Some(result) = opening.dial.take() else {
			return;
		};
		let Some(Opening { key, action, .. }) = app.windows.opening.take() else {
			return;
		};
		match result {
			Ok((client, welcome, ())) => show(app, host, key, action, client, welcome),
			Err(_) if matches!(action, Open::Restore) && app.session.restarting_daemon() => {
				// The old daemon stopped while admitting this sibling.
				// Reserve it again once its successor welcomes the owner.
				REGISTRY.with_borrow_mut(|r| r.release(&key, &action));
				app.windows.reopens.insert(0, key);
			},
			Err(error) => refused(app, &key, action, &error),
		}
	}
	if app.session.restarting_daemon()
		|| app.daemon_ux.probe.is_some()
		|| (!app.session.attached() && !app.windows.reopens.is_empty())
	{
		return;
	}
	if app.session.attached() {
		app.windows.reopens.extend(app.session.take_reopen());
	}
	while let Some((key, action)) = next_open(app) {
		let attach = match action {
			Open::Restore | Open::Quick => Attach::Restore,
			_ => Attach::Fresh,
		};
		REGISTRY.with_borrow_mut(|r| r.keys.insert(key.clone()));
		match Dial::connect(app.session.waker(), key.clone(), attach, DialMode::Join) {
			Ok(dial) => {
				app.windows.opening = Some(Opening { key, action, dial });
				break;
			},
			Err(error) => refused(app, &key, action, &error),
		}
	}
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn next_open(app: &mut Tern) -> Option<(String, Open)> {
	while !app.windows.reopens.is_empty() {
		let key = app.windows.reopens.remove(0);
		if !REGISTRY.with_borrow(|r| r.keys.contains(&key)) {
			return Some((key, Open::Restore));
		}
	}
	let fresh = || REGISTRY.with_borrow(|r| lowest_free(&r.keys));
	#[cfg(target_os = "linux")]
	if !app.windows.launches.is_empty() {
		return Some((fresh(), Open::Launch(app.windows.launches.remove(0))));
	}
	if std::mem::take(&mut app.windows.quick) {
		return Some((String::from(crate::daemon::QUICK_WINDOW), Open::Quick));
	}
	if !app.windows.reached.is_empty() {
		let reached = app.windows.reached.remove(0);
		// The key it has on its host, where it can have that here too.
		let key = reached
			.welcome
			.window
			.clone()
			.filter(|key| !key.is_empty() && !REGISTRY.with_borrow(|r| r.keys.contains(key)))
			.unwrap_or_else(fresh);
		let dir = app.session.settings.start_folder_dir();
		return Some((key, Open::Move { dir, reached: Box::new(reached) }));
	}
	if !std::mem::take(&mut app.windows.new) {
		return None;
	}
	let dir = app
		.session
		.focused()
		.filter(|p| p.dir.host.is_none())
		.map(|p| p.dir.path.clone())
		.filter(|dir| dir.is_dir())
		.unwrap_or_else(|| app.session.settings.start_folder_dir());
	Some((fresh(), Open::New { dir, carried: std::mem::take(&mut app.windows.carried) }))
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn refused(app: &mut Tern, key: &str, action: Open, error: &ConnectError) {
	REGISTRY.with_borrow_mut(|r| r.release(key, &action));
	let title = match action {
		Open::Quick => tr!("stage.windows.couldn_t_open_the_quick_terminal"),
		Open::Restore => tr!("stage.windows.couldn_t_reopen_a_window"),
		Open::New { carried, .. } => {
			for handoff in carried {
				bring_back(app, handoff);
			}
			tr!("stage.windows.couldn_t_open_a_new_window")
		},
		// What was to move never left.
		Open::Move { reached, .. } => {
			reached.client.detach();
			tr!("stage.windows.couldn_t_open_a_new_window")
		},
		#[cfg(target_os = "linux")]
		Open::Launch(_) => tr!("stage.windows.couldn_t_open_a_new_window"),
	};
	failed(app, &title, error);
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn show(
	owner: &mut Tern,
	host: &mut Host,
	key: String,
	mut action: Open,
	client: Client,
	welcome: Welcome,
) {
	// It closed, ended or lost its host while the new window's was reached.
	action = match action {
		Open::Move { dir, reached } => match reached.moving.stays(&owner.session) {
			Some(why) => {
				REGISTRY.with_borrow_mut(|r| r.keys.remove(&key));
				client.detach();
				reached.client.detach();
				stays(owner, reached.moving, why);
				return;
			},
			None => Open::Move { dir, reached },
		},
		action => action,
	};
	let dir = match &action {
		Open::New { dir, .. } | Open::Move { dir, .. } => dir.clone(),
		#[cfg(target_os = "linux")]
		Open::Launch(launch) => launch.dir.clone(),
		Open::Restore | Open::Quick => owner.session.settings.start_folder_dir(),
	};
	let mut session = crate::session::Session::new(crate::settings::Settings::load(), dir, false);
	session.set_window_key(key);
	if matches!(action, Open::Quick) {
		session.set_min_window(super::quick::MIN_KEPT);
	}
	#[cfg(target_os = "linux")]
	if let Open::Launch(launch) = &action
		&& (launch.asked || launch.command.is_some())
	{
		session.launch_in(launch.dir.clone(), launch.command.clone());
	}
	if let Some(given) = &welcome.window
		&& given != session.window_key()
	{
		REGISTRY.with_borrow_mut(|r| {
			r.keys.remove(session.window_key());
			r.keys.insert(given.clone());
		});
	}
	session.join_daemon(client, welcome);
	if let Open::Move { dir, reached } = action {
		let carried = join_moved(owner, &mut session, *reached);
		action = Open::New { dir, carried: carried.into_iter().collect() };
	}
	let mut app = Tern::new(session);
	super::account::share(owner, &mut app);
	stencil_kit::set_glass(&mut app.ui);
	match action {
		Open::Quick => {
			super::quick::mount(&mut app);
			let _ =
				stencil_window::open_app(host, app, &super::quick::options(), super::quick::TARGET);
			return;
		},
		Open::New { carried, .. } if !carried.is_empty() => {
			let key = app.session.window_key();
			// Queue before open_app: registration may be synchronous.
			REGISTRY.with_borrow_mut(|r| {
				r.arriving
					.extend(carried.into_iter().map(|h| (key.to_owned(), h)));
			});
		},
		#[cfg(target_os = "linux")]
		Open::Launch(Launched { file: Some(file), .. }) => {
			if let Err(error) = super::world::open_file(&mut app, file) {
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("stage.windows.couldn_t_open_what_tern_was_started"),
					&error,
				);
			}
		},
		_ => {},
	}
	let _ = stencil_window::open_app(host, app, &super::window::options(), TARGET);
}

/// Connects the new window `session` to the host of `reached` and takes
/// what moves there out of window `owner`, for the new one to adopt.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn join_moved(
	owner: &mut Tern,
	session: &mut crate::session::Session,
	reached: Reached,
) -> Option<Handoff> {
	let Reached { moving, route, client, welcome } = reached;
	if let Err(error) = session.attach_route(route, client, welcome) {
		failed(owner, &tr!("stage.windows.couldn_t_move_it"), &error);
		return None;
	}
	let handoff = moving.release(&mut owner.session);
	owner.render();
	handoff
}

/// What window `app` does about quitting now; `asked`: ⌘Q (or a restart)
/// asked here, which begins it: every other window is woken to run its
/// quit, and this one runs its own last.
pub fn quitting(app: &Tern, asked: bool) -> Quit {
	let Some(id) = app.windows.slot.as_ref().map(|slot| slot.0) else {
		// A window that can't be woken is on its own.
		return if asked { Quit::Last } else { Quit::No };
	};
	let (quit, wakes) = REGISTRY.with_borrow_mut(|r| {
		let mut wakes: Vec<stencil_thread::Wake> = Vec::new();
		if asked && r.quitting.is_none() {
			let others = r.open.iter().filter(|(slot, _)| *slot != id);
			wakes.extend(others.clone().map(|(_, wake)| wake.clone()));
			let due = others.map(|(slot, _)| *slot).collect();
			r.quitting = Some(Quitting { asker: Some(id), due, finished: false });
		}
		let Registry { open, quitting, .. } = r;
		let Some(q) = quitting else {
			return (Quit::No, wakes);
		};
		if q.finished {
			return (Quit::App, wakes);
		}
		if let Some(at) = q.due.iter().position(|&slot| slot == id) {
			q.due.remove(at);
			if q.due.is_empty() {
				if let Some(asker) = q.asker {
					// The window that asked finishes.
					wakes.extend(
						open
							.iter()
							.filter(|(slot, _)| *slot == asker)
							.map(|(_, wake)| wake.clone()),
					);
				} else {
					q.finished = true;
					return (Quit::Last, wakes);
				}
			}
			return (Quit::Own, wakes);
		}
		if q.due.is_empty() && q.asker.is_none_or(|asker| asker == id) {
			q.asker = None;
			q.finished = true;
			return (Quit::Last, wakes);
		}
		(Quit::No, wakes)
	});
	for wake in wakes {
		wake.wake();
	}
	quit
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::session::{Alert, Session};

	#[test]
	fn dock_badge_follows_unread_agent_panes_not_notifications() {
		let mut app =
			Tern::new(Session::new(crate::settings::Settings::default(), std::env::temp_dir(), true));
		attach(&mut app, stencil_thread::Wake::default());
		let s = &mut app.session;
		s.settings.agents.notify_needs_attention = false;
		s.settings.agents.notify_turn_finished = false;
		let first = s.focus_id().unwrap();
		s.new_space(None);
		let second = s.focus_id().unwrap();
		s.new_space(None);
		let third = s.focus_id().unwrap();
		for alert in [Alert::Bell, Alert::Done(0), Alert::Done(1), Alert::Exited(2), Alert::Waiting] {
			s.record(third, alert, String::new());
		}
		s.record_status_wait(first, None);
		s.record(first, Alert::Finished, String::new());
		s.record(first, Alert::Finished, String::new());
		s.record(second, Alert::Failed, String::new());
		assert_eq!(dock_badge(&app), None, "off by default");
		app.session.settings.agents.dock_badge = true;
		assert_eq!(dock_badge(&app), Some(2), "each unread pane counts once");
		app.session.resolve_status_wait(first);
		assert_eq!(dock_badge(&app), None, "the first pane still has an unread turn");
		let finished = app
			.session
			.inbox
			.entries()
			.iter()
			.find(|e| e.alert == Alert::Finished)
			.unwrap()
			.seq;
		app.session.dismiss_entry(finished);
		assert_eq!(dock_badge(&app), Some(1));
		app.session.focus(second);
		app.session.seen();
		assert_eq!(dock_badge(&app), Some(0), "reading clears the last unread turn");
		app.session.record_status_wait(first, None);
		assert_eq!(dock_badge(&app), Some(1));
		app.session.resolve_status_wait(first);
		assert_eq!(dock_badge(&app), Some(0), "resolving the only request clears the badge");
	}

	#[test]
	fn dock_badge_keeps_other_windows_unread_counts_when_one_closes() {
		use std::sync::{
			Arc,
			atomic::{AtomicBool, Ordering},
		};

		let open = |wake| {
			let mut settings = crate::settings::Settings::default();
			settings.agents.dock_badge = true;
			let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
			attach(&mut app, wake);
			let pane = app.session.focus_id().unwrap();
			app.session.record(pane, Alert::Finished, String::new());
			app
		};
		let woken = Arc::new(AtomicBool::new(false));
		let flag = woken.clone();
		let mut first = open(stencil_thread::Wake::new(move || flag.store(true, Ordering::Relaxed)));
		let second = open(stencil_thread::Wake::default());
		assert_eq!(dock_badge(&first), Some(1));
		assert_eq!(dock_badge(&second), Some(2));
		first.session.settings.agents.dock_badge = false;
		assert_eq!(dock_badge(&first), Some(0), "turning off the setting clears the whole tile");
		first.session.settings.agents.dock_badge = true;
		assert_eq!(dock_badge(&first), Some(2), "existing unread turns come back");
		drop(second);
		assert!(woken.load(Ordering::Relaxed));
		assert_eq!(dock_badge(&first), Some(1));
	}

	/// Window `key` of a daemon serving `socket`, once it answers.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn attached(socket: &std::path::Path, key: &str) -> (Client, Welcome) {
		use std::time::{Duration, Instant};

		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			match Client::connect_as(socket, crate::daemon::wire::ClientKind::Window, key) {
				Ok(attached) => return attached,
				Err(error) => assert!(Instant::now() < deadline, "no daemon: {error}"),
			}
			std::thread::sleep(Duration::from_millis(5));
		}
	}

	/// A window with a session of its own on this machine, run by the daemon
	/// at `socket`.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn window(socket: &std::path::Path, key: &str) -> Tern {
		let settings =
			crate::settings::Settings { shell: String::from("/bin/sh"), ..Default::default() };
		let mut session = crate::session::Session::new(settings, std::env::temp_dir(), true);
		session.set_wake(stencil_thread::Wake::Noop);
		session.set_window_key(key.to_owned());
		let (client, welcome) = attached(socket, key);
		session.join_daemon(client, welcome);
		Tern::new(session)
	}

	/// The sockets of two daemons serving in `dir`: this machine's and a
	/// remote host's. The host's panes run `/bin/sh`, whatever login shell
	/// the account has.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn daemons(dir: &std::path::Path) -> [std::path::PathBuf; 2] {
		// SAFETY: nextest runs each test in a process of its own, and the
		// daemons' threads, which read the environment, start after this.
		#[cfg(unix)]
		unsafe {
			std::env::set_var("SHELL", "/bin/sh");
		}
		["here", "there"].map(|name| {
			let dir = dir.join(name);
			std::fs::create_dir_all(&dir).expect("a directory");
			let socket = crate::daemon::private_socket(&dir);
			let served = socket.clone();
			stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
				.spawn(move || crate::daemon::serve(&served))
				.expect("daemon thread");
			socket
		})
	}

	/// Window `key` of this machine's daemon at `here`, registered among the
	/// open ones and showing the host "box", served at `there`.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn beside(here: &std::path::Path, there: &std::path::Path, key: &str) -> (Tern, hosts::HostId) {
		let mut app = window(here, key);
		let (client, welcome) = attached(there, key);
		let host = app
			.session
			.attach_client("box", client, welcome)
			.expect("the host attaches");
		attach(&mut app, stencil_thread::Wake::Noop);
		note_remotes(&app);
		(app, host)
	}

	/// The text of window `app`'s toasts.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn toasts(app: &Tern) -> String {
		app.ui
			.query_all(".toast")
			.unwrap_or_default()
			.into_iter()
			.map(|n| app.ui.text_content(n))
			.collect()
	}

	/// A window picked for a remote tab that lost the host since is refused,
	/// saying so, and the tab stays.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_remote_tab_stays_when_the_window_picked_lost_its_host() {
		let dir = tempfile::tempdir().expect("tmp");
		let [here, there] = daemons(dir.path());
		let (mut owner, _) = beside(&here, &there, "2");
		let (mut other, host) = beside(&here, &there, "3");
		let moving = Moving::Tab(owner.session.tab().expect("the host's tab").id);
		let slot = slot_of(&other).expect("registered");
		assert_eq!(takers(&owner, moving).len(), 1);
		other.session.disconnect_host(host);
		note_remotes(&other);

		move_to(&mut owner, moving, Target::Open(slot));
		assert!(owner.session.tab_index(moving.id()).is_some(), "it stays");
		assert!(REGISTRY.with_borrow(|r| r.handoffs.is_empty()));
		let said = toasts(&owner);
		assert!(
			said.contains(&*tr!("stage.windows.that_window_isn_t_connected_to", name = "box")),
			"{said}"
		);
	}

	/// Panes under way to a window that closes go to one connected to their
	/// host, not to one that can't show them.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_remote_tab_on_its_way_to_a_closing_window_goes_to_one_with_its_host() {
		let dir = tempfile::tempdir().expect("tmp");
		let [here, there] = daemons(dir.path());
		let (mut owner, _) = beside(&here, &there, "2");
		let (closing, _) = beside(&here, &there, "3");
		let mut without = window(&here, "4");
		attach(&mut without, stencil_thread::Wake::Noop);
		focus(&mut without, true);
		owner.session.new_tab();
		let moving = Moving::Tab(owner.session.tab().expect("the host's tab").id);
		let slot = slot_of(&closing).expect("registered");
		move_to(&mut owner, moving, Target::Open(slot));
		assert!(owner.session.tab_index(moving.id()).is_none(), "it left");
		drop(closing);

		let tabs = without.session.tabs.len();
		let handed = handed_to(&without).0;
		assert!(!take(&mut without, handed, false));
		assert_eq!(without.session.tabs.len(), tabs, "it can't show them");
		let handed = handed_to(&owner).0;
		assert!(take(&mut owner, handed, false));
		assert!(owner.session.tab_index(moving.id()).is_some(), "it shows again");
		assert!(REGISTRY.with_borrow(|r| r.stranded.is_empty()));
	}

	/// A window that lost the host before it took the panes leaves them to
	/// another that has it, keeping its own tabs.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_remote_tab_a_window_cannot_take_goes_to_one_that_can() {
		let dir = tempfile::tempdir().expect("tmp");
		let [here, there] = daemons(dir.path());
		let (mut owner, _) = beside(&here, &there, "2");
		let (mut other, host) = beside(&here, &there, "3");
		owner.session.new_tab();
		let moving = Moving::Tab(owner.session.tab().expect("the host's tab").id);
		move_to(&mut owner, moving, Target::Open(slot_of(&other).expect("registered")));
		other.session.disconnect_host(host);
		let tabs = other.session.tabs.len();
		let handed = handed_to(&other).0;
		assert_eq!(handed.len(), 1);
		assert!(!take(&mut other, handed, true));
		assert_eq!(other.session.tabs.len(), tabs, "what it opened with stays");
		let handed = handed_to(&owner).0;
		assert!(take(&mut owner, handed, false));
		assert!(owner.session.tab_index(moving.id()).is_some(), "it shows again");
	}

	/// A split tab of a remote host moves to a new window: it goes with its
	/// splits under the slot the host has there, its programs neither ended
	/// nor started again, and the window shows nothing else.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_remote_tab_moves_to_a_new_window_that_shows_nothing_else() {
		use std::time::{Duration, Instant};

		let dir = tempfile::tempdir().expect("tmp");
		let [here, there] = daemons(dir.path());
		let mut owner = window(&here, "2");
		// Another host first: "box" has another slot here than in the new
		// window.
		owner.session.stage_host("other").expect("a host");
		let (client, welcome) = attached(&there, "2");
		let host = owner
			.session
			.attach_client("box", client, welcome)
			.expect("the host attaches");
		owner.session.new_tab();
		owner.session.split(crate::layout::Axis::Row);
		let tab = owner.session.tab().expect("a tab");
		let (moved, panes) = (tab.id, tab.blocks());
		assert_eq!((hosts::host_of(moved), panes.len()), (host, 2));
		let deadline = Instant::now() + Duration::from_secs(20);
		// The process of each pane that moves, once it runs.
		let programs = |client: &Client| -> Vec<u32> {
			panes
				.iter()
				.filter_map(|&id| client.process(hosts::native(id)).ok()?.child)
				.map(|child| child.pid)
				.collect()
		};
		let (watcher, _) = attached(&there, "9");
		let running = loop {
			owner.session.poll();
			let running = programs(&watcher);
			if running.len() == 2 {
				break running;
			}
			assert!(Instant::now() < deadline, "its shells never started: {running:?}");
			std::thread::sleep(Duration::from_millis(10));
		};
		let moving = Moving::Tab(moved);
		assert_eq!(moving.stays(&owner.session), None);

		let mut opened = window(&here, "3");
		let route = owner.session.route_to(host).expect("a remote host");
		let (client, welcome) = attached(&there, "3");
		let reached = Reached { moving, route, client, welcome };
		let handoff = join_moved(&mut owner, &mut opened.session, reached).expect("it leaves");
		assert!(owner.session.tab_index(moved).is_none(), "gone from its window");
		let surplus = opened_with(&opened.session);
		assert!(opened.session.adopt_pane(handoff).is_none(), "it takes it");
		give_way(&mut opened.session, &surplus);

		let s = &opened.session;
		let [tab] = &s.tabs[..] else {
			panic!("one tab, not {}", s.tabs.len());
		};
		let there_now = hosts::host_of(tab.id);
		assert_ne!(there_now, host, "the host has another slot here");
		assert!(
			s.host(there_now)
				.is_some_and(|h| h.address() == owner_address(&owner, host))
		);
		let native = |ids: &[u64]| ids.iter().map(|&id| hosts::native(id)).collect::<Vec<_>>();
		assert_eq!(native(&tab.blocks()), native(&panes), "its splits as they were");
		assert_eq!(s.spaces.len(), 1, "no session of this machine beside it");
		// Its programs show there, never ended or started again.
		loop {
			owner.session.poll();
			opened.session.poll();
			let s = &opened.session;
			if s.tabs[0]
				.blocks()
				.iter()
				.all(|&id| s.pane(id).is_some_and(|p| p.term.is_some()))
			{
				break;
			}
			assert!(Instant::now() < deadline, "their screens never came");
			std::thread::sleep(Duration::from_millis(10));
		}
		assert_eq!(programs(&watcher), running);
	}

	/// The address of host `host` of window `app`.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn owner_address(app: &Tern, host: hosts::HostId) -> &str {
		app.session.host(host).expect("the host").address()
	}

	/// The tabs a remote host kept under the key it gave a new window are not
	/// the window's to close: only its own fresh ones give way.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_new_window_never_closes_what_its_host_kept() {
		let dir = tempfile::tempdir().expect("tmp");
		let socket = crate::daemon::private_socket(dir.path());
		let served = socket.clone();
		stencil_thread::Builder::new("tern-test-daemon", stencil_thread::Qos::User)
			.spawn(move || crate::daemon::serve(&served))
			.expect("daemon thread");
		let kept = window(&socket, "4");
		assert_eq!(kept.session.tabs.len(), 1);
		let mut opened = window(&socket, "5");
		let own: Vec<u64> = opened.session.tabs.iter().map(|t| t.id).collect();
		// Its structure is there once the daemon answers after it.
		let host = kept
			.session
			.host(hosts::LOCAL)
			.and_then(|h| h.link.client());
		host.expect("attached").inspect().expect("inspects");
		let (client, welcome) = attached(&socket, "4");
		let host = opened
			.session
			.attach_client("box", client, welcome)
			.expect("the host attaches");
		assert!(
			opened
				.session
				.tabs
				.iter()
				.any(|t| hosts::host_of(t.id) == host)
		);
		assert_eq!(opened_with(&opened.session), own);
	}

	/// The global hotkey settings register their keys from the window (alone
	/// in its process), unregister one when cleared, and a press of either
	/// is the window's; a bad spelling registers nothing.
	#[test]
	fn the_global_hotkeys_follow_the_settings() {
		let settings = crate::settings::Settings {
			shell: String::from("/bin/sh"),
			global_hotkey: String::from("alt+space"),
			quick_hotkey: String::from("alt+k"),
			..Default::default()
		};
		let mut app = Tern::new(crate::session::Session::new(settings, std::env::temp_dir(), true));
		sync_global(&mut app);
		let alt_space: Accelerator = "Alt+Space".parse().expect("accelerator");
		let alt_k: Accelerator = "Alt+K".parse().expect("accelerator");
		assert_eq!(app.windows.held, Hotkeys { show: Some(alt_space), quick: Some(alt_k) });
		assert!(hotkey_pressed(&mut app, alt_space));
		assert!(hotkey_pressed(&mut app, alt_k));
		assert!(!hotkey_pressed(&mut app, "Alt+J".parse().expect("accelerator")));
		app.session.settings.global_hotkey.clear();
		sync_global(&mut app);
		assert_eq!(app.windows.held, Hotkeys { show: None, quick: Some(alt_k) });
		assert!(!hotkey_pressed(&mut app, alt_space));
		app.session.settings.global_hotkey = String::from("alt");
		sync_global(&mut app);
		assert_eq!(app.windows.held.show, None, "a modifier alone is no hotkey");
	}

	/// A window opening takes on the process's settings; one whose own
	/// setting changed decides it for the process, and the others follow.
	#[test]
	fn the_window_that_changed_a_global_setting_decides_it() {
		let mut process = None;
		let mut first = (None, QuickStyle::Drop);
		assert!(follow(&mut first.0, &mut process, &mut first.1), "the first window decides");
		let mut opening = (None, QuickStyle::Summon);
		assert!(!follow(&mut opening.0, &mut process, &mut opening.1));
		assert_eq!(opening.1, QuickStyle::Drop, "a window opening takes the process's on");
		opening.1 = QuickStyle::Summon;
		assert!(follow(&mut opening.0, &mut process, &mut opening.1), "its own change decides");
		assert!(!follow(&mut first.0, &mut process, &mut first.1));
		assert_eq!(first.1, QuickStyle::Summon, "the other window follows");
	}

	/// A window that closes with the quick terminal still to open (another
	/// handshake went first) leaves the hotkey working: its next press asks
	/// again instead of waiting on a window that never opens.
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	#[test]
	fn a_quick_terminal_queued_by_a_closed_window_opens_on_the_next_press() {
		REGISTRY.with_borrow_mut(|r| {
			r.quick.window = QuickWindow::Opening;
			r.quick.asked = true;
		});
		let mut window = Window::default();
		window.quick = true;
		drop(window);
		REGISTRY.with_borrow(|r| {
			assert_eq!(r.quick.window, QuickWindow::Closed);
			assert!(!r.quick.asked);
		});
	}

	#[test]
	fn a_new_window_takes_the_lowest_key_no_window_took() {
		let taken = |keys: &[&str]| keys.iter().map(|&k| k.to_owned()).collect::<BTreeSet<_>>();
		assert_eq!(lowest_free(&taken(&[""])), "2", "the first window's key is empty");
		assert_eq!(lowest_free(&taken(&["", "2", "3"])), "4");
		// A reported window keeps its key: the gap below it fills.
		assert_eq!(lowest_free(&taken(&["", "3"])), "2");
	}

	#[cfg(desktop)]
	#[test]
	fn the_updater_passes_to_the_first_window_left_open() {
		let mut r = Registry::default();
		let wake = || stencil_thread::Wake::new(|| {});
		for slot in 1..=3 {
			r.open.push((slot, wake()));
		}
		// The launch's first window carries them; the others do not ask to.
		assert!(!r.inherits(1, true));
		assert!(!r.inherits(2, false));
		assert!(!r.inherits(3, false));
		// It closes: the first window left takes over, once.
		r.closed(1);
		assert!(!r.inherits(3, false), "window 2 comes first");
		assert!(r.inherits(2, false));
		assert!(!r.inherits(2, true));
		assert!(!r.inherits(3, false));
		// The quick terminal never does.
		r.quick.window = QuickWindow::Open(3);
		r.closed(2);
		assert!(!r.inherits(3, false));
		// Nor a window of a process where none carried them.
		let mut headless = Registry::default();
		headless.open.push((1, wake()));
		assert!(!headless.inherits(1, false));
	}

	/// The path from the carrier closing to another window carrying on: the
	/// close wakes the window that takes over, and its next sync starts
	/// what it carries, once, with what the carrier left under way.
	#[cfg(desktop)]
	#[test]
	fn closing_the_carrier_wakes_the_window_that_takes_over_its_work() {
		use std::sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		};
		let open = || {
			let session = crate::session::Session::new(
				crate::settings::Settings::default(),
				std::env::temp_dir(),
				true,
			);
			let mut app = Tern::new(session);
			let woken = Arc::new(AtomicUsize::new(0));
			let count = woken.clone();
			attach(
				&mut app,
				stencil_thread::Wake::new(move || {
					count.fetch_add(1, Ordering::SeqCst);
				}),
			);
			(app, woken)
		};
		let (first, _) = open();
		let (second, second_woken) = open();
		let (mut third, third_woken) = open();
		// The first window carries them, and closes with a check of its
		// user's still under way.
		let left = Pending { update: true, tools: [false, true, false] };
		REGISTRY.with_borrow_mut(|r| {
			r.carrier = slot_of(&first);
			r.pending = left;
		});
		drop(first);
		assert_eq!(
			(second_woken.load(Ordering::SeqCst), third_woken.load(Ordering::SeqCst)),
			(1, 0),
			"the first window left open is woken, with no other wake"
		);
		// It closes before it took over: the next one is woken instead.
		drop(second);
		assert_eq!(third_woken.load(Ordering::SeqCst), 1);
		let mut carried = Vec::new();
		inherit_with(&mut third, |_, pending| carried.push(pending));
		inherit_with(&mut third, |_, pending| carried.push(pending));
		assert_eq!(carried, [left], "it starts them once, going on with the check");
		assert_eq!(REGISTRY.with_borrow(|r| r.carrier), slot_of(&third));
	}

	/// Opening, closing and opening a window again gives the new one the
	/// closed window's key, not the next number, while a key another open
	/// window still shows stays taken.
	#[test]
	fn a_closed_windows_key_is_taken_again() {
		let mut r = Registry::default();
		let open = |r: &mut Registry, key: Option<&str>| {
			let key = key.map_or_else(|| lowest_free(&r.keys), str::to_owned);
			r.keys.insert(key.clone());
			r.next += 1;
			r.open_keys.insert(r.next, key);
			r.next
		};
		open(&mut r, Some(""));
		let second = open(&mut r, None);
		assert_eq!(r.open_keys[&second], "2");
		r.closed(second);
		assert_eq!(lowest_free(&r.keys), "2", "the closed window's key is free again");
		let again = open(&mut r, None);
		assert_eq!(r.open_keys[&again], "2");
		let mirror = open(&mut r, Some("2"));
		r.closed(again);
		assert_eq!(lowest_free(&r.keys), "3", "another window still shows 2");
		r.closed(mirror);
		assert_eq!(lowest_free(&r.keys), "2");
	}
}
