//! Going into a sheet, a subagent's card or a tile: a liquid-glass surface
//! stretches out of it to the plane's height while the plane dims and
//! recedes, the block inside at its own size.
//!
//! As stencil-app's in-place expansion does (`crates/app/src/xp`): a glass
//! shell (`.wp-xp-shell`, in the plane's layer above the cards) runs kit's
//! droplet ([`droplet`]) from where the target shows to the surface's rect,
//! clear glass while it moves (`.refract`), the regular glass past 55 %
//! (`.frost`) and a solid card once landed (`.settled`, workplane-xp.css),
//! while a dim (`.wp-xp-dim`) comes over the plane and the plane
//! recedes 3.5 % about the target's center ([`Xp::recede`], which the
//! core's placing and camera apply). The block, the target's own pane,
//! shows inside the shell at zoom 1 under its head ([`Xp::place`]), coming
//! in from a blur once the droplet is a third of the way. Landed, the shell
//! takes the rect for good and the block the keys.
//!
//! Closing (the shell's ×, a click on the dim, Escape on the plane, or in
//! the block when its program would not use it) fades the block, collapses
//! the droplet into where the target shows by then and fades the shell;
//! then the block goes back to the plane. Going into a subagent shows it in
//! its sheet's omp first (`focus:<id>`, as omp's crumbs do), and leaving
//! takes omp home again.

use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_kit::motion::{DropRect, Keyframe, droplet::droplet};
use stencil_math::{Rect, Vec2};
use stencil_term::surface::{Kind, Node, part};
use stencil_ui::{
	Document, EventKind, Key, Modifiers, NodeId,
	anim::{AnimId, AnimPlayState, Fill, Timing},
	css::{FilterFn, Length, Property, TimingFunction, Transform},
	ui,
};
use tern_icons::Icon;

use super::{Lens, PERSPECTIVE, Placed, Plan, Tern, WorkplaneView, apply, bar, ring, tab_of};

/// Corner radius of the landed surface (px).
const RADIUS: f64 = 22.0;
/// Corner radius of a sheet at 100% (px; the droplet grows from it).
const SHEET_RADIUS: f32 = 22.0;
/// Corner radius of a tile at 100% (px).
const TILE_RADIUS: f32 = 12.0;
/// How long the block fades out as the surface closes (ms).
const FADE_MS: f64 = 160.0;
/// How long after the block starts fading the droplet collapses (ms).
const CLOSE_DELAY: f64 = 60.0;
/// How long the block's entrance runs (ms).
const ENTER_MS: f64 = 520.0;
/// Where in the droplet's run the block's entrance starts (of its
/// duration).
const ENTER_AT: f64 = 0.32;
/// How far the plane recedes behind an open surface (of its size).
const RECEDE: f32 = 0.035;
/// How long the plane takes to come back as the surface closes (ms).
const BACK_MS: f64 = 800.0;
/// How long the dim takes to clear as the surface closes (ms).
const UNDIM_MS: f64 = 550.0;
/// The surface's margin to the plane's top and bottom (px).
const MARGIN_Y: f32 = 14.0;
/// The surface's head above the block: its kind, title and close (px).
const HEAD: f32 = 56.0;
/// The block's stacking level: above the plane's layer (`.tn-wp-over.xp`,
/// workplane-xp.css: z 21), which holds the shell behind it.
const Z: i32 = 22;
/// Bezier of the block's entrance and the plane's way back (`--out`).
const OUT: TimingFunction = TimingFunction::CubicBezier(0.16, 1.0, 0.3, 1.0);

/// What a surface opens into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
	/// A sheet's block, its agent's own view with its composer.
	Sheet(u64),
	/// Subagent `agent` of sheet `sheet`'s agent: the sheet's block, shown
	/// on that subagent.
	Subagent {
		/// The sheet.
		sheet: u64,
		/// The subagent's id, as its agent names it.
		agent: String,
	},
	/// A tile's block, at the size it lays out at.
	Tile(u64),
}

impl Target {
	/// The pane the surface shows: the sheet's for a sheet or subagent, the
	/// tile's for a tile.
	const fn pane(&self) -> u64 {
		match self {
			Self::Sheet(pane) | Self::Tile(pane) | Self::Subagent { sheet: pane, .. } => *pane,
		}
	}

	/// It, as `state` reports it.
	fn json(&self) -> Value {
		match self {
			Self::Sheet(pane) => json!({ "sheet": pane }),
			Self::Subagent { sheet, agent } => json!({ "sheet": sheet, "agent": agent }),
			Self::Tile(pane) => json!({ "tile": pane }),
		}
	}
}

/// The surface open on one Workplane, while one is.
#[derive(Debug, Default)]
pub struct Xp {
	/// The surface, open or closing.
	cur:    Option<Open>,
	/// Last surface handed out: callbacks check theirs is still the one.
	serial: u64,
}

