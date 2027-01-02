//! Key bindings and the editor's default keymap.
//!
//! Chords are named by key names (`Mod-Shift-z`, `Alt-ArrowUp`,
//! `Backspace`). The default keymap is the core keymap and every block's
//! and mark's shortcuts, in priority order; the old editor's chord ids
//! stay available for hosts that rebind keys, and a table maps the
//! platform's editing commands to key names.
//!
//! A chord may have several bindings; they run in order and the first
//! command returning true wins. [`Keymap::new`] lists every default
//! binding in that order.

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use stencil_ui::{EditCommand, Key, KeyPress, Modifiers, Shortcut};

use crate::edit::{
	commands::{self, Cx, Dir, Layout, base, blocks, core, first, list},
	model::{MarkType, Node, NodeType},
	state::{EditorState, Selection, Transaction, find_gap_cursor_from},
};

/// A key chord ([`stencil_ui::Shortcut`]: a key and the modifiers held).
pub type Chord = Shortcut;

/// A bound command.
pub type Handler = Box<dyn Fn(&mut Cx<'_>) -> bool + Send + Sync>;

/// Why a key name does not parse.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChordError {
	/// The name has no key part.
	#[error("{}", stencil_i18n::tr!("chord.empty", name = format!("{:?}", .0)))]
	Empty(String),
	/// A part before the key is not a modifier.
	#[error(
		"{}",
		stencil_i18n::tr!("chord.modifier", name = format!("{:?}", .0), modifier = format!("{:?}", .1))
	)]
	Modifier(String, String),
	/// The key part is not a key this editor knows.
	#[error(
		"{}",
		stencil_i18n::tr!("chord.key", name = format!("{:?}", .0), key = format!("{:?}", .1))
	)]
	Key(String, String),
}

/// Parses a key name.
///
/// A name is `-`-joined modifiers (`Mod`, `Cmd`/`Meta`/`m`,
/// `Ctrl`/`Control`/`c`, `Alt`/`a`, `Shift`/`s`) and a key (`Enter`,
/// `Backspace`, `ArrowUp`, `Space`, a character…). `Mod` is the command
/// key, which hosts report as `primary`: ⌘ on macOS (`mac`), Ctrl elsewhere,
/// where `Ctrl` is that key too and `Cmd` the Super key (`secondary`). A
/// letter is matched case-insensitively (keys report letters in lower case
/// with Shift as a modifier), so `Mod-B` is `Mod-b`.
///
/// # Errors
///
/// [`ChordError`] for a name with no key, an unknown modifier or key.
pub fn parse_chord(name: &str, mac: bool) -> Result<Chord, ChordError> {
	// The key is the last part; `-` itself is a key (`Mod--`).
	let (mods_part, key_part) = if let Some(rest) = name.strip_suffix("--") {
		(rest, "-")
	} else if name == "-" {
		("", "-")
	} else {
		match name.rfind('-') {
			Some(i) => (&name[..i], &name[i + 1..]),
			None => ("", name),
		}
	};
	if key_part.is_empty() {
		return Err(ChordError::Empty(name.to_owned()));
	}
	let mut mods = Modifiers::default();
	for m in mods_part.split('-').filter(|m| !m.is_empty()) {
		match m {
			"Mod" => mods.primary = true,
			"Cmd" | "Meta" | "m" if mac => mods.primary = true,
			"Cmd" | "Meta" | "m" => mods.secondary = true,
			"Ctrl" | "Control" | "c" if mac => mods.secondary = true,
			"Ctrl" | "Control" | "c" => mods.primary = true,
			"Alt" | "a" => mods.alt = true,
			"Shift" | "s" => mods.shift = true,
			_ => return Err(ChordError::Modifier(name.to_owned(), m.to_owned())),
		}
	}
	let key = match key_part {
		"Enter" => Key::Enter,
		"Escape" | "Esc" => Key::Escape,
		"Tab" => Key::Tab,
		"Backspace" => Key::Backspace,
		"Delete" => Key::Delete,
		"ArrowLeft" | "Left" => Key::Left,
		"ArrowRight" | "Right" => Key::Right,
		"ArrowUp" | "Up" => Key::Up,
		"ArrowDown" | "Down" => Key::Down,
		"Home" => Key::Home,
		"End" => Key::End,
		"PageUp" => Key::PageUp,
		"PageDown" => Key::PageDown,
		"Space" | " " => Key::Space,
		k => {
			let mut chars = k.chars();
			match (chars.next(), chars.next()) {
				(Some(c), None) => {
					if c.is_uppercase() {
						Key::Char(c.to_lowercase().next().unwrap_or(c))
					} else {
						Key::Char(c)
					}
				},
				_ => return Err(ChordError::Key(name.to_owned(), k.to_owned())),
			}
		},
	};
	Ok(Shortcut { key, mods })
}

