//! The phone's edit menu over a terminal's touch selection.
//!
//! On a touch client ([`super::phone::client`]) a long press on a word in a
//! terminal selects it with handles
//! ([`stencil_termview::TermHost::touch_select`]); this module answers the
//! grid's [`TouchSelect`] moments: a light impact when the selection starts, a
//! selection tick per row a dragged handle crosses, and a glass pill in the
//! shape of iOS's edit menu hung from the selected rows
//! ([`Grid::selection_anchor`](stencil_termview::Grid::selection_anchor): above
//! them, below them when there is no room), which follows them as
//! the pane scrolls. It is paged: `Copy · Paste · Select Line · Select
//! Block · ▸`, then `◂ · Quote · Find “…” · Share… · ⋯` (Quote with a
//! docked composer, Share where the system shares). It pops in over .2s
//! (.96→1 and a fade), pages slide; it hides while a handle is dragged and
//! comes back when it is let go or the selection is tapped.
//!
//! The pill, its pages and its place also serve text selected in a chat
//! message ([`super::chat_select`]).

use std::rc::Rc;

use serde_json::{Value, json};
use stencil_i18n::tr;
use stencil_platform::ShareData;
use stencil_termview::{GridMenu, TouchSelect};
use stencil_ui::{Document, NodeId, Tag, gfx::Rect, ui};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	touch::{self, Haptic},
};

/// The phone edit menu's stylesheet (`styles/term-select.css`): the glass
/// pill over a terminal's touch selection (`.ts-menu`) on `html.tn-touch`.
const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/term-select.css");

/// Registers the edit menu's [stylesheet](SHEET) with the window, once: the
/// menu rebuilds under the phone shell, so the policy is window-wide.
pub(in crate::view) fn install(app: &mut Tern) {
	stencil_kit::add_sheets(&mut app.ui, &[SHEET]);
}

/// The edit menu's state.
#[derive(Debug, Default)]
pub struct State {
	/// The menu showing, if any.
	menu: Option<Menu>,
}

/// A shown menu.
#[derive(Clone, Debug)]
pub(super) struct Menu {
	/// The grid whose selection it acts on.
	pub pane:  u64,
	/// `.ts-menu`; removed while a handle of a chat's selection is dragged.
	pub root:  NodeId,
	/// Its `.ts-page`s.
	pub pages: Vec<NodeId>,
	/// The page showing, from 1.
	pub page:  usize,
	/// The chat message's text it is over; `None` over a terminal's cells.
	pub chat:  Option<super::chat_select::Over>,
}

impl State {
	/// The menu showing.
	pub(super) const fn menu(&self) -> Option<&Menu> {
		self.menu.as_ref()
	}

	/// The chat message's text the menu showing is over.
	pub(super) fn over_mut(&mut self) -> Option<&mut super::chat_select::Over> {
		self.menu.as_mut()?.chat.as_mut()
	}

	/// Notes the menu showing.
	pub(super) fn set(&mut self, menu: Menu) {
		self.menu = Some(menu);
	}
}

/// The grid `id`'s touch selection changed: plays its haptic and shows,
/// hides or drops the menu.
pub fn event(app: &mut Tern, id: u64, what: TouchSelect) {
	match what {
		TouchSelect::Started => {
			touch::haptic(app, Haptic::Light);
			show(app, id);
		},
		TouchSelect::Released | TouchSelect::Tapped => show(app, id),
		TouchSelect::Row => touch::haptic(app, Haptic::Selection),
		TouchSelect::Grabbed | TouchSelect::Cleared => close(app),
	}
}

/// Selects the output of the latest finished command block showing in
/// grid `id` (shell integration's marks) and shows the handles and the
/// menu. False when no block's marks show.
pub fn select_output(app: &mut Tern, id: u64) -> bool {
	let Some(handle) = app.stage.grid_handle(id) else {
		return false;
	};
	let Tern { ui, session, .. } = app;
	let selected = session
		.pane_mut(id)
		.and_then(|p| p.term.as_mut())
		.and_then(|term| {
			handle.with_term(ui, Some(term), |grid, ui, term| {
				term.is_some_and(|t| grid.touch_select_output(ui, t))
			})
		})
		.unwrap_or(false);
	if selected {
		show(app, id);
	}
	selected
}

