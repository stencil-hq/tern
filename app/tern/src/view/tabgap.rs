//! The side list's own New tab buttons, each with the tab bar's block strip
//! ([`super::addstrip`]): one under a session's last tab, and one that shows
//! between two tabs.
//!
//! The first ([`Place::List`]) stands under the current session's tabs. A
//! press on another session's tab leaves it where it is until the pointer
//! leaves the list, so nothing moves under a second click; until then it
//! opens its tabs in the session it stands in.
//!
//! The second ([`Place::Gap`]) waits for a mouse to rest on the line between
//! two tabs of a session: the tabs below move down a little and a + shows in
//! the gap. It works as any New tab button: rested on, held or right-clicked,
//! the gap grows to hold the strip, and what is chosen opens as a tab right
//! there. It folds once the pointer leaves it. Tabs that are sorted or
//! grouped some other way, or filtered, have no such gaps: a new tab would
//! not stay where it was put.
//!
//! Both are entries of the list's rows ([`Slots`]): they stand among the
//! session's rows, or, while they have no place there, in a holder of their
//! own. Their heights are CSS (`styles/tabs.css`, `.tn-vt-add`), but the
//! strip's, which is as high as its icons wrap ([`fit`]).

use stencil_icons::IconHandle;
use stencil_ui::{
	Event, EventKind, NodeId, PointerButton, PointerType, Tag, TimerId, css::Length, gfx::Vec2,
};

use super::{
	Tern,
	addstrip::{self, Place},
	commands::Command,
	menus, panedrag, tabbar, tabdrag, vtabs, zoom,
};
use crate::settings::{TabGrouping, TabSorting};

/// How far off the line between two tabs the pointer still rests on it, in
/// the list's px (tabs.css `--lead`).
const REACH: f32 = 4.0;
/// How long the pointer rests on the line before the gap opens.
const REST_MS: f64 = 300.0;
/// How long the pointer may be off the gap before it folds.
const LEAVE_MS: f64 = 250.0;
/// How long the gap takes to fold (tabs.css `.tn-vt-add`).
const FOLD_MS: f64 = 180.0;
/// How long a chosen block's tab may take to show in the gap's place.
const TAKE_MS: f64 = 400.0;
/// The gap's height with only its + in it (tabs.css `.between`).
const SLOT: f32 = 20.0;
/// The well's space around the strip's icons (tabs.css `.vt-blocks`).
const PAD: f32 = 2.0;

/// The buttons' boxes and where the gap is.
#[derive(Default)]
pub struct TabGap {
	list:   NodeId,
	gap:    NodeId,
	/// Holds the boxes that stand nowhere among the rows.
	hold:   NodeId,
	/// The session [`Place::List`] stands in.
	home:   Option<u64>,
	/// Where the pointer was last in the list, window px.
	at:     Vec2,
	/// The tab the pointer rests above, and the timer that opens the gap.
	rest:   Option<(u64, TimerId)>,
	/// The tab the gap is above, and its session.
	before: Option<(u64, u64)>,
	/// A tab is about to take the gap's place.
	taken:  bool,
	/// The pointer is off the gap.
	off:    bool,
	/// The pointer is in the list.
	over:   bool,
}

/// Where the boxes stand among the list's rows.
#[derive(Clone, Copy)]
pub struct Slots {
	/// The session whose rows [`Place::List`] ends.
	pub home:   Option<u64>,
	/// The tab [`Place::Gap`] is above.
	pub before: Option<u64>,
	/// Where a box without a place goes.
	pub hold:   NodeId,
	list:       NodeId,
	gap:        NodeId,
}

impl Slots {
	/// The box at `at`.
	pub const fn node(self, at: Place) -> NodeId {
		if matches!(at, Place::Gap) {
			self.gap
		} else {
			self.list
		}
	}
}

