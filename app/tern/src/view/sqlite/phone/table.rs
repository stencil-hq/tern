//! The table page (the phone's Browse area): a header naming the table
//! over `N of M rows`, chips for the filters, the sort and the columns in
//! place of the filter row and the toolbar, the grid with its first text
//! column pinned, a row index chip to drag through the rows (a tap goes to
//! a row), and the pill: Find · Plot · **+ Record**.
//!
//! A tap on a row pushes its row page; a tap on a header steps its sort
//! (↑ ↓ off); a long press on a header lifts the column menu.

use stencil_db::sqlite::query::{Direction, OrderBy};
use stencil_i18n::tr;
use stencil_kit::{MenuItem, grid::Pos};
use stencil_ui::{Document, EventKind, NodeId, PointerButton, PointerType, Tag, css::Length, ui};
use tern_icons::Icon;

use super::super::{
	SqliteView,
	browse::{self, filters, model::RowCount},
	dialogs, phone_query,
};
use crate::{
	session::sqlite::SqliteBlock,
	view::{
		Tern,
		block_pill::{self, Act, Pill},
		menus,
		touch::{self, Haptic},
	},
};

/// The grid's header height (px): the index chip stays under it.
const HEAD: f32 = 30.0;
/// The index chip's height (px).
const CHIP_H: f32 = 32.0;
/// Room the action pill keeps at the grid's foot (px).
const FOOT: f32 = 96.0;

/// The table page's parts over the grid.
pub struct TablePage {
	/// The retained header and chips, also the column menu anchor.
	root:     NodeId,
	/// Its action pill.
	pub pill: Pill,
}

#[derive(Clone)]
enum TableBarAct {
	More(NodeId),
	OpenFilter,
	EditFilter(String, String),
	ClearFilter(String),
	FlipSort(String),
	ClearSort,
	OpenColumns,
}

/// A drag of the index chip.
#[derive(Clone, Copy, Debug)]
struct Drag {
	/// The pointer's y at the press.
	y0:     f32,
	/// The scroll offset then.
	top0:   f32,
	/// It moved past a tap.
	moved:  bool,
	/// The hundred of rows last ticked.
	bucket: usize,
}

/// Mounts block `id`'s table page into the Browse area `parent`, its
/// header over the grids' `body`.
pub fn mount(ui: &mut Document, parent: NodeId, body: NodeId, id: u64) -> TablePage {
	let bar = ui.create(Tag::Div);
	ui.add_class(bar, "sqp-tbar");
	ui.on_action(bar, move |doc, act: &TableBarAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| match act {
			TableBarAct::More(anchor) => more(app, id, anchor),
			TableBarAct::OpenFilter => super::open_filter(app, id, None),
			TableBarAct::EditFilter(c, t) => {
				let col = column_of(app, id, &c);
				super::sheets::open_filter(app, id, col, Some(t));
			},
			TableBarAct::ClearFilter(c) => {
				if let Some(col) = column_of(app, id, &c) {
					filters::set_filter(app, id, col, "");
					touch::haptic(app, Haptic::Light);
				}
			},
			TableBarAct::FlipSort(flip) => {
				if let Some(col) = column_of(app, id, &flip) {
					header_tap(app, id, col);
				}
			},
			TableBarAct::ClearSort => set_sort(app, id, Vec::new()),
			TableBarAct::OpenColumns => super::sheets::open_columns(app, id),
		});
		true
	});
	ui.insert_before(parent, bar, Some(body));
	let pill = block_pill::mount(ui, parent);
	block_pill::set(ui, pill, vec![
		Act::new(tr!("sqlite.phone_table.find"))
			.icon(Icon::Search)
			.bare()
			.key("find")
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| browse::find::open(app, id, false))
			}),
		Act::new(tr!("sqlite.phone_table.plot"))
			.icon(Icon::Chart)
			.key("plot")
			.on_click(move |doc| crate::view::defer(doc, move |app| phone_query::open_plot(app, id))),
		Act::new(tr!("sqlite.phone_table.record"))
			.icon(Icon::Plus)
			.primary()
			.key("record")
			.on_click(move |doc| crate::view::defer(doc, move |app| super::row::push_new(app, id))),
	]);
	TablePage { root: bar, pill }
}

/// The table page arrives (pushed from the database page): it slides in.
pub fn arrive(app: &mut Tern, id: u64) {
	let Some(root) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.browse.root)
	else {
		return;
	};
	super::push_in(&mut app.ui, root);
}

