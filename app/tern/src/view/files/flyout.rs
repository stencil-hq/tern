//! The Files pane's hover card.
//!
//! The pointer resting [`DELAY_MS`] on a file
//! row (the tree's `.ft-row`, the Changes tab's `.ki-file`) flies the file
//! out of it in a read-only peek ([`quicklook::hover_row`]), timed like a
//! tooltip:
//! - while a card shows, moving to another file row moves the card there at
//!   once (the same card, naming that file; the file itself is read once the
//!   pointer rests on the row, so rows it only crosses read nothing), and for
//!   [`WARM_MS`] after the pointer left a card the next rests no time;
//! - it stays while the pointer is on its row or on the card, the pointer
//!   heading for the card keeping its row hovered on the way
//!   ([`stencil_ui::Document::set_aim_host`]: the safe triangle), and goes
//!   [`GRACE_MS`] after it left both;
//! - a press anywhere but on the card or its row, a key (Esc included, the
//!   card's own text keeping its keys), the wheel over the pane or a drag
//!   starting hides it, and that row shows none again until the pointer leaves
//!   it;
//! - while a context menu opened on it is open ([`quicklook::menu`]), it stays
//!   wherever the pointer goes, and presses and keys in the menu are the
//!   menu's;
//! - a click on its row ([`promote`]) glimpses the file, the glimpse growing
//!   out of the card ([`super::super::glimpse::grow_from`]).
//!
//! No card shows while a glimpse does (it follows the tree instead), while
//! a pane is dragged, while another peek is open, or for touch, which has
//! no hover. Everything the card shows is a click away, so nothing needs
//! it.
//!
//! A pointer move only notes that it happened ([`follow`]): the card
//! catches up once before the next frame ([`settle`]; a press lets it
//! catch up first), however many moves that frame brings, and a hidden
//! card's shell is kept for the next row ([`quicklook::hide_row`]), so
//! moving, scrolling and typing mount, render and read nothing.

use stencil_ui::{
	EventKind, Key, NodeId, PointerButton, PointerType,
	input::{HoverTiming, HoverWatch},
};

use super::FileRef;
use crate::view::{Tern, defer_tracked, glimpse, quicklook};

/// How long (ms) the pointer rests on a file row before its card shows.
/// Matches the surface hovercard's 350/200/150 ms timing.
pub const DELAY_MS: f64 = 350.0;
/// How long (ms) after a card hid the next one shows without a rest.
pub const WARM_MS: f64 = 200.0;
/// How long (ms) a card waits for the pointer to come back to its row or
/// onto it (on its way there, the row stays hovered).
pub const GRACE_MS: f64 = 150.0;

/// The hover card's timing (see the module docs).
#[derive(Debug, Default)]
pub struct Flyout {
	/// What the pointer does.
	watch:   HoverWatch<FileRef>,
	/// Row whose tooltip is suppressed while its card is open.
	host:    Option<NodeId>,
	/// A primary press is down: nothing changes until it lifts.
	pressed: bool,
	/// The last pointer was a finger.
	touch:   bool,
	/// The pointer moved since the card last caught up with it: [`settle`]
	/// is on its way ([`follow`]).
	noted:   bool,
	/// The card its own pointer listeners are on ([`show`]): kept from row
	/// to row, it takes them once.
	wired:   Option<NodeId>,
}

/// What the pointer is over.
enum Under {
	/// The card.
	Card,
	/// A file row: its file and element.
	Row(FileRef, NodeId),
	/// Anything else.
	Away,
}

/// Deferred flyout updates scheduled on `app.tree.root`.
#[derive(Clone, Copy)]
enum FlyoutAction {
	Follow,
	Due,
}

