//! Watch, picture in picture made a phone's (`#tn-ph-watch`).
//!
//! One pane kept
//! in sight in a small card over the other pages, its icon and name, a live
//! dot while it runs and a live picture of it under them — its cells as a
//! mirror of its grid, enlarged as the drawer's cards are
//! ([`super::phone::COVER_ZOOM`]) and scrolled so its latest line sits at
//! the card's foot. While its pane is out of sight the card draws it every
//! [`REFRESH_MS`] that it changed, laid out where nothing sees it as the
//! overview's darkroom does ([`super::thumbs`]); a pane drawing no grid (a
//! page, a file) shows its icon instead.
//!
//! The card is its own handle: dragged, it follows the finger 1:1; let go,
//! it lands in the nearest corner by where the throw was heading
//! (bouncy, a light impact); thrown off a side, it tucks into a slim tab at
//! that edge (a rigid impact) until a tap brings it back. A tap opens the
//! pane, a long press offers Open, Tuck and Stop watching. It hides while
//! its pane is the one on the screen. The ⋯ sheet's Watch and the search's
//! Watch in corner start it ([`watch`]).

use std::hash::{Hash, Hasher};

use stencil_i18n::tr;
use stencil_math::{Rect, Size, Vec2};
use stencil_ui::{
	Document, Event, InlineStyle, NodeId, PointerButton, TimerId,
	css::{Property as P, Transform},
	ui,
};

use super::{
	Tern,
	deck::{self, Deck},
	phone_sheet::{self, Row, Spec},
	surface,
	touch::{self, Haptic},
};

/// The card's size (px; `phone.css`).
const SIZE: Size = Size { w: 164.0, h: 104.0 };
/// Its head's height (px; `.pwt-head` in `phone.css`): the picture fills
/// the rest.
const HEAD: f32 = 30.0;
/// Its margin from the screen's sides (px).
const MARGIN: f32 = 12.0;
/// What a tucked card leaves in sight (px).
const TAB: f32 = 20.0;
/// The top bar's height (px; `--ph-top` in `phone.css`) before it is laid out.
const TOP: f32 = 52.0;
/// Room kept at the foot for a chat's composer or the key row (px).
const FOOT: f32 = 132.0;
/// How far a press travels before it drags the card (px).
const SLOP: f32 = 6.0;
/// How far ahead a release projects the card by its speed (ms).
const PROJECT: f32 = 180.0;
/// How often the card draws its pane while the pane is out of sight (ms).
const REFRESH_MS: f64 = 1000.0;

/// A corner the card rests in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Corner {
	/// Top left.
	TopLeft,
	/// Top right.
	TopRight,
	/// Bottom left.
	BottomLeft,
	/// Bottom right.
	#[default]
	BottomRight,
}

impl Corner {
	/// Whether it is on the left.
	const fn left(self) -> bool {
		matches!(self, Self::TopLeft | Self::BottomLeft)
	}

	/// Whether it is at the top.
	const fn top(self) -> bool {
		matches!(self, Self::TopLeft | Self::TopRight)
	}

	/// The corner on side `left`, at the top when `top`.
	const fn of(left: bool, top: bool) -> Self {
		match (left, top) {
			(true, true) => Self::TopLeft,
			(false, true) => Self::TopRight,
			(true, false) => Self::BottomLeft,
			(false, false) => Self::BottomRight,
		}
	}
}

/// The Watch card (a field of the phone shell).
#[derive(Default)]
pub struct Watch {
	/// `#tn-ph-watch`.
	root:   NodeId,
	/// The pane mirrored into the picture, and its grid's mirror.
	mirror: Option<(u64, NodeId)>,
	/// The pane's `.tn-pane` laid out out of sight while it is (`.shot`),
	/// and whether it was paused (`.sf-paused`) before.
	held:   Option<(NodeId, bool)>,
	/// What the hidden pane showed when last drawn ([`stamp`]).
	drawn:  Option<u64>,
	/// The picture's place last set: size (px), scale and offset (px).
	framed: Option<Rect>,
	/// The pane it watches.
	pane:   Option<u64>,
	/// The corner it rests in.
	corner: Corner,
	/// It is tucked into its side's edge.
	tucked: bool,
	/// A press on it that may become a drag, or the drag.
	press:  Option<Press>,
	/// The timer that draws its picture again while watching ([`refresh`]).
	timer:  Option<TimerId>,
}