/// One surface.
#[derive(Debug)]
struct Open {
	/// What it shows.
	target:  Target,
	/// Its identity ([`Xp::serial`]).
	serial:  u64,
	/// Its rect on the stage (px), head included.
	rect:    Rect,
	/// The stage point the plane recedes toward: the target's center.
	center:  Vec2,
	/// `.wp-xp-shell`: the glass.
	shell:   NodeId,
	/// `.wp-xp-dim`, over the plane.
	dim:     NodeId,
	/// Where it is in its life.
	phase:   Phase,
	/// The droplet under way and when it ends (ms into its run, delay
	/// included).
	droplet: Option<(AnimId, f64)>,
	/// The rest of its motion: the spec sweep and the entrance, or the
	/// fade out; cancelled as it settles or closes.
	anims:   Vec<AnimId>,
	/// How far the plane receded and dimmed (0 to 1).
	e:       f32,
	/// The dim's opacity last written.
	dimmed:  f32,
}

/// Where a surface is in its life.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
	/// Stretching out of its target.
	Opening,
	/// Landed: its block has the keys.
	Settled,
	/// Collapsing back, from how far the plane receded (`e`) and the dim's
	/// opacity as it started.
	Closing {
		/// [`Open::e`] then.
		e:   f32,
		/// [`Open::dimmed`] then.
		dim: f32,
	},
}

impl Xp {
	/// The pane outlives the plane when it is moved to another tab.
	pub(super) fn release(&self, ui: &mut Document, stage: &super::Stage, id: u64) {
		if let Some(o) = &self.cur {
			for a in o
				.droplet
				.iter()
				.map(|(a, _)| *a)
				.chain(o.anims.iter().copied())
			{
				ui.anim_cancel(a);
			}
			if let Some(root) = stage.pane_root(o.target.pane()) {
				restore(ui, root, id);
			}
		}
	}

	/// Whether a surface is open, or closing.
	pub const fn is_open(&self) -> bool {
		self.cur.is_some()
	}

	/// The plane receding behind the surface: the stage point it shrinks
	/// toward and its scale ([`super::Lens`]).
	pub(super) fn recede(&self) -> Option<(Vec2, f32)> {
		self
			.cur
			.as_ref()
			.filter(|o| o.e > 0.0)
			.map(|o| (o.center, recede_scale(o.e)))
	}

	/// Places the block the surface shows where the surface is: under its
	/// head, at zoom 1, above the plane's layer.
	pub(super) fn place(&self, plan: &mut Plan) {
		let Some(o) = &self.cur else {
			return;
		};
		if let Some(p) = plan.of_mut(o.target.pane()) {
			*p = Placed {
				x: o.rect.x,
				y: o.rect.y + HEAD,
				w: o.rect.w,
				h: (o.rect.h - HEAD).max(0.0),
				k: 1.0,
				z: Z,
				away: false,
				depth: None,
				..*p
			};
		}
	}
}

/// The surface's rect in a plane surface `w`×`h` px: agents at most 820 px
/// wide and 44 px clear of each side, tiles at most 1100 px and 28 px
/// clear, centered, [`MARGIN_Y`] from the top and bottom.
fn surface_rect(w: f32, h: f32, tile: bool) -> Rect {
	let wide = if tile {
		(w - 56.0).min(1100.0)
	} else {
		(w - 88.0).min(820.0)
	}
	.max(0.0);
	Rect::new(((w - wide) / 2.0).round(), MARGIN_Y, wide.round(), (h - 2.0 * MARGIN_Y).max(0.0))
}

/// Smoothstep.
fn smooth(t: f32) -> f32 {
	t * t * (3.0 - 2.0 * t)
}

/// How far the plane recedes and dims at droplet progress `p` while
/// opening: all the way by 70 %, smoothly.
fn recede_at(p: f32) -> f32 {
	smooth((p / 0.7).clamp(0.0, 1.0))
}

/// The plane's scale receded by `e`.
fn recede_scale(e: f32) -> f32 {
	1.0 - RECEDE * e
}

/// Duration (ms) of the droplet (it depends only on its springs), opening
/// or closing.
#[cfg(native)]
fn droplet_ms(open: bool) -> f64 {
	droplet(DropRect::default(), DropRect::default(), open).1
}

/// How long a surface takes to open until it settled (ms), for world
/// commands that wait for it.
#[cfg(native)]
pub(super) fn open_ms() -> f64 {
	droplet_ms(true)
}

/// How long a surface takes to close until its block is back (ms).
#[cfg(native)]
pub(super) fn close_ms() -> f64 {
	droplet_ms(false) + CLOSE_DELAY
}

/// `r` as the droplet's rounded rectangle with corner radius `radius`.
fn drop_rect(r: Rect, radius: f32) -> DropRect {
	DropRect::new(f64::from(r.x), f64::from(r.y), f64::from(r.w), f64::from(r.h), f64::from(radius))
}

