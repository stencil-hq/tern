//! A pane replayed from what its program wrote.
//!
//! A terminal the host writes a recording to, the [`Grid`] drawing it and the
//! [`View`]s of its TSP surfaces mounted into the grid's hosts: a compact port
//! of Tern's per-frame pane glue (`app/tern/src/view/surface.rs`:
//! `Views::sync`, `plan`/`finish`, `tick`) without what only a live program or
//! input need (acks, events, thumbnails, the IME, menus).
//!
//! The host owns the terminal, writes to it and says when it shows another
//! screen ([`Pane::replaced`]). A frame runs as Tern's does: the writes
//! ([`Pane::sync`]: the views diffed with their documents, then the grid
//! drawn), app logic ([`Pane::tick`]), then once the frame is laid out the
//! fits ([`Pane::fit`]: the grid measures its cell, draws again while the
//! views' fits move what it lays out).
//!
//! The recorded grid is never refitted: the pane is as large as its columns
//! and rows take ([`Pane::natural`]), and a host with less room scales it.
//!
//! Its program is gone, but its viewer is not: what they copy from a surface
//! goes to the clipboard, and a link they open there is an action of the grid
//! as an OSC 8 one in the cells is ([`TermAction::OpenHyperlink`]), for the
//! host to follow or not. Only what they click does either
//! ([`View::play_back`]). What a surface would tell its program is dropped.

use std::{cell::RefCell, rc::Rc};

use stencil_math::{Size, Vec2};
use stencil_term::{
	CellSize, RevealAt, Screen, SurfaceId, SurfaceMode, Terminal, surface::EpochId,
};
use stencil_termview::{Align, Cover, Grid, GridHandle, Options, Target, TermAction};
use stencil_ui::{Document, ItemsRevision, NodeId, Tag, css::Length, text::LineHeight};

use crate::{
	Chat, ChatWidth, Env, Hosts, Intro, Output, Place, Tags, View,
	view::{Caption, TAB_WIDTH},
};

/// Tern's default terminal and interface font size (px).
const FONT: u16 = 13;
/// Tern's default padding around the cells (px).
const PADDING: f32 = 10.0;
/// The cell (em) assumed until the grid measured its own: Ioskeley Mono
/// Term's advance and row.
const CELL: Size = Size::new(0.6, 17.0 / 13.0);
/// Most grid draws and view fits one frame's fit spends settling
/// (Tern's `DRAW_ROUNDS`).
const DRAW_ROUNDS: usize = 3;

/// How a replayed pane reads: the settings of its host that a live pane
/// follows, Tern's own defaults by default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
	/// Dark theme, for the surfaces (the grid follows the document's).
	pub dark:            bool,
	/// Reduce Motion ([`Env::reduce_motion`]).
	pub reduce_motion:   bool,
	/// The terminal's font size (px).
	pub font:            u16,
	/// The interface's font size (px, [`Env::ui_font`]).
	pub ui_font:         f32,
	/// How the grid draws.
	pub options:         Options,
	/// How chats read ([`Env::chat`]).
	pub chat:            Chat,
	/// How wide their column runs ([`Env::chat_width`]).
	pub chat_width:      ChatWidth,
	/// Headings scale with their level ([`Env::sized_headings`]).
	pub sized_headings:  bool,
	/// Markdown takes the theme's colors ([`Env::theme_markdown`]).
	pub theme_markdown:  bool,
	/// Diffs go side by side when wide ([`Env::split_diffs`]).
	pub split_diffs:     bool,
	/// Columns per tab stop ([`Env::tab_width`]).
	pub tab_width:       u8,
	/// Runs of work fold under one head ([`Env::fold_work`]).
	pub fold_work:       bool,
	/// Finished ones to their head alone ([`Env::fold_finished`]).
	pub fold_finished:   bool,
	/// Thoughts never fold ([`Env::expand_thoughts`]).
	pub expand_thoughts: bool,
	/// Lines a folded thought shows ([`Env::thought_lines`]).
	pub thought_lines:   u8,
	/// Code wraps ([`Env::wrap_code`]).
	pub wrap_code:       bool,
	/// Command blocks show their native view ([`Env::native_output`]).
	pub native_output:   bool,
	/// The pane stands in a window among live ones: its surfaces raise no
	/// toasts, load no pages and take no keyboard there
	/// ([`View::mount_copy`]), and their timers go by the terminal's clock
	/// ([`View::follow_clock`]), which its host keeps at the moment shown.
	pub embedded:        bool,
}