/// A press on the card.
#[derive(Clone, Copy)]
struct Press {
	/// Where it started.
	x0:     f32,
	y0:     f32,
	/// The card's place then (px).
	at:     Vec2,
	/// Moving: a drag.
	moving: bool,
	/// The last move, for the release's speed.
	last:   (f32, f32, f64),
	/// The release's speed (px/ms).
	v:      Vec2,
}

/// Mounts the hidden card into the window's card, over the panes.
pub fn mount(app: &mut Tern) {
	let win = super::phone::top_bar(app);
	let Some(win) = app.ui.parent(win) else {
		return;
	};
	let ui = &mut app.ui;
	app.phone_ui.bar.watch.root = ui!(retain ui, win =>
		<div id="tn-ph-watch" role="button" tabindex="0" hidden aria-haspopup="dialog"
			on:pointerdown={|doc, ev| down(doc, ev)} on:pointermove={|doc, ev| moved(doc, ev)}
			on:pointerup={|doc, ev| up(doc, ev)} on:pointercancel={|doc, ev| cancel(doc, ev)}/>
	);
	ui.on_event(app.phone_ui.bar.watch.root, stencil_ui::EventKind::LostPointerCapture, cancel);
}

/// Starts watching pane `pane` in the bottom right corner, with a light
/// impact as the card lands.
pub fn watch(app: &mut Tern, pane: u64) {
	forget(app);
	let w = &mut app.phone_ui.bar.watch;
	w.pane = Some(pane);
	w.corner = Corner::BottomRight;
	w.tucked = false;
	app.ui.set_attr(w.root, "hidden", true);
	touch::haptic(app, Haptic::Light);
	place(app);
	refresh(app);
	app.render();
}

/// Stops watching.
pub fn stop(app: &mut Tern) {
	forget(app);
	let w = &mut app.phone_ui.bar.watch;
	w.pane = None;
	let root = w.root;
	app.ui.set_attr(root, "hidden", true);
}

/// Lets go of the pane watched so far: its mirror goes, and it hides as
/// the stage left it.
fn forget(app: &mut Tern) {
	if let Some(timer) = app.phone_ui.bar.watch.timer.take() {
		let root = app.phone_ui.bar.watch.root;
		app.ui.cancel_timer_for(root, timer);
	}
	drop_picture(app);
}

/// Releases only the picture: a replacement grid keeps the Watch timer.
fn drop_picture(app: &mut Tern) {
	release(app);
	let w = &mut app.phone_ui.bar.watch;
	w.drawn = None;
	w.framed = None;
	let Some((pane, mirror)) = w.mirror.take() else {
		return;
	};
	surface::unmirror(app, pane, mirror);
	if let Some(handle) = app.stage.grid_handle(pane) {
		handle.with_grid(&mut app.ui, |grid, doc| grid.unmirror(doc, mirror));
	}
	if app.ui.contains(mirror) {
		app.ui.remove(mirror);
	}
}

/// The pane it watches (automation state).
pub const fn watching(app: &Tern) -> Option<u64> {
	app.phone_ui.bar.watch.pane
}

/// Shows the card while its pane lives and isn't the one on the screen
/// (each render; its picture moves on each [`REFRESH_MS`]).
pub fn sync(app: &mut Tern) {
	show(app, false);
}

/// Shows the card as [`sync`] does; `draw`: its pane out of sight is drawn
/// again when what it shows changed.
fn show(app: &mut Tern, draw: bool) {
	let Some(pane) = app.phone_ui.bar.watch.pane else {
		return;
	};
	if !super::phone::on(app) {
		forget(app);
		let root = app.phone_ui.bar.watch.root;
		app.ui.set_attr(root, "hidden", true);
		return;
	}
	let Some(p) = app.session.pane(pane) else {
		stop(app);
		return;
	};
	let on_stage = app.session.tab().is_some_and(|t| t.focus == pane);
	let root = app.phone_ui.bar.watch.root;
	if on_stage {
		release(app);
		app.ui.patch_attr(root, "hidden", true);
		return;
	}
	let name = p.label();
	let busy = p.busy();
	let deck = Deck::pane(&app.session, p);
	let blank = app.stage.grid(&app.ui, pane).is_none();
	let was_hidden = app.ui.attr(root, "hidden").is_some();
	let mut pic = NodeId::default();
	ui!(patch &mut app.ui, root =>
		<div hidden={false} aria-label={tr!("phone.watch.watching_open", pane = &name)}>
			<div class="pwt-head">
				<span class="pwt-dk" aria-hidden="true">{deck::IconStack(&deck)}</span>
				<span class="pwt-name">{name}</span>
				<span class="pwt-live" aria-hidden="true" hidden={!busy}/>
			</div>
			<div class="pwt-shot" class:blank={blank} aria-hidden="true">
				<div ref={&mut pic} class="pwt-pic"/>
				<span class="pwt-big">
					if blank { {deck::IconStack(&deck)} }
				</span>
			</div>
		</div>
	);
	picture(app, pane, pic, draw || was_hidden);
	if was_hidden {
		app.ui.add_class(root, "pwt-in");
	}
}

