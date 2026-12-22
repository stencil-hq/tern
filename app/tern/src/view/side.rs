//! Side panels: the plugins' columns at the stage's left and right edges
//! (`styles/side.css`).
//!
//! A window entry mounts a UI bundle in `side.left` or `side.right`
//! (`tern.ui.mount`, [`crate::plugins`]). The column belongs to the window,
//! not to a tab: switching tabs or sessions changes the stage's panes and
//! leaves it as it stands, with its scroll, focus and drafts. Several
//! mounts in one column share its height, in mount order.
//!
//! A column takes its room from the stage, as the Files pane does
//! ([`super::files`]): the stage gives up an inline margin, so the column
//! keeps the stage's top and bottom under every layout's bars. The left one
//! stands at the window's side of the Files pane (`side.left · Files ·
//! panes · side.right`). The columns are the stage's siblings, placed from
//! its box ([`stage_resized`]), so a tab sliding out on the carousel, which
//! clips the stage, never passes over them; a stage that a tab swipe moves
//! is cropped beside them too ([`super::tabswipe`]).
//!
//! A column shows while it holds a mount and the stage keeps [`MIN_STAGE`]
//! beside both; otherwise it folds away with its mounts alive, and comes
//! back as the window widens. The phone shell has none. Dragging a column's
//! inner edge resizes it and a double click gives it back its default
//! width; the widths are remembered ([`Settings::side_left_width`]).
//!
//! [`Settings::side_left_width`]: crate::settings::Settings::side_left_width

use stencil_ui::{
	Document, EventKind, NodeId, PointerButton, Sheet, Tag,
	css::{Length, Property as P},
	sheet,
};
use tern_plugins::replica::slots::{self, Slot};

use super::{
	Tern,
	reactive::{self, Change, Phase, Reaction},
};
use crate::settings::{DEFAULT_SIDE_WIDTH, MAX_SIDE_WIDTH, MIN_SIDE_WIDTH};

const SIDE: Sheet = sheet!("../../styles/side.css");

/// The width the stage keeps beside the columns (px): narrower, they fold.
const MIN_STAGE: f32 = 480.0;
/// The share of the window one column takes at most.
const MAX_SHARE: f32 = 0.4;
/// How long the panes take to give a column room or grow back into it (ms).
const GLIDE_MS: f64 = 320.0;

/// A stage edge with a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
	/// The window's side of the Files pane.
	Left,
	/// Past the panes.
	Right,
}

impl Side {
	/// Both, in the order [`SidePanels`] keeps them.
	const ALL: [Self; 2] = [Self::Left, Self::Right];

	const fn at(self) -> usize {
		self as usize
	}

	/// The slot a window entry names to mount in it.
	const fn slot(self) -> Slot {
		match self {
			Self::Left => Slot::SideLeft,
			Self::Right => Slot::SideRight,
		}
	}

	/// Its `data-side`.
	const fn name(self) -> &'static str {
		match self {
			Self::Left => "left",
			Self::Right => "right",
		}
	}
}

/// A drag of a column's inner edge.
#[derive(Clone, Copy, Debug)]
struct Grip {
	side: Side,
	/// Viewport `x` where the drag started.
	x0:   f32,
	/// The column's width then (px).
	w0:   f32,
	/// Its remembered width then, restored when the drag is canceled.
	prev: Option<u16>,
}

/// The columns' hosts and the room they hold.
#[derive(Debug, Default)]
pub struct SidePanels {
	/// The columns ([`Side::at`]); unset until [`mount`].
	hosts: [NodeId; 2],
	/// The room each takes beside the stage (px): its width while it shows.
	room:  [u16; 2],
	/// The stage's box the columns stand against, as gaps in the panel
	/// (px): top, bottom, left, right. The left and right gaps leave out the
	/// stage's own margins.
	frame: Option<[f32; 4]>,
	/// The edge being dragged.
	grip:  Option<Grip>,
}

struct View;

impl Reaction for View {
	type Props = ();

	const PHASE: Phase = Phase::Layout;

	fn react(app: &mut Tern, _: NodeId, (): &(), _: Change) {
		sync(app);
	}
}

pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.side.hosts[Side::Left.at()];
	reactive::install::<View>(&mut app.ui, owner, ());
}

