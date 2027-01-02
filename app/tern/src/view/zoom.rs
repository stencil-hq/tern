//! The interface's font size beyond the grid, and pinching both sizes.
//!
//! The whole window follows the interface's font size
//! ([`crate::settings::Settings::ui_size`]: the terminal's unless set apart
//! in Settings › Appearance): the frame (tab bar, tab column, status line;
//! the traffic lights are re-centered in the zoomed bar,
//! `tabbar::titlebar_height`), every block's views and bars (SQLite's own
//! point sizes too: they are sizes at the default font), the settings
//! sheet, and what pops up over them (the palette and pickers, menus, find,
//! completions, quick look, peek labels, toasts, tooltips). The sheets give
//! those roots `zoom:var(--tn-zoom)`, that size over [`DEFAULT_FONT`]
//! ([`factor`]), so a sheet's px read as drawn at the default size. Surfaces
//! (`tern_surface::View`) zoom their regions by the same ratio (their
//! sheets are drawn for the same default), so equal px read equal in a
//! surface and in a block beside it; their text in the terminal's face
//! keeps the terminal's size. File editors have their own zoom. Each browser
//! tab has its own page zoom: size keys and pinches over the browser change
//! that page alone ([`step_font`], [`magnify_page`]). A
//! notebook's cells follow the notebook's text size instead (`--nb-zoom`:
//! the terminal's font size until ⌘+ ⌘− change it in that block). Dims and
//! backdrops, dragged widths (the Files pane) and live thumbnails stay
//! window px.
//!
//! Under a zoom, measured lengths (rects, box sizes, scroll offsets) are
//! window px, while a px length written into a zoomed element's style is
//! multiplied by its zoom: writers read an element's rect in its own px
//! (`Document::local_rect`) or convert window px with its zoom
//! (`Document::zoom_of`: `Zoom::local`, or [`factor`] where a root is known to
//! carry `--tn-zoom`), and a sheet's px constant mirrored in code is multiplied
//! by it (`Zoom::window`; uniform virtual rows take their stride in the sheet's
//! px: `Document::set_uniform_items_css`). A frame length the stage must clear
//! is a window-px variable (`--tn-bar`, layouts.css) rather than a mirror in
//! code.
//!
//! Two fingers on a touch screen (a trackpad pinch too) scale the grid's font
//! from its size when the pinch began, in whole pixels within `FONT_RANGE`,
//! the interface's by as many pixels (as ⌘+ ⌘− do), saved as the settings.
//! Over a browser block's page they scale its page zoom instead, in
//! [`PAGE_STEPS`] within [`PAGE_RANGE`], kept with the block's page.
//! Phaseless steps (Ctrl+wheel) are left to the page.

use std::convert::Infallible;

use stencil_code::Mode;
use stencil_ui::{Document, Event, EventKind, NodeId, RetainedComponent, ScrollPhase};

use super::Tern;
use crate::{session::Pane, settings::DEFAULT_FONT};

/// A browser tab's page zoom range (Safari's 50–300%).
pub const PAGE_RANGE: (f32, f32) = (0.5, 3.0);
/// Page zoom steps per 100%: a pinch moves it in 5% steps, each reflowing
/// the page, rather than every finger move.
pub const PAGE_STEPS: f32 = 20.0;

// Surfaces zoom by `ui_font / DESIGN_FONT` as the pane sheets do by
// `--tn-zoom`: one design size, or a surface outsizes the block beside it.
const _: () = assert!(tern_surface::view::DESIGN_FONT == DEFAULT_FONT as f32);

/// A pinch in progress: the font or page zoom it started from and the scale so
/// far.
#[derive(Clone, Copy, Debug, Default)]
pub struct Zoom {
	/// `(font px at the start, cumulative scale)` while fingers pinch.
	pinch: Option<(u16, f32)>,
	/// `(browser block, tab, initial page zoom, cumulative scale)`.
	page:  Option<(u64, u64, f32, f32)>,
}

/// Interface zoom scale provided on the document root for [`Zoom`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct UiZoom(pub f32);

/// `--tn-zoom`: the interface's font size over [`DEFAULT_FONT`].
pub fn factor(app: &Tern) -> f32 {
	f32::from(app.session.settings.ui_size()) / f32::from(DEFAULT_FONT)
}

pub(in crate::view) fn install(app: &mut Tern) {
	let html = app.ui.root();
	app.ui.mount_component::<Zoom>(html, ());
}

impl RetainedComponent for Zoom {
	type Action = Infallible;
	type Props<'a> = ();
	type State = ();

	fn mount(_doc: &mut Document, html: NodeId, (): ()) -> (NodeId, ()) {
		(html, ())
	}