/// Mirrors the out-of-sight grid into `pic` and scrolls to its latest line.
fn picture(app: &mut Tern, pane: u64, pic: NodeId, draw: bool) {
	let w = &app.phone_ui.bar.watch;
	// Another pane's, or a grid since replaced (the pane restarted).
	let stale = w.mirror.is_some_and(|(p, m)| {
		p != pane
			|| !app
				.stage
				.grid(&app.ui, p)
				.is_some_and(|g| g.mirrors().contains(&m))
	});
	if stale {
		drop_picture(app);
	}
	let fresh = app.phone_ui.bar.watch.mirror.is_none();
	if fresh {
		let Tern { ui, stage, .. } = app;
		let Some(mirror) = stage
			.grid_handle(pane)
			.and_then(|handle| handle.with_grid(ui, |grid, doc| grid.mirror(doc, pic)))
		else {
			return;
		};
		app.phone_ui.bar.watch.mirror = Some((pane, mirror));
		surface::mirror(app, pane, mirror);
	}
	if fresh || draw {
		draw_hidden(app, pane);
		frame(app, pane, pic);
	}
}

/// Draws pane `pane`, out of sight, for its mirror when what it shows
/// changed since: laid out where nothing sees it (`.tn-pane.off.shot`,
/// `stage.css`), its cells and surfaces drawn as the overview's darkroom
/// draws a hidden tab ([`surface::refresh_hidden`]).
fn draw_hidden(app: &mut Tern, pane: u64) {
	let Some(root) = app.stage.pane_root(pane) else {
		return;
	};
	if !app.ui.has_class(root, "off") {
		// Shown beside the focus: the stage draws it.
		release(app);
		return;
	}
	let now = app
		.session
		.pane(pane)
		.and_then(|p| p.term.as_ref().or(p.ended.as_ref()))
		.map(stamp);
	if now.is_none() || now == app.phone_ui.bar.watch.drawn {
		return;
	}
	if app.phone_ui.bar.watch.held.is_none_or(|(r, _)| r != root) {
		release(app);
		let paused = app.ui.has_class(root, "sf-paused");
		app.ui.add_class(root, "shot");
		app.ui.add_class(root, "sf-paused");
		app.phone_ui.bar.watch.held = Some((root, paused));
	}
	let cx = surface::Cx::of(app, false);
	// A grid never laid out (its tab not shown since launch) takes the
	// cell the focused one measured.
	let cell = app
		.session
		.focus_id()
		.and_then(|id| app.stage.grid(&app.ui, id))
		.and_then(stencil_termview::Grid::cell);
	let offers = surface::offers(&app.session, pane);
	let Tern { ui, stage, session, .. } = app;
	let (Some(handle), Some(views), Some(p)) =
		(stage.grid_handle(pane), stage.surfaces_only_mut(pane), session.pane_mut(pane))
	else {
		return;
	};
	let caption = p.label();
	let me = surface::PaneCx {
		id: pane,
		dir: p.dir.path.clone(),
		focused: false,
		caption: surface::caption(p, &caption),
		place: None,
		run_code: false,
		attach: false,
		offers,
		profile: "",
		pull: None,
		git: None,
		checkout: false,
	};
	let Some(term) = p.term.as_mut().or(p.ended.as_mut()) else {
		return;
	};
	if handle
		.with_grid(ui, |grid, doc| {
			if let Some(cell) = cell {
				grid.adopt_cell(doc, cell);
			}
			surface::refresh_hidden(doc, grid, views, term, &me, &cx);
			surface::sync_copies(doc, grid, views, term, &me, &cx);
		})
		.is_some()
	{
		app.phone_ui.bar.watch.drawn = now;
	}
}

