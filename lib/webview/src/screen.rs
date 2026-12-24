//! A web view element's screen: the child the window's driver keeps last in
//! the element (`div.web-screen`, absolutely positioned over it, its corners
//! the element's), where the document draws the page: the latest frame of a
//! page that shows in the document ([`WebSlot::in_scene`], [`WebSlot::frame`],
//! stretched over the element's box), else, while the page is covered
//! ([`WebSlot::covered`]), its still, blurred by its veil (`div.web-veil`, its
//! one child: a backdrop blur over what it draws). Being last in the element,
//! it draws over the element's own content (a placeholder card, the still the
//! app draws for a frozen page), and under whatever the document paints
//! above the element, as the page would show there.
//!
//! The driver makes it the first time the page shows in the document or is
//! covered ([`sync`]); unembedding the page removes it.

use stencil_platform::WebPixels;
use stencil_ui::{
	Document, NodeId, PaintCx, Painted, Tag,
	gfx::{self, ImageData, ImageFormat},
};

use crate::{WebDocument, WebSlot};

/// The screen's style: over the element's padding box (the element is its
/// containing block) with its corners, passing the pointer through.
const STYLE: &str =
	"position:absolute;inset:0;border-radius:inherit;pointer-events:none;overflow:hidden";
/// The style of the screen's veil (`div.web-veil`, its one child), over what
/// the screen draws: it blurs that in while the page is covered
/// ([`VEILED`]), its edges sharp.
const VEIL: &str = "position:absolute;inset:0;pointer-events:none;transition:backdrop-filter .24s";
/// [`VEIL`] while the page is covered.
const VEILED: &str = "position:absolute;inset:0;pointer-events:none;transition:backdrop-filter \
                      .24s;-webkit-backdrop-filter:blur(12px);backdrop-filter:blur(12px)";

/// Brings element `node`'s screen in step with its slot: made when the page
/// first shows in the document or is covered, kept the element's last child
/// (an app appending content after it would draw over the page), blurred
/// while covered.
pub fn sync(doc: &mut Document, node: NodeId) {
	let Some(slot) = doc.web_slot(node) else {
		return;
	};
	let (covered, needed) = (slot.covered && !slot.in_scene, slot.covered || slot.in_scene);
	let (screen, blurred) = match slot.screen.filter(|&(s, _)| doc.parent(s) == Some(node)) {
		Some(screen) => screen,
		None if needed => (make(doc, node), false),
		None => return,
	};
	if doc.children(node).last() != Some(&screen) {
		doc.append(node, screen);
	}
	if blurred != covered {
		if let Some(&veil) = doc.children(screen).first() {
			doc.set_style(veil, if covered { VEILED } else { VEIL });
		}
		if let Some(slot) = slot_mut(doc, node) {
			slot.screen = Some((screen, covered));
		}
	}
}

/// Repaints element `node`'s screen, when it has one: its still or what it
/// shows changed.
pub fn repaint(doc: &mut Document, node: NodeId) {
	if let Some((screen, _)) = doc.web_slot(node).and_then(|s| s.screen)
		&& doc.contains(screen)
	{
		// Only the pixels of this aria-hidden child changed. Keep the
		// document generation (and the window's input context) intact.
		doc.mark_repaint(screen);
	}
}

/// Makes `pixels`, a new frame of element `node`'s page, the one its screen
/// draws; the frame before goes (the engine has its buffer back once the
/// GPU no longer draws it). Dropped unless the page shows in the document.
pub fn show(doc: &mut Document, node: NodeId, pixels: WebPixels) {
	if !doc.web_slot(node).is_some_and(|s| s.in_scene) {
		return;
	}
	#[cfg(target_os = "macos")]
	let external = matches!(pixels, WebPixels::Surface { .. });
	let (key, size) = match pixels {
		WebPixels::Still(still) => {
			let size = [still.width, still.height];
			let image = ImageData {
				width:  still.width,
				height: still.height,
				format: ImageFormat::Rgba8Premul,
				bytes:  still.rgba,
			};
			(doc.add_image_for(node, image), size)
		},
		#[cfg(target_os = "macos")]
		WebPixels::Surface { surface, release } => {
			let image = gfx::ExternalImage::iosurface(surface, move || drop(release));
			let size = image.size();
			(doc.add_external_image(image), size)
		},
	};
	let old = slot_mut(doc, node).and_then(|s| {
		#[cfg(target_os = "macos")]
		{
			s.external_frame = external;
		}
		s.frame.replace((key, size))
	});
	if let Some((old, _)) = old {
		doc.remove_image(old);
	}
	sync(doc, node);
	repaint(doc, node);
}

/// Makes element `node`'s screen, last in it.
fn make(doc: &mut Document, node: NodeId) -> NodeId {
	let screen = doc.create(Tag::Div);
	doc.add_class(screen, "web-screen");
	doc.set_attr(screen, "aria-hidden", "true");
	doc.set_style(screen, STYLE);
	doc.set_painted(screen, Screen { page: node });
	let veil = doc.create(Tag::Div);
	doc.add_class(veil, "web-veil");
	doc.set_style(veil, VEIL);
	doc.append(screen, veil);
	doc.append(node, screen);
	if let Some(slot) = slot_mut(doc, node) {
		slot.screen = Some((screen, false));
	}
	screen
}

/// Element `node`'s web view slot, mutably.
fn slot_mut(doc: &mut Document, node: NodeId) -> Option<&mut WebSlot> {
	doc.native_slot_mut(node)?.view.downcast_mut()
}

/// Draws page `page` where it shows: its latest frame stretched over the
/// box while it shows in the document (and the app does not hide it), else
/// its still while covered, anchored at the top-left and scaled to cover the
/// box (the screen clips it).
struct Screen {
	/// The page's element.
	page: NodeId,
}

impl Painted for Screen {
	fn ink(
		&self,
		_border_box: stencil_ui::PxRect<stencil_ui::LocalPx>,
	) -> Option<stencil_ui::PxRect<stencil_ui::LocalPx>> {
		// Covering scales the still past the box.
		None
	}

	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let Some(slot) = cx.doc.web_slot(self.page) else {
			return;
		};
		let r = cx.content.raw();
		if slot.in_scene {
			let Some(image) = slot
				.frame
				.filter(|_| !slot.hidden)
				.and_then(|(key, _)| cx.image(key))
			else {
				return;
			};
			let radii = cx.radii();
			cx.scene.image(r, radii, image, 1.0, gfx::Sampling::Linear);
			return;
		}
		let Some((key, [w, h])) = slot.still.filter(|_| slot.covered) else {
			return;
		};
		let Some(image) = cx.image(key) else {
			return;
		};
		let (w, h) = (w as f32, h as f32);
		if w <= 0.0 || h <= 0.0 {
			return;
		}
		let cover = (r.w / w).max(r.h / h);
		let rect = gfx::Rect { w: w * cover, h: h * cover, ..r };
		cx.scene
			.image(rect, gfx::Radii::ZERO, image, 1.0, gfx::Sampling::Linear);
	}
}