/// Droplet samples as `left/top/width/height/border-radius` keyframes, to a
/// tenth of a px; the last lands exactly.
fn droplet_frames(samples: &[DropRect]) -> Vec<Keyframe> {
	let last = samples.len().saturating_sub(1);
	samples
		.iter()
		.enumerate()
		.map(|(i, d)| {
			let px = |v: f64| {
				Length::from(if i == last {
					v
				} else {
					(v * 10.0).round() / 10.0
				})
			};
			Keyframe::new()
				.set(Property::Left, px(d.rect.x))
				.set(Property::Top, px(d.rect.y))
				.set(Property::Width, px(d.rect.w))
				.set(Property::Height, px(d.rect.h))
				.radius(px(d.r))
		})
		.collect()
}

/// The box `p` covers on the stage: its layout box scaled by its zoom, and
/// posed in depth, about its center as its pose sees it.
fn stage_box(p: &Placed) -> Rect {
	let (w, h) = (p.w * p.k, p.h * p.k);
	let Some(d) = p.depth else {
		return Rect::new(p.x, p.y, w, h);
	};
	let near = PERSPECTIVE / (PERSPECTIVE - d.z).max(1.0);
	let s = d.s * near;
	let (cx, cy) = (p.x + w / 2.0 + d.x * p.k * near, p.y + h / 2.0 + d.y * p.k * near);
	Rect::new(cx - w * s / 2.0, cy - h * s / 2.0, w * s, h * s)
}

/// Where `target` shows on Workplane `id`'s plane now, the plane at rest
/// (neither receding nor showing a surface), with its corner radius at the
/// zoom it shows at.
fn source(app: &Tern, id: u64, target: &Target) -> Option<DropRect> {
	let view = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)?;
	let tab = tab_of(app, id)?;
	let lens = Lens { recede: None, ..view.lens() };
	let sheets = view.sheets(tab);
	let mut plan = lens.plan(&sheets);
	view.rings.pose(&lens, &sheets, &mut plan);
	let k = lens.zoom();
	let shown = |pane: u64| plan.of(pane).map(stage_box);
	match target {
		Target::Sheet(pane) => shown(*pane).map(|r| drop_rect(r, SHEET_RADIUS * k)),
		Target::Subagent { sheet, agent } => ring::card(app, id, *sheet, agent)
			.or_else(|| shown(*sheet))
			.map(|r| drop_rect(r, SHEET_RADIUS * k)),
		Target::Tile(pane) => shown(*pane).map(|r| drop_rect(r, TILE_RADIUS * k)),
	}
}

/// The surface's rect on the stage for Workplane view `view`.
fn stage_rect(view: &WorkplaneView, tile: bool) -> Rect {
	let r = surface_rect(view.v.w, view.v.h, tile);
	Rect::new(r.x + view.origin.x, r.y + view.origin.y, r.w, r.h)
}

/// Writes `r` as `node`'s inline box.
fn put_rect(app: &mut Tern, node: NodeId, r: Rect) {
	app.ui
		.style(node)
		.set(Property::Left, Length::Px(r.x))
		.set(Property::Top, Length::Px(r.y))
		.set(Property::Width, Length::Px(r.w))
		.set(Property::Height, Length::Px(r.h));
}

/// The open surface of Workplane `id`, while it is surface `serial`.
fn current(app: &Tern, id: u64, serial: u64) -> Option<&Open> {
	app.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)?
		.xp
		.cur
		.as_ref()
		.filter(|o| o.serial == serial)
}

/// [`current`], to change.
fn current_mut(app: &mut Tern, id: u64, serial: u64) -> Option<&mut Open> {
	app.stage
		.registered_mut::<crate::view::workplane::WorkplaneView>(id)?
		.xp
		.cur
		.as_mut()
		.filter(|o| o.serial == serial)
}

#[derive(Clone, Copy)]
enum XpAction {
	Close,
}

/// The entrance and exit animate the same retained header. The shell
/// owns its slot, including while the droplet changes shape.
fn header(ui: &mut Document, shell: NodeId) -> NodeId {
	ui!(retain ui, shell => <header class="wp-xp-head"/>)
}