/// What a pane's terminal shows, as a number that changes with it: its
/// screen, scroll and surfaces.
fn stamp(term: &stencil_term::Terminal) -> u64 {
	let mut hash = stencil_hash::hasher();
	let screen = term.screen();
	screen.version().hash(&mut hash);
	screen.graphics_generation().hash(&mut hash);
	screen.display_offset().hash(&mut hash);
	for s in screen.surfaces().iter() {
		s.key().hash(&mut hash);
		s.seq().hash(&mut hash);
		s.sheets_version().hash(&mut hash);
	}
	hash.finish()
}

/// Gives the pane watched back to the stage as it left it: hidden.
fn release(app: &mut Tern) {
	let Some((root, paused)) = app.phone_ui.bar.watch.held.take() else {
		return;
	};
	app.phone_ui.bar.watch.drawn = None;
	if app.ui.contains(root) {
		app.ui.remove_class(root, "shot");
		if !paused {
			app.ui.remove_class(root, "sf-paused");
		}
	}
}

/// Sizes the picture as pane `pane` shows on the stage and scales it into
/// the card's frame, enlarged by [`super::phone::COVER_ZOOM`] from its left,
/// scrolled so its latest line (the cursor's, or the last with text; a
/// covered pane's foot) sits at the frame's foot.
fn frame(app: &mut Tern, pane: u64, pic: NodeId) {
	let stage = app.ui.box_size(app.stage.root());
	if stage.w <= 0.0 || stage.h <= 0.0 {
		return;
	}
	let scale = SIZE.w * super::phone::COVER_ZOOM / stage.w;
	let seen = (SIZE.h - HEAD) / scale;
	// The last row with text, or the cursor's when lower.
	let last = app
		.session
		.pane(pane)
		.and_then(|p| p.term.as_ref().or(p.ended.as_ref()))
		.and_then(|term| {
			let screen = term.screen();
			let text = (0..screen.rows()).rev().find(|&row| {
				screen
					.runs(row)
					.iter()
					.any(|run| !run.text.trim().is_empty())
			});
			text.max(screen.cursor().map(|(row, _)| row))
		});
	let pad = app.session.settings.padding().h;
	let Tern { ui, stage: s, .. } = app;
	let foot = s
		.grid(ui, pane)
		.filter(|g| !ui.has_class(g.root(), "covered"))
		.zip(last)
		.and_then(|(g, row)| {
			// Rows sit apart where command blocks part: measured from the
			// first.
			let first = g.cell_rect(ui, 0, 0, 1)?;
			let at = g.cell_rect(ui, row, 0, 1)?;
			Some(pad * 2.0 + at.y - first.y + at.h)
		})
		.unwrap_or(stage.h);
	let off = (foot - seen).clamp(0.0, (stage.h - seen).max(0.0));
	let want = Rect { x: stage.w, y: stage.h, w: scale, h: off };
	if app.phone_ui.bar.watch.framed == Some(want) {
		return;
	}
	app.phone_ui.bar.watch.framed = Some(want);
	app.ui.set_style(
		pic,
		InlineStyle::new()
			.with(P::Width, stage.w)
			.with(P::Height, stage.h)
			.with(P::Transform, [Transform::translate_y(-off * scale), Transform::scale(scale)]),
	);
}

/// Draws the pane again every [`REFRESH_MS`] while watching ([`sync`]
/// draws it only when what it shows changed).
fn refresh(app: &mut Tern) {
	let root = app.phone_ui.bar.watch.root;
	let timer = app.ui.after_for(root, REFRESH_MS, move |doc| {
		crate::view::defer(doc, |app| {
			if app.phone_ui.bar.watch.pane.is_none() {
				return;
			}
			show(app, true);
			if app.phone_ui.bar.watch.pane.is_some() {
				refresh(app);
			}
		});
	});
	app.phone_ui.bar.watch.timer = Some(timer);
}

