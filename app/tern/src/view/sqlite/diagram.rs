//! The Schema Diagram area: a full-panel graph of the database's tables and
//! their foreign-key links.
//!
//! Every table is a card listing its columns with their types and PK/FK
//! marks; edges run from a foreign-key column row to the referenced
//! primary-key row. The canvas pans by dragging the background, zooms with
//! the wheel or the toolbar buttons (anchored under the pointer), and fits
//! the whole graph with one action. Table cards drag to reposition; a click
//! on a card opens its data. Arrange returns every table to the grid.
//!
//! ```text
//! .sq-area.sq-diagram
//!   .sq-dg-bar     [fit] [−] [+] │ [arrange]
//!   .sq-dg-canvas  the pan/zoom viewport (tabindex; keys: + − 0, arrows pan)
//!     .sq-dg-world transform: translate(pan) scale(zoom)
//!       <svg class="sq-dg-edges">  one <path> per foreign key
//!       .sq-dg-table  absolutely positioned cards
//!         .sq-dg-t-head   table name
//!         .sq-dg-t-row    column name · type · PK/FK marks
//!   .sq-dg-empty   calm empty state when the schema has no tables
//! ```
//!
//! The model ([`model`]) extracts tables, columns and links from the
//! schema and provides the initial table layout.

mod model;

use stencil_db::sqlite::{ObjectId, schema::Schema};
use stencil_i18n::tr;
use stencil_math::Vec2;
use stencil_ui::{Document, EventKind, Key, NodeId, PointerButton, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use self::model::{Diagram, HEADER_HEIGHT, ROW_HEIGHT, TABLE_WIDTH};
use super::SqliteView;
use crate::view::Tern;

/// The smallest zoom (5%, for large schemas).
const MIN_ZOOM: f32 = 0.05;
/// The largest zoom (250%).
const MAX_ZOOM: f32 = 2.5;
/// Pointer travel (px) before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.0;
/// Padding around the content when fitting, in viewport px.
const FIT_MARGIN: f32 = 48.0;
/// One arrow-key pan step, in viewport px.
const PAN_STEP: f32 = 60.0;

/// An action from the toolbar buttons.
#[derive(Clone, Debug)]
enum DiagramAct {
	/// Fit the whole graph in the viewport.
	Fit,
	/// Zoom in one step about the viewport centre.
	ZoomIn,
	/// Zoom out one step about the viewport centre.
	ZoomOut,
	/// Return every table to the grid layout and fit.
	Arrange,
	Open(ObjectId),
}

/// What a drag on the canvas is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
	/// Panning the background.
	Pan,
	/// Dragging the table at this index.
	Table(usize),
}

/// A drag in progress.
#[derive(Clone, Copy, Debug)]
struct Drag {
	kind:    DragKind,
	start_x: f32,
	start_y: f32,
	/// The pan offset when the drag started.
	pan_x:   f32,
	pan_y:   f32,
	/// The zoom factor when the drag started.
	zoom:    f32,
	/// The table's position when the drag started.
	table_x: f32,
	table_y: f32,
	/// Whether the pointer has moved past the threshold.
	moved:   bool,
}

/// One column row's render props.
#[derive(Clone, Debug, PartialEq)]
struct ColumnProps {
	name:    String,
	ty:      String,
	primary: bool,
	foreign: bool,
}

/// One table card's render props.
#[derive(Clone, Debug, PartialEq)]
struct TableProps {
	id:      ObjectId,
	name:    String,
	x:       f32,
	y:       f32,
	height:  f32,
	columns: Vec<ColumnProps>,
}

/// The diagram pane's render props.
#[derive(Clone, Debug, Default, PartialEq)]
struct DiagramProps {
	tables: Vec<TableProps>,
	edges:  String,
	empty:  bool,
}

/// The retained diagram pane.
struct DiagramPane;

/// The pane's mutable state.
struct DiagramPaneState {
	props:  DiagramProps,
	canvas: NodeId,
	world:  NodeId,
}