/// Brings the page up to date with the current tab.
pub fn sync(ui: &mut Document, view: &mut SqliteView, _block: &SqliteBlock) {
	let Some(tab) = view.browse.tab() else {
		return;
	};
	wire(ui, tab.grid.root(), view.id);
	let name = &tab.table.name;
	let total = view.structure.row_count(name);
	let shown = match tab.model.count() {
		RowCount::Complete(n) | RowCount::Partial(n) => Some(n),
		RowCount::Unknown => None,
	};
	let filtered = !tab.settings.filters.is_empty() || !tab.settings.global_filters.is_empty();
	let sub = match (shown, total) {
		(Some(n), Some(t)) if filtered && t as usize != n => {
			tr!(
				"sqlite.phone_table.value_1_of_value_2_rows",
				value_1 = stencil_i18n::Arg::display(&(browse::thousands(n))),
				value_2 = stencil_i18n::Arg::display(&(browse::thousands(t as usize)))
			)
		},
		(Some(n), _) => format!("{} rows", browse::thousands(n)),
		(None, _) => tr!("sqlite.phone_table.counting_rows").into_owned(),
	};
	let cols = tab.query.columns.len();
	let hidden = tab
		.grid
		.get(ui)
		.map_or(0, |g| (1..=cols).filter(|&c| g.is_hidden(c)).count());
	let shown = cols - hidden;
	let cols_text = if shown == cols {
		cols.to_string()
	} else {
		format!("{shown}/{cols}")
	};
	// The desktop template places its own slots first when it patches.
	let bar = view.phone.table.root;
	let body = view.browse.body(ui);
	if !ui
		.children(view.browse.root)
		.windows(2)
		.any(|pair| pair == [bar, body])
	{
		ui.insert_before(view.browse.root, bar, Some(body));
	}
	ui!(patch ui, bar =>
		<div class="sqp-tbar">
			<div class="sqp-head">
				<span class="sqp-hb-w"/>
				<div class="sqp-ht-w">
					<div class="sqp-ht" role="heading" aria-level="2">{name.as_str()}</div>
					<div class="sqp-hs">{sub}</div>
				</div>
				<span class="sqp-hb-w end">
					<button class="sqp-hb tp-press tp-btn" type="button" aria-label={tr!("sqlite.phone_table.table_actions")}
						on:click={|doc, ev| doc.emit(ev.current, TableBarAct::More(ev.current))}><i:more/></button>
				</span>
			</div>
			<div class="sqp-chips" role="toolbar" aria-label={tr!("sqlite.phone_table.filters_and_columns")}>
				<button class="sqp-chip tp-press tp-btn" type="button" data-key="filter" on:click={TableBarAct::OpenFilter}>
					<i:funnel/><span>{tr!("sqlite.phone_table.filter")}</span>
				</button>
				for (column, text) in tab.settings.filters.iter(), key = column.clone() {
					<span class="sqp-chip on" data-key="filter-on">
						<button class="sqp-chip-b" type="button"
							on:click={TableBarAct::EditFilter(column.clone(), text.clone())}>{chip_text(column, text)}</button>
						<button class="sqp-chip-x" type="button"
							aria-label={tr!("sqlite.phone_table.clear_the_filter_on_column", column = stencil_i18n::Arg::display(column))}
							on:click={TableBarAct::ClearFilter(column.clone())}><i:x/></button>
					</span>
				}
				if let Some(sort) = tab.settings.sort.first() {
					<span class="sqp-chip on" data-key="sort">
						<button class="sqp-chip-b" type="button" on:click={TableBarAct::FlipSort(sort.expr.clone())}>
							{if sort.direction == Direction::Descending { "↓ " } else { "↑ " }}{sort.expr.as_str()}
						</button>
						<button class="sqp-chip-x" type="button" aria-label={tr!("sqlite.phone_table.clear_the_sort")}
							on:click={TableBarAct::ClearSort}><i:x/></button>
					</span>
				}
				<button class="sqp-chip tp-press tp-btn" type="button" data-key="columns"
					on:click={TableBarAct::OpenColumns}>
					<i:columns/><span>{tr!("sqlite.phone_table.columns")}</span><span class="n">{cols_text}</span>
				</button>
			</div>
		</div>
	);
	drop(tab);
	let _ = place_idx(ui, view);
}

/// A filter as its chip reads: `album_id < 4`, `name ~ salt`.
pub fn chip_text(column: &str, text: &str) -> String {
	let (op, rest) = super::sheets::split_filter(text);
	format!("{column} {} {rest}", op.symbol())
}

/// Grid column of `name` in block `id`'s current tab.
fn column_of(app: &Tern, id: u64, name: &str) -> Option<usize> {
	app.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.tab())
		.and_then(|t| t.meta.columns.iter().position(|c| c.name == name))
		.map(|i| i + 1)
}