/// Where the card rests (px, its top left): its corner, or its side's edge
/// when tucked.
fn rest(app: &mut Tern) -> Vec2 {
	// Under the top bar as laid out (it grows by the status bar, `--tn-top`).
	let top_bar = super::phone::top_bar(app);
	let bar = app.ui.rect(top_bar).raw();
	let w = &app.phone_ui.bar.watch;
	let (vw, vh) = (app.ui.viewport.w, app.ui.viewport.h);
	let x = match (w.corner.left(), w.tucked) {
		(true, false) => MARGIN,
		(false, false) => vw - SIZE.w - MARGIN,
		(true, true) => TAB - SIZE.w,
		(false, true) => vw - TAB,
	};
	let top = if bar.h > 0.0 { bar.y + bar.h } else { TOP } + MARGIN;
	let y = if w.corner.top() {
		top
	} else {
		(vh - SIZE.h - FOOT).max(top)
	};
	Vec2::new(x, y)
}

/// Puts the card where it rests (on its spring, `phone.css`).
fn place(app: &mut Tern) {
	let Vec2 { x, y } = rest(app);
	let w = &app.phone_ui.bar.watch;
	let (root, tucked) = (w.root, w.tucked);
	let ui = &mut app.ui;
	ui.toggle_class(root, "pwt-tucked", tucked);
	ui.style(root)
		.set(P::Transform, [Transform::translate_x(x), Transform::translate_y(y)]);
}

/// Only the pointer captured by this card can move it. Track ownership
/// synchronously even when down and move share a host event drain.
struct Captured(stencil_ui::Pointer);

/// A press on the card: a long press (secondary) opens its menu, else it
/// may become a drag.
fn down(doc: &mut Document, ev: &mut Event) {
	if ev.button == PointerButton::Secondary {
		ev.prevent();
		crate::view::defer(doc, |app| {
			touch::haptic(app, Haptic::Medium);
			menu(app);
		});
		return;
	}
	if ev.button != PointerButton::Primary {
		return;
	}
	ev.stop();
	doc.set_pointer_capture(ev.current);
	doc.set_state(ev.current, Captured(ev.pointer));
	let (x, y, time) = (ev.x, ev.y, ev.time);
	crate::view::defer(doc, move |app| watch_down(app, x, y, time));
}

/// Sets up a press on the card: where it rests, and where the finger landed.
fn watch_down(app: &mut Tern, x: f32, y: f32, time: f64) {
	app.phone_ui.bar.watch.press = Some(Press {
		x0:     x,
		y0:     y,
		at:     rest(app),
		moving: false,
		last:   (x, y, time),
		v:      Vec2::ZERO,
	});
}

/// The finger moving while the card holds the pointer: past [`SLOP`] the
/// card follows it.
fn moved(doc: &mut Document, ev: &mut Event) {
	if !doc
		.state::<Captured>(ev.current)
		.is_some_and(|p| p.0.id == ev.pointer.id)
	{
		return;
	}
	ev.prevent();
	let (x, y, time) = (ev.x, ev.y, ev.time);
	crate::view::defer(doc, move |app| watch_moved(app, x, y, time));
}

/// Moves the card with the finger to (`x`, `y`).
fn watch_moved(app: &mut Tern, x: f32, y: f32, time: f64) {
	let Some(mut p) = app.phone_ui.bar.watch.press else {
		return;
	};
	let d = Vec2::new(x, y) - Vec2::new(p.x0, p.y0);
	if !p.moving {
		if d.length() < SLOP {
			return;
		}
		p.moving = true;
		let root = app.phone_ui.bar.watch.root;
		app.ui.add_class(root, "pwt-drag");
	}
	let dt = (time - p.last.2).max(1.0) as f32;
	p.v = (Vec2::new(x, y) - Vec2::new(p.last.0, p.last.1)) / dt;
	p.last = (x, y, time);
	let root = app.phone_ui.bar.watch.root;
	let at = p.at + d;
	app.ui
		.style(root)
		.set(P::Transform, [Transform::translate_x(at.x), Transform::translate_y(at.y)]);
	app.phone_ui.bar.watch.press = Some(p);
}

/// The finger lifted on the card: defers where it was to [`watch_up`].
fn up(doc: &mut Document, ev: &mut Event) {
	if ev.button != PointerButton::Primary
		|| !doc
			.state::<Captured>(ev.current)
			.is_some_and(|p| p.0.id == ev.pointer.id)
	{
		return;
	}
	doc.take_state::<Captured>(ev.current);
	let (x, y) = (ev.x, ev.y);
	crate::view::defer(doc, move |app| watch_up(app, x, y));
}