	fn patch(_doc: &mut Document, _html: NodeId, _state: &mut (), (): ()) {}

	fn render(doc: &mut Document, html: NodeId, _state: &mut ()) {
		// Blocks fitting their chrome to their width measure in zoomed CSS px.
		// A new scale changes that measurement even at the same window width.
		let zoom = doc.use_context::<UiZoom>(html).map_or(1.0, |z| z.0);
		doc.memo::<Self, _>(html, zoom, |doc, root| {
			doc.style(root).var("--tn-zoom", zoom);
			doc.renotify_sizes();
		});
	}
}

/// What the size shortcuts will change when invoked from the palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SizeTarget {
	#[default]
	Interface,
	Editor,
	Page {
		pane: u64,
		tab:  u64,
		page: Option<stencil_ui::NodeId>,
	},
}

pub(super) fn size_target(app: &Tern) -> SizeTarget {
	if super::palette::is_open(app) {
		return app.palette.size_target;
	}
	if editor_active(app) {
		SizeTarget::Editor
	} else if super::browser::focused(app)
		&& !super::find::has_focus(app)
		&& !super::stage::surface_holds_keys(app)
		&& !super::browser::content_overlay(app)
		&& !super::files::has_focus(app)
		&& !super::files::phone::is_open(app)
		&& !super::phone_hosts::is_open(app)
		&& !super::inspector_dock::has_focus(app)
		&& !super::tabbar::chrome_has_keys(app)
		&& let Some(pane) = app.session.focused()
		&& let Some(tabs) = pane.tabs()
	{
		let view = super::browser::web(app, pane.id).and_then(|web| web.view(&app.ui));
		if view.is_some_and(|view| view.overview()) {
			return SizeTarget::Interface;
		}
		SizeTarget::Page { pane: pane.id, tab: tabs.shown_key(), page: view.map(|view| view.page()) }
	} else {
		SizeTarget::Interface
	}
}

/// The size keys target the topmost active editor, not the pane underneath it.
fn editor_active(app: &Tern) -> bool {
	let mode = super::quicklook::focused(app)
		.map(|view| view.mode())
		.or_else(|| super::draft::focused(app))
		.or_else(|| {
			let pane = app.session.focused()?;
			if let Some(file) = pane.file() {
				return Some(file.mode);
			}
			let view = super::explorer::editor(app, pane.id)?;
			view.contains_focus(&app.ui).then(|| view.mode())
		});
	matches!(mode, Some(Mode::Text | Mode::Source | Mode::Hex))
}

/// A browser stays selected behind Settings and file previews. The size
/// commands belong to the surface with the keys, not the page underneath.
pub(super) fn page_target(app: &Tern) -> Option<(u64, f32)> {
	page_zoom(app, size_target(app))
}

/// A palette command belongs to the page it described when opened.
fn page_zoom(app: &Tern, target: SizeTarget) -> Option<(u64, f32)> {
	let SizeTarget::Page { pane, tab, page } = target else {
		return None;
	};
	let active = app.session.focused()?;
	let tabs = active.tabs()?;
	// A newly attached window can reuse a saved key after closing the
	// original tab. A mounted view must still be the one we showed.
	if active.id != pane
		|| tabs.shown_key() != tab
		|| page.is_some() && super::browser::web(app, pane)?.page(&app.ui) != page
	{
		return None;
	}
	Some((pane, tabs.shown().zoom))
}

/// Size shown by the phone's text stepper for the active view.
pub fn font_size(app: &Tern) -> u16 {
	let settings = &app.session.settings;
	if size_target(app) == SizeTarget::Editor {
		settings.files.font_size
	} else {
		settings.font_size
	}
}

/// Steps the focused page by ten percentage points or the font by one pixel.
/// Reset affects only the same target.
pub(super) fn step_font(app: &mut Tern, by: Option<i16>, target: Option<SizeTarget>) {
	let target = target.unwrap_or_else(|| size_target(app));
	if matches!(target, SizeTarget::Page { .. }) {
		if let Some((id, zoom)) = page_zoom(app, target) {
			let next = by.map_or(1.0, |step| page_sized(zoom + f32::from(step) / 10.0));
			app.session.set_page_zoom(id, next);
			// Typing in the palette makes a mouse-clicked opener keyboard
			// focused on restore. Keep repeated size keys with the page.
			if super::tabbar::chrome_has_keys(app) {
				app.ui.blur();
			}
		}
		return;
	}
	let s = &app.session.settings;
	if target == SizeTarget::Editor {
		let px = by.map_or(DEFAULT_FONT, |step| s.files.font_size.saturating_add_signed(step));
		app.session.set_editor_font(px);
	} else if let Some(step) = by {
		app.session
			.zoom_font(s.font_size.saturating_add_signed(step));
	} else {
		app.session.reset_font();
	}
}

