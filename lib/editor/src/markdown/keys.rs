//! The rendered Markdown editor's key table (the code view's is
//! [`stencil_code::keys`]; Tern's `keys.rs` points to both).
//!
//! Text keys come from the platform's text system as editing commands, as
//! in the code view: arrows move over *visible* characters (hidden syntax
//! is never a stop; → onto an atom selects it), ⌥ by words, ⌘←/→ to the
//! visual line's edges, ⌘↑/↓ to the document's ends, ⇧ extends; ⌫ ⌦ ⌥⌫
//! ⌘⌫; ⏎; ⌘A; ⌘C ⌘X ⌘V; ⌘Z ⇧⌘Z; Tab; Esc. The chords below have no
//! text-system command; the view takes them from the key press
//! (`EditorPolicy::markdown_chord`, by default [`chord`] over
//! [`Chord::DEFAULTS`]; a host that rebinds keys names chords by
//! [`Chord::id`]).
//! ⌘E (Rendered ↔ Source) and ⌘K (the palette) are the host's. Find takes
//! the code view's keys (`CodePolicy::chord`: [`stencil_code::keys`]' ⌘F, ⌘G /
//! ⇧⌘G, Use Selection for Find) and its bar, over the text the view draws
//! (`super::find`).
//!
//! | Keys | Rendered Markdown |
//! |---|---|
//! | ⌘B / ⌘I / ⇧⌘X | bold / italic / strikethrough: wrap or unwrap the selection; at a caret, the next typed text |
//! | `` ` `` `*` `_` `~` over a selection | wrap it in code / emphasis / strikethrough |
//! | ⇧⌘K | the link card: edit the link at the caret, or link the selection |
//! | ⏎ | split the block (lists continue, an empty item outdents or ends the list); in a table, the cell below (a new row past the last); on a selected atom, its source |
//! | ⇧⏎ | a hard break |
//! | Tab / ⇧Tab (on touch, the key strip's ⇥ / ⇤) | nest / lift a list item; in a table, the next / previous cell (a new row past the last) |
//! | ⌫ at a block's start | a heading, list item or quote becomes text; text joins the block before, or selects it when it is a figure |
//! | ⌘F (⌥⌘F too) | find in the drawn text (no replace) |
//! | ⌘G / ⇧⌘G, ⏎ / ⇧⏎ in the find field | next / previous match |
//! | Esc | one layer: menu or popover, the slash menu, the find bar, then block selection; with nothing open, select the block |
//! | ⇧↑ / ⇧↓ in block selection | extend it by a block |
//! | ⌥↑ / ⌥↓ | move the block (or the selected blocks) up / down |
//! | ⌘D in block selection | duplicate the block |
//! | ⌫ / ⌘C / ⌘X in block selection | delete / copy / cut the blocks' Markdown |
//! | `/` at an empty block or after a space | the slash menu (↑↓ ⏎ Esc, type to filter) |
//! | ⌘-click a link | open it (⌥⌘ beside); `#slug` scrolls to the heading |
//!
//! Pointer: click places the caret, drag selects, double-click words,
//! triple-click the block, ⇧-click extends; a press in the left margin
//! selects blocks; the handle (`⋮⋮`, hover or the caret's block on touch)
//! drags a block or opens its menu, `+` adds a block below; a task box
//! toggles; math, diagrams and HTML open their source on click; the
//! secondary button opens the context menu.

use std::{collections::HashMap, sync::LazyLock};

use stencil_macros::keymap;
use stencil_ui::{KeyPress, Shortcut};

/// A Markdown chord ([`chord`]), named in a host's keymap by [`Chord::id`]
/// (`bold`).
#[keymap]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chord {
	/// ⌘B.
	#[key(keys = ["cmd+b"])]
	Bold,
	/// ⌘I.
	#[key(keys = ["cmd+i"])]
	Italic,
	/// ⇧⌘X.
	#[key(id = "strikethrough", keys = ["shift+cmd+x"])]
	Strike,
	/// ⇧⌘K.
	#[key(keys = ["shift+cmd+k"])]
	Link,
	/// ⌥↑ (false) / ⌥↓ (true).
	#[key(of = false, id = "move_block_up", keys = ["alt+up"])]
	#[key(of = true, id = "move_block_down", keys = ["alt+down"])]
	MoveBlock(bool),
	/// ⌘D (block selection).
	#[key(id = "duplicate_block", keys = ["cmd+d"])]
	Duplicate,
	/// ⇧Tab.
	#[key(keys = ["shift+tab"])]
	Outdent,
	/// ⇧⏎.
	#[key(keys = ["shift+enter"])]
	HardBreak,
	/// ⇧↑ (false) / ⇧↓ (true) in block selection.
	#[key(of = false, id = "extend_blocks_up", keys = ["shift+up"])]
	#[key(of = true, id = "extend_blocks_down", keys = ["shift+down"])]
	ExtendBlocks(bool),
}

/// The Markdown chord `press` presses under [`Chord::DEFAULTS`], if any.
pub fn chord(press: &KeyPress) -> Option<Chord> {
	static KEYS: LazyLock<HashMap<Shortcut, Chord>> = LazyLock::new(|| {
		Chord::DEFAULTS
			.iter()
			.map(|&(keys, c)| (keys.parse().expect("default Markdown chords parse"), c))
			.collect()
	});
	Shortcut::pressed(press).find_map(|chord| KEYS.get(&chord).copied())
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Key, KeyPress, Modifiers, Shortcut};

	use super::{Chord, chord};

	#[test]
	fn the_palette_and_mode_chords_stay_the_hosts() {
		let meta = Modifiers { primary: true, ..Modifiers::default() };
		assert_eq!(chord(&KeyPress::new(Key::Char('k'), meta)), None, "⌘K is the palette");
		assert_eq!(chord(&KeyPress::new(Key::Char('e'), meta)), None, "⌘E toggles the mode");
		assert_eq!(
			chord(&KeyPress::new(Key::Char('k'), Modifiers { shift: true, ..meta })),
			Some(Chord::Link)
		);
		assert_eq!(chord(&KeyPress::new(Key::Char('B'), meta)), Some(Chord::Bold));
	}

	#[test]
	fn every_default_parses_and_binds_one_chord() {
		let mut seen = Vec::new();
		for &(keys, _) in Chord::DEFAULTS {
			let shortcut: Shortcut = keys.parse().expect(keys);
			assert!(!seen.contains(&shortcut), "{keys} is bound twice");
			seen.push(shortcut);
		}
	}
}