/// Mounts both in their holder, where they wait for a place in the list.
pub fn mount(app: &mut Tern) {
	let list = vtabs::list(app);
	let hold = app.ui.create(Tag::Div);
	app.ui.append(list, hold);
	app.ui.add_class(hold, "tn-vt-hold");
	app.vtabs.gap.hold = hold;
	for at in [Place::List, Place::Gap] {
		let ui = &mut app.ui;
		let [root, button, strip] = [Tag::Div, Tag::Button, Tag::Div].map(|tag| ui.create(tag));
		ui.append(hold, root);
		ui.append(root, button);
		ui.append(root, strip);
		ui.add_class(root, "tn-vt-add");
		ui.toggle_class(root, "between", at == Place::Gap);
		ui.attach_component_sheets(root, "tn-vt-add", &[tabbar::TABS]);
		ui.add_class(button, "tn-vt-new");
		ui.set_attr(button, "aria-label", stencil_i18n::tr!("core.vtabs.new_tab"));
		ui.set_attr(button, "title", Command::NewTab.title());
		ui.on_event(button, EventKind::Click, move |doc, _| {
			super::defer(doc, move |app| addstrip::click(app, at));
		});
		ui.add_class(strip, "vt-blocks");
		let icon = IconHandle::mount(Command::NewTab.icon(), ui, button);
		ui.observe_size(strip, move |doc, _, _| {
			super::defer_tracked(doc, move |app| fit(app, at));
		});
		let add = addstrip::mount(ui, at, button, icon, strip, &[root]);
		if at == Place::Gap {
			// Only a pointer opens it.
			ui.set_attr(button, "tabindex", "-1");
		} else {
			panedrag::attach_space(ui, button, None);
			super::files::drag::attach_new_tab(ui, button);
		}
		app.tabbar.add[at] = add;
		match at {
			Place::List => app.vtabs.gap.list = root,
			_ => app.vtabs.gap.gap = root,
		}
	}
	app.ui.on_event(list, EventKind::PointerMove, |doc, ev| {
		if ev.pointer.kind == PointerType::Mouse {
			let at = Vec2::new(ev.x, ev.y);
			super::defer_tracked(doc, move |app| moved(app, at));
		}
	});
	app.ui
		.on_event(list, EventKind::PointerDown, |doc, ev: &mut Event| {
			if ev.button == PointerButton::Primary {
				super::defer_tracked(doc, forget);
			}
		});
	app.ui.on_event(list, EventKind::PointerLeave, |doc, _| {
		super::defer_tracked(doc, |app| {
			app.vtabs.gap.over = false;
			forget(app);
			off(app);
			if app
				.vtabs
				.gap
				.home
				.is_some_and(|home| home != app.session.space)
			{
				app.render();
			}
		});
	});
}

/// Whether tabs show where they are kept, so one can open between two.
fn placed(app: &Tern) -> bool {
	let settings = &app.session.settings;
	by_session(app) && settings.tab_sorting == TabSorting::Manual
}

/// Whether the list shows every tab of each session.
fn by_session(app: &Tern) -> bool {
	app.session.settings.tab_grouping == TabGrouping::Session && !vtabs::filtered(app)
}

/// The session the + at `at` opens tabs in.
pub fn space(app: &Tern, at: Place) -> Option<u64> {
	match at {
		Place::Bar => None,
		Place::List => app.vtabs.gap.home,
		Place::Gap => app.vtabs.gap.before.map(|(_, space)| space),
	}
}

/// The tab the gap is above.
pub fn before(app: &Tern) -> Option<u64> {
	app.vtabs.gap.before.map(|(tab, _)| tab)
}

/// The + under a session's tabs, and that session, while it shows.
pub fn shown(app: &Tern) -> Option<(u64, NodeId)> {
	app.vtabs.gap.home.map(|home| (home, app.vtabs.gap.list))
}

/// Whether a tab is about to show in the gap's place.
pub const fn taken(app: &Tern) -> bool {
	app.vtabs.gap.taken
}

/// Whether `node`, which has the keys, is an icon of a strip that is out: the
/// strip's own keys move them on, not the list's.
pub fn holds(app: &Tern, node: NodeId) -> bool {
	[Place::List, Place::Gap].into_iter().any(|at| {
		addstrip::open_at(app, at)
			&& addstrip::strip(app, at)
				.is_some_and(|strip| app.ui.inclusive_ancestors(node).any(|n| n == strip))
	})
}