impl Default for Look {
	fn default() -> Self {
		Self {
			dark:            false,
			reduce_motion:   false,
			font:            FONT,
			ui_font:         f32::from(FONT),
			options:         Options {
				padding: Vec2::splat(PADDING),
				line_height: LineHeight::Normal,
				bold_is_bright: true,
				..Options::default()
			},
			chat:            Chat::default(),
			chat_width:      ChatWidth::default(),
			sized_headings:  false,
			theme_markdown:  false,
			split_diffs:     false,
			tab_width:       TAB_WIDTH,
			fold_work:       false,
			fold_finished:   false,
			expand_thoughts: false,
			thought_lines:   1,
			wrap_code:       true,
			native_output:   true,
			embedded:        false,
		}
	}
}

impl Look {
	/// The size (CSS px) `cols`×`rows` cells and the padding around them take:
	/// of `cell`, or of the default face's until a grid measured one.
	#[must_use]
	pub fn natural(&self, (cols, rows): (u16, u16), cell: Option<Size>) -> Size {
		let cell = cell.unwrap_or_else(|| CELL * f32::from(self.font));
		let padding = self.options.padding;
		Size::new(
			f32::from(cols).mul_add(cell.w, 2.0 * padding.x),
			f32::from(rows).mul_add(cell.h, 2.0 * padding.y),
		)
	}
}

/// A replayed pane: its terminal, the grid drawing it and its surfaces'
/// views.
pub struct Pane {
	/// The terminal the recording is written to.
	term:     Rc<RefCell<Terminal>>,
	/// The pane's element (`.sf-replay`), which the grid fills.
	el:       NodeId,
	/// The grid.
	grid:     GridHandle,
	/// The surfaces' views.
	views:    Views,
	/// How it reads.
	look:     Look,
	/// The element's size as last set (CSS px).
	sized:    Option<Size>,
	/// The cell and device scale the grid last measured at: a new
	/// measure drops the rows it painted.
	measured: Option<(Size, f32)>,
}

impl Pane {
	/// Mounts a pane showing `term` into `parent`, at its natural size.
	pub fn mount(
		doc: &mut Document,
		parent: NodeId,
		term: Rc<RefCell<Terminal>>,
		look: Look,
	) -> Self {
		let el = doc.create(Tag::Div);
		doc.add_class(el, "sf-replay");
		doc.append(parent, el);
		let source = Rc::clone(&term);
		let grid = GridHandle::mount(doc, el, source);
		let mut pane =
			Self { term, el, grid, views: Views::default(), look, sized: None, measured: None };
		pane.dress(doc);
		pane.size(doc);
		pane
	}

	/// The pane's element, for a host that places or scales it.
	pub const fn root(&self) -> NodeId {
		self.el
	}

	/// The grid drawing its cells.
	pub const fn grid(&self) -> GridHandle {
		self.grid
	}

	/// How it reads.
	pub const fn look(&self) -> &Look {
		&self.look
	}

	/// Reads as `look` says from the next frame on; whether that changes it.
	pub fn set_look(&mut self, doc: &mut Document, look: Look) -> bool {
		if self.look == look {
			return false;
		}
		self.look = look;
		self.dress(doc);
		true
	}

	/// Has the grid draw as [`Look`] says.
	fn dress(&self, doc: &mut Document) {
		let Look { options, font, .. } = self.look;
		self.grid.with_grid(doc, |grid, doc| {
			grid.set_options(doc, options);
			grid.set_font(doc, font);
		});
	}

	/// The terminal shows another screen: a keyframe, or a blank one. The
	/// views and what the grid drew start over (nothing of the last screen's
	/// scroll position or surface blocks carries over); the grid keeps its
	/// element and measured cell, so the next frame draws at once.
	pub fn replaced(&mut self, doc: &mut Document) {
		self.unmount_views(doc);
		self.views = Views::default();
		self.grid.with_grid(doc, Grid::reset);
	}