/// Attaches the pane's and the document's listeners.
pub fn attach(app: &mut Tern) {
	let (root, body) = (app.tree.root, app.ui.body());
	app.ui.on_action::<FlyoutAction>(root, |doc, action| {
		let action = *action;
		// Quick Look renders an opened card and schedules a closed card's
		// cleanup. Following the pointer or waiting for a rest needs neither.
		defer_tracked(doc, move |app| match action {
			FlyoutAction::Follow => {
				app.tree.flyout.noted = false;
				settle(app);
			},
			FlyoutAction::Due => settle(app),
		});
		true
	});
	app.ui.on(root, EventKind::PointerMove, |doc, ev| {
		let touch = ev.pointer.kind == PointerType::Touch;
		defer_tracked(doc, move |app| moved(app, touch));
	});
	app.ui
		.on(root, EventKind::PointerLeave, |doc, _| defer_tracked(doc, follow));
	app.ui
		.on(root, EventKind::Wheel, |doc, _| defer_tracked(doc, dismiss));
	app.ui.on_capture(body, EventKind::PointerDown, |doc, ev| {
		let touch = ev.pointer.kind == PointerType::Touch;
		let primary = ev.button == PointerButton::Primary;
		let target = ev.target;
		defer_tracked(doc, move |app| press(app, touch, primary, target));
	});
	for kind in [EventKind::PointerUp, EventKind::PointerCancel, EventKind::DragEnd] {
		app.ui.on_capture(body, kind, |doc, _| {
			defer_tracked(doc, |app| app.tree.flyout.pressed = false);
		});
	}
	app.ui.on_capture(body, EventKind::KeyDown, |doc, ev| {
		let escape = ev.key == Some(Key::Escape);
		defer_tracked(doc, move |app| key(app, escape));
	});
}

/// Whether no card may show now: a glimpse shows, a pane is dragged, a
/// menu or another peek is open, or the pointer is a finger.
pub fn blocked(app: &Tern) -> bool {
	app.tree.flyout.touch
		|| app.session.glimpse().is_some()
		|| app.pane_drag.dragging().is_some()
		|| crate::view::menus::is_open(app)
		|| (quicklook::is_open(app) && quicklook::row_card(app).is_none())
}

/// A pointer move over the pane or the card.
fn moved(app: &mut Tern, touch: bool) {
	app.tree.flyout.touch = touch;
	follow(app);
}

/// Notes that the pointer moved over the pane or the card: [`settle`] runs
/// once before the next frame, however many moves arrive until then.
pub fn follow(app: &mut Tern) {
	if std::mem::replace(&mut app.tree.flyout.noted, true) {
		return;
	}
	let root = app.tree.root;
	app.ui.after_for(root, 0.0, move |doc| {
		doc.emit(root, FlyoutAction::Follow);
	});
}

/// Brings the card up to where the pointer is (see the module docs):
/// [`follow`] asks for it, and its own timers call it again when a rest or
/// the grace runs out.
fn settle(app: &mut Tern) {
	if app.tree.flyout.pressed || quicklook::menu(app).is_some() {
		return;
	}
	let now = app.ui.now;
	let card = quicklook::row_card(app).map(|(_, f)| f.clone());
	if blocked(app) {
		if card.is_some() {
			quicklook::hide_row(app);
		}
		app.tree.flyout.watch.clear();
		return;
	}
	let under = under(app);
	let host = match &under {
		Under::Card => card.clone(),
		Under::Row(file, _) => Some(file.clone()),
		Under::Away => None,
	};
	let watch = &mut app.tree.flyout.watch;
	if card.is_none() && watch.shown().is_some() {
		watch.dismiss(None, now, WARM_MS);
	}
	let previous_due = watch.due();
	watch.follow(
		host,
		now,
		HoverTiming { delay: DELAY_MS, warm: WARM_MS, grace: GRACE_MS },
		true,
		false,
	);
	let shown = watch.shown().cloned();
	let due = watch.due();
	if shown != card {
		match (shown, under) {
			(Some(file), Under::Row(_, host)) => show(app, &file, host, card.is_some()),
			(None, _) if card.is_some() => {
				quicklook::hide_row(app);
			},
			_ => {},
		}
	}
	if let Some(due) = due.filter(|due| Some(*due) != previous_due) {
		let root = app.tree.root;
		app.ui.debounce(root, (due - now).max(0.0), move |doc| {
			doc.emit(root, FlyoutAction::Due);
		});
	}
}

/// What the pointer is over: the card, a file row of the pane (a folder is
/// none), or anything else.
fn under(app: &Tern) -> Under {
	if let Some((card, _)) = quicklook::row_card(app)
		&& app.ui.hovered_within(card).is_some()
	{
		return Under::Card;
	}
	let Some(hovered) = app.ui.hovered_within(app.tree.root) else {
		return Under::Away;
	};
	let tree_row = app.ui.closest(hovered, ".ft-row").and_then(|row| {
		let i = app.ui.item_index(super::items(app)?, row)?;
		match super::row_path(app, i)? {
			(host, path, false) => Some((row, FileRef { host, path })),
			(_, _, true) => None,
		}
	});
	let row = tree_row.or_else(|| {
		let row = app.ui.closest(hovered, ".ki-row.ki-file")?;
		Some((row, crate::view::git::changes::files::hover_file(app, row)?))
	});
	match row {
		Some((row, file)) => Under::Row(file, row),
		None => Under::Away,
	}
}