/// Mounts both columns into the panel, beside the stage, and publishes them
/// as the window's `side.left` and `side.right` slots.
pub fn mount(app: &mut Tern) {
	let panel = app.regions.panel;
	let doc = &mut app.ui;
	stencil_kit::add_sheets(doc, &[SIDE]);
	let body = doc.body();
	for side in Side::ALL {
		let label = match side {
			Side::Left => stencil_i18n::tr!("core.side.left"),
			Side::Right => stencil_i18n::tr!("core.side.right"),
		};
		let host = doc.create(Tag::Aside);
		doc.add_class(host, "tn-side");
		doc.set_attr(host, "data-side", side.name());
		doc.set_attr(host, "aria-label", label.into_owned());
		doc.append(panel, host);
		mount_grip(doc, host, side);
		slots::register(doc, body, side.slot(), host);
		// The sheet shows the column while it holds a mount, so one that came
		// or went without the window entry asking (a reload, a faulted
		// bundle) changes its box.
		doc.observe_size(host, |doc, _, _| super::defer_tracked(doc, sync));
		app.side.hosts[side.at()] = host;
	}
}

/// Mounts `side`'s resize grip on its column's inner edge.
fn mount_grip(doc: &mut Document, host: NodeId, side: Side) {
	let description =
		stencil_i18n::tr!("files_carly.files_mod.drag_to_resize_double_click_for_the_default_width");
	let grip = doc.create(Tag::Div);
	doc.add_class(grip, "tn-side-grip");
	doc.set_attr(grip, "role", "separator");
	doc.set_attr(grip, "aria-orientation", "vertical");
	doc.set_attr(grip, "aria-description", description.into_owned());
	doc.append(host, grip);
	doc.on_event(grip, EventKind::PointerDown, move |doc, ev| {
		let (button, x, current) = (ev.button, ev.x, ev.current);
		if button != PointerButton::Primary {
			return;
		}
		ev.stop();
		ev.prevent();
		super::defer(doc, move |app| grip_down(app, side, x, current));
	});
	doc.on_event(grip, EventKind::PointerMove, |doc, ev| {
		let x = ev.x;
		super::defer(doc, move |app| grip_move(app, x));
	});
	for kind in [EventKind::PointerUp, EventKind::LostPointerCapture] {
		doc.on_event(grip, kind, |doc, ev| {
			let current = ev.current;
			super::defer(doc, move |app| grip_up(app, current));
		});
	}
	doc.on_event(grip, EventKind::PointerCancel, |doc, ev| {
		let current = ev.current;
		super::defer(doc, move |app| grip_cancel(app, current));
	});
	doc.on_event(grip, EventKind::DblClick, move |doc, ev| {
		ev.stop();
		super::defer(doc, move |app| set_width(app, side, None));
	});
}

/// The room `side`'s column takes beside the stage (px): 0 while it is
/// empty or folded.
pub fn room(app: &Tern, side: Side) -> f32 {
	f32::from(app.side.room[side.at()])
}

/// The room both columns take (px).
pub fn rooms(app: &Tern) -> f32 {
	room(app, Side::Left) + room(app, Side::Right)
}

/// `side`'s remembered width.
const fn saved(app: &Tern, side: Side) -> Option<u16> {
	match side {
		Side::Left => app.session.settings.side_left_width,
		Side::Right => app.session.settings.side_right_width,
	}
}

/// Remembers `side`'s width (in memory: [`set_width`] and the drag's end
/// save it).
const fn remember(app: &mut Tern, side: Side, width: Option<u16>) {
	match side {
		Side::Left => app.session.settings.side_left_width = width,
		Side::Right => app.session.settings.side_right_width = width,
	}
}

/// `width` within [`MIN_SIDE_WIDTH`]…min([`MAX_SIDE_WIDTH`], 40% of the
/// window).
fn clamp_width(app: &Tern, width: u16) -> u16 {
	let vw = app.ui.viewport.w;
	let max = if vw > 0.0 {
		(vw * MAX_SHARE).max(f32::from(MIN_SIDE_WIDTH)) as u16
	} else {
		MAX_SIDE_WIDTH
	};
	width.clamp(MIN_SIDE_WIDTH, MAX_SIDE_WIDTH.min(max))
}

/// Whether `side`'s column holds a mount.
fn holds(app: &Tern, side: Side) -> bool {
	let host = app.side.hosts[side.at()];
	app.ui
		.children(host)
		.iter()
		.any(|&child| app.ui.has_class(child, "plugin-mount"))
}

/// The room each column wants: its width while it holds a mount, none on
/// the phone or once the stage would keep less than [`MIN_STAGE`].
fn wanted(app: &Tern) -> [u16; 2] {
	if super::phone::on(app) {
		return [0; 2];
	}
	let want = Side::ALL.map(|side| {
		if holds(app, side) {
			clamp_width(app, saved(app, side).unwrap_or(DEFAULT_SIDE_WIDTH))
		} else {
			0
		}
	});
	let taken = f32::from(want[0]) + f32::from(want[1]);
	let vw = app.ui.viewport.w;
	if vw > 0.0 && vw - taken < MIN_STAGE {
		[0; 2]
	} else {
		want
	}
}