/// Replaces the current table's sort.
fn set_sort(app: &mut Tern, id: u64, sort: Vec<OrderBy>) {
	let Some(table) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.tab())
		.map(|t| t.table.clone())
	else {
		return;
	};
	app.session
		.update_sqlite_project(id, |p| p.settings_mut(&table).sort = sort);
	browse::requery(app, id);
}

/// A tap on header `col`: sorts ascending, then descending, then not at
/// all, with a selection tick per step.
pub fn header_tap(app: &mut Tern, id: u64, col: usize) {
	let Some(name) = filters::column_name(app, id, col) else {
		return;
	};
	let now = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.and_then(|v| v.browse.tab())
		.and_then(|t| match t.settings.sort.as_slice() {
			[only] if only.expr == name => Some(only.direction),
			_ => None,
		});
	let next = match now {
		None => vec![OrderBy::column(name, Direction::Ascending)],
		Some(Direction::Ascending) => vec![OrderBy::column(name, Direction::Descending)],
		Some(Direction::Descending) => Vec::new(),
	};
	touch::haptic(app, Haptic::Selection);
	set_sort(app, id, next);
}

/// Opens column `name`'s long-press menu under its header (scenarios).
#[cfg(native)]
pub fn column_menu(app: &mut Tern, id: u64, name: &str) -> bool {
	let Some(col) = column_of(app, id, name) else {
		return false;
	};
	let Some(bar) = app
		.stage
		.registered::<crate::view::sqlite::SqliteView>(id)
		.map(|v| v.phone.table.root)
	else {
		return false;
	};
	let r = app.ui.rect(bar).raw();
	super::lifted(app);
	browse::columns::header_menu(app, id, Some(col), r.x + r.w * 0.4, r.y + r.h + HEAD);
	true
}

/// ⋯ in the header: the table's other actions.
fn more(app: &mut Tern, id: u64, anchor: NodeId) {
	let Some(view) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let Some(tab) = view.browse.tab() else { return };
	let table = tab.table.clone();
	let is_view = tab.meta.is_view;
	drop(tab);
	let (t1, t2) = (table.clone(), table);
	let mut items = vec![
		MenuItem::new(tr!("sqlite.phone_table.columns_2"))
			.lead(Icon::Columns)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| super::sheets::open_columns(app, id));
			}),
		MenuItem::new(tr!("sqlite.phone_table.clear_filters"))
			.lead(Icon::FunnelX)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| filters::clear(app, id));
			}),
		MenuItem::new(tr!("sqlite.phone_table.refresh"))
			.lead(Icon::Repeat)
			.on_click(move |doc: &mut Document| {
				crate::view::defer(doc, move |app| browse::refresh(app, id));
			}),
		MenuItem::separator(),
		MenuItem::new(tr!("sqlite.phone_table.export_csv_json"))
			.lead(Icon::Share)
			.on_click(move |doc: &mut Document| {
				let t1 = t1.clone();
				crate::view::defer(doc, move |app| {
					dialogs::export_data(app, id, dialogs::DataKind::Csv, vec![t1]);
				});
			}),
		MenuItem::new(tr!("sqlite.phone_table.modify_table"))
			.lead(Icon::Pen)
			.disabled(is_view)
			.on_click(move |doc: &mut Document| {
				let t2 = t2.clone();
				crate::view::defer(doc, move |app| phone_query::open_schema(app, id, Some(t2)));
			}),
	];
	if app
		.session
		.pane(id)
		.and_then(|p| p.sqlite())
		.is_some_and(|block| super::super::offers_text(view, block))
	{
		items.push(
			MenuItem::new(tr!("files_carly.file_sheets.view_as_text"))
				.lead(Icon::Code)
				.on_click(move |doc: &mut Document| {
					crate::view::defer(doc, move |app| super::super::show_text(app, id));
				}),
		);
	}
	menus::toggle_below(app, anchor, items);
}