/// Opens a surface on Workplane `id` into `target`, growing out of where it
/// shows on the plane.
pub(super) fn open(app: &mut Tern, id: u64, target: Target) {
	if let Some(o) = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
		.and_then(|v| v.xp.cur.as_ref())
	{
		if o.target == target && !matches!(o.phase, Phase::Closing { .. }) {
			return;
		}
		close(app, id, true);
	}
	let pane = target.pane();
	let on_plane = tab_of(app, id).is_some_and(|tab| tab.on_plane(pane));
	let (Some(root), true) = (app.stage.pane_root(pane), on_plane) else {
		return;
	};
	bar::close(app, id, true);
	let tile = matches!(target, Target::Tile(_));
	let Some(view) = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
	else {
		return;
	};
	let (over, rect) = (view.over, stage_rect(view, tile));
	let from = source(app, id, &target).unwrap_or_else(|| {
		let c = Vec2::new(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
		drop_rect(Rect::new(c.x - 100.0, c.y - 80.0, 200.0, 160.0), TILE_RADIUS)
	});
	if let Target::Subagent { sheet, agent } = &target {
		show_agent(app, *sheet, agent);
		ring::set_open(app, id, *sheet, agent, true);
	}
	let (kind, title) = heading(app, &target);
	let live = app.session.pane(pane).is_some_and(|p| p.working());
	let ui = &mut app.ui;
	let dim = ui!(retain ui, over =>
		<div class="wp-xp-dim" aria-hidden="true" on:click={XpAction::Close}/>
	);
	let shell = ui!(retain ui, over =>
		<div class="wp-xp-shell" class:live={live} role="group" aria-label={title.as_str()}/>
	);
	let spec = ui!(retain ui, shell => <div class="wp-xp-spec"/>);
	let head = header(ui, shell);
	let is_sheet = matches!(target, Target::Sheet(_));
	ui!(patch ui, head =>
		<header on:pointerdown={move |doc, ev| {
			if is_sheet && (ev.button == stencil_ui::PointerButton::Secondary
				|| (cfg!(target_os = "macos") && ev.mods.secondary))
			{
				let (x, y) = (ev.x, ev.y);
				ev.stop();
				super::super::defer(doc, move |app| {
					let menu = stencil_termview::GridMenu { x, y, ..Default::default() };
					if let Some(sheet) = tab_of(app, id).and_then(|t| t.sheet(pane))
						&& sheet.action.as_deref().and_then(|a| app.plugins.sheet_command(a)).is_some()
					{
						super::super::menus::pane_menu(app, pane, menu);
					}
				});
			}
		}}>
			<i class="dot"/>
			<span class="kind">{kind}</span>
			<span class="title">{title}</span>
			<span class="grow"/>
			<button class="wp-xp-x" aria-label={tr!("stage.workplane.xp_close")}
				title={tr!("stage.workplane.xp_close_hint")}
				on:click={XpAction::Close}><i:x/></button>
		</header>
	);
	ui.add_class(over, "xp");
	ui.add_class(root, "xp");
	let to = DropRect { r: RADIUS, ..drop_rect(rect, 0.0) };
	let (samples, dur) = droplet(from, to, true);
	let a = ui.animate(shell, droplet_frames(&samples), Timing {
		duration: dur,
		fill: Fill::Both,
		..Timing::default()
	});
	let sweep = ui.animate(
		spec,
		vec![
			Keyframe::new()
				.set(Property::Transform, Transform::translate_y(Length::Percent(-60.0)))
				.set(Property::Opacity, 0.0_f32),
			Keyframe::new().at(0.25).set(Property::Opacity, 0.9_f32),
			Keyframe::new()
				.set(Property::Transform, Transform::translate_y(Length::Percent(160.0)))
				.set(Property::Opacity, 0.0_f32),
		],
		Timing {
			duration: dur * 0.9,
			easing: TimingFunction::CubicBezier(0.3, 0.1, 0.2, 1.0),
			fill: Fill::Both,
			..Timing::default()
		},
	);
	let mut anims = vec![sweep];
	for node in [root, head] {
		anims.push(ui.animate(
			node,
			vec![
					Keyframe::new()
						.set(Property::Opacity, 0.0_f32)
						.set(Property::Transform, [Transform::translate_y(16.0), Transform::scale(0.985)])
						.set(Property::Filter, FilterFn::Blur(Length::Px(6.0))),
					Keyframe::new()
						.set(Property::Opacity, 1.0_f32)
						.set(Property::Transform, Transform::default())
						.set(Property::Filter, FilterFn::Blur(Length::ZERO)),
				],
			Timing {
				duration: ENTER_MS,
				delay: dur * ENTER_AT,
				easing: OUT,
				fill: Fill::Both,
				..Timing::default()
			},
		));
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::workplane::WorkplaneView>(id)
	else {
		return;
	};
	view.xp.serial += 1;
	let serial = view.xp.serial;
	app.ui.add_class(shell, "refract");
	let c = from.rect.center();
	#[expect(clippy::cast_possible_truncation, reason = "stage px")]
	let center = Vec2::new(c.x as f32, c.y as f32);
	view.xp.cur = Some(Open {
		target,
		serial,
		rect,
		center,
		shell,
		dim,
		phase: Phase::Opening,
		droplet: Some((a, dur)),
		anims,
		e: 0.0,
		dimmed: 0.0,
	});
	app.ui
		.on_finish(a, move |doc| super::super::defer(doc, move |app| settle(app, id, serial)));
	for owner in [dim, shell] {
		app.ui.on_action::<XpAction>(owner, move |doc, _| {
			super::super::defer(doc, move |app| {
				if current(app, id, serial).is_some() {
					close(app, id, false);
				}
			});
			true
		});
	}
	let free = escape_free(app, pane);
	app.ui.provide(root, Expanded { id, pane, free });
	apply(app, id);
}

/// What the surface's head says for `target`: its kind and title.
fn heading(app: &Tern, target: &Target) -> (String, String) {
	let label = |pane: u64| app.session.pane(pane).map_or_default(|p| p.label());
	match target {
		Target::Sheet(pane) => {
			let name = app
				.session
				.tab()
				.and_then(|tab| tab.sheet(*pane))
				.and_then(|s| s.title.clone())
				.unwrap_or_else(|| label(*pane));
			(tr!("stage.workplane.kind_agent").into_owned(), name)
		},
		Target::Subagent { agent, .. } => {
			(tr!("stage.workplane.xp_subagent").into_owned(), agent.clone())
		},
		Target::Tile(pane) => (tr!("stage.workplane.xp_tile").into_owned(), label(*pane)),
	}
}

/// The opening droplet landed: the shell takes the rect for good, its
/// motion goes, the plane stays receded and dimmed, and the block takes the
/// keys (its composer).
fn settle(app: &mut Tern, id: u64, serial: u64) {
	let Some(o) = current_mut(app, id, serial).filter(|o| o.phase == Phase::Opening) else {
		return;
	};
	o.phase = Phase::Settled;
	o.e = 1.0;
	o.dimmed = 1.0;
	let (shell, dim, rect, pane) = (o.shell, o.dim, o.rect, o.target.pane());
	let anims: Vec<AnimId> = o
		.droplet
		.take()
		.into_iter()
		.map(|(a, _)| a)
		.chain(o.anims.drain(..))
		.collect();
	for a in anims {
		app.ui.anim_cancel(a);
	}
	put_rect(app, shell, rect);
	app.ui.style(shell).radius(RADIUS as f32);
	app.ui.style(dim).set(Property::Opacity, 1.0_f32);
	app.ui.remove_class(shell, "refract");
	app.ui.remove_class(shell, "frost");
	app.ui.add_class(shell, "settled");
	apply(app, id);
	if super::shown(app) == Some(id) {
		focus_block(app, id, pane);
	}
}

/// Gives block `pane` the session's focus and the keys, without the plane
/// moving to show where it lay.
fn focus_block(app: &mut Tern, id: u64, pane: u64) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::workplane::WorkplaneView>(id)
	{
		view.focus = Some(pane);
	}
	if app.session.focus_id() != Some(pane) {
		app.session.focus(pane);
		app.render();
	}
	crate::view::stage::focus_grid(app);
}

/// Closes Workplane `id`'s surface, back into where it came from
/// (`instant`: at once); whether one was open.
pub(super) fn close(app: &mut Tern, id: u64, instant: bool) -> bool {
	let Some(o) = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
		.and_then(|v| v.xp.cur.as_ref())
	else {
		return false;
	};
	let serial = o.serial;
	if let Phase::Closing { .. } = o.phase {
		if instant {
			finish(app, id, serial);
		}
		return true;
	}
	let (shell, rect, target) = (o.shell, o.rect, o.target.clone());
	if let Target::Subagent { sheet, .. } = &target {
		go_home(app, *sheet);
	}
	let block_had_keys = app.session.focus_id() == Some(target.pane());
	if block_had_keys {
		app.session.focus(id);
		app.render();
	}
	if super::shown(app) == Some(id)
		&& let Some(view) = app.stage.registered::<WorkplaneView>(id)
	{
		view.focus(&mut app.ui);
	}
	if instant {
		finish(app, id, serial);
		return true;
	}
	// Where the shell is now: the surface's rect, or as far as the droplet
	// came.
	let at = current(app, id, serial).map_or(rect, |o| {
		if o.phase == Phase::Settled {
			return rect;
		}
		let (box_, stage) = (app.ui.rect_now(o.shell).raw(), app.ui.rect_now(app.stage.root()).raw());
		Rect::new(box_.x - stage.x, box_.y - stage.y, box_.w, box_.h)
	});
	let to = source(app, id, &target).unwrap_or_else(|| {
		let c = Vec2::new(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
		drop_rect(Rect::new(c.x - 60.0, c.y - 40.0, 120.0, 80.0), TILE_RADIUS)
	});
	let pane = target.pane();
	let root = app.stage.pane_root(pane);
	if let Some(root) = root {
		app.ui.provide(root, Expanded { id, pane, free: false });
	}
	let Some(o) = current_mut(app, id, serial) else {
		return true;
	};
	let opening: Vec<AnimId> = o
		.droplet
		.take()
		.into_iter()
		.map(|(a, _)| a)
		.chain(o.anims.drain(..))
		.collect();
	o.phase = Phase::Closing { e: o.e, dim: o.dimmed };
	let ui = &mut app.ui;
	for a in opening {
		ui.anim_cancel(a);
	}
	ui.remove_class(shell, "settled");
	ui.remove_class(shell, "frost");
	let mut anims = Vec::new();
	let head = header(ui, shell);
	for node in root.into_iter().chain([head]) {
		anims.push(ui.animate(
			node,
			vec![
					Keyframe::new()
						.set(Property::Opacity, 1.0_f32)
						.set(Property::Transform, Transform::default()),
					Keyframe::new()
						.set(Property::Opacity, 0.0_f32)
						.set(Property::Transform, [Transform::translate_y(8.0), Transform::scale(0.99)]),
				],
			Timing {
				duration: FADE_MS,
				easing: TimingFunction::EASE_IN,
				fill: Fill::Forwards,
				..Timing::default()
			},
		));
	}
	let from = DropRect { r: RADIUS, ..drop_rect(at, 0.0) };
	let (samples, dur) = droplet(from, to, false);
	let a = ui.animate(shell, droplet_frames(&samples), Timing {
		duration: dur,
		delay: CLOSE_DELAY,
		fill: Fill::Both,
		..Timing::default()
	});
	anims.push(ui.animate(
		shell,
		vec![
			Keyframe::new().set(Property::Opacity, 1.0_f32),
			Keyframe::new().at(0.7).set(Property::Opacity, 1.0_f32),
			Keyframe::new().set(Property::Opacity, 0.0_f32),
		],
		Timing { duration: dur + CLOSE_DELAY, fill: Fill::Forwards, ..Timing::default() },
	));
	ui.add_class(shell, "refract");
	if let Some(o) = current_mut(app, id, serial) {
		o.droplet = Some((a, dur + CLOSE_DELAY));
		o.anims = anims;
	}
	app.ui
		.on_finish(a, move |doc| super::super::defer(doc, move |app| finish(app, id, serial)));
	true
}

/// The surface is gone: its shell and dim go, the plane comes back whole,
/// and its block returns to the plane.
fn finish(app: &mut Tern, id: u64, serial: u64) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::workplane::WorkplaneView>(id)
	else {
		return;
	};
	let Some(o) = view.xp.cur.take_if(|o| o.serial == serial) else {
		return;
	};
	let over = view.over;
	let ui = &mut app.ui;
	for a in o.droplet.iter().map(|(a, _)| *a).chain(o.anims) {
		ui.anim_cancel(a);
	}
	for node in [o.shell, o.dim] {
		if ui.contains(node) {
			ui.remove(node);
		}
	}
	ui.remove_class(over, "xp");
	if let Some(root) = app.stage.pane_root(o.target.pane()) {
		restore(&mut app.ui, root, id);
	}
	if let Target::Subagent { sheet, agent } = &o.target {
		ring::set_open(app, id, *sheet, agent, false);
	}
	apply(app, id);
}

/// Steps Workplane `id`'s surface at app time `now`; whether it still
/// moves.
///
/// Opening, the shell frosts past 55 % of the droplet's progress and the
/// plane recedes and dims with it; closing, the plane comes back and the
/// dim clears on their own curves.
pub(super) fn tick(app: &mut Tern, id: u64, _now: f64) -> bool {
	let Some(o) = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
		.and_then(|v| v.xp.cur.as_ref())
	else {
		return false;
	};
	let Some((anim, end)) = o.droplet else {
		return false;
	};
	let (serial, shell, dim, phase) = (o.serial, o.shell, o.dim, o.phase);
	let t = app.ui.anim_current_time(anim).unwrap_or(0.0);
	let p = (t / end.max(1.0)).clamp(0.0, 1.0);
	#[expect(clippy::cast_possible_truncation, reason = "a fraction")]
	let (e, dimmed) = match phase {
		Phase::Opening => {
			app.ui.toggle_class(shell, "frost", p > 0.55);
			let e = recede_at(p as f32);
			(e, e)
		},
		Phase::Closing { e, dim } => {
			let back = |ms: f64| 1.0 - OUT.evaluate((t / ms).clamp(0.0, 1.0) as f32);
			(e * back(BACK_MS), dim * back(UNDIM_MS))
		},
		Phase::Settled => return false,
	};
	let round = |v: f32| (v * 1000.0).round() / 1000.0;
	let (e, dimmed) = (round(e), round(dimmed));
	let finished = app.ui.anim_state(anim) == Some(AnimPlayState::Finished);
	if finished {
		app.ui.remove_class(shell, "refract");
	}
	let Some(o) = current_mut(app, id, serial) else {
		return false;
	};
	let moved = o.e != e;
	let fade = o.dimmed != dimmed;
	o.e = e;
	o.dimmed = dimmed;
	if fade {
		app.ui.style(dim).set(Property::Opacity, dimmed);
	}
	if moved {
		apply(app, id);
	}
	!finished
}

/// Follows the session for Workplane `id`, which shows: a surface whose
/// block left the plane closes at once; the shell's dot follows whether its
/// block works.
pub(super) fn sync(app: &mut Tern, id: u64) {
	let Some(o) = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
		.and_then(|v| v.xp.cur.as_ref())
	else {
		return;
	};
	let (pane, shell, phase, rect) = (o.target.pane(), o.shell, o.phase, o.rect);
	let Some(root) = app
		.stage
		.pane_root(pane)
		.filter(|_| tab_of(app, id).is_some_and(|tab| tab.on_plane(pane)))
	else {
		close(app, id, true);
		return;
	};
	let live = app.session.pane(pane).is_some_and(|p| p.working());
	app.ui.toggle_class(shell, "live", live);
	if matches!(o.target, Target::Sheet(_)) {
		let (_, title) = heading(app, &o.target);
		if app
			.ui
			.attr(shell, "aria-label")
			.and_then(|v| v.text())
			.as_deref()
			!= Some(&title)
			&& let Some(&label) = app
				.ui
				.query_all_in(shell, ".wp-xp-head .title")
				.ok()
				.as_deref()
				.and_then(|nodes| nodes.first())
		{
			app.ui.set_text(label, &title);
			app.ui.set_attr(shell, "aria-label", title);
		}
	}
	let free = !matches!(phase, Phase::Closing { .. }) && escape_free(app, pane);
	app.ui.add_class(root, "xp");
	app.ui.provide(root, Expanded { id, pane, free });
	// The plane's surface changed size: a landed surface fits it again.
	let tile = matches!(o.target, Target::Tile(_));
	let Some(fit) = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
		.map(|view| stage_rect(view, tile))
	else {
		return;
	};
	if phase == Phase::Settled && fit != rect {
		let serial = o.serial;
		if let Some(o) = current_mut(app, id, serial) {
			o.rect = fit;
		}
		put_rect(app, shell, fit);
		apply(app, id);
	}
}

/// Whether Workplane view `view`'s surface has landed, for `ctl state`
/// and world commands: `{open, target, settled}`.
pub(super) fn state(view: &WorkplaneView) -> Value {
	let Some(o) = &view.xp.cur else {
		return json!({ "open": false, "target": null, "settled": false });
	};
	json!({
		"open": !matches!(o.phase, Phase::Closing { .. }),
		"target": o.target.json(),
		"settled": o.phase == Phase::Settled,
	})
}

/// Which expanded pane owns Escape, inherited by the pane's focused child.
/// The stage listener follows the live tree, including a remounted block.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Expanded {
	id:   u64,
	pane: u64,
	free: bool,
}