/// Shows `file`'s card out of its row `host` (`warm`: in place of another
/// row's, whose card moves over).
fn show(app: &mut Tern, file: &FileRef, host: NodeId, warm: bool) {
	let at = app.ui.rect(host).raw();
	let side = app.ui.rect(app.tree.root).raw();
	if !quicklook::hover_row(app, file, at, side, warm) {
		app.tree.flyout.watch.clear();
		return;
	}
	app.tree.flyout.host = Some(host);
	HoverWatch::<FileRef>::suppress_tooltip(&mut app.ui, host, true);
	if let Some((card, _)) = quicklook::row_card(app) {
		HoverWatch::<FileRef>::suppress_tooltip(&mut app.ui, card, true);
		app.ui.set_aim_host(card, Some(host));
		if app.tree.flyout.wired != Some(card) {
			app.tree.flyout.wired = Some(card);
			for kind in [EventKind::PointerMove, EventKind::PointerLeave] {
				app.ui.on(card, kind, |doc, _| defer_tracked(doc, follow));
			}
		}
	}
}

/// Releases the row's tooltip, and the card's link to it, when a row card
/// closes.
pub(crate) fn release_host(app: &mut Tern) {
	if let Some(host) = app.tree.flyout.host.take() {
		HoverWatch::<FileRef>::suppress_tooltip(&mut app.ui, host, false);
	}
	if let Some(card) = app.tree.flyout.wired {
		app.ui.set_aim_host(card, None);
	}
}

/// Hides the card and calls off a rest, silencing the row under the
/// pointer until it leaves it (a press, a key, the wheel, a drag).
pub fn dismiss(app: &mut Tern) {
	let fly = &app.tree.flyout;
	if fly.watch.shown().is_none()
		&& fly.watch.pending().is_none()
		&& fly.watch.warm_until() <= app.ui.now
		&& quicklook::row_card(app).is_none()
	{
		return;
	}
	let silenced = match under(app) {
		Under::Row(file, ..) => Some(file),
		Under::Card | Under::Away => None,
	};
	quicklook::hide_row(app);
	// Explicit dismissal ends the warm window. Otherwise the next row
	// scrolling under a stationary pointer opens and reads its file at once.
	app.tree.flyout.watch.dismiss(silenced, app.ui.now, 0.0);
}

/// A press anywhere: on the card, its menu or its row it stays (the row's
/// click glimpses it, [`promote`]); anywhere else it hides.
fn press(app: &mut Tern, touch: bool, primary: bool, target: NodeId) {
	// A move the card has not caught up with came before the press: the
	// press finds the card where that move leaves it.
	if app.tree.flyout.noted {
		settle(app);
	}
	app.tree.flyout.touch = touch;
	app.tree.flyout.pressed = primary;
	let Some((card, file)) = quicklook::row_card(app).map(|(n, f)| (n, f.clone())) else {
		dismiss(app);
		return;
	};
	let menu = quicklook::menu(app);
	if app
		.ui
		.inclusive_ancestors(target)
		.any(|a| a == card || Some(a) == menu)
	{
		return;
	}
	if matches!(under(app), Under::Row(f, _) if f == file) {
		return;
	}
	dismiss(app);
}

/// A key: hides the card, unless its menu is open, or its own text has focus
/// and the key is not Esc.
fn key(app: &mut Tern, escape: bool) {
	if quicklook::menu(app).is_some() {
		return;
	}
	if let Some((card, _)) = quicklook::row_card(app)
		&& !escape
		&& app
			.ui
			.focused()
			.is_some_and(|f| app.ui.inclusive_ancestors(f).any(|a| a == card))
	{
		return;
	}
	dismiss(app);
}

/// A click on `file`'s row glimpses it: when its card shows, the card goes
/// and the glimpse grows out of it. Whether a card showed.
pub fn promote(app: &mut Tern, file: &FileRef) -> bool {
	let Some(card) = quicklook::row_card(app)
		.filter(|(_, f)| *f == file)
		.map(|(n, _)| n)
	else {
		dismiss(app);
		return false;
	};
	let from = app.ui.rect(card).raw();
	glimpse::grow_from(app, from);
	quicklook::close(app);
	let fly = &mut app.tree.flyout;
	fly.watch.dismiss(Some(file.clone()), app.ui.now, WARM_MS);
	fly.pressed = false;
	true
}