impl RetainedComponent for DiagramPane {
	type Action = DiagramAct;
	type Props<'a> = DiagramProps;
	type State = DiagramPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: Self::Props<'_>) -> (NodeId, Self::State) {
		let root = doc.create(Tag::Section);
		doc.add_class(root, "sq-area");
		doc.add_class(root, "sq-diagram");
		doc.set_attr(root, "aria-label", tr!("sqlite.diagram.title"));
		doc.append(parent, root);
		(root, DiagramPaneState { props, canvas: NodeId::default(), world: NodeId::default() })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut Self::State, props: Self::Props<'_>) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut Self::State) {
		let p = state.props.clone();
		let mut canvas = NodeId::default();
		let mut world = NodeId::default();

		ui!(patch doc, root =>
			<section class="sq-area sq-diagram" aria-label={tr!("sqlite.diagram.title")}>
				<div class="sq-dg-bar sq-hbs" role="toolbar" aria-label={tr!("sqlite.diagram.title")}>
					<button class="icon-btn sq-hb" title={tr!("sqlite.diagram.fit")}
						aria-label={tr!("sqlite.diagram.fit")}
						on:click={DiagramAct::Fit}>
						<i:fit/>
					</button>
					<button class="icon-btn sq-hb" title={tr!("sqlite.diagram.zoom_out")}
						aria-label={tr!("sqlite.diagram.zoom_out")}
						on:click={DiagramAct::ZoomOut}>
						<i:zoom-out/>
					</button>
					<button class="icon-btn sq-hb" title={tr!("sqlite.diagram.zoom_in")}
						aria-label={tr!("sqlite.diagram.zoom_in")}
						on:click={DiagramAct::ZoomIn}>
						<i:zoom-in/>
					</button>
					<span class="sq-div"/>
					<button class="icon-btn sq-hb" title={tr!("sqlite.diagram.arrange")}
						aria-label={tr!("sqlite.diagram.arrange")}
						on:click={DiagramAct::Arrange}>
						<i:grid/>
					</button>
				</div>
				<div ref={&mut canvas} class="sq-dg-canvas" tabindex="0" role="application"
					aria-label={tr!("sqlite.diagram.title")}>
					<div ref={&mut world} class="sq-dg-world">
						<svg class="sq-dg-edges" aria-hidden="true">
							<path class="sq-dg-edge" d={p.edges.as_str()}/>
						</svg>
						for table in p.tables, key = table.id.clone() {
							<div class="sq-dg-table"
								style:--tx={table.x}
								style:--ty={table.y}
								style:--tw={TABLE_WIDTH}
								style:--hh={HEADER_HEIGHT}
								style:--rh={ROW_HEIGHT}
								style:--th={table.height}>
								<button class="sq-dg-t-head" on:click={move |doc, ev| {
									// Pointer activation is handled when the canvas drag ends.
									if ev.clicks == 0 {
										doc.emit(ev.current, DiagramAct::Open(table.id.clone()));
									}
								}}>
									<i:table/>
									<span class="sq-dg-t-name">{table.name.clone()}</span>
								</button>
								<div class="sq-dg-t-body">
									for col in &table.columns, key = col.name.clone() {
										<div class="sq-dg-t-row">
											<span class="sq-dg-t-marks">
												if col.primary {
													<i:key class="sq-dg-pk"/>
												}
												if col.foreign {
													<i:link class="sq-dg-fk"/>
												}
											</span>
											<span class="sq-dg-t-col">{col.name.clone()}</span>
											<span class="sq-dg-t-ty">{col.ty.clone()}</span>
										</div>
									}
								</div>
							</div>
						}
					</div>
				</div>
				if p.empty {
					<div class="sq-dg-empty">
						<i:database class="sq-dg-empty-icon"/>
						<div class="sq-dg-empty-t">{tr!("sqlite.diagram.empty")}</div>
					</div>
				}
		</section>
		);