/// Closes both: the list goes.
pub fn close(app: &mut Tern) {
	drop_gap(app);
	addstrip::close(app, Place::List);
}

/// The session the + belongs under now: the current one, but where it is
/// while the pointer is in the list.
fn wants(app: &Tern) -> Option<u64> {
	let gap = &app.vtabs.gap;
	if !by_session(app) {
		return None;
	}
	gap.home
		.filter(|&home| gap.over && app.session.spaces.iter().any(|sp| sp.id == home))
		.or(Some(app.session.space))
}

/// Whether [`slots`] would move the + under a session's tabs.
pub fn moves(app: &Tern) -> bool {
	app.vtabs.gap.home != wants(app)
}

/// Other rows are about to show than the gap opened between: it closes, and
/// a tab that opened in it takes its place.
///
/// The rows below come up to a tab smaller than the open gap from under their
/// group's end, which shows them while they move (tabs.css `.filling`).
pub fn changed(app: &mut Tern) {
	if app.vtabs.gap.taken {
		let list = vtabs::list(app);
		app.ui.add_class(list, "filling");
		app.ui
			.debounce(list, vtabs::SETTLE_MS, move |doc| doc.remove_class(list, "filling"));
	}
	drop_gap(app);
}

/// Where both stand in the list about to show. Groups that go (their rows'
/// parents are `gone`) leave them behind.
pub fn slots(app: &mut Tern, gone: &[NodeId]) -> Slots {
	let home = wants(app);
	if home.is_none() {
		addstrip::close(app, Place::List);
	}
	app.vtabs.gap.home = home;
	if !placed(app) {
		drop_gap(app);
	}
	let gap = &app.vtabs.gap;
	let slots = Slots { home, before: before(app), hold: gap.hold, list: gap.list, gap: gap.gap };
	for node in [slots.list, slots.gap] {
		if app
			.ui
			.parent(node)
			.is_some_and(|parent| gone.contains(&parent))
		{
			app.ui.append(slots.hold, node);
		}
	}
	slots
}

/// The line between two tabs at `at` (window px): the tab under it and its
/// session.
fn line(app: &Tern, at: Vec2) -> Option<(u64, u64)> {
	let (space, _) = vtabs::group_at(app, at)?;
	let rows = vtabs::rows_of(app, space);
	let reach = REACH * zoom::factor(app);
	rows.windows(2).find_map(|pair| {
		let (above, below) = (app.ui.rect_now(pair[0].1).raw(), app.ui.rect_now(pair[1].1).raw());
		let line = f32::midpoint(above.y + above.h, below.y);
		((at.y - line).abs() <= reach).then_some((pair[1].0, space))
	})
}

/// The mouse moved in the list.
fn moved(app: &mut Tern, at: Vec2) {
	app.vtabs.gap.over = true;
	app.vtabs.gap.at = at;
	if app.vtabs.gap.before.is_some() {
		let slot = app.ui.rect_now(app.vtabs.gap.gap).raw();
		let zoom = zoom::factor(app);
		let least = (SLOT + REACH) * zoom;
		// The box reaches up over the line it opened on (tabs.css `.between`).
		if at.y >= slot.y && at.y <= slot.y + slot.h.max(least) + REACH * zoom {
			back(app);
		} else {
			off(app);
		}
		return;
	}
	let free =
		placed(app) && !tabdrag::pressed(app) && !menus::is_open(app) && !addstrip::is_open(app);
	let next = line(app, at).filter(|_| free);
	if next.map(|(tab, _)| tab) == app.vtabs.gap.rest.map(|(tab, _)| tab) {
		return;
	}
	forget(app);
	let Some((tab, space)) = next else {
		return;
	};
	let gap = app.vtabs.gap.gap;
	let timer = app.ui.after_for(gap, REST_MS, move |doc| {
		super::defer_tracked(doc, move |app| {
			app.vtabs.gap.rest = None;
			// The list may have scrolled under a pointer that stayed.
			if line(app, app.vtabs.gap.at) == Some((tab, space)) {
				reveal(app, tab, space);
			}
		});
	});
	app.vtabs.gap.rest = Some((tab, timer));
}

