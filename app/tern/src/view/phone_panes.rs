//! The phone's pane strip: every open pane of the session, by name, at the
//! window's foot.
//!
//! One pane fills the phone's screen at a time, so while the session has
//! more than one the strip (`#tn-ph-panes`, under `#panel` in the window
//! card) names them: tab after tab, a split tab's panes in reading order,
//! the shown one on a plate. Up to three share its width; past that it
//! slides to keep the shown one in the middle.
//!
//! - A swipe along it shows the next pane (leftward) or the previous one
//!   (rightward), stopping at the ends. The names follow the finger: 1:1 where
//!   there are more that way, else on a rubber band.
//! - A tap on a name shows that pane.
//! - A long press names the pane ([`menus::rename_pane`]; also Rename pane… in
//!   the ⋯ sheet).
//!
//! It gives way to the software keyboard (`#panel.ph-typing`, or a short
//! window) and the welcome. `styles/phone-layout.css` ends the panes above
//! it, clear of the home indicator it then covers.

use stencil_i18n::tr;
use stencil_ui::{Document, Event, NodeId, PointerButton, css::Length, ui};

use super::{
	Tern,
	deck::{self, Card, Deck},
	edge_panel::Drag,
	menus, phone,
	touch::{self, Haptic},
};

/// How many names share the strip's width (the `33.333%` in `phone.css`).
const ACROSS: usize = 3;
/// How fast a shorter swipe must leave to count (px/ms).
const FLING: f32 = 0.35;
/// How far the names move per px of a finger that has none to bring in.
const RUBBER: f32 = 0.35;

/// The swipe along the strip (a field of [`phone::Phone`]).
#[derive(Default)]
pub struct Panes {
	/// A press on the strip, followed once it is a swipe.
	press: Option<Press>,
}

/// A finger on the strip.
#[derive(Clone, Copy)]
struct Press {
	drag:   Drag,
	/// The gesture arena gave the strip the press.
	moving: bool,
}

/// A name on the strip.
struct Item {
	pane: u64,
	name: String,
	card: Card,
	on:   bool,
}

/// The current session's open panes in the strip's order. Parked panes and
/// pictures in picture are not among them.
fn items(app: &Tern) -> Vec<Item> {
	let s = &app.session;
	let shown = s.tab().map(|t| t.id);
	s.tabs
		.iter()
		.filter(|t| t.space == s.space)
		.flat_map(|t| {
			let focus = (shown == Some(t.id)).then(|| t.focused_leaf());
			t.root
				.leaves()
				.into_iter()
				.filter_map(|id| s.pane(id))
				.map(move |p| Item {
					pane: p.id,
					name: s.pane_title(p.id),
					card: Card::of(s, p),
					on:   focus == Some(p.id),
				})
		})
		.collect()
}

/// Which name stands first on a strip of `count` that keeps `at` in the
/// middle, short of the ends.
fn first(at: usize, count: usize) -> usize {
	at.saturating_sub(ACROSS / 2)
		.min(count.saturating_sub(ACROSS))
}

/// The name a swipe from `at` lands on, `None` past an end.
fn next(at: usize, count: usize, forward: bool) -> Option<usize> {
	if forward {
		Some(at + 1).filter(|&to| to < count)
	} else {
		at.checked_sub(1)
	}
}

fn slot(ui: &Document, id: &str) -> NodeId {
	ui.get_element_by_id(id).expect("mounted pane strip")
}

/// Mounts the strip into the window card `win`, hidden until [`sync`] finds
/// panes for it.
pub(super) fn mount(ui: &mut Document, win: NodeId) {
	ui!(retain ui, win =>
		<nav id="tn-ph-panes" data-gesture-drag="x" data-preserve-focus="" aria-label={tr!("phone.panes.open_panes")} hidden
			on:pointerdown={|doc, ev| {
				if ev.button == PointerButton::Primary {
					let (x, time) = (ev.x, ev.time);
					crate::view::defer(doc, move |app| down(app, x, time));
				}
			}}
			on:pointermove={|doc, ev| {
				let won = doc.gesture_won(ev.current);
				let (x, time) = (ev.x, ev.time);
				crate::view::defer(doc, move |app| moved(app, x, time, won));
			}}
			on:pointerup={|doc, ev| {
				let (x, time) = (ev.x, ev.time);
				crate::view::defer(doc, move |app| up(app, x, time));
			}}
			on:pointercancel={|doc, _| crate::view::defer(doc, |app| {
				settle(app);
			})}>
			<div id="tn-ph-reel" class="ph-pn-reel" role="tablist"/>
		</nav>
	);
}