		state.canvas = canvas;
		state.world = world;
	}
}

/// The diagram view: the pane plus the camera and drag state that survives
/// syncs.
pub(super) struct DiagramView {
	/// The pane's root node.
	pub(super) root: NodeId,
	/// The block this view belongs to.
	id:              u64,
	/// The canvas node, for measuring the viewport and wiring events.
	canvas:          NodeId,
	/// The world node, for setting the transform.
	world:           NodeId,
	/// The pan offset in viewport px.
	pan_x:           f32,
	pan_y:           f32,
	/// The zoom factor.
	zoom:            f32,
	/// The table positions in world coordinates.
	positions:       Vec<(f32, f32)>,
	/// Each table's height in world coordinates.
	heights:         Vec<f32>,
	/// Each table's object id, for opening on click.
	object_ids:      Vec<ObjectId>,
	/// Whether the positions came from the user dragging (vs the grid).
	custom:          bool,
	/// The drag in progress.
	drag:            Option<Drag>,
	/// The schema sequence this view was last synced with.
	schema_seq:      Option<u64>,
	/// The graph built from that schema.
	diagram:         Option<Diagram>,
	/// Whether the camera has been fitted at least once.
	fitted:          bool,
	/// The last props patched into the component.
	props:           DiagramProps,
}

/// Mounts block `id`'s diagram into `parent`.
pub(super) fn mount(ui: &mut Document, parent: NodeId, id: u64) -> DiagramView {
	let props = DiagramProps::default();
	let root = ui.mount_component::<DiagramPane>(parent, props);
	let state = ui.component_state::<DiagramPane>(root);
	let (canvas, world) = state.map_or_else(Default::default, |s| (s.canvas, s.world));

	ui.on_action(root, move |doc, act: &DiagramAct| {
		let act = act.clone();
		crate::view::defer(doc, move |app| handle_action(app, id, &act));
		true
	});

	if canvas != NodeId::default() {
		wire_canvas(ui, canvas, id);
	}

	DiagramView {
		root,
		id,
		canvas,
		world,
		pan_x: 0.0,
		pan_y: 0.0,
		zoom: 1.0,
		positions: Vec::new(),
		heights: Vec::new(),
		object_ids: Vec::new(),
		custom: false,
		drag: None,
		schema_seq: None,
		diagram: None,
		fitted: false,
		props: DiagramProps::default(),
	}
}

/// Wires the canvas pointer, wheel and key events.
fn wire_canvas(ui: &mut Document, canvas: NodeId, id: u64) {
	ui.on(canvas, EventKind::PointerDown, move |doc, ev| {
		if ev.button != PointerButton::Primary || !ev.pointer.primary {
			return;
		}
		let (x, y) = (ev.x, ev.y);
		doc.focus(canvas);
		doc.set_pointer_capture(canvas);
		ev.prevent();
		crate::view::defer(doc, move |app| canvas_down(app, id, x, y));
	});
	ui.on(canvas, EventKind::PointerMove, move |doc, ev| {
		if !ev.pointer.primary {
			return;
		}
		let (x, y) = (ev.x, ev.y);
		crate::view::defer(doc, move |app| canvas_move(app, id, x, y));
	});
	ui.on(canvas, EventKind::PointerUp, move |doc, ev| {
		if ev.pointer.primary {
			crate::view::defer(doc, move |app| canvas_up(app, id));
		}
	});
	ui.on(canvas, EventKind::PointerCancel, move |doc, _| {
		crate::view::defer(doc, move |app| canvas_cancel(app, id));
	});
	ui.on(canvas, EventKind::Wheel, move |doc, ev| {
		let (x, y, delta) = (ev.x, ev.y, ev.delta);
		ev.prevent();
		crate::view::defer(doc, move |app| canvas_wheel(app, id, x, y, delta));
	});
	ui.on(canvas, EventKind::Magnify, move |doc, ev| {
		let (x, y, scale) = (ev.x, ev.y, ev.scale);
		ev.prevent();
		crate::view::defer(doc, move |app| {
			canvas_cancel(app, id);
			zoom_at_pointer(app, id, x, y, scale);
		});
	});
	ui.on(canvas, EventKind::KeyDown, move |doc, ev| {
		if ev.mods.primary || ev.mods.secondary || ev.mods.alt {
			return;
		}
		let Some(key) = ev.key else { return };
		let code = match key {
			Key::Char('+' | '=') => 0u8,
			Key::Char('-') => 1,
			Key::Char('0') => 2,
			Key::Left => 3,
			Key::Right => 4,
			Key::Up => 5,
			Key::Down => 6,
			_ => return,
		};
		ev.prevent();
		crate::view::defer(doc, move |app| canvas_key(app, id, code));
	});
}