/// The menu for automation: its pane, page and the selected text.
pub fn state(app: &Tern) -> Value {
	let menu = app.phone_ui.term_select.menu();
	menu
		.filter(|m| app.ui.contains(m.root))
		.map_or(Value::Null, |m| {
			json!({
				"pane": m.pane,
				"page": m.page,
				"text": super::read::selection(app, m.pane),
			})
		})
}

/// Removes the menu.
pub(super) fn close(app: &mut Tern) {
	if let Some(menu) = app.phone_ui.term_select.menu.take() {
		if let Some(main) = menu.chat.as_ref().and_then(|over| over.main) {
			app.ui.pin_item(main, None);
		}
		let root = menu.chat.map_or(menu.root, |over| over.layer);
		if app.ui.contains(root) {
			app.ui.remove(root);
		}
	}
}

/// Drops grid `id`'s touch selection and the menu.
fn end(app: &mut Tern, id: u64) {
	close(app);
	if let Some(handle) = app.stage.grid_handle(id) {
		let Tern { ui, session, .. } = app;
		let term = session.pane_mut(id).and_then(|p| p.term.as_mut());
		handle.with_term(ui, term, |grid, ui, term| grid.end_touch_select(ui, term));
	}
}

/// Shows the menu's first page over grid `id`'s touch selection.
fn show(app: &mut Tern, id: u64) {
	close(app);
	let Some(anchor) = app
		.stage
		.grid(&app.ui, id)
		.and_then(|g| g.selection_anchor())
	else {
		return;
	};
	let pane = app.session.mirror_host(id).unwrap_or(id);
	let quote = super::composer::reply_quote(app, pane);
	let find = super::read::selection(app, id).map(|text| {
		let line = text.lines().next().unwrap_or_default().trim();
		let short: String = line.chars().take(14).collect();
		let more = line.chars().count() > 14 || text.trim_end().contains('\n');
		tr!("phone.term_select.find_selection", short = short, suffix = if more { "…" } else { "" })
	});
	let (root, pill) = mount(&mut app.ui, anchor);
	let one = add_page(&mut app.ui, pill);
	let two = add_page(&mut app.ui, pill);
	item(app, one, &tr!("phone.term_select.copy"), "ts-copy", None, move |app| {
		if super::keys::copy(app, id) {
			touch::haptic(app, Haptic::Success);
		}
		close(app);
	});
	item(app, one, &tr!("phone.term_select.paste"), "ts-paste", None, move |app| {
		end(app, id);
		Command::Paste.run(app);
	});
	item(app, one, &tr!("phone.term_select.select_line"), "ts-line", None, move |app| {
		if let Some(handle) = app.stage.grid_handle(id) {
			let Tern { ui, session, .. } = app;
			if let Some(term) = session.pane_mut(id).and_then(|p| p.term.as_mut()) {
				handle.with_term(ui, Some(term), |grid, ui, term| {
					if let Some(term) = term {
						grid.touch_select_line(ui, term);
					}
				});
			}
		}
	});
	item(app, one, &tr!("phone.term_select.select_block"), "ts-block", None, move |app| {
		if let Some(handle) = app.stage.grid_handle(id) {
			let Tern { ui, session, .. } = app;
			if let Some(term) = session.pane_mut(id).and_then(|p| p.term.as_mut()) {
				handle.with_term(ui, Some(term), |grid, ui, term| {
					if let Some(term) = term {
						grid.touch_select_block(ui, term);
					}
				});
			}
		}
	});
	arrow(app, one, true, 2);
	arrow(app, two, false, 1);
	if let Some(quoted) = quote {
		item(app, two, &tr!("phone.term_select.quote"), "ts-quote", None, move |app| {
			end(app, id);
			super::composer::reply(app, pane, &quoted);
		});
	}
	if let Some(label) = find {
		item(app, two, &label, "ts-find", None, move |app| {
			let text = super::read::selection(app, id).unwrap_or_default();
			end(app, id);
			super::find::open(app);
			super::find::set_query(app, text.lines().next().unwrap_or_default());
		});
	}
	if SHARES {
		item(app, two, &tr!("phone.term_select.share"), "ts-share", None, move |app| {
			let Some(text) = super::read::selection(app, id) else {
				return;
			};
			share(app, text);
		});
	}
	item(
		app,
		two,
		&tr!("phone.term_select.more_actions"),
		"ts-more",
		Some(Icon::More),
		move |app| {
			let at = place(app);
			close(app);
			let c = at.center();
			let selection_url = app
				.session
				.pane(id)
				.and_then(|p| p.term.as_ref().or(p.ended.as_ref()))
				.and_then(|term| term.screen().selection_url());
			let menu =
				GridMenu { x: c.x, y: c.y, selected: true, selection_url, ..GridMenu::default() };
			super::menus::pane_menu(app, pane, menu);
		},
	);
	app.ui.set_attr(two, "hidden", true);
	app.phone_ui.term_select.set(Menu {
		pane: id,
		root,
		pages: vec![one, two],
		page: 1,
		chat: None,
	});
}