/// Brings the columns up to date: which show, how wide, and the room the
/// stage gives them.
///
/// The panes give way or grow back on their spring, as they do beside the
/// Files pane; a dragged edge moves them at once.
pub fn sync(app: &mut Tern) {
	let hosts = app.side.hosts;
	if !app.ui.contains(hosts[0]) {
		return;
	}
	let want = wanted(app);
	for side in Side::ALL {
		let (host, room) = (hosts[side.at()], want[side.at()]);
		// The sheet shows a column that holds a mount; folded, it stays away.
		app.ui.toggle_class(host, "fold", room == 0);
		if room > 0 {
			app.ui
				.style(host)
				.var("--side-w", Length::Px(f32::from(room)));
		}
	}
	if want == app.side.room {
		return;
	}
	let stage = app.stage.root();
	// Before the first layout there is nothing to glide from.
	let was = app.side.frame.map(|_| app.ui.rect(stage).raw());
	app.side.room = want;
	super::files::rooms_changed(app);
	app.ui
		.style(stage)
		.set(P::MarginRight, f32::from(want[Side::Right.at()]));
	let bar = super::widgets::bar(app);
	app.ui
		.style(bar)
		.var("--side-room-r", Length::Px(f32::from(want[Side::Right.at()])));
	if let Some(was) = was
		&& app.side.grip.is_none()
	{
		super::stage::resize_from(app, was, GLIDE_MS);
	}
}

/// Places the columns against the stage's box once it is laid out
/// ([`super::stage`]'s size observer, before the Files pane hears of it).
///
/// They take its top and bottom, and the edges it would have without the
/// room it gives up, which is the room that layout had. Then a window that
/// crossed [`MIN_STAGE`] or moved a width's cap folds, shows or resizes the
/// columns; the stage's next size finds them in place.
pub fn stage_resized(app: &mut Tern) {
	let hosts = app.side.hosts;
	if !app.ui.contains(hosts[0]) {
		return;
	}
	place(app);
	sync(app);
}

/// Sets the columns' place from the stage's laid out box.
fn place(app: &mut Tern) {
	let hosts = app.side.hosts;
	let (stage, panel) = (app.stage.root(), app.regions.panel);
	let at = app.ui.offset_in(stage, panel);
	let (size, room) = (app.ui.box_size(stage), app.ui.box_size(panel));
	let left = at.x - super::files::room(app) - self::room(app, Side::Left);
	let right = room.w - at.x - size.w - self::room(app, Side::Right);
	let frame = [at.y, room.h - at.y - size.h, left, right];
	if app.side.frame == Some(frame) {
		return;
	}
	app.side.frame = Some(frame);
	for side in Side::ALL {
		let edge = match side {
			Side::Left => left,
			Side::Right => right,
		};
		app.ui
			.style(hosts[side.at()])
			.var("--side-top", Length::Px(frame[0]))
			.var("--side-bottom", Length::Px(frame[1]))
			.var("--side-edge", Length::Px(edge));
	}
}

/// Keeps `side`'s new width (`None`: the default).
fn set_width(app: &mut Tern, side: Side, width: Option<u16>) {
	let width = width.map(|w| clamp_width(app, w));
	if saved(app, side) != width {
		remember(app, side, width);
		app.session.save_settings();
	}
	app.render();
}

/// Starts dragging `side`'s inner edge.
fn grip_down(app: &mut Tern, side: Side, x: f32, current: NodeId) {
	let w0 = room(app, side);
	if w0 <= 0.0 {
		return;
	}
	app.side.grip = Some(Grip { side, x0: x, w0, prev: saved(app, side) });
	app.ui.set_pointer_capture(current);
	app.ui.add_class(current, "dragging");
}

/// Follows the pointer with the column's edge: the left column grows as it
/// moves right, the right one as it moves left.
fn grip_move(app: &mut Tern, x: f32) {
	let Some(grip) = app.side.grip else {
		return;
	};
	let dx = match grip.side {
		Side::Left => x - grip.x0,
		Side::Right => grip.x0 - x,
	};
	let width = clamp_width(app, (grip.w0 + dx).round().max(0.0) as u16);
	remember(app, grip.side, Some(width));
	sync(app);
}

/// Ends the drag and keeps the width.
fn grip_up(app: &mut Tern, current: NodeId) {
	let Some(grip) = app.side.grip.take() else {
		return;
	};
	app.ui.remove_class(current, "dragging");
	if saved(app, grip.side) != grip.prev {
		app.session.save_settings();
	}
	app.render();
}

/// Cancels an interrupted drag: the column takes back the width it had.
fn grip_cancel(app: &mut Tern, current: NodeId) {
	let Some(grip) = app.side.grip.take() else {
		return;
	};
	app.ui.remove_class(current, "dragging");
	remember(app, grip.side, grip.prev);
	app.render();
}