/// Brings the diagram up to date with the view's schema.
pub(super) fn sync(ui: &mut Document, view: &mut DiagramView, schema: &Schema, schema_seq: u64) {
	if view.schema_seq == Some(schema_seq) {
		return;
	}
	view.schema_seq = Some(schema_seq);

	let diagram = Diagram::from_schema(schema);
	let empty = diagram.tables.is_empty();

	let layout = diagram.layout();
	if !view.custom
		|| !view
			.object_ids
			.iter()
			.eq(diagram.tables.iter().map(|t| &t.id))
	{
		view.positions = layout;
		view.custom = false;
	}

	view.heights = diagram
		.tables
		.iter()
		.map(|table| HEADER_HEIGHT + table.columns.len() as f32 * ROW_HEIGHT)
		.collect();
	view.object_ids = diagram.tables.iter().map(|t| t.id.clone()).collect();

	let tables: Vec<TableProps> = diagram
		.tables
		.iter()
		.enumerate()
		.map(|(i, table)| {
			let (x, y) = view.positions.get(i).copied().unwrap_or((0.0, 0.0));
			TableProps {
				id: table.id.clone(),
				name: if table.id.schema == "main" {
					table.id.name.clone()
				} else {
					table.id.to_string()
				},
				x,
				y,
				height: view.heights.get(i).copied().unwrap_or(HEADER_HEIGHT),
				columns: table
					.columns
					.iter()
					.map(|c| ColumnProps {
						name:    c.name.clone(),
						ty:      c.ty.clone(),
						primary: c.primary,
						foreign: c.foreign,
					})
					.collect(),
			}
		})
		.collect();

	let edges = build_edges(&diagram, &view.positions);
	view.diagram = Some(diagram);

	view.props = DiagramProps { tables, edges, empty };
	ui.patch_component::<DiagramPane>(view.root, view.props.clone());

	if let Some(state) = ui.component_state::<DiagramPane>(view.root) {
		view.canvas = state.canvas;
		view.world = state.world;
	}

	apply_camera(ui, view);

	if !view.fitted && !empty && view.canvas != NodeId::default() {
		view.fitted = true;
		let canvas = view.canvas;
		let id = view.id;
		ui.after_layout(canvas, move |doc| {
			crate::view::defer(doc, move |app| fit(app, id));
		});
	}
}