/// Mounts an empty menu in `anchor` (termview's `.tv-tsel-anchor`): its
/// `.ts-menu` and the pill its pages go in ([`add_page`]).
pub(super) fn mount(ui: &mut Document, anchor: NodeId) -> (NodeId, NodeId) {
	let mut pill = NodeId::default();
	let root = ui!(retain ui, anchor =>
		<div class="ts-menu">
			<div ref={&mut pill} class="ts-pill" role="menu" aria-label={tr!("phone.term_select.edit")}
				on:pointerdown={|_, ev| ev.keep_focus()}/>
		</div>
	);
	(root, pill)
}

/// Adds a page to `pill`.
pub(super) fn add_page(ui: &mut Document, pill: NodeId) -> NodeId {
	let page = ui.create(Tag::Div);
	ui.add_class(page, "ts-page");
	ui.append(pill, page);
	page
}

/// Where the menu showing is (window px).
fn place(app: &mut Tern) -> Rect {
	let root = app.phone_ui.term_select.menu().map(|m| m.root);
	root.map_or_default(|root| app.ui.rect(root).raw())
}

/// Closes the menu and shows the system's share sheet with `text` where it was.
pub(super) fn share(app: &mut Tern, text: String) {
	let at = place(app);
	close(app);
	app.system
		.share(ShareData { text: Some(text), ..ShareData::default() }, at);
}

/// Whether the system can share text here (`System::share` does nothing
/// on Android and Linux yet).
pub(super) const SHARES: bool = !cfg!(any(target_os = "android", target_os = "linux"));

/// Adds a menu item named `label` with class `class` to page `page`, running
/// `run`: the text `label`, or `icon` in its place.
pub(super) fn item(
	app: &mut Tern,
	page: NodeId,
	label: &str,
	class: &str,
	icon: Option<Icon>,
	run: impl Fn(&mut Tern) + 'static,
) -> NodeId {
	let ui = &mut app.ui;
	let run = Rc::new(run);
	let node = ui.create(Tag::Button);
	ui.append(page, node);
	if let Some(icon) = icon {
		ui!(patch ui, node =>
			<button class="ts-item ts-icon tp-press" role="menuitem" aria-label={label.to_owned()}
				on:click={move |doc, _| {
					let run = Rc::clone(&run);
					super::defer(doc, move |app| run(app));
				}}><i:{icon}/></button>
		);
	} else {
		ui!(patch ui, node =>
			<button class="ts-item tp-press" role="menuitem"
				on:click={move |doc, _| {
					let run = Rc::clone(&run);
					super::defer(doc, move |app| run(app));
				}}><span>{label}</span></button>
		);
	}
	ui.toggle_class(node, class, true);
	node
}

/// Adds the paging arrow to page `to` (its `next` side, else `prev`) to page
/// `page`.
pub(super) fn arrow(app: &mut Tern, on: NodeId, next: bool, to: usize) -> NodeId {
	let (label, dir) = if next {
		(tr!("phone.term_select.more"), "next")
	} else {
		(tr!("phone.term_select.back"), "prev")
	};
	let node = item(app, on, &label, "ts-arrow", Some(Icon::ChevR), move |app| page(app, to));
	app.ui.toggle_class(node, dir, true);
	node
}

/// Turns the menu to page `to` (from 1), sliding it in from its side.
fn page(app: &mut Tern, to: usize) {
	let Some(menu) = app.phone_ui.term_select.menu.as_mut() else {
		return;
	};
	let back = to < std::mem::replace(&mut menu.page, to);
	let ui = &mut app.ui;
	ui.toggle_class(menu.root, "back", back);
	ui.toggle_class(menu.root, "paged", true);
	for (i, &p) in menu.pages.iter().enumerate() {
		if to == i + 1 {
			ui.remove_attr(p, "hidden");
		} else {
			ui.set_attr(p, "hidden", true);
		}
	}
}