/// The finger lifted at (`x`, `y`): a tap opens the pane (or brings a
/// tucked card back); a drag lands in the corner its throw heads for, or
/// tucks past a side.
fn watch_up(app: &mut Tern, x: f32, y: f32) {
	let Some(p) = app.phone_ui.bar.watch.press.take() else {
		return;
	};
	let root = app.phone_ui.bar.watch.root;
	app.ui.remove_class(root, "pwt-drag");
	if !p.moving {
		if app.phone_ui.bar.watch.tucked {
			app.phone_ui.bar.watch.tucked = false;
			touch::haptic(app, Haptic::Light);
			place(app);
		} else {
			open(app);
		}
		return;
	}
	let (vw, vh) = (app.ui.viewport.w, app.ui.viewport.h);
	let x = p.at.x + (x - p.x0) + p.v.x * PROJECT;
	let y = p.at.y + (y - p.y0) + p.v.y * PROJECT;
	let (cx, cy) = (x + SIZE.w / 2.0, y + SIZE.h / 2.0);
	let left = cx < vw / 2.0;
	let tuck = cx < 0.0 || cx > vw;
	let w = &mut app.phone_ui.bar.watch;
	let was = (w.corner, w.tucked);
	w.corner = Corner::of(left, cy < vh / 2.0);
	w.tucked = tuck;
	let now = (w.corner, w.tucked);
	place(app);
	if tuck && !was.1 {
		touch::haptic(app, Haptic::Rigid);
	} else if now != was || !tuck {
		touch::haptic(app, Haptic::Light);
	}
}

/// The system took the pointer: the card goes back where it rested.
fn cancel(doc: &mut Document, ev: &mut Event) {
	if doc.take_state::<Captured>(ev.current).is_some() {
		crate::view::defer(doc, watch_cancel);
	}
}

/// Puts a card whose pointer the system took back where it rested.
fn watch_cancel(app: &mut Tern) {
	if app.phone_ui.bar.watch.press.take().is_some() {
		let root = app.phone_ui.bar.watch.root;
		app.ui.remove_class(root, "pwt-drag");
		place(app);
	}
}

/// Opens the watched pane: its tab shows with it focused.
fn open(app: &mut Tern) {
	let Some(pane) = app.phone_ui.bar.watch.pane else {
		return;
	};
	let Some(index) = app.session.tab_of(pane) else {
		return;
	};
	super::phone::close(app);
	app.session.select_tab(index);
	app.session.focus(pane);
	app.render();
}

/// The card's menu: Open, Tuck (or Bring back), Stop watching.
fn menu(app: &mut Tern) {
	let Some(name) = app
		.phone_ui
		.bar
		.watch
		.pane
		.and_then(|p| app.session.pane(p))
		.map(|p| p.label())
	else {
		return;
	};
	let tucked = app.phone_ui.bar.watch.tucked;
	phone_sheet::open(
		app,
		Spec::new(name)
			.sub(tr!("phone.watch.watching"))
			.at(phone_sheet::Detent::Medium)
			.class("pwt-menu"),
		move |app, parts| {
			let ui: &mut Document = &mut app.ui;
			let group = phone_sheet::group(ui, parts.page, &tr!("phone.watch.watch"));
			Row::new(tr!("phone.watch.open"))
				.icon(tern_icons::Icon::Expand)
				.on_click(|doc| {
					crate::view::defer(doc, |app| {
						phone_sheet::close(app);
						open(app);
					});
				})
				.mount(ui, group);
			Row::new(if tucked {
				tr!("phone.watch.bring_back")
			} else {
				tr!("phone.watch.tuck_to_the_edge")
			})
			.icon(tern_icons::Icon::Pip)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					app.phone_ui.bar.watch.tucked = !tucked;
					touch::haptic(app, if tucked { Haptic::Light } else { Haptic::Rigid });
					place(app);
				});
			})
			.mount(ui, group);
			Row::new(tr!("phone.watch.stop_watching"))
				.icon(tern_icons::Icon::X)
				.destructive()
				.on_click(|doc| {
					crate::view::defer(doc, |app| {
						phone_sheet::close(app);
						stop(app);
					});
				})
				.mount(ui, group);
		},
	);
}