/// Builds the SVG path for every foreign-key link.
fn build_edges(diagram: &Diagram, positions: &[(f32, f32)]) -> String {
	use std::fmt::Write as _;

	let mut edges = String::new();
	for link in &diagram.links {
		let Some(&(fx, fy)) = positions.get(link.from) else {
			continue;
		};
		let Some(&(tx, ty)) = positions.get(link.to) else {
			continue;
		};

		let from_y = fy + HEADER_HEIGHT + link.from_column as f32 * ROW_HEIGHT + ROW_HEIGHT / 2.0;
		let to_y = match link.to_column {
			Some(col) => ty + HEADER_HEIGHT + col as f32 * ROW_HEIGHT + ROW_HEIGHT / 2.0,
			None => ty + HEADER_HEIGHT / 2.0,
		};
		let (from_x, to_x, direction) = if link.from == link.to {
			(fx + TABLE_WIDTH, tx + TABLE_WIDTH, 1.0)
		} else if tx >= fx {
			(fx + TABLE_WIDTH, tx, 1.0)
		} else {
			(fx, tx + TABLE_WIDTH, -1.0)
		};
		let dx = (to_x - from_x).abs().max(48.0) * 0.5 * direction;
		let target_control = if link.from == link.to {
			to_x + dx
		} else {
			to_x - dx
		};
		let _ = write!(
			edges,
			"M {} {} C {} {}, {} {}, {} {} ",
			from_x,
			from_y,
			from_x + dx,
			from_y,
			target_control,
			to_y,
			to_x,
			to_y,
		);
	}
	edges
}

/// Applies the camera transform to the world node.
fn apply_camera(ui: &mut Document, view: &DiagramView) {
	if view.world == NodeId::default() {
		return;
	}
	ui.set_style(
		view.world,
		format!(
			"transform:translate({}px,{}px) scale({});transform-origin:0 0;",
			view.pan_x, view.pan_y, view.zoom
		),
	);
}

/// Canvas-local coordinates of a viewport point, if the canvas is mounted.
/// Takes the canvas node rather than the view so callers can hold a mutable
/// borrow of the view across the call.
fn canvas_local(ui: &mut Document, canvas: NodeId, x: f32, y: f32) -> Option<Vec2> {
	if canvas == NodeId::default() {
		return None;
	}
	let rect = ui.rect(canvas).raw();
	let z = ui.zoom_of(canvas);
	Some((Vec2::new(x, y) - rect.origin()).map(|v| z.local(v)))
}

/// Re-patches the component with the current positions.
fn repatch(app: &mut Tern, id: u64) {
	// Clone what we need before taking the mutable borrow.
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let Some(diagram) = &sqlite.diagram.diagram else {
		return;
	};
	let root = sqlite.diagram.root;
	let mut props = sqlite.diagram.props.clone();
	let positions = sqlite.diagram.positions.clone();

	for (i, table) in props.tables.iter_mut().enumerate() {
		if let Some(&(x, y)) = positions.get(i) {
			table.x = x;
			table.y = y;
		}
	}
	props.edges = build_edges(diagram, &positions);

	app.ui.patch_component::<DiagramPane>(root, props.clone());

	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let view = &mut sqlite.diagram;
	view.props = props;
	if let Some(state) = app.ui.component_state::<DiagramPane>(root) {
		view.canvas = state.canvas;
		view.world = state.world;
	}
	apply_camera(&mut app.ui, view);
}

/// Handles a toolbar action.
fn handle_action(app: &mut Tern, id: u64, act: &DiagramAct) {
	match act {
		DiagramAct::Fit => fit(app, id),
		DiagramAct::ZoomIn => zoom_step(app, id, 1.25),
		DiagramAct::ZoomOut => zoom_step(app, id, 0.8),
		DiagramAct::Open(table) => super::open_diagram_table(app, id, table),
		DiagramAct::Arrange => arrange(app, id),
	}
}