/// Shows the session's open panes, or hides the strip while there is only
/// one to show.
pub(super) fn sync(app: &mut Tern) {
	let items = if phone::greets(app) {
		Vec::new()
	} else {
		items(app)
	};
	let shows = items.len() > 1;
	let ui = &mut app.ui;
	let strip = slot(ui, "tn-ph-panes");
	ui.set_attr(strip, "hidden", !shows);
	for id in ["tn-ph-win", "tn-ph-edge"] {
		let node = slot(ui, id);
		ui.toggle_class(node, "ph-panes", shows);
	}
	if !shows {
		return;
	}
	let reel = slot(ui, "tn-ph-reel");
	let at = items.iter().position(|i| i.on).unwrap_or(0);
	#[expect(clippy::cast_precision_loss, reason = "a handful of panes")]
	let rest = first(at, items.len()) as f32 * -100.0 / ACROSS as f32;
	ui.style(reel).var("--pn-at", Length::Percent(rest));
	ui!(patch ui, reel =>
		<div class="ph-pn-reel" role="tablist">
			for (item, pane) in items.iter().map(|i| (i, i.pane)), key = item.pane {
				<button class="ph-pn tp-press" class:on={item.on} type="button" role="tab"
					data-pane={item.pane.to_string()} aria-selected={if item.on { "true" } else { "false" }}
					on:click={move |doc, _| crate::view::defer(doc, move |app| show(app, pane))}
					on:pointerdown={move |doc, ev| hold(doc, ev, pane)}>
					<span class="ph-pn-dk" aria-hidden="true" memo={item.card}>
						{deck::IconStack(&Deck { cards: vec![item.card], ..Deck::default() })}
					</span>
					<span class="ph-pn-t">{item.name.as_str()}</span>
				</button>
			}
		</div>
	);
}

/// A long press (or a secondary click) on a name renames its pane.
fn hold(doc: &mut Document, ev: &mut Event, pane: u64) {
	if ev.button == PointerButton::Secondary {
		ev.prevent();
		ev.stop();
		let anchor = ev.current;
		crate::view::defer(doc, move |app| menus::rename_pane(app, pane, anchor));
	}
}

/// Shows pane `pane`, with a selection tick when it is another.
fn show(app: &mut Tern, pane: u64) {
	let Some(index) = app.session.tab_of(pane) else {
		return;
	};
	if app.session.focus_id() != Some(pane) {
		touch::haptic(app, Haptic::Selection);
		phone::show_pane(app, index, pane);
	}
}

fn down(app: &mut Tern, x: f32, time: f64) {
	let strip = slot(&app.ui, "tn-ph-panes");
	let width = app.ui.rect(strip).raw().w.max(1.0);
	app.phone_ui.bar.panes.press =
		Some(Press { drag: Drag::new(0.0, x, width, time), moving: false });
}

/// The finger moving: once the gesture arena gave the strip the press, the
/// names follow it and its release clicks none of them.
fn moved(app: &mut Tern, x: f32, time: f64, won: bool) {
	let Some(mut press) = app.phone_ui.bar.panes.press else {
		return;
	};
	press.drag.follow(x, time);
	press.moving |= won;
	app.phone_ui.bar.panes.press = Some(press);
	if !press.moving {
		return;
	}
	let items = items(app);
	let count = items.len();
	let at = items.iter().position(|i| i.on).unwrap_or(0);
	let dx = x - press.drag.x0;
	let brings = next(at, count, dx < 0.0).is_some_and(|to| first(to, count) != first(at, count));
	let dx = if brings { dx } else { dx * RUBBER };
	let ui = &mut app.ui;
	let reel = slot(ui, "tn-ph-reel");
	ui.add_class(reel, "ph-drag");
	ui.style(reel).var("--pn-dx", Length::Px(dx));
}

/// The finger lifted: a swipe far or fast enough shows the pane next to the
/// one shown.
fn up(app: &mut Tern, x: f32, time: f64) {
	let Some(mut press) = settle(app).filter(|p| p.moving) else {
		return;
	};
	// A finger that rested before it lifted flings nothing.
	press.drag.follow(x, time);
	let (dx, speed) = (press.drag.travel(), press.drag.speed());
	// Flung back the way it came, it changes nothing.
	let far = dx.abs() >= touch::SWIPE_STEP && speed * dx.signum() > -FLING;
	if !far && speed * dx.signum() < FLING {
		return;
	}
	let items = items(app);
	if let Some(at) = items.iter().position(|i| i.on)
		&& let Some(to) = next(at, items.len(), dx < 0.0)
	{
		show(app, items[to].pane);
	}
}

/// Lets go of the names, which spring to rest (`phone.css`); the press that
/// held them.
fn settle(app: &mut Tern) -> Option<Press> {
	let press = app.phone_ui.bar.panes.press.take()?;
	if press.moving {
		let ui = &mut app.ui;
		let reel = slot(ui, "tn-ph-reel");
		ui.remove_class(reel, "ph-drag");
		ui.style(reel).var("--pn-dx", Length::ZERO);
	}
	Some(press)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_strip_keeps_the_shown_pane_in_the_middle_short_of_its_ends() {
		let firsts = |count: usize| (0..count).map(|at| first(at, count)).collect::<Vec<_>>();
		assert_eq!(firsts(2), [0, 0]);
		assert_eq!(firsts(3), [0, 0, 0]);
		assert_eq!(firsts(5), [0, 0, 1, 2, 2]);
	}
}