/// Wires the touch input of grids not wired yet: a finger pressed on a
/// cell pans rather than drags a selection, and a tap pushes its row.
fn wire(ui: &mut Document, root: NodeId, id: u64) {
	struct TouchGrid;
	if ui.state::<TouchGrid>(root).is_some() {
		return;
	}
	ui.set_state(root, TouchGrid);
	ui.on(root, EventKind::PointerDown, move |doc, ev| {
		if phone_query::on(doc)
			&& ev.pointer.kind == PointerType::Touch
			&& ev.button == PointerButton::Primary
		{
			// The grid captured the press for a selection drag: a finger pans
			// instead.
			doc.release_pointer_capture();
		}
	});
	ui.on(root, EventKind::Click, move |doc, ev| {
		if !phone_query::on(doc)
			|| ev.button != PointerButton::Primary
			|| doc.closest(ev.target, ".gr-row").is_none()
		{
			return;
		}
		crate::view::defer(doc, move |app| {
			let row = app
				.stage
				.registered::<SqliteView>(id)
				.and_then(|v| v.browse.tab())
				.and_then(|t| t.grid.get(&app.ui)?.current())
				.map(|p: Pos| p.row);
			if let Some(row) = row {
				super::open_row(app, id, row);
			}
		});
	});
}

/// Puts the index chip beside the rows in view, at the scroll's share of
/// the grid's height, naming the first row in view.
fn place_idx(ui: &mut Document, view: &SqliteView) -> Option<(NodeId, usize)> {
	let body = view.browse.body(ui);
	let id = view.id;
	let position = view.browse.tab().and_then(|tab| {
		let grid = tab.grid.get(ui)?;
		let scroller = grid.scroller();
		let client = ui.client_size(scroller).h;
		let max = ui.scroll_size(scroller).h - client;
		if max < 1.0 || tab.model.rows() == 0 {
			return None;
		}
		let top = ui.node(scroller).scroll[1];
		let room = (client - HEAD - CHIP_H - FOOT).max(0.0);
		let y = HEAD + 6.0 + room * (top / max).clamp(0.0, 1.0);
		Some((scroller, grid.visible_rows().start, y))
	});
	let row = position.map(|(scroller, first, _)| (scroller, first));
	let chip = ui!(retain ui, body =>
		<div class="sqp-idx" class:off={row.is_none()} role="button" tabindex="0"
			memo={(row, stencil_i18n::revision())} aria-label={tr!("sqlite.phone_table.go_to_row")}
			on:pointerdown={move |doc, ev| {
				if let Some((scroller, first)) = row && ev.button == PointerButton::Primary {
					ev.prevent();
					ev.stop();
					doc.set_pointer_capture(ev.current);
					let top0 = doc.node(scroller).scroll[1];
					doc.set_state(ev.current, Drag { y0: ev.y, top0, moved: false, bucket: first / 100 });
				}
			}}
			on:pointermove={move |doc, ev| {
				if let Some((scroller, _)) = row {
					idx_move_at(doc, scroller, ev.current, ev.y);
				}
			}}
			on:pointerup={move |doc, ev| {
				doc.release_pointer_capture();
				if doc.take_state::<Drag>(ev.current).is_some_and(|d| !d.moved) {
					crate::view::defer(doc, move |app| super::sheets::open_goto(app, id));
				}
			}}
			on:pointercancel={|doc, ev| {
				doc.release_pointer_capture();
				doc.take_state::<Drag>(ev.current);
			}}>
			if let Some((_, first)) = row {
				<span class="sqp-idx-t">{browse::thousands(first + 1)}</span>
			}
		</div>
	);
	let (_, first, y) = position?;
	ui.style(chip).var("--sqp-idx-y", Length::Px(y));
	Some((chip, first))
}

/// Tick on the hundred the grid actually reached while a finger scrubs it.
pub(in crate::view::sqlite) fn follow_idx(app: &mut Tern, id: u64) {
	if let Some(view) = app.stage.registered::<SqliteView>(id)
		&& let Some((chip, first)) = place_idx(&mut app.ui, view)
		&& let Some(d) = app.ui.state_mut::<Drag>(chip)
		&& d.moved
		&& d.bucket != first / 100
	{
		d.bucket = first / 100;
		touch::haptic(app, Haptic::Selection);
	}
}

/// The chip follows the finger 1:1; the rows scroll by the same share.
fn idx_move_at(ui: &mut Document, scroller: NodeId, chip: NodeId, y: f32) {
	let Some(d) = ui.state_mut::<Drag>(chip) else {
		return;
	};
	let dy = y - d.y0;
	if !d.moved && dy.abs() < 4.0 {
		return;
	}
	d.moved = true;
	let top0 = d.top0;
	let client = ui.client_size(scroller).h;
	let max = (ui.scroll_size(scroller).h - client).max(0.0);
	let room = (client - HEAD - CHIP_H - FOOT).max(1.0);
	let top = (top0 + dy / room * max).clamp(0.0, max);
	let left = ui.node(scroller).scroll[0];
	ui.scroll_to(scroller, left, top, stencil_ui::ScrollBehavior::Auto);
}
