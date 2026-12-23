//! The ⇧⇥ inspection tooltip, `JupyterLab`'s: help for the object at the
//! edited code cell's caret (the call around it, inside an argument list)
//! from the kernel (`obj?`), on a glass card under the caret (over it near
//! the window's bottom). Its `text/plain` keeps the kernel's ANSI headings
//! ([`super::output::text::set_spans`]); the card scrolls past
//! 420×320. A second ⇧⇥ while it shows expands it: taller, with the
//! source when the kernel has it (`obj??`). Esc, typing, the caret
//! moving or the editor losing focus close it; nothing found shows
//! nothing.
//!
//! The kernel's inspection replies come here first ([`poll`]): the
//! tooltip's own, the Help sheet's ([`super::help`]), the rest dropped.

use stencil_i18n::tr;
use stencil_notebook::{MimeBundle, kernel::RequestId};
use stencil_ui::{
	Document, InlineStyle, NodeId, Tag, Zoom,
	css::Property as P,
	gfx::{Rect, Vec2},
	ui,
};

use super::{complete::caret, kernel, output::text};
use crate::view::Tern;

/// The card's width and heights (px; `styles/notebook.css`), to place it.
const WIDTH: f32 = 420.0;
/// Its tallest.
const HEIGHT: f32 = 320.0;
/// Its tallest expanded.
const TALL: f32 = 560.0;

/// Between the caret and the card (px).
const GAP: f32 = 4.0;

/// A block's tooltip: the request out, the card.
#[derive(Default)]
pub struct Tooltip {
	/// The request waiting for its reply.
	asked: Option<Asked>,
	/// The card.
	open:  Option<Open>,
}

/// A request waiting for the kernel.
struct Asked {
	/// The request (`None`: the kernel is still starting).
	request: Option<RequestId>,
	/// The kernel epoch when asked.
	epoch:   u64,
	/// The cell, its text and caret (bytes) when asked.
	at:      (u32, String, usize),
	/// 0: `obj?`, 1: `obj??`.
	detail:  u8,
}

/// The card on screen.
struct Open {
	/// `.nb-tip`.
	root:   NodeId,
	/// The cell, its text and caret (bytes) it describes.
	at:     (u32, String, usize),
	/// Expanded.
	detail: u8,
}

impl Tooltip {
	/// Whether the card shows.
	pub const fn is_open(&self) -> bool {
		self.open.is_some()
	}

	/// Whether a request waits for the kernel.
	#[cfg(native)]
	pub const fn asking(&self) -> bool {
		self.asked.is_some()
	}

	/// What `state` reports.
	pub fn state(&self, doc: &Document) -> serde_json::Value {
		serde_json::json!({
			"asking": self.asked.is_some(),
			"open": self.open.as_ref().map(|o| serde_json::json!({
				"cell": o.at.0,
				"expanded": o.detail > 0,
				"text": doc.text_content(o.root).chars().take(200).collect::<String>(),
			})),
		})
	}
}

/// Whether ⇧⇥ inspects in the focused block: a code cell's editor has one
/// caret and no selection (else ⇧⇥ outdents).
pub fn applies(app: &Tern) -> bool {
	super::focused(app).is_some_and(|id| caret(app, id).is_some())
}

/// ⇧⇥ in block `id`: asks for the help at the caret, or, while the card
/// shows for the same spot, expands it.
pub fn toggle(app: &mut Tern, id: u64) {
	let Some(at) = caret(app, id) else {
		return;
	};
	let detail = match app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.tip.open.as_ref())
	{
		Some(open) if open.at == at && open.detail == 0 => 1,
		Some(open) if open.at == at => {
			close(app, id);
			return;
		},
		_ => 0,
	};
	if app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.kernel.kernel_mut().is_none())
	{
		kernel::start(app, id);
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let epoch = view.kernel.epoch;
	let cursor = at.1[..at.2].chars().count();
	let request = view
		.kernel
		.kernel_mut()
		.map(|k| k.inspect(&at.1, cursor, detail));
	tracing::debug!(id, cell = at.0, cursor, detail, "notebook inspection asked");
	view.tip.asked = Some(Asked { request, epoch, at, detail });
}

/// Hands block `id`'s inspection replies to the tooltip and the Help sheet,
/// and sends a request that waited for the kernel to start; whether
/// anything changed.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let replies = {
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		else {
			return false;
		};
		if let Some(asked) = view.tip.asked.as_mut() {
			if asked.epoch != view.kernel.epoch {
				view.tip.asked = None;
			} else if asked.request.is_none() {
				if view.kernel.dead.is_some() {
					view.tip.asked = None;
				} else if let Some(kernel) = view.kernel.kernel_mut() {
					let cursor = asked.at.1[..asked.at.2].chars().count();
					asked.request = Some(kernel.inspect(&asked.at.1, cursor, asked.detail));
				}
			}
		}
		view.help.send_waiting(&mut view.kernel);
		std::mem::take(&mut view.kernel.inspections)
	};
	let mut changed = false;
	for (request, found, data) in replies {
		let mine = app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.and_then(|v| v.tip.asked.as_ref())
			.is_some_and(|a| a.request == Some(request));
		if mine {
			let asked = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
				.and_then(|v| v.tip.asked.take());
			if let Some(asked) = asked {
				show(app, id, asked, found, &data);
			}
			changed = true;
		} else {
			changed |= super::help::answer(app, id, request, found, data);
		}
	}
	changed
}