/// The pointer rests on no line.
fn forget(app: &mut Tern) {
	if let Some((_, timer)) = app.vtabs.gap.rest.take() {
		let gap = app.vtabs.gap.gap;
		app.ui.cancel_timer_for(gap, timer);
	}
}

/// Opens the gap above `tab` of session `space`.
fn reveal(app: &mut Tern, tab: u64, space: u64) {
	drop_gap(app);
	if !placed(app) || tabdrag::pressed(app) || menus::is_open(app) {
		return;
	}
	app.vtabs.gap.before = Some((tab, space));
	app.vtabs.gap.off = false;
	app.render();
	addstrip::enter(app, Place::Gap);
}

/// The pointer left the gap: it folds unless the pointer comes back or its
/// strip is out, which folds it itself.
fn off(app: &mut Tern) {
	if app.vtabs.gap.before.is_none() || app.vtabs.gap.off {
		return;
	}
	app.vtabs.gap.off = true;
	// The gap opened under a pointer that may not have moved since, and told
	// the strip so itself ([`reveal`]).
	addstrip::exit(app, Place::Gap);
	let gap = app.vtabs.gap.gap;
	app.ui.debounce(gap, LEAVE_MS, |doc| {
		super::defer_tracked(doc, |app| {
			if app.vtabs.gap.off && !addstrip::open_at(app, Place::Gap) {
				hide(app);
			}
		});
	});
}

/// The pointer came back to the gap, which may be folding already.
fn back(app: &mut Tern) {
	if !std::mem::take(&mut app.vtabs.gap.off) {
		return;
	}
	if !addstrip::open_at(app, Place::Gap) {
		let gap = app.vtabs.gap.gap;
		app.ui.style(gap).clear_var("--h");
	}
	addstrip::enter(app, Place::Gap);
}

/// Folds the gap away.
fn hide(app: &mut Tern) {
	let Some((tab, _)) = app.vtabs.gap.before else {
		return;
	};
	let gap = app.vtabs.gap.gap;
	app.ui.style(gap).var("--h", Length::Px(0.0));
	app.ui.debounce(gap, FOLD_MS, move |doc| {
		super::defer_tracked(doc, move |app| {
			if before(app) == Some(tab) && app.vtabs.gap.off {
				drop_gap(app);
				app.render();
			}
		});
	});
	app.vtabs.gap.off = true;
}

/// A tab is about to open in the gap: it stays until the list shows the tab
/// ([`changed`]).
pub fn take(app: &mut Tern) {
	app.vtabs.gap.taken = true;
	let gap = app.vtabs.gap.gap;
	app.ui.debounce(gap, TAKE_MS, |doc| {
		super::defer_tracked(doc, |app| {
			// The tab showed meanwhile, and another gap may be open.
			if app.vtabs.gap.taken {
				drop_gap(app);
				app.render();
			}
		});
	});
}

/// The gap is over: the list's next pass takes its box out.
fn drop_gap(app: &mut Tern) {
	app.vtabs.gap.taken = false;
	if app.vtabs.gap.before.take().is_none() {
		return;
	}
	addstrip::close(app, Place::Gap);
	let gap = app.vtabs.gap.gap;
	app.ui.style(gap).clear_var("--h");
}

/// The box at `at`, one of the side list's.
const fn root(app: &Tern, at: Place) -> NodeId {
	let gap = &app.vtabs.gap;
	if matches!(at, Place::Gap) {
		gap.gap
	} else {
		gap.list
	}
}

/// The strip at `at` stretches out, and its box with it.
pub fn spread(app: &mut Tern, at: Place) {
	let root = root(app, at);
	app.ui.add_class(root, "open");
	fit(app, at);
}

/// Gives the box at `at` the height its open strip's icons wrap to, now and
/// whenever the list's width wraps them anew.
fn fit(app: &mut Tern, at: Place) {
	let Some(strip) = addstrip::strip(app, at).filter(|_| addstrip::open_at(app, at)) else {
		return;
	};
	let root = root(app, at);
	let h = app.ui.rect(strip).raw().h;
	let h = app.ui.zoom_of(root).local(h) + 2.0 * PAD;
	app.ui.style(root).var("--h", Length::Px(h));
}