pub(super) fn restore(doc: &mut Document, root: NodeId, id: u64) {
	if let Some(&expanded) = doc.context::<Expanded>(root)
		&& expanded.id == id
	{
		doc.provide(root, Expanded { free: false, ..expanded });
		doc.remove_class(root, "xp");
	}
}

pub(super) fn attach(doc: &mut Document, stage: NodeId) {
	doc.on_capture_event(stage, EventKind::KeyDown, |doc, ev| {
		let Some(press) = ev.key_press() else {
			return;
		};
		if press.key != Key::Escape
			|| press.mods != Modifiers::default()
			|| doc.input_trap() != stencil_ui::top_layer::InputTrap::None
			|| doc.layer_owns_keys()
		{
			return;
		}
		let Some(&Expanded { id, pane, free: true }) = doc.context::<Expanded>(ev.target) else {
			return;
		};
		ev.prevent();
		ev.stop();
		super::super::defer(doc, move |app| escape(app, id, pane));
	});
}

/// Escape in block `pane` while Workplane `id`'s surface shows it: closes
/// the surface when the block's program would not use the key.
fn escape(app: &mut Tern, id: u64, pane: u64) {
	let showing = app
		.stage
		.registered::<crate::view::workplane::WorkplaneView>(id)
		.and_then(|v| v.xp.cur.as_ref())
		.is_some_and(|o| o.target.pane() == pane && !matches!(o.phase, Phase::Closing { .. }));
	if !showing || !escape_free(app, pane) {
		return;
	}
	close(app, id, false);
}