/// Fits the whole graph in the viewport.
fn fit(app: &mut Tern, id: u64) {
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let canvas = sqlite.diagram.canvas;
	if canvas == NodeId::default() || sqlite.diagram.positions.is_empty() {
		return;
	}
	let rect = app.ui.rect(canvas).raw();
	let z = app.ui.zoom_of(canvas);
	let (vw, vh) = (z.local(rect.w), z.local(rect.h));
	if vw <= 0.0 || vh <= 0.0 {
		return;
	}
	let positions = sqlite.diagram.positions.clone();
	let heights = sqlite.diagram.heights.clone();

	let mut min_x = f32::MAX;
	let mut min_y = f32::MAX;
	let mut max_x = f32::MIN;
	let mut max_y = f32::MIN;
	for (i, &(x, y)) in positions.iter().enumerate() {
		let h = heights.get(i).copied().unwrap_or(HEADER_HEIGHT);
		min_x = min_x.min(x);
		min_y = min_y.min(y);
		max_x = max_x.max(x + TABLE_WIDTH);
		max_y = max_y.max(y + h);
	}
	let content_w = (max_x - min_x).max(1.0);
	let content_h = (max_y - min_y).max(1.0);

	let margin = FIT_MARGIN.min(vw.min(vh) / 8.0);
	let zoom = ((vw - margin * 2.0) / content_w)
		.min((vh - margin * 2.0) / content_h)
		.clamp(MIN_ZOOM, 1.25);
	let pan_x = (vw - content_w * zoom) / 2.0 - min_x * zoom;
	let pan_y = (vh - content_h * zoom) / 2.0 - min_y * zoom;

	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let view = &mut sqlite.diagram;
	view.zoom = zoom;
	view.pan_x = pan_x;
	view.pan_y = pan_y;
	apply_camera(&mut app.ui, view);
}

/// Zooms by `factor` about the viewport centre.
fn zoom_step(app: &mut Tern, id: u64, factor: f32) {
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let canvas = sqlite.diagram.canvas;
	if canvas == NodeId::default() {
		return;
	}
	let rect = app.ui.rect(canvas).raw();
	let z = app.ui.zoom_of(canvas);
	zoom_at(app, id, z.local(rect.w / 2.0), z.local(rect.h / 2.0), factor);
}

/// Zooms by `factor` about the canvas-local point (`x`, `y`).
fn zoom_at(app: &mut Tern, id: u64, x: f32, y: f32, factor: f32) {
	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let view = &mut sqlite.diagram;
	let old_zoom = view.zoom;
	let new_zoom = (old_zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
	if (new_zoom - old_zoom).abs() < f32::EPSILON {
		return;
	}
	let world_x = (x - view.pan_x) / old_zoom;
	let world_y = (y - view.pan_y) / old_zoom;
	view.zoom = new_zoom;
	view.pan_x = x - world_x * new_zoom;
	view.pan_y = y - world_y * new_zoom;
	apply_camera(&mut app.ui, view);
}

/// Returns every table to the grid layout and fits.
fn arrange(app: &mut Tern, id: u64) {
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let Some(diagram) = &sqlite.diagram.diagram else {
		return;
	};
	let layout = diagram.layout();
	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	sqlite.diagram.positions = layout;
	sqlite.diagram.custom = false;
	repatch(app, id);
	fit(app, id);
}

// --- Pointer and key handlers (wired directly, they carry coordinates) ---

fn canvas_down(app: &mut Tern, id: u64, x: f32, y: f32) {
	// Read camera and positions immutably, compute the local point.
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let canvas = sqlite.diagram.canvas;
	let Some(local) = canvas_local(&mut app.ui, canvas, x, y) else {
		return;
	};
	let view = &sqlite.diagram;
	let world = Vec2::new((local.x - view.pan_x) / view.zoom, (local.y - view.pan_y) / view.zoom);

	// Hit-test against the table cards.
	let mut hit = None;
	for (i, &(tx, ty)) in view.positions.iter().enumerate() {
		let h = view.heights.get(i).copied().unwrap_or(HEADER_HEIGHT);
		if world.x >= tx && world.x <= tx + TABLE_WIDTH && world.y >= ty && world.y <= ty + h {
			hit = Some(i);
			break;
		}
	}
	let (pan_x, pan_y, zoom) = (view.pan_x, view.pan_y, view.zoom);
	let positions = view.positions.clone();

	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let view = &mut sqlite.diagram;
	let (kind, table_x, table_y) = match hit {
		Some(index) => {
			let (tx, ty) = positions.get(index).copied().unwrap_or((0.0, 0.0));
			(DragKind::Table(index), tx, ty)
		},
		None => (DragKind::Pan, 0.0, 0.0),
	};
	view.drag = Some(Drag {
		kind,
		start_x: local.x,
		start_y: local.y,
		pan_x,
		pan_y,
		zoom,
		table_x,
		table_y,
		moved: false,
	});
}

fn canvas_move(app: &mut Tern, id: u64, x: f32, y: f32) {
	// Read canvas and drag immutably, compute the local point.
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let canvas = sqlite.diagram.canvas;
	let Some(local) = canvas_local(&mut app.ui, canvas, x, y) else {
		return;
	};
	let Some(drag) = sqlite.diagram.drag else {
		return;
	};

	let dx = local.x - drag.start_x;
	let dy = local.y - drag.start_y;
	if !drag.moved && dx.abs() + dy.abs() < DRAG_THRESHOLD {
		return;
	}

	match drag.kind {
		DragKind::Pan => {
			let (pan_x, pan_y) = (drag.pan_x + dx, drag.pan_y + dy);
			let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
				return;
			};
			let view = &mut sqlite.diagram;
			view.pan_x = pan_x;
			view.pan_y = pan_y;
			if let Some(d) = view.drag.as_mut() {
				d.moved = true;
			}
			apply_camera(&mut app.ui, view);
		},
		DragKind::Table(index) => {
			let nx = drag.table_x + dx / drag.zoom;
			let ny = drag.table_y + dy / drag.zoom;
			let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
				return;
			};
			let view = &mut sqlite.diagram;
			if let Some(pos) = view.positions.get_mut(index) {
				*pos = (nx, ny);
			}
			view.custom = true;
			if let Some(d) = view.drag.as_mut() {
				d.moved = true;
			}
			repatch(app, id);
		},
	}
}

