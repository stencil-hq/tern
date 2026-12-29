//! The editor's chrome: what floats around the document, each feature in a
//! file of its own under this module, reached only through the dispatch
//! points below (the adapter calls each at one fixed place).
//!
//! | Feature | File | Dispatch points |
//! |---|---|---|
//! | Slash menu (`/`, ↑↓ ⏎ Tab Esc, type to filter) | `slash.rs` | [`event`] (`Trigger`, `TriggerExit`; placed at `Editor::coords_at_pos(range.start)`, a choice runs `Editor::run` deleting `range` first), [`key`] |
//! | Wikilink palette (`[[`, ↑↓ ⏎ Tab Esc, type to filter; hosts with `EditorPolicy::wiki_links`) | `wiki.rs` | [`event`] (`Trigger`, `TriggerExit`; placed as the slash menu, a choice replaces `range` with `[[name]]`), [`key`] |
//! | Bubble editor bar on text selections | `bubble.rs` | [`event`] (`SelectionChanged`), [`key`] (⌥Tab into the bar, Esc), [`scrolled`], [`after`] and [`tick`] (focus, selection, document, drags, resize, show delay) |
//! | Block handle (`⋮⋮` drag with live shift, block menu, `+`), block selection look | `handle.rs` | [`event`] (`SelectionChanged`, `Changed`: `.mde-picked`, touch), [`key`] (Esc cancels a drag; typing hides the handle), [`hover`], [`leave`], [`scrolled`], [`tick`] (mount, autoscroll, settle); its own grip and `+` handlers |
//! | Link card (⇧⌘K, hover 400 ms) | `link_card.rs` | [`event`] (`LinkCard`), [`hover`], [`key`], [`tick`] |
//! | Atom source popovers (math, mermaid, images) | `source.rs` | [`press`], [`key`] |
//! | Code blocks' language chip | `language.rs` | [`hover`], [`press`] |
//! | Copy/Cut flavors, context menu commands, drops (files, URLs, text) | `clipboard.rs` | [`drag_over`], [`drag_leave`], [`drop`]; Copy/Cut and the context menu from `super::input` |
//!
//! Every floating panel is placed with [`stencil_ui::placement::place`] inside
//! the pane ([`place::pane`]: the scroller less its scrollbar), so none
//! overflows it.

pub(super) mod bubble;
pub(super) mod clipboard;
pub(super) mod handle;
pub(super) mod language;
pub(super) mod link_card;
pub(super) mod place;
pub(super) mod slash;
pub(super) mod source;
pub(super) mod wiki;

use stencil_markdown::edit::EditorEvent;
use stencil_ui::{Document, Event, KeyPress, NodeId};

use super::{MarkdownEditor, input::Did};

/// The chrome's state: one field per feature.
#[derive(Default)]
pub(super) struct Chrome {
	/// The slash palette, while open.
	pub(super) slash:     slash::Slash,
	/// The wikilink palette and the notes it lists.
	pub(super) wiki:      wiki::Wiki,
	/// The link card and its hover delay.
	pub(super) card:      link_card::LinkCard,
	/// The atom source popover, while open.
	pub(super) source:    Option<source::Source>,
	/// The code block language menu, while open.
	pub(super) language:  Option<language::Menu>,
	/// The drop line and what lay under the last context-menu press.
	pub(super) clipboard: clipboard::Clipboard,
	/// The bubble editor bar over text selections.
	pub(super) bubble:    bubble::Bubble,
	/// The block handle, its drag and menu, and the block selection's look.
	pub(super) handle:    handle::Handle,
}

/// An editor event, before the adapter's own handling: whether the chrome
/// consumed it (slash menu, bubble bar, link card).
pub(super) fn event(ed: &mut MarkdownEditor, ui: &mut Document, ev: &EditorEvent) -> bool {
	bubble::event(ed, ui, ev);
	if matches!(ev, EditorEvent::SelectionChanged | EditorEvent::Changed(_)) {
		handle::event(ed, ui);
	}
	if let EditorEvent::LinkCard { .. } = ev {
		return link_card::event(ed, ui);
	}
	slash::event(ed, ui, ev) || wiki::event(ed, ui, ev)
}