/// Whether block `pane`'s program would not use an Escape: no turn runs
/// and, in an omp chat, nothing is typed in its composer and nothing is open
/// over it (a picker or panel, a popover, the tray's closer look, a page or
/// a doc being edited). On a subagent, omp's own way home decides
/// (`View::leaves_agent`, as `view/keys.rs` asks it). A program without a
/// chat keeps the key while it runs.
fn escape_free(app: &Tern, pane: u64) -> bool {
	let Some(block) = app.session.pane(pane) else {
		return true;
	};
	if block.working() {
		return false;
	}
	let Some(term) = block.term.as_ref() else {
		return true;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return !block.busy();
	};
	let Some(view) = app.stage.surfaces(pane).and_then(|views| views.live(term)) else {
		return true;
	};
	let ui = &app.ui;
	if view.web_focused(ui)
		|| view.doc_editing(ui)
		|| view.tray_focused(ui)
		|| view.look_open()
		|| view.popover_open(ui)
	{
		return false;
	}
	let doc = surface.doc();
	if !tern_surface::View::crumbs(surface).is_empty() {
		return view.leaves_agent(ui, surface);
	}
	let layered = doc
		.get("layer")
		.is_some_and(|layer| doc.children(layer).any(|n| n.kind() != Kind::Toast));
	if layered || doc.has_blocking_overlay() {
		return false;
	}
	let draft = doc
		.get("dock")
		.and_then(|dock| find(doc, dock, &|n| n.kind() == Kind::Editor));
	draft.is_none_or(|editor| editor.text().trim().is_empty())
}