	/// Takes the pane out of the document, and its programs' stylesheets.
	pub fn unmount(mut self, doc: &mut Document) {
		self.unmount_views(doc);
		doc.remove(self.el);
	}

	/// Drops the surfaces' views and their blocks in the grid.
	fn unmount_views(&mut self, doc: &mut Document) {
		for m in self.views.mounted.drain(..) {
			drop(m.view.unmount(doc));
			if !m.cover {
				self
					.grid
					.with_grid(doc, |grid, doc| grid.drop_block(doc, m.key));
			}
		}
	}

	/// The columns and rows shown.
	pub fn cols_rows(&self) -> (u16, u16) {
		let term = self.term.borrow();
		let screen = term.screen();
		(screen.cols(), screen.rows())
	}

	/// Copies the grid's current selection, returning whether it copied.
	pub fn copy(&self, doc: &mut Document) -> bool {
		self
			.grid
			.with(doc, |grid, doc, term| grid.copy(doc, term.as_deref()))
			.unwrap_or(false)
	}

	/// Selects all the grid holds, its scrollback with it, returning whether
	/// that is anything.
	pub fn select_all(&self, doc: &mut Document) -> bool {
		self
			.grid
			.with(doc, |grid, doc, term| term.is_some_and(|term| grid.select_all(doc, term)))
			.unwrap_or(false)
	}

	/// The measured cell (CSS px), once the grid measured it.
	pub fn cell(&self, doc: &Document) -> Option<Size> {
		self
			.grid
			.get(doc)
			.and_then(Grid::cell)
			.map(stencil_termview::Cell::size)
	}

	/// The size (CSS px) its cells and the padding around them take.
	pub fn natural(&self, doc: &Document) -> Size {
		self.look.natural(self.cols_rows(), self.cell(doc))
	}

	/// Sizes the pane's element to its natural size: the grid fits the
	/// screen's cells exactly, never the other way round.
	fn size(&mut self, doc: &mut Document) {
		let size = self.natural(doc);
		size_el(doc, self.el, &mut self.sized, size);
	}

	/// The frame's writes: the views diffed with their documents, then the
	/// grid drawn (Tern's `surface::sync`).
	pub fn sync(&mut self, doc: &mut Document) {
		self.size(doc);
		self.grid.with(doc, |grid, doc, term| {
			let Some(term) = term else {
				return;
			};
			self.views.sync(doc, grid, term, &self.look);
			grid.draw(doc, term);
		});
	}

	/// Rebuilds localized surface content, keeping the recording and grid in
	/// place.
	pub fn locale_changed(&mut self, doc: &mut Document) {
		for m in self.views.mounted.drain(..) {
			drop(m.view.unmount(doc));
		}
		self.views.docked = None;
		self.sync(doc);
	}

	/// App logic: the grid's motion and the views' timers (Tern's
	/// `stage::tick` for a pane); true while frames are needed.
	pub fn tick(&mut self, doc: &mut Document) -> bool {
		self
			.grid
			.with(doc, |grid, doc, mut term| {
				let mut frames = grid.tick(doc, term.as_deref_mut(), false);
				if let Some(term) = term {
					self.views.sync(doc, grid, term, &self.look);
				}
				frames |= self.views.tick(doc);
				frames
			})
			.unwrap_or(false)
	}

	/// Whether the next frame drawn needs the app: the views still step.
	pub fn frame_pending(&self, doc: &Document) -> bool {
		self.views.stepping
			|| self
				.views
				.mounted
				.iter()
				.any(|m| m.view.window_pending(doc))
	}