/// The strip at `at` folded.
pub fn fold(app: &mut Tern, at: Place) {
	let root = root(app, at);
	app.ui.remove_class(root, "open");
	match at {
		Place::Gap if app.vtabs.gap.taken => {},
		Place::Gap => hide(app),
		_ => {
			app.ui.style(root).clear_var("--h");
		},
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Modifiers, Pointer};

	use super::*;
	use crate::{
		session::Session,
		settings::{Settings, TabOrientation},
		view::sidebar,
	};

	/// Three side tabs.
	fn side_tabs() -> Tern {
		let settings =
			Settings { tabs: TabOrientation::Vertical, tabs_resizable: true, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.session.new_tab();
		app.session.new_tab();
		pass(&mut app, 1000.0);
		pass(&mut app, 2000.0);
		app
	}

	/// The line above the `at`th tab.
	fn line_above(app: &mut Tern, at: usize) -> Vec2 {
		let rows = vtabs::rows_of(app, app.session.space);
		let row = app.ui.rect(rows[at].1).raw();
		Vec2::new(row.x + 60.0, row.y)
	}

	fn pass(app: &mut Tern, now: f64) {
		app.ui.update(now);
		app.ui.run_callbacks();
		app.ui.begin_layout_batch();
		app.ui.finish_layout(|_| {});
		app.drain_deferred();
		app.render();
		app.ui.update(now);
	}

	fn input(app: &mut Tern, ev: InputEvent) {
		app.ui.handle_input(ev);
		app.drain_deferred();
		app.render();
	}

	fn hover(app: &mut Tern, at: Vec2) {
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		input(app, InputEvent::PointerMove { x: at.x, y: at.y, pointer, mods });
	}

	fn click(app: &mut Tern, at: Vec2) {
		let (pointer, mods, button) = (Pointer::MOUSE, Modifiers::default(), PointerButton::Primary);
		let (x, y) = (at.x, at.y);
		input(app, InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		input(app, InputEvent::PointerUp { x, y, button, pointer, mods });
	}

	fn height(app: &mut Tern) -> f32 {
		app.ui.rect(app.vtabs.gap.gap).raw().h
	}

	#[test]
	fn a_click_where_the_pointer_rested_opens_a_tab_there() {
		for off in [-4.0, 0.0, 3.0] {
			let mut app = side_tabs();
			let was: Vec<u64> = app.session.tabs.iter().map(|t| t.id).collect();
			let at = line_above(&mut app, 1) + Vec2::new(0.0, off);
			hover(&mut app, at);
			pass(&mut app, 2000.0 + REST_MS + 1.0);
			pass(&mut app, 2650.0);
			click(&mut app, at);
			let now: Vec<u64> = app.session.tabs.iter().map(|t| t.id).collect();
			assert_eq!(now.len(), was.len() + 1, "{off} px off the line");
			assert_eq!((now[0], &now[2..]), (was[0], &was[1..]), "{off} px off the line");
		}
	}

	#[test]
	fn a_click_hits_the_gap_in_a_smaller_interface_too() {
		for off in [-2.0, 0.0, 2.0] {
			let mut app = side_tabs();
			app.session.settings.ui_font_size = Some(8);
			pass(&mut app, 2100.0);
			pass(&mut app, 2900.0);
			let list = vtabs::list(&app);
			assert!(app.ui.zoom_of(list).window(1.0) < 0.8, "the interface got smaller");
			let was: Vec<u64> = app.session.tabs.iter().map(|t| t.id).collect();
			let at = line_above(&mut app, 1) + Vec2::new(0.0, off);
			hover(&mut app, at);
			pass(&mut app, 2900.0 + REST_MS + 1.0);
			pass(&mut app, 3550.0);
			click(&mut app, at);
			let now: Vec<u64> = app.session.tabs.iter().map(|t| t.id).collect();
			assert_eq!(now.len(), was.len() + 1, "{off} px off the line");
			assert_eq!((now[0], &now[2..]), (was[0], &was[1..]), "{off} px off the line");
		}
	}

	/// A menu may outlive the gap it opened from.
	#[test]
	fn a_choice_after_the_gap_went_leaves_the_next_one_working() {
		let mut app = side_tabs();
		take(&mut app);
		pass(&mut app, 2000.0 + TAKE_MS + 1.0);
		let tabs = app.session.tabs.len();
		let at = line_above(&mut app, 1);
		hover(&mut app, at);
		pass(&mut app, 2500.0 + REST_MS);
		pass(&mut app, 3000.0);
		click(&mut app, at);
		assert_eq!(app.session.tabs.len(), tabs + 1);
	}

	#[test]
	fn sorting_the_tabs_closes_the_gap() {
		let mut app = side_tabs();
		let at = line_above(&mut app, 1);
		hover(&mut app, at);
		pass(&mut app, 2000.0 + REST_MS + 1.0);
		assert!(before(&app).is_some());
		app.session.settings.tab_sorting = TabSorting::Name;
		app.render();
		assert_eq!(before(&app), None, "a new tab would not stay there");
	}

	#[test]
	fn an_open_strip_stays_whole_as_the_list_narrows() {
		let mut app = side_tabs();
		sidebar::set_width(&mut app, Some(420));
		pass(&mut app, 2500.0);
		let at = line_above(&mut app, 1);
		hover(&mut app, at);
		pass(&mut app, 2500.0 + REST_MS + 1.0);
		pass(&mut app, 3500.0);
		assert!(addstrip::open_at(&app, Place::Gap));
		pass(&mut app, 4000.0);
		let wide = height(&mut app);
		sidebar::set_width(&mut app, Some(200));
		for now in [4010.0, 4020.0, 4500.0, 5000.0] {
			pass(&mut app, now);
		}
		assert!(height(&mut app) > wide, "the icons wrapped to more rows");
		let strip = addstrip::strip(&app, Place::Gap).expect("the strip");
		let cells: Vec<NodeId> = addstrip::offered(&app.ui, strip).collect();
		let gap = app.ui.rect(app.vtabs.gap.gap).raw();
		for cell in cells {
			assert!(app.ui.rect(cell).raw().bottom() <= gap.bottom(), "a cell is cut off");
		}
		let below = vtabs::rows_of(&app, app.session.space)[1].1;
		assert!(app.ui.rect(below).raw().y >= gap.bottom(), "the rows below make room");
	}

	#[test]
	fn a_pointer_back_while_the_gap_folds_opens_it_again() {
		let mut app = side_tabs();
		let first = line_above(&mut app, 1);
		hover(&mut app, first);
		pass(&mut app, 2000.0 + REST_MS + 1.0);
		assert!(before(&app).is_some());
		pass(&mut app, 2700.0);
		hover(&mut app, Vec2::new(first.x, first.y + 200.0));
		pass(&mut app, 2700.0 + LEAVE_MS + 1.0);
		hover(&mut app, first);
		pass(&mut app, 3200.0);
		pass(&mut app, 3500.0);
		assert!(before(&app).is_some());
		assert!(height(&mut app) >= SLOT, "the gap stayed folded");
	}

	#[test]
	fn a_gap_opened_after_a_tab_took_the_last_one_stays() {
		let mut app = side_tabs();
		let first = line_above(&mut app, 1);
		hover(&mut app, first);
		pass(&mut app, 2000.0 + REST_MS + 1.0);
		pass(&mut app, 2400.0);
		click(&mut app, first);
		assert_eq!(before(&app), None, "the tab took its place");
		pass(&mut app, 2410.0);
		hover(&mut app, first);
		pass(&mut app, 2410.0 + REST_MS + 1.0);
		let open = before(&app);
		assert!(open.is_some());
		pass(&mut app, 2400.0 + TAKE_MS + 20.0);
		assert_eq!(before(&app), open);
	}

	#[test]
	fn a_list_scrolled_under_the_resting_pointer_opens_no_gap() {
		let mut app = side_tabs();
		let first = line_above(&mut app, 1);
		hover(&mut app, first);
		// The line is no longer where the pointer rests.
		app.vtabs.gap.at.y += 15.0;
		pass(&mut app, 2000.0 + REST_MS + 1.0);
		assert_eq!(before(&app), None);
	}
}