fn canvas_up(app: &mut Tern, id: u64) {
	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let view = &mut sqlite.diagram;
	let Some(drag) = view.drag.take() else { return };

	// A press on a table that never became a drag opens the table.
	if let DragKind::Table(index) = drag.kind
		&& !drag.moved
		&& let Some(object_id) = view.object_ids.get(index).cloned()
	{
		super::open_diagram_table(app, id, &object_id);
	}
}

fn canvas_cancel(app: &mut Tern, id: u64) {
	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	sqlite.diagram.drag = None;
}

fn canvas_wheel(app: &mut Tern, id: u64, x: f32, y: f32, delta: Vec2) {
	let d = if delta.y == 0.0 { delta.x } else { delta.y };
	let factor = (f64::from(d) * -0.002).exp().clamp(0.5, 2.0) as f32;
	zoom_at_pointer(app, id, x, y, factor);
}

fn zoom_at_pointer(app: &mut Tern, id: u64, x: f32, y: f32, factor: f32) {
	let Some(sqlite) = app.stage.registered::<SqliteView>(id) else {
		return;
	};
	let canvas = sqlite.diagram.canvas;
	let Some(local) = canvas_local(&mut app.ui, canvas, x, y) else {
		return;
	};
	zoom_at(app, id, local.x, local.y, factor);
}

fn canvas_key(app: &mut Tern, id: u64, code: u8) {
	match code {
		0 => zoom_step(app, id, 1.25),
		1 => zoom_step(app, id, 0.8),
		2 => fit(app, id),
		3 => pan_by(app, id, PAN_STEP, 0.0),
		4 => pan_by(app, id, -PAN_STEP, 0.0),
		5 => pan_by(app, id, 0.0, PAN_STEP),
		6 => pan_by(app, id, 0.0, -PAN_STEP),
		_ => {},
	}
}

fn pan_by(app: &mut Tern, id: u64, dx: f32, dy: f32) {
	let Some(sqlite) = app.stage.registered_mut::<SqliteView>(id) else {
		return;
	};
	let view = &mut sqlite.diagram;
	view.pan_x += dx;
	view.pan_y += dy;
	apply_camera(&mut app.ui, view);
}