	/// The fits once the frame is laid out (Tern's `surface::plan` and
	/// `finish`): the grid measures its cell (the screen keeps its size,
	/// taking only the cell's pixels), draws again when that or its blocks
	/// moved, and the views fit to the part of their blocks it shows,
	/// drawing again while their fits move what it lays out.
	pub fn fit(&mut self, doc: &mut Document) {
		let opened = self.grid.with(doc, |grid, doc, term| {
			let Some(term) = term else {
				return Vec::new();
			};
			let fit = grid.fit(doc, term);
			// The grid drops its painted rows when it measures the cell anew (a
			// zoom to a new device scale, a keyframe of another size): draw them
			// again even when the screen's size held.
			let measured = grid.cell().map(|cell| (cell.size(), doc.scale));
			let remeasured = measured != self.measured;
			self.measured = measured;
			if let Some(cell) = grid.cell() {
				let Size { w, h } = cell.size();
				let scale = doc.scale;
				let px = |v: f32| (v * scale).round() as u32;
				let screen = term.screen();
				let (cols, rows) = (screen.cols(), screen.rows());
				term.resize_pixels(cols, rows, CellSize::new(px(w), px(h)));
			}
			let screen = term.screen();
			let cell = grid.cell().map(stencil_termview::Cell::size);
			let size = self.look.natural((screen.cols(), screen.rows()), cell);
			size_el(doc, self.el, &mut self.sized, size);
			if remeasured || !grid.laid_out(doc) || fit.draw {
				grid.draw(doc, term);
			}
			let mut draw = self.views.fit(doc, grid, term, &self.look, false);
			let mut rounds = 0;
			loop {
				if grid.laid_out(doc) && !draw {
					break;
				}
				// Still settling: the next frame goes on from here.
				if rounds == DRAW_ROUNDS {
					let now = doc.now;
					doc.wake_at(now);
					break;
				}
				rounds += 1;
				grid.draw(doc, term);
				draw = self.views.fit(doc, grid, term, &self.look, true);
			}
			self.views.after_draw(doc, grid, term)
		});
		for link in opened.unwrap_or_default() {
			doc.emit(self.grid.root(), link);
		}
	}
}

/// Writes the pane's size onto its element when it changes: half a pixel
/// more keeps rounding from losing a column or row to the grid's fit.
fn size_el(doc: &mut Document, el: NodeId, sized: &mut Option<Size>, n: Size) {
	let size = Size::new(n.w + 0.5, n.h + 0.5);
	if *sized == Some(size) {
		return;
	}
	*sized = Some(size);
	doc.style(el)
		.var("--sf-replay-w", Length::Px(size.w))
		.var("--sf-replay-h", Length::Px(size.h));
}

/// What a view of the pane's surfaces syncs and fits with: the pane shown and
/// focused in a focused window, nothing in it reaching outside.
fn env<'a>(
	surfaces: &'a stencil_term::Surfaces,
	look: &Look,
	(cell, advance): (Size, f32),
	now: f64,
) -> Env<'a> {
	Env {
		surfaces,
		dark: look.dark,
		reduce_motion: look.reduce_motion,
		font: f32::from(look.font),
		ui_font: look.ui_font,
		cell,
		advance,
		now,
		visible: true,
		sized_headings: look.sized_headings,
		theme_markdown: look.theme_markdown,
		split_diffs: look.split_diffs,
		tab_width: look.tab_width,
		fold_work: look.fold_work,
		fold_finished: look.fold_finished,
		expand_thoughts: look.expand_thoughts,
		thought_lines: look.thought_lines,
		wrap_code: look.wrap_code,
		chat: look.chat,
		focused: true,
		fold_unfocused: true,
		window_focused: true,
		phone: false,
		compact: false,
		caption: Caption::default(),
		place: Place::default(),
		dir: "",
		tags: Tags::default(),
		chat_width: look.chat_width,
		intro: Intro::default(),
		settings_window: false,
		native_editing: true,
		markdown_composer: false,
		plain_links: false,
		run_code: false,
		native_output: look.native_output,
		images: None,
		images_version: 0,
		attach: false,
		draft_editor: false,
		web: None,
	}
}

/// The grid's cell and advance (CSS px), or the screen's cell before the
/// grid measured one.
fn cell(grid: &Grid, screen: &Screen) -> (Size, f32) {
	let px = |v: u32| v as f32;
	grid.cell().map_or_else(
		|| {
			let c = screen.cell_size();
			(Size::new(px(c.width), px(c.height)), px(c.width))
		},
		|cell| (cell.size(), cell.advance()),
	)
}