/// Commands bound to chords, tried in order.
pub struct Keymap {
	/// The bindings of each chord, in priority order.
	bindings: HashMap<Chord, Vec<Handler>>,
	/// Whether `Mod` is ⌘.
	mac:      bool,
}

impl Keymap {
	/// An empty keymap (`mac`: `Mod` is ⌘).
	pub fn empty(mac: bool) -> Self {
		Self { bindings: HashMap::new(), mac }
	}

	/// The editor's default keymap (see the module docs).
	pub fn new(mac: bool) -> Self {
		let mut k = Self::empty(mac);
		k.add_defaults();
		k
	}

	/// Binds `name` (a key name, [`parse_chord`]) after its existing
	/// bindings.
	///
	/// # Panics
	///
	/// When `name` does not parse (bindings are written in code).
	pub fn bind(
		&mut self,
		name: &str,
		handler: impl Fn(&mut Cx<'_>) -> bool + Send + Sync + 'static,
	) {
		let chord = parse_chord(name, self.mac).unwrap_or_else(|e| panic!("{e}"));
		self
			.bindings
			.entry(chord)
			.or_default()
			.push(Box::new(handler));
	}

	/// Binds `name` before its existing bindings (it runs first).
	///
	/// # Panics
	///
	/// When `name` does not parse.
	pub fn bind_first(
		&mut self,
		name: &str,
		handler: impl Fn(&mut Cx<'_>) -> bool + Send + Sync + 'static,
	) {
		let chord = parse_chord(name, self.mac).unwrap_or_else(|e| panic!("{e}"));
		self
			.bindings
			.entry(chord)
			.or_default()
			.insert(0, Box::new(handler));
	}

	/// Whether anything is bound to `chord`.
	pub fn is_bound(&self, chord: &Chord) -> bool {
		self.bindings.contains_key(chord)
	}

	/// Runs the commands bound to `chord` on `state` until one applies.
	pub fn run_chord(
		&self,
		state: &EditorState,
		chord: &Chord,
		layout: Option<&dyn Layout>,
	) -> Option<Transaction> {
		let handlers = self.bindings.get(chord)?;
		let mut tr = state.tr();
		for h in handlers {
			let cp = tr.checkpoint();
			if h(&mut Cx { tr: &mut tr, dry: false, layout }) {
				return Some(tr);
			}
			tr.rollback(cp);
		}
		None
	}

	/// Handles a key press: tries the chords it may mean
	/// ([`Shortcut::pressed`]) in order; the transaction of the first
	/// command that applies.
	pub fn handle(
		&self,
		state: &EditorState,
		press: &KeyPress,
		layout: Option<&dyn Layout>,
	) -> Option<Transaction> {
		Shortcut::pressed(press).find_map(|chord| self.run_chord(state, &chord, layout))
	}

	/// Handles the key named `name` (a key name, e.g. from
	/// [`edit_command_key`]).
	pub fn handle_name(
		&self,
		state: &EditorState,
		name: &str,
		layout: Option<&dyn Layout>,
	) -> Option<Transaction> {
		let chord = parse_chord(name, self.mac).ok()?;
		self.run_chord(state, &chord, layout)
	}

	/// The default bindings, in effective order.
	fn add_defaults(&mut self) {
		// Backspace right after an input rule restores the typed text, before
		// any block's own Backspace; then a heading's start turns it into
		// text.
		for key in ["Backspace", "Shift-Backspace"] {
			self.bind(key, |cx: &mut Cx<'_>| first(cx, &[&core::undo_input_rule, &heading_backspace]));
		}
		// Priority 1000: Paragraph, Link (exitable mark).
		self.bind("Mod-Alt-0", blocks::set_paragraph);
		self.bind("ArrowRight", mark_exit(MarkType::Link));
		// The old editor's block moves (host-level, before any extension).
		self.bind("Alt-ArrowUp", blocks::move_block(false));
		self.bind("Alt-ArrowDown", blocks::move_block(true));
		self.bind("Shift-ArrowUp", blocks::extend_blocks(false));
		self.bind("Shift-ArrowDown", blocks::extend_blocks(true));
		// Tables and task lists.
		self.bind("Tab", blocks::go_to_next_cell);
		self.bind("Shift-Tab", blocks::go_to_previous_cell);
		self.bind("Enter", blocks::table_enter);
		self.bind("Backspace", blocks::delete_empty_row(-1));
		self.bind("Delete", blocks::delete_empty_row(1));
		self.bind("Mod-Shift-9", list::toggle_task_list);
		// Marks, lists, headings, breaks, gap cursor, code blocks, quotes.
		self.bind("Mod-Shift-s", blocks::toggle_strike);
		self.bind("Mod-Shift-x", blocks::toggle_strike);
		self.bind("Mod-Shift-7", list::toggle_ordered_list);
		// List keymap.
		self.bind("Delete", list::handle_delete);
		self.bind("Mod-Delete", list::handle_delete);
		self.bind("Backspace", list::handle_backspace);
		self.bind("Mod-Backspace", list::handle_backspace);
		self.bind("Tab", list::handle_tab);
		// List item.
		self.bind("Enter", list::split_list_item(None));
		self.bind("Tab", list::sink_list_item);
		self.bind("Shift-Tab", list::lift_list_item);
		self.bind("Mod-i", blocks::toggle_italic);
		for level in 1..=6u8 {
			self.bind(&format!("Mod-Alt-{level}"), blocks::toggle_heading(level));
		}
		self.bind("Mod-Enter", blocks::set_hard_break(true));
		self.bind("Shift-Enter", blocks::set_hard_break(true));
		// Gap cursor.
		self.bind("ArrowLeft", gap_arrow(false, -1));
		self.bind("ArrowRight", gap_arrow(false, 1));
		self.bind("ArrowUp", gap_arrow(true, -1));
		self.bind("ArrowDown", gap_arrow(true, 1));
		// Code block.
		self.bind("Mod-Alt-c", blocks::toggle_code_block(""));
		self.bind("Backspace", blocks::code_block_backspace);
		self.bind("Tab", blocks::code_block_tab);
		self.bind("Shift-Tab", blocks::code_block_shift_tab);
		self.bind("Enter", blocks::code_block_enter);
		self.bind("ArrowUp", blocks::code_block_arrow_up);
		self.bind("ArrowDown", blocks::code_block_arrow_down);
		// Code mark (exitable).
		self.bind("ArrowRight", mark_exit(MarkType::Code));
		self.bind("Mod-e", blocks::toggle_code);
		self.bind("Mod-Shift-8", list::toggle_bullet_list);
		self.bind("Mod-Shift-b", blocks::toggle_blockquote);
		self.bind("Backspace", blocks::blockquote_backspace);
		self.bind("Mod-b", blocks::toggle_bold);
		// Core keymap.
		self.bind("Enter", handle_enter);
		self.bind("Mod-Enter", base::exit_code);
		for key in ["Backspace", "Mod-Backspace", "Shift-Backspace"] {
			self.bind(key, handle_backspace);
		}
		for key in ["Delete", "Mod-Delete"] {
			self.bind(key, handle_delete);
		}
		self.bind("Mod-a", base::select_all);
		if self.mac {
			self.bind("Ctrl-h", handle_backspace);
			self.bind("Alt-Backspace", handle_backspace);
			self.bind("Ctrl-d", handle_delete);
			self.bind("Ctrl-Alt-Backspace", handle_delete);
			self.bind("Alt-Delete", handle_delete);
			self.bind("Alt-d", handle_delete);
			self.bind("Ctrl-a", base::select_textblock_start);
			self.bind("Ctrl-e", base::select_textblock_end);
		}
	}
}

/// Core Backspace (`core/src/extensions/keymap.ts`): undo the
/// input rule just applied, turn an empty first textblock into a
/// paragraph, delete the selection, join backward, select the node before.
pub fn handle_backspace(cx: &mut Cx<'_>) -> bool {
	first(cx, &[
		&core::undo_input_rule,
		&clear_empty_first_block,
		&core::delete_selection,
		&|cx: &mut Cx<'_>| without_layout(cx, base::join_backward),
		&|cx: &mut Cx<'_>| without_layout(cx, base::select_node_backward),
	])
}

/// Backspace at the start of a heading turns it into a paragraph.
///
/// Any heading, empty or not, keeps its text and the caret; the next
/// Backspace then joins or lifts as usual. List items and quotes
/// already turn into text on the first Backspace the same way.
pub fn heading_backspace(cx: &mut Cx<'_>) -> bool {
	let sel = cx.selection();
	let Some(pos) = sel.cursor() else {
		return false;
	};
	let rp = cx.tr.doc().resolve(pos);
	if rp.parent().kind() != NodeType::Heading || rp.parent_offset() != 0 {
		return false;
	}
	base::set_block_type(NodeType::Paragraph, None)(cx)
}

/// Runs `cmd` without the layout, so it takes its position-based branch
/// (the core Backspace and Delete chains decide by positions only).
fn without_layout(cx: &mut Cx<'_>, cmd: commands::Command) -> bool {
	let layout = cx.layout.take();
	let applied = cmd(cx);
	cx.layout = layout;
	applied
}

/// The second step of [`handle_backspace`]: an empty textblock at the
/// start of the document (or alone in an isolating parent) that is not a
/// paragraph is cleared to one.
fn clear_empty_first_block(cx: &mut Cx<'_>) -> bool {
	let sel = cx.selection();
	let doc = cx.doc();
	let anchor = sel.ranchor(&doc);
	let pos = anchor.pos();
	let parent = anchor.parent();
	let parent_pos = if parent.is_textblock() && pos > 0 {
		doc.resolve(pos - 1)
	} else {
		anchor.clone()
	};
	let isolating = parent_pos.parent().kind().spec().isolating;
	let start = pos - anchor.parent_offset();
	let at_start = if isolating && parent_pos.parent().child_count() == 1 {
		start == pos
	} else {
		Selection::at_start(&doc).from() == pos
	};
	if !sel.empty()
		|| !parent.is_textblock()
		|| !parent.text_content().is_empty()
		|| !at_start
		|| parent.kind() == NodeType::Paragraph
	{
		return false;
	}
	core::clear_nodes(cx)
}

/// Core Delete: delete the selection, the current empty node,
/// join forward, select the node after.
pub fn handle_delete(cx: &mut Cx<'_>) -> bool {
	first(cx, &[
		&core::delete_selection,
		&core::delete_current_node,
		&|cx: &mut Cx<'_>| without_layout(cx, base::join_forward),
		&|cx: &mut Cx<'_>| without_layout(cx, base::select_node_forward),
	])
}

/// Core Enter: a newline in code, a paragraph next to a selected
/// block, lift an empty block, split the block keeping its marks.
pub fn handle_enter(cx: &mut Cx<'_>) -> bool {
	first(cx, &[
		&base::newline_in_code,
		&base::create_paragraph_near,
		&base::lift_empty_block,
		&core::split_block(true),
	])
}

/// Leaving an exitable mark (→ at the end of a textblock ending in the
/// mark): what is typed next goes outside it.
///
/// The stored marks drop it, and the next → moves on. Tiptap types a space
/// outside the mark instead, which here would write it into the file: an
/// arrow key never edits.
pub fn mark_exit(kind: MarkType) -> impl Fn(&mut Cx<'_>) -> bool + Send + Sync + 'static {
	move |cx| {
		let doc = cx.doc();
		let from = cx.selection().rfrom(&doc);
		if from.pos() != from.end(from.depth()) {
			return false;
		}
		let marks = cx
			.tr
			.stored_marks()
			.cloned()
			.unwrap_or_else(|| from.marks());
		let Some(mark) = marks.get(kind).cloned() else {
			return false;
		};
		if !cx.dry {
			cx.tr.remove_stored_mark(&mark);
		}
		true
	}
}

/// The gap cursor's arrow keys.
///
/// From a text caret at its textblock's edge (per the layout), or from a
/// node selection or gap cursor, move to the next gap cursor position.
pub fn gap_arrow(vertical: bool, dir: i8) -> impl Fn(&mut Cx<'_>) -> bool + Send + Sync + 'static {
	let side = match (vertical, dir > 0) {
		(true, true) => Dir::Down,
		(true, false) => Dir::Up,
		(false, true) => Dir::Right,
		(false, false) => Dir::Left,
	};
	move |cx| {
		let doc = cx.doc();
		let sel = cx.selection();
		let mut start = if dir > 0 {
			sel.rto(&doc)
		} else {
			sel.rfrom(&doc)
		};
		let mut must_move = sel.empty();
		if sel.is_text() {
			if cx.end_of_textblock(side) != Some(true) || start.depth() == 0 {
				return false;
			}
			must_move = false;
			let d = start.depth();
			start = doc.resolve(if dir > 0 {
				start.after(d)
			} else {
				start.before(d)
			});
		}
		let Some(found) = find_gap_cursor_from(&start, dir, must_move) else {
			return false;
		};
		if !cx.dry {
			cx.tr
				.set_selection(Selection::gap(found))
				.scroll_into_view();
		}
		true
	}
}

/// A command the host can bind by the old editor's chord id.
pub enum ChordAction {
	/// Run this command.
	Run(Handler),
	/// Open the link card (host UI).
	LinkCard,
}

/// The command for one of the old editor's chord ids.
///
/// The ids are `bold`, `italic`, `strikethrough`, `link`, `move_block_up`,
/// `move_block_down`, `duplicate_block`, `outdent`, `hard_break`,
/// `extend_blocks_up` and `extend_blocks_down`, so a host keymap that
/// rebinds them keeps working.
pub fn chord_action(id: &str) -> Option<ChordAction> {
	let run = |h: Handler| Some(ChordAction::Run(h));
	match id {
		"bold" => run(Box::new(blocks::toggle_bold)),
		"italic" => run(Box::new(blocks::toggle_italic)),
		"strikethrough" => run(Box::new(blocks::toggle_strike)),
		"link" => Some(ChordAction::LinkCard),
		"move_block_up" => run(Box::new(blocks::move_block(false))),
		"move_block_down" => run(Box::new(blocks::move_block(true))),
		"duplicate_block" => run(Box::new(blocks::duplicate_block)),
		"outdent" => run(Box::new(|cx: &mut Cx<'_>| {
			first(cx, &[&blocks::go_to_previous_cell, &list::lift_list_item])
		})),
		"hard_break" => run(Box::new(blocks::set_hard_break(true))),
		"extend_blocks_up" => run(Box::new(blocks::extend_blocks(false))),
		"extend_blocks_down" => run(Box::new(blocks::extend_blocks(true))),
		_ => None,
	}
}

/// The key name a platform editing command presses.
///
/// `None`: the view handles it itself, as browsers do motion, clipboard
/// and undo. The view runs the keymap with this name first and falls back
/// to its own
/// behavior when no command applies.
pub const fn edit_command_key(cmd: EditCommand, mac: bool) -> Option<&'static str> {
	Some(match cmd {
		EditCommand::DeleteBackward => "Backspace",
		EditCommand::DeleteForward => "Delete",
		EditCommand::DeleteWordBackward => {
			if mac {
				"Alt-Backspace"
			} else {
				"Ctrl-Backspace"
			}
		},
		EditCommand::DeleteWordForward => {
			if mac {
				"Alt-Delete"
			} else {
				"Ctrl-Delete"
			}
		},
		EditCommand::DeleteToLineStart => "Mod-Backspace",
		EditCommand::DeleteToLineEnd => "Mod-Delete",
		EditCommand::InsertNewline => "Enter",
		EditCommand::InsertTab => "Tab",
		EditCommand::SelectAll => "Mod-a",
		EditCommand::Cancel => "Escape",
		EditCommand::MoveLeft { extend: false } => "ArrowLeft",
		EditCommand::MoveRight { extend: false } => "ArrowRight",
		EditCommand::MoveUp { extend: false } => "ArrowUp",
		EditCommand::MoveDown { extend: false } => "ArrowDown",
		EditCommand::MoveUp { extend: true } => "Shift-ArrowUp",
		EditCommand::MoveDown { extend: true } => "Shift-ArrowDown",
		_ => return None,
	})
}

/// Wraps a text selection in the mark `text` stands for.
///
/// The old editor wrapped selections typed over with `` ` `` (code), `*`
/// and `_` (emphasis) and `~` (strikethrough). The transaction, else
/// `None` (the text is typed normally).
pub fn wrap_selection(state: &EditorState, text: &str) -> Option<Transaction> {
	let kind = match text {
		"`" => MarkType::Code,
		"*" | "_" => MarkType::Em,
		"~" => MarkType::Strike,
		_ => return None,
	};
	let sel = state.selection;
	if !sel.is_text() || sel.empty() || in_code(&state.doc, sel) {
		return None;
	}
	commands::run(state, core::toggle_mark(crate::edit::model::Mark::new(kind), false), None)
}

/// Whether the selection starts in a code block.
fn in_code(doc: &Node, sel: Selection) -> bool {
	sel.rfrom(doc).parent().kind().is_code()
}