/// The kernel answered `asked`: the card shows its help when the caret is
/// still where it asked and something was found.
fn show(app: &mut Tern, id: u64, asked: Asked, found: bool, data: &MimeBundle) {
	let text = data
		.text(stencil_filetype::mime::TEXT_PLAIN)
		.unwrap_or_default();
	if !found || text.trim().is_empty() || caret(app, id).as_ref() != Some(&asked.at) {
		tracing::debug!(id, found, "notebook inspection: nothing to show");
		return;
	}
	let Some(caret_box) = ({
		let Tern { ui, stage, .. } = &mut *app;
		stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
			.and_then(|v| {
				let doc = v.model.as_ref()?.get(asked.at.0)?.doc.borrow();
				v.views
					.get_mut(asked.at.0)?
					.code?
					.with_view(ui, |ui, view| view.caret_box(ui, &doc))
					.flatten()
			})
	}) else {
		return;
	};
	let Some(view) = app.stage.registered_mut::<super::NotebookView>(id) else {
		return;
	};
	let viewport = Vec2::from(app.ui.viewport);
	let doc = &mut app.ui;
	let tall = asked.detail > 0;
	// Expanding a reply keeps the card and the reader's scroll position.
	let root = view.tip.open.as_ref().map_or_else(
		|| {
			let root = doc.create(Tag::Div);
			doc.append(doc.body(), root);
			doc.attach_component_sheets(root, "tn-notebook-tip", &[super::NOTEBOOK]);
			root
		},
		|open| open.root,
	);
	let mut text_node = NodeId::default();
	ui!(patch doc, root =>
		<div class="nb-tip" role="tooltip" aria-label={tr!("blocks.notebook.inspection")}
			class:more={tall}
			on:pointerdown={|_doc, ev| ev.stop()}>
			<div ref={&mut text_node} class="nb-tip-text nbo-text"/>
		</div>
	);
	text::set_spans(doc, text_node, &stencil_notebook::ansi::parse(text.trim_end()));
	let z = doc.zoom_of(root);
	let style = place(viewport, caret_box, if tall { TALL } else { HEIGHT }, z);
	doc.set_style(root, style);
	view.tip.open = Some(Open { root, at: asked.at, detail: asked.detail });
	super::sync_assist(app, id);
}

/// The card's position by the viewport box `caret`, in its own px at zoom
/// `z` (it follows the font size): under the caret, or over it when a card
/// `height` px tall fits only there.
fn place(viewport: Vec2, caret: Rect, height: f32, z: Zoom) -> InlineStyle {
	let (vw, vh) = (viewport.x, viewport.y);
	let height = z.window(height);
	let left = z.local(caret.x.min(vw - z.window(WIDTH) - 8.0).max(8.0));
	let below = caret.y + caret.h + GAP;
	if below + height > vh && caret.y - GAP > vh - below {
		InlineStyle::new()
			.with(P::Left, left)
			.with(P::Bottom, z.local(vh - caret.y + GAP))
			.with(P::MaxHeight, z.local((caret.y - GAP - 8.0).min(height)))
	} else {
		InlineStyle::new()
			.with(P::Left, left)
			.with(P::Top, z.local(below))
			.with(P::MaxHeight, z.local((vh - below - 8.0).min(height)))
	}
}

/// Closes block `id`'s card and forgets its request.
pub fn close(app: &mut Tern, id: u64) {
	{
		let Tern { ui, stage, .. } = app;
		if let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) {
			view.tip.asked = None;
			if let Some(open) = view.tip.open.take() {
				ui.remove(open.root);
			}
		}
	}
	super::sync_assist(app, id);
}

/// The caret moved or the text changed in block `id`: the card describing
/// another spot closes.
pub fn caret_moved(app: &mut Tern, id: u64) {
	let at = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| {
			v.tip
				.open
				.as_ref()
				.map(|o| o.at.clone())
				.or_else(|| v.tip.asked.as_ref().map(|a| a.at.clone()))
		});
	if let Some(at) = at
		&& caret(app, id).as_ref() != Some(&at)
	{
		close(app, id);
	}
}

/// Every sync: a card whose editor lost focus closes.
pub fn sync(app: &mut Tern, id: u64) {
	let open = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.tip.open.is_some() || v.tip.asked.is_some());
	if open && caret(app, id).is_none() {
		close(app, id);
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{
		InlineStyle, Zoom,
		css::{DeclValue, Length, Property as P, Value},
		gfx::Rect,
	};

	use super::{HEIGHT, place};

	/// `style`'s px value for `property`.
	fn px(style: &InlineStyle, property: P) -> Option<f32> {
		style
			.declarations()
			.into_iter()
			.find(|d| d.property == property)
			.and_then(|d| match d.value {
				DeclValue::Value(Value::Length(Length::Px(v))) => Some(v),
				_ => None,
			})
	}

	#[test]
	fn the_card_goes_over_the_caret_only_when_it_fits_better_there() {
		let at = |caret: Rect, z: f32| {
			place(stencil_math::Vec2::new(1200.0, 800.0), caret, HEIGHT, Zoom::new(z))
		};
		let near_top = at(Rect::new(100.0, 100.0, 2.0, 18.0), 1.0);
		assert_eq!(px(&near_top, P::Top), Some(122.0), "{near_top:?}");
		let near_bottom = at(Rect::new(100.0, 700.0, 2.0, 18.0), 1.0);
		assert_eq!(px(&near_bottom, P::Bottom), Some(104.0), "{near_bottom:?}");
		let right_edge = at(Rect::new(1150.0, 100.0, 2.0, 18.0), 1.0);
		assert_eq!(px(&right_edge, P::Left), Some(772.0), "{right_edge:?}");
		// At twice the font size the card is twice as wide in window px, and
		// what is written into it is in its own (halved) px.
		let zoomed = at(Rect::new(1150.0, 100.0, 2.0, 18.0), 2.0);
		assert_eq!(px(&zoomed, P::Left), Some(176.0), "{zoomed:?}");
		assert_eq!(px(&zoomed, P::Top), Some(61.0), "{zoomed:?}");
	}
}