/// One surface's view in the pane.
struct Mounted {
	/// The surface.
	key:    SurfaceId,
	/// Its view.
	view:   View,
	/// Mounted over the whole pane (a screen-mode surface).
	cover:  bool,
	/// The last `reveal` request handled.
	reveal: u64,
	/// The part of its block shown at its last fit.
	fitted: Option<(f32, f32)>,
	/// Drawn since its marks were last read.
	remark: bool,
	/// The version of its blocks' extents its marks were last read at.
	marked: Option<ItemsRevision>,
}

/// The pane's surface views (Tern's `surface::Views`, trimmed).
#[derive(Default)]
struct Views {
	/// Mounted surfaces.
	mounted:  Vec<Mounted>,
	/// Continuous motion or pending fits from the last [`Views::tick`].
	stepping: bool,
	/// The live inline view's floor and slot as last read, with the
	/// surface, its document version and the UI document's structure
	/// generation they were read at.
	docked:   Option<Docked>,
}

/// The live inline view's floor and slot, with what they were read at:
/// the surface, its document epoch and the UI document's structure
/// generation.
type Docked = ((SurfaceId, EpochId, u64), [Option<NodeId>; 2]);

impl Views {
	/// Mounts views for new surfaces, drops those of gone ones and diffs
	/// every view with its document.
	fn sync(&mut self, ui: &mut Document, grid: &mut Grid, term: &Terminal, look: &Look) {
		let screen = term.screen();
		let surfaces = screen.surfaces();
		grid.set_underlap(look.chat.underlap());
		grid.set_docking(look.chat.docking());
		let mut at = 0;
		while at < self.mounted.len() {
			let key = self.mounted[at].key;
			let cover = surfaces.get(key).map(|s| s.mode() == SurfaceMode::Screen);
			if cover.is_some_and(|c| c == self.mounted[at].cover) {
				at += 1;
				continue;
			}
			let gone = self.mounted.swap_remove(at);
			drop(gone.view.unmount(ui));
			if !gone.cover {
				grid.drop_block(ui, key);
			}
		}
		// Shown before the views sync: a screen surface's first `reveal`
		// scrolls its `main`, which a hidden cover can't.
		let covered = surfaces
			.live()
			.is_some_and(|s| s.mode() == SurfaceMode::Screen);
		grid.set_cover(ui, if covered { Cover::On } else { Cover::Off });
		let cell = cell(grid, screen);
		let tail = surfaces
			.iter()
			.rfind(|surface| surface.mode() != SurfaceMode::Screen)
			.map(stencil_term::Surface::key);
		let (mut floor, mut slot) = (None, None);
		for surface in surfaces.iter() {
			let key = surface.key();
			let cover = surface.mode() == SurfaceMode::Screen;
			if !self.mounted.iter().any(|m| m.key == key) {
				// A screen surface's dock and overlays live in the cover with
				// it: the pane's dock and layer hold the inline surface's.
				let (main, dock, layer) = if cover {
					(grid.cover(), grid.cover(), grid.cover())
				} else {
					(grid.block(ui, key), grid.dock(), grid.layer())
				};
				let hosts = Hosts { main, dock, layer };
				let mut view = if look.embedded {
					View::mount_copy(ui, hosts)
				} else {
					View::mount(ui, hosts)
				};
				view.pace(true);
				view.play_back();
				self.mounted.push(Mounted {
					key,
					view,
					cover,
					reveal: 0,
					fitted: None,
					remark: false,
					marked: None,
				});
			}
			let Some(m) = self.mounted.iter_mut().find(|m| m.key == key) else {
				continue;
			};
			if look.embedded {
				m.view.follow_clock(ui.now, surfaces.clock());
			}
			let env = env(surfaces, look, cell, ui.now);
			m.remark |= m.view.sync(ui, surface, &env);
			// The live inline surface's composer floors the pane's dock.
			if tail == Some(key) {
				let at = (key, surface.doc().epoch(), ui.structure_generation());
				let parts = match self.docked {
					Some((seen, parts)) if seen == at => parts,
					_ => {
						let parts = [m.view.floor(ui, surface), m.view.slot(ui)];
						self.docked = Some((at, parts));
						parts
					},
				};
				[floor, slot] = parts;
			}
		}
		grid.set_floor(floor);
		grid.set_slot(slot);
	}