/// The edits of a popover editing live share one undo step: the caret
/// offset they are recorded with and their time (see `source.rs`).
pub(super) fn edit_group(ed: &MarkdownEditor) -> Option<(usize, f64)> {
	source::edit_group(ed)
}

/// A key press, before the host's chords and the editor's keymap: whether
/// an open menu or popover took it. What it asks of the host after the
/// borrow goes to `out` (the editor's own events are drained after).
pub(super) fn key(
	ed: &mut MarkdownEditor,
	ui: &mut Document,
	press: &KeyPress,
	out: &mut Vec<Did>,
) -> bool {
	handle::key(ed, ui, press)
		|| slash::key(ed, ui, press, out)
		|| wiki::key(ed, ui, press)
		|| link_card::key(ed, ui, press)
		|| source::key(ed, ui, press)
		|| bubble::key(ed, ui, press)
}

/// A primary or secondary press on `target`, before the editor's: whether
/// the chrome took it (a handle, a chip, an atom opening its source).
/// `adds_languages`: [`EditorPolicy::adds_languages`].
pub(super) fn press(
	ed: &mut MarkdownEditor,
	ui: &mut Document,
	target: NodeId,
	adds_languages: bool,
) -> bool {
	link_card::press(ed, ui, target)
		|| language::press(ed, ui, target, adds_languages)
		|| source::press(ed, ui, target)
}

/// The pointer moved to viewport (`x`, `y`) over `target` with no drag on
/// (hover affordances).
pub(super) fn hover(ed: &mut MarkdownEditor, ui: &mut Document, x: f32, y: f32, target: NodeId) {
	link_card::hover(ed, ui, target);
	language::hover(ed, ui, target);
	handle::hover(ed, ui, x, y, target);
}

/// The pointer left the scroller.
pub(super) fn leave(ed: &mut MarkdownEditor, ui: &mut Document) {
	link_card::leave(ed, ui);
	handle::leave(ed, ui);
}

/// The editor stopped taking edits: what offers them goes.
pub(super) fn lock(ed: &mut MarkdownEditor, ui: &mut Document) {
	link_card::close(ed, ui);
	handle::lock(ed, ui);
}

/// The scroller scrolled (floating chrome follows or closes).
pub(super) fn scrolled(ed: &mut MarkdownEditor, ui: &mut Document) {
	link_card::scrolled(ed, ui);
	source::scrolled(ed, ui);
	language::scrolled(ed, ui);
	bubble::scrolled(ed, ui);
	handle::scrolled(ed, ui);
}

/// A system drag moves over the document: accepting it is the chrome's
/// (it sets the drop operation and prevents the event).
pub(super) fn drag_over(ed: &mut MarkdownEditor, ui: &mut Document, ev: &mut Event) {
	clipboard::drag_over(ed, ui, ev);
}

/// A system drag left the document (or dropped).
pub(super) fn drag_leave(ed: &MarkdownEditor, ui: &mut Document) {
	clipboard::drag_leave(ed, ui);
}

/// Something was dropped on `root`.
pub(super) fn drop(ui: &mut Document, root: NodeId, ev: &mut Event) {
	clipboard::drop(ui, root, ev);
}

/// After every input handler that reached the editor (keys, text, the
/// pointer, focus and blur, scrolling, menu commands): chrome that follows
/// the selection, focus or document checks them again.
pub(super) fn after(ed: &mut MarkdownEditor, ui: &mut Document) {
	bubble::sync(ed, ui);
}

/// Per frame (timers, animations): whether more frames are needed.
pub(super) fn tick(ed: &mut MarkdownEditor, ui: &mut Document, now: f64) -> bool {
	bubble::sync(ed, ui);
	let more = handle::tick(ed, ui, now);
	link_card::tick(ed, ui, now) || more
}