/// Listens for pinches anywhere in the window.
pub fn mount(app: &mut Tern) {
	let body = app.ui.body();
	app.ui.on_event(body, EventKind::Magnify, |doc, ev| {
		// A pinch over a picture in picture resizes it instead.
		if ev.is_prevented() {
			return;
		}
		let (phase, scale) = (ev.phase, ev.scale);
		if matches!(phase, ScrollPhase::Began | ScrollPhase::Changed) {
			ev.prevent();
		}
		super::defer(doc, move |app| magnify(app, phase, scale));
	});
}

/// One pinch step: the font follows the pinch's total scale, the
/// interface's by as much.
fn magnify(app: &mut Tern, phase: ScrollPhase, ev_scale: f32) {
	if !app.session.settings.pinch_zoom {
		app.zoom.pinch = None;
		return;
	}
	let (font, scale) = match phase {
		ScrollPhase::Began => (app.session.settings.font_size, ev_scale),
		ScrollPhase::Changed => match app.zoom.pinch {
			Some((font, scale)) => (font, scale * ev_scale),
			None => return,
		},
		ScrollPhase::Ended | ScrollPhase::Canceled => {
			app.zoom.pinch = None;
			return;
		},
		ScrollPhase::None => return,
	};
	app.zoom.pinch = Some((font, scale));
	let px = sized(font, scale);
	if px != app.session.settings.font_size {
		app.session.zoom_font(px);
		app.render();
	}
}

/// One pinch step over browser block `id`'s page.
///
/// Its page zoom follows the pinch's total scale and the rest of the window
/// stays. A floating block
/// that is not expanded resizes under the pinch instead (`pip`).
pub fn magnify_page(app: &mut Tern, id: u64, ev: &mut Event) {
	// Only the native page can handle pass-through. Over the toolbar
	// the same gesture still adjusts the tab's layout zoom.
	let page = app.ui.closest(ev.target, ".kit-web-pages").is_some();
	if (page && super::browser::pinch_to_page_active(app))
		|| (!page && !app.session.settings.pinch_zoom)
	{
		app.zoom.page = None;
		return;
	}
	if ev.is_prevented() || (app.session.is_pip(id) && !app.pip.expanded_is(id)) {
		return;
	}
	if matches!(ev.phase, ScrollPhase::Ended | ScrollPhase::Canceled) {
		if app.zoom.page.take().is_some() {
			ev.prevent();
		}
		return;
	}
	let Some(tabs) = app.session.pane(id).and_then(Pane::tabs) else {
		return;
	};
	let tab = tabs.shown_key();
	let (from, scale) = match ev.phase {
		ScrollPhase::Began => (tabs.shown().zoom, ev.scale),
		ScrollPhase::Changed => match app.zoom.page.take() {
			Some((block, key, from, scale)) if (block, key) == (id, tab) => (from, scale * ev.scale),
			_ => return,
		},
		_ => return,
	};
	ev.prevent();
	app.zoom.page = Some((id, tab, from, scale));
	if app.session.set_page_zoom(id, page_sized(from * scale)) {
		app.render();
	}
}

/// Keep pinches and keys on the same 5% grid, including at both limits.
fn page_sized(zoom: f32) -> f32 {
	let (min, max) = PAGE_RANGE;
	((zoom * PAGE_STEPS).round() / PAGE_STEPS).clamp(min, max)
}

/// The font `font` scaled by `scale`, in whole pixels within the grid's
/// range.
fn sized(font: u16, scale: f32) -> u16 {
	let (min, max) = stencil_termview::FONT_RANGE;
	let px = (f32::from(font) * scale)
		.round()
		.clamp(f32::from(min), f32::from(max));
	px as u16
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_font_follows_the_pinch_within_its_range() {
		let (min, max) = stencil_termview::FONT_RANGE;
		assert_eq!(sized(14, 1.0), 14);
		assert_eq!(sized(14, 1.5), 21.min(max));
		assert_eq!(sized(14, 1.02), 14);
		assert_eq!(sized(14, 0.01), min);
		assert_eq!(sized(14, 100.0), max);
	}

	#[test]
	fn the_page_zoom_follows_the_pinch_in_steps_within_its_range() {
		let (min, max) = PAGE_RANGE;
		assert_eq!(page_sized(1.02), 1.0, "under half a step stays");
		assert_eq!(page_sized(1.04), 1.05);
		assert_eq!(page_sized(3.1), max);
		assert_eq!(page_sized(0.01), min);
	}
}
