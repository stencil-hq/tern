//! Custom emoji: a document's own pictures for `:name:` shortcodes
//! ([`Inline::Emoji`]).
//!
//! A host installs them on a document once ([`install_emoji`]). Every
//! [`MarkdownView`] in that document then reads shortcodes
//! ([`Options::shortcodes`]) and draws each one the host has as
//! `span.md-emoji[role=img]`, named and titled with the shortcode as
//! written, around an `img.md-emoji-img` as tall as a line's text that a
//! selection copies as the shortcode. A document without them reads none,
//! and its views draw as they always did.
//!
//! The host decodes off the UI thread, as an image's does ([`OnImage`]): an
//! emoji still loading holds a square, and shows once the host says a decode
//! landed ([`refresh_emoji`]). One the host cannot draw after all is its
//! shortcode's text again.

use super::*;

/// Emoji callback: what the host has for the emoji named so, as [`OnImage`]
/// answers for an image's source; `None` when it has none after all.
pub type OnEmoji = Rc<dyn Fn(&mut Document, &str) -> Option<Answer>>;

/// A document's custom emoji ([`install_emoji`]).
#[derive(Clone)]
pub struct Emoji {
	/// Whether an emoji is named so ([`Options::shortcodes`]): asked for
	/// each shortcode a parse meets, so it answers from what the host
	/// already knows.
	pub known:   fn(&str) -> bool,
	/// Draws them.
	pub picture: OnEmoji,
}

/// A document's emoji and the drawn ones its host still loads (its body's
/// state).
struct Installed {
	/// What the host installed.
	emoji:   Emoji,
	/// The emoji waiting for their pictures.
	waiting: Vec<Slot>,
}

/// One drawn emoji.
struct Slot {
	/// Its `span.md-emoji`.
	el:    NodeId,
	/// Its `img.md-emoji-img`.
	frame: NodeId,
	/// Its name.
	name:  Box<str>,
	/// The host's claim on the picture while it loads.
	hold:  Option<Hold>,
}

/// The ratio an emoji holds until its picture's size is known.
const SQUARE: gfx::Size = gfx::Size { w: 1.0, h: 1.0 };

/// Gives the Markdown views of `doc` the custom emoji `emoji`, in place of
/// any it had.
pub fn install_emoji(doc: &mut Document, emoji: Emoji) {
	let body = doc.body();
	doc.set_state(body, Installed { emoji, waiting: Vec::new() });
}

/// What `doc`'s Markdown views read shortcodes with
/// ([`Options::shortcodes`]); `None` in a document without custom emoji.
pub fn shortcodes(doc: &Document) -> Option<Shortcodes> {
	doc.state::<Installed>(doc.body())
		.map(|installed| Shortcodes::new(installed.emoji.known))
}

/// Asks the host again for every emoji of `doc` still loading (after it
/// reported a decode landing) and shows those that came, in place.
pub fn refresh_emoji(doc: &mut Document) {
	let body = doc.body();
	let Some(installed) = doc.state_mut::<Installed>(body) else {
		return;
	};
	if installed.waiting.is_empty() {
		return;
	}
	let picture = Rc::clone(&installed.emoji.picture);
	let mut waiting = std::mem::take(&mut installed.waiting);
	waiting.retain_mut(|slot| {
		doc.contains(slot.el) && {
			let answer = picture(doc, &slot.name);
			show(doc, slot, answer)
		}
	});
	if let Some(installed) = doc.state_mut::<Installed>(body) {
		installed.waiting.append(&mut waiting);
	}
}

/// Shows what the host has for `slot`'s emoji; returns whether it still
/// loads.
fn show(doc: &mut Document, slot: &mut Slot, answer: Option<Answer>) -> bool {
	let Answer { picture, hold } = answer.unwrap_or_else(|| Picture::Missing.into());
	let (art, size) = match picture {
		Picture::Ready { key, size } => (Art::Raster(key), size),
		Picture::Vector { svg } => {
			let size = svg.size();
			(Art::Vector(svg), size)
		},
		// A read that waits to start holds the square a loading one does.
		Picture::Queued | Picture::Loading { size: None } => {
			slot.hold = hold;
			doc.set_intrinsic(slot.frame, Some(SQUARE));
			return true;
		},
		Picture::Loading { size: Some(size) } => {
			slot.hold = hold;
			doc.set_intrinsic(slot.frame, Some(size));
			return true;
		},
		Picture::Missing => {
			slot.hold = None;
			let text = format!(":{}:", slot.name);
			doc.remove(slot.frame);
			doc.append_text(slot.el, &text);
			for attr in ["role", "aria-label", "title"] {
				doc.remove_attr(slot.el, attr);
			}
			doc.remove_class(slot.el, "md-emoji");
			return false;
		},
	};
	slot.hold = None;
	doc.set_intrinsic(slot.frame, Some(size));
	doc.set_painted(slot.frame, FramePaint { art, fit: None, radius: 0.0, hold });
	false
}

impl Builder<'_> {
	/// Appends the custom emoji `name`, written as the shortcode `text`, to
	/// `parent` (see the module docs); returns its `span.md-emoji`, or
	/// `None` when the document has no picture for it.
	pub(crate) fn emoji(&mut self, parent: NodeId, name: &str, text: &str) -> Option<NodeId> {
		let body = self.doc.body();
		let picture = Rc::clone(&self.doc.state::<Installed>(body)?.emoji.picture);
		let answer = picture(self.doc, name).filter(|answer| answer.picture != Picture::Missing)?;
		let el = self.el(parent, Tag::Span, &["md-emoji"]);
		self.doc.set_attr(el, "role", "img");
		self.doc.set_attr(el, "aria-label", text.to_owned());
		self.doc.set_attr(el, "title", text.to_owned());
		let frame = self.el(el, Tag::Img, &["md-emoji-img"]);
		self.doc.set_attr(frame, "aria-hidden", "true");
		self.doc.set_copy_text(frame, Some(text.into()));
		let mut slot = Slot { el, frame, name: name.into(), hold: None };
		if show(self.doc, &mut slot, Some(answer))
			&& let Some(installed) = self.doc.state_mut::<Installed>(body)
		{
			installed.waiting.push(slot);
		}
		Some(el)
	}
}