/// The first node under `node` (itself included), depth first, that `hit`
/// takes.
fn find<'d>(
	doc: &'d stencil_term::surface::Document,
	node: &'d Node,
	hit: &dyn Fn(&Node) -> bool,
) -> Option<&'d Node> {
	if hit(node) {
		return Some(node);
	}
	doc.children(node).find_map(|child| find(doc, child, hit))
}

/// Shows subagent `agent` in sheet `sheet`'s omp, as a click on its crumb
/// does (`focus:<id>` on the composer).
fn show_agent(app: &mut Tern, sheet: u64, agent: &str) {
	let Tern { session, stage, .. } = app;
	let Some(term) = session.pane(sheet).and_then(|p| p.term.as_ref()) else {
		return;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return;
	};
	let doc = surface.doc();
	let composer = doc
		.get("dock")
		.and_then(|dock| find(doc, dock, &|n| part::composer(n) == Some("composer")))
		.map(|n| n.id().to_owned());
	let (Some(composer), Some(view)) = (
		composer,
		stage
			.surfaces_only_mut(sheet)
			.and_then(|views| views.live_mut(term)),
	) else {
		return;
	};
	view.menu_chosen(&composer, None, &format!("focus:{agent}"));
	app.render();
}

/// Takes sheet `sheet`'s omp home from the subagent it shows, as its
/// viewing row's way back does.
fn go_home(app: &mut Tern, sheet: u64) {
	let Tern { session, stage, .. } = app;
	let Some(term) = session.pane(sheet).and_then(|p| p.term.as_ref()) else {
		return;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return;
	};
	let popped = stage
		.surfaces_only_mut(sheet)
		.and_then(|views| views.live_mut(term))
		.is_some_and(|view| view.pop(surface, usize::MAX));
	if popped {
		app.render();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_surface_centers_agents_at_820_and_tiles_at_1100_with_14px_margins() {
		let agent = surface_rect(1440.0, 900.0, false);
		assert_eq!(agent, Rect::new(310.0, 14.0, 820.0, 872.0));
		let tile = surface_rect(1440.0, 900.0, true);
		assert_eq!(tile, Rect::new(170.0, 14.0, 1100.0, 872.0));
		// A narrow plane keeps the side margins instead.
		assert_eq!(surface_rect(700.0, 500.0, false), Rect::new(44.0, 14.0, 612.0, 472.0));
		assert_eq!(surface_rect(700.0, 500.0, true), Rect::new(28.0, 14.0, 644.0, 472.0));
	}

	#[test]
	fn the_plane_recedes_smoothly_by_70_percent_of_the_droplet_to_96_5_percent() {
		assert_eq!(recede_at(0.0), 0.0);
		assert!((recede_at(0.35) - 0.5).abs() < 1e-6);
		assert_eq!(recede_at(0.7), 1.0);
		assert_eq!(recede_at(1.0), 1.0);
		assert!((recede_scale(1.0) - 0.965).abs() < 1e-6);
		assert_eq!(recede_scale(0.0), 1.0);
		let mut last = 0.0;
		for i in 0..=20 {
			let e = recede_at(i as f32 / 20.0);
			assert!(e >= last, "it never comes back while opening");
			last = e;
		}
	}

	#[test]
	fn a_posed_box_covers_its_scaled_box_about_its_center() {
		let flat = Placed {
			x:     100.0,
			y:     50.0,
			w:     400.0,
			h:     300.0,
			k:     0.5,
			z:     1,
			tile:  false,
			away:  false,
			depth: None,
			edge:  super::super::Edge::default(),
		};
		assert_eq!(stage_box(&flat), Rect::new(100.0, 50.0, 200.0, 150.0));
		let posed = Placed {
			depth: Some(super::super::Depth { x: 40.0, s: 0.5, ..super::super::Depth::FLAT }),
			..flat
		};
		// Half its size about its center, moved 40 plane px (20 at 50%).
		assert_eq!(stage_box(&posed), Rect::new(170.0, 87.5, 100.0, 75.0));
	}

	#[test]
	fn droplet_keyframes_round_to_tenths_but_land_exactly() {
		use stencil_ui::css::{DeclValue, Value};
		let keys = droplet_frames(&[
			DropRect::new(0.25, 3.04, 8.0, 9.96, 1.0),
			DropRect::new(310.0, 14.0, 820.5, 872.0, 22.0),
		]);
		for (frame, rect, radius) in
			[(&keys[0], [0.3, 3.0, 8.0, 10.0], 1.0), (&keys[1], [310.0, 14.0, 820.5, 872.0], 22.0)]
		{
			let value = |p| &frame.props.iter().find(|d| d.property == p).unwrap().value;
			for (property, size) in [Property::Left, Property::Top, Property::Width, Property::Height]
				.into_iter()
				.zip(rect)
			{
				assert_eq!(value(property), &DeclValue::Value(Value::Length(Length::Px(size))));
			}
			for &corner in Property::BorderRadius.longhands() {
				assert_eq!(
					value(corner),
					&DeclValue::Value(Value::Radius(Length::Px(radius), Length::Px(radius)))
				);
			}
		}
		assert!(open_ms() > close_ms() - CLOSE_DELAY, "opening is the slower droplet");
	}
}