	/// Fits the views to the laid-out frame: every view, or with `moved`
	/// only those whose part of their block shown changed since their last
	/// fit; reads the marks of the views drawn, scrolled or measured anew.
	/// True when the marks changed: the grid draws its track again.
	fn fit(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &Terminal,
		look: &Look,
		moved: bool,
	) -> bool {
		let screen = term.screen();
		let surfaces = screen.surfaces();
		let cell = cell(grid, screen);
		let mut marked = false;
		for m in &mut self.mounted {
			let Some(surface) = surfaces.get(m.key) else {
				continue;
			};
			let measured = if m.cover {
				None
			} else {
				grid.block_view(m.key)
			};
			if !moved || measured != m.fitted {
				let env = env(surfaces, look, cell, ui.now);
				m.remark |= m.view.fit(ui, surface, &env);
			}
			if m.cover {
				m.fitted = measured;
				continue;
			}
			let revision = m.view.items_revision(ui);
			if m.remark || m.fitted != measured || m.marked != revision {
				m.remark = false;
				m.marked = revision;
				if let Some(marks) = m.view.marks(ui, surface) {
					grid.set_marks(m.key, marks);
					marked = true;
				}
			}
			m.fitted = measured;
		}
		marked
	}

	/// After the grid drew: scrolls to what the program asked to reveal and
	/// copies what the viewer did, showing where it came from. Returns the links
	/// they opened; the views' other outputs are dropped (a recording answers
	/// nothing).
	fn after_draw(
		&mut self,
		ui: &mut Document,
		grid: &mut Grid,
		term: &mut Terminal,
	) -> Vec<TermAction> {
		let (mut reveals, mut opened) = (Vec::new(), Vec::new());
		for m in &mut self.mounted {
			let Some(surface) = term.screen().surfaces().get(m.key) else {
				continue;
			};
			if let Some(r) = surface.reveal()
				&& r.serial > m.reveal
			{
				m.reveal = r.serial;
				reveals.push((m.key, r.id.clone(), None, r.at));
			}
			for out in m.view.take() {
				match out {
					Output::Reveal { id, span, at } => reveals.push((m.key, id, span, at)),
					Output::Copy { text, node } => {
						if let Some(rect) = node.and_then(|id| m.view.rect(ui, &id)) {
							grid.flash_copied_at(ui, rect);
						}
						ui.copy(text);
					},
					// As an OSC 8 link's, its text need not say where it leads.
					Output::Open { target: url, mods } => {
						opened.push(TermAction::OpenHyperlink { url, mods });
					},
					_ => {},
				}
			}
		}
		for (key, id, span, at) in reveals {
			let Some(m) = self.mounted.iter().find(|m| m.key == key && !m.cover) else {
				continue;
			};
			let Some(surface) = term.screen().surfaces().get(key) else {
				continue;
			};
			let Some((top, h)) = m.view.offset(ui, surface, &id) else {
				continue;
			};
			let (top, h) = span.map_or((top, h), |(at, h)| (top + at, h));
			let align = match at {
				RevealAt::Start => Align::Start,
				RevealAt::End => Align::End,
				RevealAt::Nearest => Align::Nearest,
			};
			grid.reveal(ui, term, Target::Block { key, top, h }, align);
		}
		opened
	}

	/// Keeps continuous motion on the repaint grid, or asks for the frame
	/// the next discrete change is due at; true when the next display frame
	/// is needed.
	fn tick(&mut self, doc: &mut Document) -> bool {
		let now = doc.now;
		let next = self
			.mounted
			.iter_mut()
			.filter_map(|m| m.view.tick(doc, now))
			.reduce(f64::min);
		self.stepping = next.is_some_and(|due| due <= now);
		let Some(due) = next else {
			return false;
		};
		if self.stepping {
			let paced = doc
				.frame_policy()
				.next_tick(stencil_ui::anim::AnimClass::Repaint, now);
			let Some(at) = paced else {
				return true;
			};
			doc.wake_at(at);
			return false;
		}
		doc.wake_at(due);
		false
	}
}
