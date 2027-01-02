//! The old editor's keys, input rules and pointer behaviors, driven through
//! the host's input path (key presses, the text system's commands, pointer
//! events) and checked against the Markdown they leave and where the
//! selection lands (source offsets).

use stencil_code::OpenTarget;
use stencil_ui::{EditCommand, InputEvent, Key, Modifiers, Pointer, PointerButton};

use super::{super::view_input, App, app, frame, goto};

/// A frame 1.5 s after the last (each step its own undo group).
fn next(app: &mut App) {
	let now = app.ui.now + 1500.0;
	frame(app, now);
}

/// Modifiers: ⌘, ⇧, ⌥.
const fn mods(meta: bool, shift: bool, alt: bool) -> Modifiers {
	Modifiers { primary: meta, shift, alt, secondary: false, alt_right: false }
}

/// Presses `key` with `mods`.
fn chord(app: &mut App, key: Key, mods: Modifiers) {
	let physical = Default::default();
	app.send(InputEvent::KeyDown { key, mods, repeat: false, physical });
	app.send(InputEvent::KeyUp { key, mods, physical });
	next(app);
}

/// The text system's command `c` (arrows, deletions, Esc).
fn cmd(app: &mut App, c: EditCommand) {
	app.send(InputEvent::Command(c));
	next(app);
}

/// Types `s` a character at a time (⏎ for `\n`), as a keyboard does.
fn typed(app: &mut App, s: &str) {
	for ch in s.chars() {
		if ch == '\n' {
			app.key(Key::Enter);
		} else {
			app.type_text(&ch.to_string());
		}
		next(app);
	}
}

/// `s` without its final line breaks (whether the writer ends a document
/// it grew with one is not what these tests check).
fn body(s: &str) -> &str {
	s.trim_end_matches('\n')
}

/// Selects source offsets `anchor..head`.
fn select(app: &mut App, anchor: usize, head: usize) {
	app.with(|md, ui, _| md.select(ui, anchor, head));
	next(app);
}

/// The selection as source offsets.
fn sel(app: &mut App) -> (usize, usize) {
	let s = app.md().selection();
	(s.anchor, s.head)
}

/// Clicks `clicks` times at source offset `at` with `mods`.
fn click_at(app: &mut App, at: usize, clicks: u32, mods: Modifiers) {
	let (x, y) = app.with(|md, ui, _| {
		let pos = md.editor.pos_of(at);
		let r = md.editor.coords_at_pos(ui, pos, 1).expect("on screen");
		(r.x + 1.0, r.y + r.h / 2.0)
	});
	let (pointer, button) = (Pointer::MOUSE, PointerButton::Primary);
	app.send(InputEvent::PointerDown { x, y, button, clicks, pointer, mods });
	app.send(InputEvent::PointerUp { x, y, button, pointer, mods });
	next(app);
}

#[test]
fn every_shown_syntax_makes_its_block_and_backspace_gives_it_back() {
	// (typed, the Markdown after typing `y`, the Markdown after ⌫ instead)
	let rules: &[(&str, &str, &str)] = &[
		("# ", "# y", "\\# "),
		("###### ", "###### y", "\\###### "),
		("- ", "- y", "\\- "),
		("* ", "* y", "\\* "),
		("+ ", "+ y", "\\+ "),
		("1. ", "1. y", "1\\. "),
		("1) ", "1) y", "1\\) "),
		("[ ] ", "- [ ] y", "[ \\] "),
		("[x] ", "- [x] y", "[x\\] "),
		("- [ ] ", "- [ ] y", "- [ \\] "),
		("> ", "> y", "\\> "),
		("> [!NOTE] ", "> [!NOTE]\n> y", "> [!NOTE\\] "),
		("> [!TIP] ", "> [!TIP]\n> y", "> [!TIP\\] "),
		("> [!IMPORTANT] ", "> [!IMPORTANT]\n> y", "> [!IMPORTANT\\] "),
		("> [!WARNING] ", "> [!WARNING]\n> y", "> [!WARNING\\] "),
		("> [!CAUTION] ", "> [!CAUTION]\n> y", "> [!CAUTION\\] "),
		("```rust ", "```rust\ny\n```", "\\`\\`\\`rust "),
		("```rust\n", "```rust\ny\n```", "\\`\\`\\`rust\n"),
		("$$\nx\n$$", "$$\nx\n$$\n\ny", "\\$\\$\n\nx\n\n\\$\\$"),
		("---", "---\n\ny", "\\---"),
		("![alt](src)", "![alt](src)y", "![alt\\](src)"),
		("| a | b |\n", "| a | b |\n| --- | --- |\n| y |  |", "| a | b |\n"),
		("**x**", "**x**y", "\\*\\*x\\*\\*"),
		("*x*", "*x*y", "\\*x\\*"),
		("_x_", "*x*y", "\\_x\\_"),
		("~~x~~", "~~x~~y", "\\~\\~x\\~\\~"),
		("`x`", "`x`y", "\\`x\\`"),
		("$$x$$", "$x$y", "\\$\\$x\\$\\$"),
	];
	for &(syntax, made, back) in rules {
		let mut a = app("");
		typed(&mut a, syntax);
		typed(&mut a, "y");
		assert_eq!(body(&a.text()), made, "{syntax:?} then `y`");
		let mut b = app("");
		typed(&mut b, syntax);
		b.key(Key::Backspace);
		next(&mut b);
		assert_eq!(body(&b.text()), body(back), "{syntax:?} then ⌫");
	}
}

#[test]
fn mark_chords_and_wrapping_characters_format_the_selection() {
	let text = "one two three\n";
	for (key, m, made) in [
		(Key::Char('b'), mods(true, false, false), "one **two** three\n"),
		(Key::Char('i'), mods(true, false, false), "one *two* three\n"),
		(Key::Char('x'), mods(true, true, false), "one ~~two~~ three\n"),
	] {
		let mut a = app(text);
		select(&mut a, 4, 7);
		chord(&mut a, key, m);
		assert_eq!(a.text(), made, "{key:?}");
		chord(&mut a, key, m);
		assert_eq!(a.text(), text, "{key:?} again unwraps");
	}
	for (ch, made) in [
		("`", "one `two` three\n"),
		("*", "one *two* three\n"),
		("_", "one *two* three\n"),
		("~", "one ~~two~~ three\n"),
	] {
		let mut a = app(text);
		select(&mut a, 4, 7);
		typed(&mut a, ch);
		assert_eq!(a.text(), made, "{ch} over a selection");
	}
}

#[test]
fn enter_tab_and_backspace_shape_blocks() {
	let table = "| a | b |\n| - | - |\n| c | d |\n";
	// (text, caret, steps, the Markdown after)
	type Step = fn(&mut App);
	let cases: &[(&str, usize, &[Step], &str)] = &[
		("- one\n", 5, &[|a| typed(a, "\nx")], "- one\n- x\n"),
		("- one\n", 5, &[|a| typed(a, "\n\nx")], "- one\n\nx"),
		("- one\n- two\n", 11, &[|a| a.key(Key::Tab)], "- one\n  - two\n"),
		(
			"- one\n  - two\n",
			13,
			&[|a| chord(a, Key::Tab, mods(false, true, false))],
			"- one\n- two\n",
		),
		(
			"one\n",
			3,
			&[|a| chord(a, Key::Enter, mods(false, true, false)), |a| typed(a, "x")],
			"one\\\nx\n",
		),
		(
			table,
			23,
			&[|a| a.key(Key::Tab), |a| typed(a, "x")],
			"| a | b |\n| --- | --- |\n| c | x |\n",
		),
		(
			table,
			27,
			&[|a| a.key(Key::Tab), |a| typed(a, "x")],
			"| a | b |\n| --- | --- |\n| c | d |\n| x |  |\n",
		),
		(table, 3, &[|a| typed(a, "\nx")], "| a | b |\n| --- | --- |\n| cx | d |\n"),
		("# Head\n", 2, &[|a| a.key(Key::Backspace)], "Head\n"),
		("one\n\n# Head\n", 7, &[|a| a.key(Key::Backspace)], "one\n\nHead\n"),
		("> quo\n", 2, &[|a| a.key(Key::Backspace)], "quo\n"),
		("- one\n", 2, &[|a| a.key(Key::Backspace)], "one\n"),
		("one\n\ntwo\n", 5, &[|a| a.key(Key::Backspace)], "onetwo\n"),
		("one\n\ntwo\n", 0, &[|a| chord(a, Key::Down, mods(false, false, true))], "two\n\none\n"),
		("one\n\ntwo\n", 5, &[|a| chord(a, Key::Up, mods(false, false, true))], "two\n\none\n"),
	];
	for &(text, at, steps, made) in cases {
		let mut a = app(text);
		goto(&mut a, at);
		next(&mut a);
		for step in steps {
			step(&mut a);
			next(&mut a);
		}
		assert_eq!(body(&a.text()), body(made), "{text:?} at {at}");
	}
}

#[test]
fn arrows_move_over_visible_text_and_words_lines_and_ends() {
	let f = false;
	let cases: &[(&str, usize, EditCommand, (usize, usize))] = &[
		// Hidden syntax is never a stop.
		("a **bold** b\n", 1, EditCommand::MoveRight { extend: f }, (2, 2)),
		("a **bold** b\n", 2, EditCommand::MoveRight { extend: f }, (5, 5)),
		("a **bold** b\n", 4, EditCommand::MoveLeft { extend: f }, (1, 1)),
		// → onto an image atom selects it.
		("a ![alt](src) b\n", 2, EditCommand::MoveRight { extend: f }, (2, 13)),
		("one two three\n", 0, EditCommand::MoveWordRight { extend: f }, (3, 3)),
		("one two three\n", 13, EditCommand::MoveWordLeft { extend: f }, (8, 8)),
		("one two three\n", 7, EditCommand::MoveLineStart { extend: f }, (0, 0)),
		("one two three\n", 3, EditCommand::MoveLineEnd { extend: f }, (13, 13)),
		("one two three\n", 3, EditCommand::MoveLineEnd { extend: true }, (3, 13)),
		("one\n\ntwo\n", 7, EditCommand::MoveDocStart { extend: f }, (0, 0)),
		("one\n\ntwo\n", 0, EditCommand::MoveDocEnd { extend: f }, (8, 8)),
		("one\n\ntwo\n", 1, EditCommand::MoveDown { extend: f }, (6, 6)),
		("one\n\ntwo\n", 6, EditCommand::MoveUp { extend: f }, (1, 1)),
		("one\n\ntwo\n", 2, EditCommand::SelectAll, (0, 8)),
	];
	for &(text, at, c, want) in cases {
		let mut a = app(text);
		goto(&mut a, at);
		cmd(&mut a, c);
		assert_eq!(sel(&mut a), want, "{c:?} at {at} in {text:?}");
	}
	let deletions: &[(usize, EditCommand, &str)] = &[
		(0, EditCommand::DeleteForward, "ne two three\n"),
		(7, EditCommand::DeleteWordBackward, "one  three\n"),
		(4, EditCommand::DeleteToLineEnd, "one \n"),
	];
	for &(at, c, made) in deletions {
		let mut a = app("one two three\n");
		goto(&mut a, at);
		cmd(&mut a, c);
		assert_eq!(a.text(), made, "{c:?} at {at}");
	}
}

/// Blocks drawn as one unit, whose source is not on screen.
const UNITS: [&str; 2] = [
	"<figure>\n  <img src=\"a.png\" alt=\"A station\">\n  <figcaption>A station at \
	 dusk</figcaption>\n</figure>",
	"```mermaid\ngraph TD\n  A --> B\n```",
];

#[test]
fn keys_stop_once_at_a_block_drawn_as_a_unit() {
	let f = false;
	for block in UNITS {
		let text = format!("Before\n\n{block}\n\n{block}\n\nAfter\n");
		let starts = [8, 8 + block.len() + 2];
		let (before, after) = (6, text.len() - 6);
		for (from, stops, beyond, keys) in [
			(before, starts, after..=after + 5, [
				EditCommand::MoveRight { extend: f },
				EditCommand::MoveWordRight { extend: f },
				EditCommand::MoveDown { extend: f },
			]),
			(after, [starts[1], starts[0]], 0..=before, [
				EditCommand::MoveLeft { extend: f },
				EditCommand::MoveWordLeft { extend: f },
				EditCommand::MoveUp { extend: f },
			]),
		] {
			for key in keys {
				let mut a = app(&text);
				goto(&mut a, from);
				for stop in stops {
					cmd(&mut a, key);
					let selection = a.md().editor.state().selection;
					assert!(selection.is_node(), "{key:?}: {selection:?} by {block:?}");
					let (at, _) = sel(&mut a);
					assert!((stop..stop + block.len()).contains(&at), "{key:?} by {block:?}: {at}");
				}
				cmd(&mut a, key);
				let (anchor, head) = sel(&mut a);
				assert!(anchor == head && beyond.contains(&head), "{key:?} past {block:?}: {head}");
			}
		}
		// Extending a selection passes over them.
		for (from, key, beyond) in [
			(before, EditCommand::MoveWordRight { extend: true }, after),
			(after, EditCommand::MoveWordLeft { extend: true }, before),
		] {
			let mut a = app(&text);
			goto(&mut a, from);
			cmd(&mut a, key);
			assert_eq!(sel(&mut a), (from, beyond), "{key:?} over {block:?}");
		}
		// ↓ leaves a code block its own way.
		let mut a = app(&format!("```\ncode\n```\n\n{block}\n"));
		goto(&mut a, 8);
		cmd(&mut a, EditCommand::MoveDown { extend: f });
		let selection = a.md().editor.state().selection;
		assert!(selection.is_node(), "{selection:?} from code to {block:?}");
		// So does ↑ a formula open for editing.
		let mut a = app(&format!("{block}\n\n$$\nx\n$$\n"));
		cmd(&mut a, EditCommand::MoveDocStart { extend: f });
		for (key, in_formula) in
			[(EditCommand::MoveDown { extend: f }, true), (EditCommand::MoveUp { extend: f }, false)]
		{
			cmd(&mut a, key);
			cmd(&mut a, key);
			let selection = a.md().editor.state().selection;
			assert_eq!(selection.is_text(), in_formula, "{key:?}: {selection:?} by {block:?}");
			assert!(!selection.is_gap(), "{key:?} passes {block:?}");
		}
	}
}

/// Whether the caret is in a unit's source, where it does not show.
fn lost(app: &mut App) -> bool {
	app.with(|md, ui, _| {
		let caret = md.editor.state().selection.cursor().is_some();
		caret && md.editor.caret_rect(ui).is_none_or(|r| r.h == 0.0)
	})
}

#[test]
fn a_key_selects_the_unit_the_host_put_the_caret_in() {
	let f = false;
	for block in UNITS {
		for key in [
			EditCommand::MoveRight { extend: f },
			EditCommand::MoveWordLeft { extend: f },
			EditCommand::MoveDown { extend: f },
		] {
			let (mut a, at) = (app(block), block.len() / 2);
			goto(&mut a, at);
			assert!(lost(&mut a), "in {block:?}");
			cmd(&mut a, key);
			let selection = a.md().editor.state().selection;
			assert!(selection.is_node(), "{key:?}: {selection:?} in {block:?}");
			// A range there, as find selects a match.
			select(&mut a, at, at + 1);
			assert_eq!(sel(&mut a), (at, at + 1), "in {block:?}");
			cmd(&mut a, key);
			let selection = a.md().editor.state().selection;
			assert!(selection.is_node(), "{key:?} from a range: {selection:?} in {block:?}");
		}
		// So do one that would not move it, and a deletion that would join its
		// source with the text beside it.
		let text = format!("Before\n\n{block}\n\nAfter\n");
		for (at, key) in [
			(8, EditCommand::MoveLineStart { extend: f }),
			(8, EditCommand::DeleteBackward),
			(8 + block.len(), EditCommand::DeleteForward),
		] {
			let mut a = app(&text);
			goto(&mut a, at);
			assert!(lost(&mut a), "at {at} of {text:?}");
			cmd(&mut a, key);
			assert_eq!(a.text(), text, "{key:?}");
			assert!(a.md().editor.state().selection.is_node(), "{key:?} in {block:?}");
		}
	}
}

#[test]
fn typing_at_the_ends_of_a_document_keeps_the_unit_there() {
	let f = false;
	for block in UNITS {
		for (key, typed_x) in [
			(EditCommand::MoveDocStart { extend: f }, format!("x\n\n{block}")),
			(EditCommand::MoveDocEnd { extend: f }, format!("{block}\n\nx")),
		] {
			let mut a = app(block);
			cmd(&mut a, key);
			// As Source mode gives it back.
			let (anchor, head) = sel(&mut a);
			select(&mut a, anchor, head);
			assert!(!lost(&mut a), "{key:?}, selected again");
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "{key:?}");
			// The caret an undo restores is there again, not in the source.
			cmd(&mut a, EditCommand::Undo);
			assert_eq!(a.text(), block);
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "{key:?}, undone");
			// Nor is the one deleting the line leaves.
			cmd(&mut a, EditCommand::DeleteBackward);
			cmd(&mut a, EditCommand::DeleteBackward);
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "{key:?}, deleted");
		}
		let mut a = app("");
		a.send(InputEvent::Paste(block.to_owned()));
		next(&mut a);
		typed(&mut a, "x");
		assert_eq!(body(&a.text()), format!("{block}\n\nx"), "pasted");
		// Nor does what is typed next replace one pasted before text.
		let mut a = app("Before\n\nAfter\n");
		select(&mut a, 0, 6);
		a.send(InputEvent::Paste(block.to_owned()));
		next(&mut a);
		typed(&mut a, "x");
		assert_eq!(body(&a.text()), format!("{block}\n\nxAfter"), "pasted before text");
		// From a formula open for editing, which leaving it closes.
		let text = format!("$$\nx^2\n$$\n\n{block}");
		let mut a = app(&text);
		cmd(&mut a, EditCommand::MoveDocEnd { extend: f });
		cmd(&mut a, EditCommand::MoveUp { extend: f });
		cmd(&mut a, EditCommand::MoveUp { extend: f });
		assert!(a.md().editor.state().selection.is_text(), "in the formula");
		cmd(&mut a, EditCommand::MoveDocEnd { extend: f });
		typed(&mut a, "x");
		assert_eq!(body(&a.text()), format!("{text}\n\nx"));
	}
}

#[test]
fn deleting_beside_a_unit_selects_it_then_deletes_it() {
	for block in UNITS {
		let text = format!("Before\n\n{block}\n\nAfter\n");
		for (at, key) in [(text.len() - 6, Key::Backspace), (6, Key::Delete)] {
			let mut a = app(&text);
			goto(&mut a, at);
			chord(&mut a, key, Modifiers::default());
			assert!(a.md().editor.state().selection.is_node(), "{key:?} by {block:?}");
			assert_eq!(a.text(), text, "{key:?} changes nothing yet");
			chord(&mut a, key, Modifiers::default());
			assert_eq!(a.text(), "Before\n\nAfter\n", "{key:?}");
		}
		// The one ending a list's last item, which ⌫ after the list joins.
		let text = format!("- One\n\n  {}\n\nAfter\n", block.replace('\n', "\n  "));
		let mut a = app(&text);
		goto(&mut a, text.len() - 6);
		chord(&mut a, Key::Backspace, Modifiers::default());
		assert!(a.md().editor.state().selection.is_node(), "in a list: {block:?}");
		assert_eq!(a.text(), text, "in a list");
		// The one below a list whose last item is empty, which ⌦ there joins.
		let mut a = app(&format!("- One\n- Two\n  - x\n\n{block}\n"));
		goto(&mut a, 17);
		cmd(&mut a, EditCommand::DeleteBackward);
		chord(&mut a, Key::Delete, Modifiers::default());
		assert!(a.md().editor.state().selection.is_node(), "by a list: {block:?}");
		assert_eq!(a.text(), format!("- One\n- Two\n\n  - \n\n{block}\n"));
	}
}

#[test]
fn what_replaces_a_range_with_an_end_in_a_unit_takes_all_of_the_unit() {
	let text = |s: &str| InputEvent::Text(s.to_owned());
	let preedit = InputEvent::Preedit { text: "か".to_owned(), cursor: None };
	let key = |key| InputEvent::KeyDown {
		key,
		mods: Modifiers::default(),
		repeat: false,
		physical: Default::default(),
	};
	let inputs = [
		(vec![text("x")], "x"),
		(vec![InputEvent::Paste("pasted".to_owned())], "pasted"),
		(vec![preedit, text("か")], "か"),
		(vec![InputEvent::Command(EditCommand::Cut)], ""),
		(vec![InputEvent::Command(EditCommand::DeleteBackward)], ""),
		(vec![InputEvent::Command(EditCommand::DeleteWordForward)], ""),
		(vec![InputEvent::Command(EditCommand::InsertNewline)], "\n\n"),
		(vec![key(Key::Backspace)], ""),
		(vec![key(Key::Enter)], "\n\n"),
	];
	for block in UNITS {
		let source = format!("Before\n\n{block}\n\nAfter\n\n- Item\n");
		let (middle, after) = (8 + block.len() / 2, 8 + block.len() + 2);
		for (input, made) in &inputs {
			// On into the text below, and up into the text above, from the ends
			// of its source and, as Source mode selects it, from within.
			for ((anchor, head), rest) in [
				((8, after + 3), ["Before\n\n", "er\n\n- Item"]),
				((middle, after + 3), ["Before\n\n", "er\n\n- Item"]),
				((after - 2, 3), ["Bef", "\n\nAfter\n\n- Item"]),
				((middle, 3), ["Bef", "\n\nAfter\n\n- Item"]),
			] {
				let mut a = app(&source);
				select(&mut a, anchor, head);
				assert!(highlighted(&mut a), "{anchor}..{head} shows all it replaces");
				a.send(InputEvent::Command(EditCommand::Copy));
				let copied = a.ui.copied().map(str::to_owned);
				assert_eq!(copied, a.md().editor.copy_text(), "{anchor}..{head}");
				let markdown = a.md().editor.copy_markdown().expect("a range");
				assert!(markdown.contains(block), "{anchor}..{head}: {markdown:?}");
				for event in input {
					a.send(event.clone());
					next(&mut a);
				}
				typed(&mut a, "y");
				let text = a.text();
				assert_eq!(body(&text), rest.join(&format!("{made}y")), "{input:?} {anchor}..{head}");
			}
		}
		// All of a document that is one unit, as Source mode selects it.
		let mut a = app(&format!("{block}\n"));
		select(&mut a, 0, block.len() + 1);
		typed(&mut a, "xy");
		assert_eq!(body(&a.text()), "xy", "{block:?}");
	}
}

/// Whether the box of the first block drawn as a unit from its source shows as
/// selected, with a ring or in a range.
fn highlighted(app: &mut App) -> bool {
	app.with(|md, ui, _| {
		let (view, doc) = (md.editor.view(), &md.editor.state().doc);
		let source = |at| doc.node_at(at).is_some_and(|node| node.is_textblock());
		let unit = (0..doc.content().size()).find(|&at| source(at) && view.is_unit(at));
		let unit = ui
			.rect_now(unit.and_then(|at| view.node_dom(at)).expect("drawn"))
			.raw();
		let mut rects = Vec::new();
		md.editor.selection_rects(ui, &mut rects);
		rects.extend(md.editor.node_selection_rect(ui));
		rects.contains(&unit)
	})
}

#[test]
fn extending_a_selection_takes_in_all_of_a_unit_or_none() {
	type C = EditCommand;
	let (f, t) = (false, true);
	for block in UNITS {
		let last = format!("Before\n\n{block}\n");
		let first = format!("{block}\n\nAfter\n");
		let middle = format!("Before\n\n{block}\n\nAfter\n");
		let before_rule = format!("Before\n\n{block}\n\n---\n");
		let after_rule = format!("---\n\n{block}\n\nAfter\n");
		let (end, start) = (C::MoveDocEnd { extend: f }, C::MoveDocStart { extend: f });
		let (up, down) = (C::MoveUp { extend: t }, C::MoveDown { extend: t });
		let (left, right) = (C::MoveLeft { extend: t }, C::MoveRight { extend: t });
		let text_end = C::MoveLineEnd { extend: f };
		let text_start = C::MoveLineStart { extend: f };
		for (text, keys, typed_x) in [
			// From beside it, it is next.
			(&last, vec![end, up], "Before\n\nx".to_owned()),
			(&last, vec![end, up, up], "x".to_owned()),
			(&last, vec![end, left, left, left], "Beforx".to_owned()),
			(&last, vec![end, C::MoveDocStart { extend: t }], "x".to_owned()),
			(&last, vec![end, C::PageUp { extend: t }], "x".to_owned()),
			(&first, vec![start, down], "x\n\nAfter".to_owned()),
			(&first, vec![start, down, down], "x".to_owned()),
			(&first, vec![start, right, right, right], "xfter".to_owned()),
			(&first, vec![start, C::MoveDocEnd { extend: t }], "x".to_owned()),
			// From the text before or after it, and back.
			(&last, vec![start, text_end, down], "Beforex".to_owned()),
			(&last, vec![start, text_end, right], "Beforex".to_owned()),
			(&last, vec![start, text_end, right, left, left], format!("Beforx\n\n{block}")),
			(&last, vec![start, text_end, down, up], format!("Beforex\n\n{block}")),
			(&before_rule, vec![start, text_end, right], "Beforex\n\n---".to_owned()),
			(&after_rule, vec![end, text_start, up], "---\n\nxAfter".to_owned()),
			(&first, vec![end, text_start, up], "xAfter".to_owned()),
			(&first, vec![end, text_start, left, right, right], format!("{block}\n\nxfter")),
			(&first, vec![end, text_start, up, down], format!("{block}\n\nxAfter")),
			// Selected, it stays so either way.
			(
				&middle,
				vec![start, text_end, C::MoveRight { extend: f }, right, right],
				"Before\n\nxfter".to_owned(),
			),
			(
				&middle,
				vec![start, text_end, C::MoveRight { extend: f }, left, left],
				"Beforx\n\nAfter".to_owned(),
			),
			(
				&middle,
				vec![end, text_start, C::MoveLeft { extend: f }, C::MoveDocStart { extend: t }],
				"x\n\nAfter".to_owned(),
			),
			(
				&middle,
				vec![end, text_start, C::MoveLeft { extend: f }, C::PageUp { extend: t }],
				"x\n\nAfter".to_owned(),
			),
		] {
			let mut a = app(text);
			for &key in &keys {
				cmd(&mut a, key);
			}
			assert_eq!(highlighted(&mut a), !typed_x.contains(block), "{keys:?} in {text:?}");
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "{keys:?} in {text:?}");
		}
		// A ⇧-click from a selected one, and a drag into it from beside it.
		for (at, typed_x) in [(3, "Befx\n\nAfter"), (middle.len() - 4, "Before\n\nxter")] {
			let mut a = app(&middle);
			goto(&mut a, 6);
			cmd(&mut a, C::MoveRight { extend: f });
			click_at(&mut a, at, 1, mods(false, true, false));
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "a ⇧-click at {at}");
		}
		let mut a = app(&last);
		let (x, upper, below) = a.with(|md, ui, _| {
			let unit = md.editor.view().node_dom(8).expect("drawn");
			let unit = ui.rect_now(unit).raw();
			(unit.x + 1.0, unit.y + unit.h / 4.0, unit.bottom() + 5.0)
		});
		let (pointer, button, mods) = (Pointer::MOUSE, PointerButton::Primary, Modifiers::default());
		a.send(InputEvent::PointerDown { x, y: below, button, clicks: 1, pointer, mods });
		assert!(!highlighted(&mut a), "a press below it");
		a.send(InputEvent::PointerMove { x, y: upper, pointer, mods });
		assert!(highlighted(&mut a), "a drag into it");
		typed(&mut a, "x");
		assert_eq!(body(&a.text()), "Before\n\nx", "a drag into it");
		// A drag up into the text from its lower half, where it ends the
		// document, and from its upper one.
		for (share, typed_x) in [(0.9, "Befx".to_owned()), (0.1, format!("Befx\n\n{block}\n\nAfter"))]
		{
			let mut a = app(if share > 0.5 { &last } else { &middle });
			let (from, to) = a.with(|md, ui, _| {
				let unit = ui
					.rect_now(md.editor.view().node_dom(8).expect("drawn"))
					.raw();
				let text = md.editor.coords_at_pos(ui, 4, 1).expect("on screen");
				((unit.x + 1.0, unit.y + unit.h * share), (text.x, text.y + text.h / 2.0))
			});
			let (pointer, button) = (Pointer::MOUSE, PointerButton::Primary);
			let mods = Modifiers::default();
			a.send(InputEvent::PointerDown { x: from.0, y: from.1, button, clicks: 1, pointer, mods });
			a.send(InputEvent::PointerMove { x: to.0, y: to.1, pointer, mods });
			a.send(InputEvent::PointerUp { x: to.0, y: to.1, button, pointer, mods });
			assert_eq!(highlighted(&mut a), share > 0.5, "a drag from {share}");
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "a drag from {share}");
		}
	}
}

#[test]
fn extending_from_a_selected_image_or_rule_goes_on_from_it() {
	let line = "A ![i](a.png) b\n\nnext\n";
	let rule = "up\n\n---\n\ndown\n";
	for (text, back, typed_x) in [
		(line, false, "A ![i](a.png)x b\n\nnext"),
		(line, true, "A x![i](a.png) b\n\nnext"),
		(rule, false, "up\n\n---\n\nxdown"),
		(rule, true, "upx\n\n---\n\ndown"),
	] {
		let mut a = app(text);
		goto(&mut a, 2);
		cmd(&mut a, EditCommand::MoveRight { extend: false });
		assert!(a.md().editor.state().selection.is_node(), "{text:?}");
		cmd(
			&mut a,
			if back {
				EditCommand::MoveLeft { extend: true }
			} else {
				EditCommand::MoveRight { extend: true }
			},
		);
		typed(&mut a, "x");
		assert_eq!(body(&a.text()), typed_x, "back: {back}");
	}
}

#[test]
fn the_caret_after_a_unit_in_a_list_reads_back_as_its_end() {
	for block in UNITS {
		let block = block.replace('\n', "\n  ");
		let mut a = app(&format!("- One\n\n  {block}\n\n- Two\n"));
		// The end of the source: before a closing fence.
		let end = 9 + block.strip_suffix("\n  ```").unwrap_or(&block).len();
		select(&mut a, end, end);
		assert!(a.md().editor.state().selection.is_gap(), "{block:?}");
		assert_eq!(sel(&mut a), (end, end), "{block:?}");
	}
}

#[test]
fn removing_a_unit_keeps_out_of_the_next_ones_source() {
	for block in UNITS {
		let before = format!("Before\n\n{block}\n\n{block}\n\nAfter\n");
		for c in [EditCommand::DeleteForward, EditCommand::DeleteBackward, EditCommand::Cut] {
			let mut a = app(&before);
			goto(&mut a, 6);
			cmd(&mut a, EditCommand::MoveRight { extend: false });
			// As Source mode gives it back.
			let (anchor, head) = sel(&mut a);
			select(&mut a, anchor, head);
			cmd(&mut a, c);
			assert_eq!(a.text(), format!("Before\n\n{block}\n\nAfter\n"), "{c:?}");
			assert!(!lost(&mut a), "{c:?} of {block:?}");
			// Undone, it is selected again: typing replaces it alone.
			cmd(&mut a, EditCommand::Undo);
			assert_eq!(a.text(), before, "{c:?}, undone");
			let selection = a.md().editor.state().selection;
			assert!(selection.is_node(), "{c:?}, undone: {selection:?}");
			typed(&mut a, "x");
			assert_eq!(a.text(), format!("Before\n\nx\n\n{block}\n\nAfter\n"), "{c:?}, undone");
		}
		// Esc in a formula open for editing, as it was or edited.
		for edit in ["", "y"] {
			let mut a = app(&format!("Before\n\n$$\nx\n$$\n\n{block}\n\nAfter\n"));
			goto(&mut a, 6);
			cmd(&mut a, EditCommand::MoveRight { extend: false });
			typed(&mut a, edit);
			assert!(a.md().editor.state().selection.is_text(), "in the formula");
			cmd(&mut a, EditCommand::Cancel);
			assert!(!lost(&mut a), "past a formula to {block:?}");
			typed(&mut a, "z");
			assert!(a.text().contains(block), "past a formula: {:?}", a.text());
		}
	}
}

#[test]
fn the_key_after_an_edit_replaces_no_unit_beside_it() {
	type C = EditCommand;
	let f = false;
	let (start, end) = (C::MoveDocStart { extend: f }, C::MoveDocEnd { extend: f });
	let (line_start, line_end) = (C::MoveLineStart { extend: f }, C::MoveLineEnd { extend: f });
	let (left, right) = (C::MoveLeft { extend: f }, C::MoveRight { extend: f });
	let command = InputEvent::Command;
	let paste = |text: &str| InputEvent::Paste(text.to_owned());
	for block in UNITS {
		let below_rule = format!("Before\n\n---\n\n{block}\n\nAfter\n");
		let removed = format!("Beforex\n\n{block}\n\nAfter");
		for (text, keys, edits, typed_x) in [
			// A rule above it is deleted, and back.
			(&below_rule, vec![line_end, right], vec![command(C::DeleteBackward)], removed.clone()),
			(&below_rule, vec![line_end, right], vec![command(C::Cut)], removed),
			(
				&below_rule,
				vec![line_end, right],
				vec![command(C::DeleteBackward), command(C::Undo)],
				format!("Before\n\n---\n\n{block}\n\nxAfter"),
			),
			// One is pasted there, where more than the unit follows.
			(
				&format!("Before\n\n{block}\n\nAfter\n"),
				vec![C::MoveLineEnd { extend: true }],
				vec![paste("---")],
				format!("---\n\n{block}\n\nxAfter"),
			),
			(
				&format!("Before\n\n---\n\n{block}\n\n---\n\nAfter\n"),
				vec![line_end, right],
				vec![paste("***")],
				format!("Before\n\n***\n\n{block}\n\n---\n\nxAfter"),
			),
			(
				&format!("Before\n\n---\n\n{block}\n\n{block}\n\nAfter\n"),
				vec![line_end, right],
				vec![paste("***")],
				format!("Before\n\n***\n\n{block}\n\n{block}\n\nxAfter"),
			),
			(
				&format!("Before\n\n---\n\n{block}\n\n---\n"),
				vec![line_end, right],
				vec![paste("***")],
				format!("Beforex\n\n***\n\n{block}\n\n---"),
			),
			// The empty line below it is deleted.
			(
				&format!("Before\n\n{block}\n\n\n\nAfter\n"),
				vec![end, line_start, left],
				vec![command(C::DeleteBackward)],
				format!("Before\n\n{block}\n\nxAfter"),
			),
			// There is no text.
			(
				&format!("{block}\n\n---\n\n{block}\n"),
				vec![right, right],
				vec![command(C::DeleteBackward)],
				format!("{block}\n\n{block}\n\nx"),
			),
		] {
			let mut a = app(text);
			for key in [vec![start], keys].concat() {
				cmd(&mut a, key);
			}
			for edit in &edits {
				a.send(edit.clone());
				next(&mut a);
			}
			typed(&mut a, "x");
			assert_eq!(body(&a.text()), typed_x, "{edits:?} in {text:?}");
		}
	}
}

#[test]
fn typing_goes_on_in_a_fence_that_draws_as_it_is_typed() {
	let mut a = app("");
	typed(&mut a, "```math\nx+z");
	assert!(lost(&mut a), "the formula is drawn");
	cmd(&mut a, EditCommand::DeleteBackward);
	typed(&mut a, "y");
	assert_eq!(body(&a.text()), "```math\nx+y\n```");
	// An undo leaves the caret there, too.
	for (source, undone, rest) in [("g", "x", ""), ("gr", "gx", ""), ("gr", "gx", "\n\nAfter")] {
		let mut a = app(&format!("a{rest}\n"));
		goto(&mut a, 1);
		cmd(&mut a, EditCommand::DeleteBackward);
		typed(&mut a, &format!("```mermaid\n{source}"));
		cmd(&mut a, EditCommand::Undo);
		typed(&mut a, "x");
		let fence = format!("```mermaid\n{undone}\n```{rest}");
		assert_eq!(body(&a.text()), fence, "{source:?} undone");
	}
}

/// How far the editor is scrolled, and its page's height.
fn scrolled(app: &mut App) -> (f32, f32) {
	app.with(|md, ui, _| {
		let s = view_input::scroller(ui, md.editor.root()).expect("it scrolls");
		(ui.node(s).scroll[1], ui.client_size(s).h)
	})
}

/// How far the editor can be scrolled.
fn bottom(app: &mut App) -> f32 {
	app.with(|md, ui, _| {
		let s = view_input::scroller(ui, md.editor.root()).expect("it scrolls");
		ui.max_scroll(s)[1]
	})
}

#[test]
fn a_page_from_a_line_as_tall_as_most_of_it_is_a_page() {
	let tall = format!("$\\begin{{matrix}}{}\\end{{matrix}}$", "1\\\\".repeat(30));
	let mut a = app(&format!("Before {tall}\n\n{}", "line\n\n".repeat(300)));
	goto(&mut a, 3);
	next(&mut a);
	let caret = a.caret().expect("a caret");
	cmd(&mut a, EditCommand::PageDown { extend: false });
	let (top, page) = scrolled(&mut a);
	assert!(caret.h > page / 2.0, "{caret:?} on a page of {page}");
	assert!((top - page).abs() < 45.0, "scrolled to {top}, a page is {page}");
}

#[test]
fn a_page_that_ends_on_a_unit_goes_to_the_text_past_it() {
	// The unit is a page below the first line, half a page tall.
	let unit = format!("<div align=\"center\">\n{}</div>", "  A line of it<br>\n".repeat(20));
	let lines = "line\n\n".repeat(19);
	let text = format!("{lines}{unit}\n\nAfter\n\n{lines}{lines}");
	let after = text.find("After").expect("in the text");
	for extend in [false, true] {
		let mut a = app(&text);
		cmd(&mut a, EditCommand::PageDown { extend });
		let anchor = if extend { 0 } else { after };
		assert_eq!(sel(&mut a), (anchor, after), "extending: {extend}");
	}
}

#[test]
fn page_keys_show_all_of_what_is_taller_than_the_page() {
	let f = false;
	let unit = format!("<div align=\"center\">\n{}</div>", "  A line of it<br>\n".repeat(150));
	let line = format!("$\\begin{{matrix}}{}\\end{{matrix}}$", "1\\\\".repeat(150));
	let words = "word ".repeat(400);
	for tall in [&line, &unit] {
		let mut a = app(&format!("{words}\n\n{tall}\n\n{words}\n\n{tall}\n"));
		cmd(&mut a, EditCommand::MoveDocStart { extend: f });
		let (_, page) = scrolled(&mut a);
		for (key, dir) in [
			(EditCommand::PageDown { extend: f }, 1.0),
			(EditCommand::PageUp { extend: f }, -1.0),
			(EditCommand::PageDown { extend: f }, 1.0),
		] {
			let (mut at, _) = scrolled(&mut a);
			let mut pages = 0;
			loop {
				cmd(&mut a, key);
				let (now, _) = scrolled(&mut a);
				// A page, and at most the rest of a line its edge cuts off.
				let moved = (now - at) * dir;
				assert!(moved >= 0.0 && moved < page + 45.0, "{key:?} from {at} to {now}");
				assert!(!lost(&mut a), "{key:?} at {now}");
				if moved == 0.0 {
					break;
				}
				pages += 1;
				at = now;
			}
			assert!(pages > 7, "{key:?}: {pages} pages");
			let end = if dir < 0.0 { 0.0 } else { bottom(&mut a) };
			assert!((at - end).abs() < 1.0, "{key:?} stops at {at}, not {end}");
		}
		if tall == &unit {
			// Past the end of the last unit, from its start and from afar.
			for (away, past) in [
				(EditCommand::MoveLeft { extend: f }, EditCommand::MoveRight { extend: f }),
				(EditCommand::MoveDocStart { extend: f }, EditCommand::MoveDocEnd { extend: f }),
			] {
				cmd(&mut a, away);
				cmd(&mut a, past);
				let gap = a.with(|md, ui, _| md.editor.gap_cursor_rect(ui));
				assert!(gap.is_some_and(|r| r.y > 0.0 && r.y < page), "{past:?}: {gap:?}");
			}
		}
	}
}

#[test]
fn closing_a_units_source_leaves_the_caret_in_text() {
	let none = Modifiers::default();
	for block in UNITS {
		let (before, after) = (format!("Before\n\n{block}\n\n{block}\n\n"), "After\n");
		let mut a = app(&format!("{before}{after}"));
		goto(&mut a, 6);
		cmd(&mut a, EditCommand::MoveRight { extend: false });
		chord(&mut a, Key::Enter, none);
		assert!(a.md().chrome.source.is_some(), "⏎ opens the source of {block:?}");
		chord(&mut a, Key::Escape, none);
		typed(&mut a, "x");
		assert_eq!(a.text(), format!("{before}x{after}"));
		// Between two of them, where there is no text.
		let mut a = app(&format!("{block}\n\n{block}\n"));
		cmd(&mut a, EditCommand::MoveDocStart { extend: false });
		cmd(&mut a, EditCommand::MoveRight { extend: false });
		chord(&mut a, Key::Enter, none);
		chord(&mut a, Key::Escape, none);
		typed(&mut a, "x");
		assert_eq!(body(&a.text()), format!("{block}\n\nx\n\n{block}"));
	}
}

#[test]
fn clicks_place_select_extend_and_focus() {
	let none = Modifiers::default();
	let mut a = app("one two three\n\nnext\n");
	click_at(&mut a, 5, 2, none);
	assert_eq!(sel(&mut a), (4, 7), "a double click selects the word");
	click_at(&mut a, 1, 1, none);
	click_at(&mut a, 10, 1, mods(false, true, false));
	assert_eq!(sel(&mut a), (1, 10), "⇧-click extends");
	let root = a.md().editor.root();
	a.ui.blur();
	click_at(&mut a, 2, 1, none);
	assert_eq!(a.ui.focused(), Some(root), "a click focuses the editor");
	assert_eq!(sel(&mut a), (2, 2));
}

#[test]
fn links_open_on_command_click_or_any_click_while_read_only() {
	let text = "see [docs](other.md) and [web](https://x.dev) and [h](#head)\n\n# Head\n";
	let mut a = app(text);
	let at = |s: &str| text.find(s).expect("a link") + 1;
	click_at(&mut a, at("docs"), 1, Modifiers::default());
	assert!(a.opened().is_empty(), "a plain click edits");
	for s in ["docs", "web", "[h]"] {
		click_at(&mut a, at(s), 1, mods(true, false, false));
	}
	assert_eq!(a.opened(), [
		OpenTarget::Path {
			path:     "other.md".into(),
			line:     None,
			col:      None,
			fragment: None,
		},
		OpenTarget::Url("https://x.dev".into()),
		OpenTarget::Anchor("head".into()),
	]);
	// `#head` scrolls to the heading and puts the caret there.
	assert!(a.with(|md, ui, doc| md.goto_anchor(ui, doc, "head")));
	assert_eq!(sel(&mut a).1, text.find("Head").expect("the heading"));
	let mut ro = app("see [docs](other.md)\n");
	ro.with(|md, ui, _| md.set_editable(ui, false));
	click_at(&mut ro, 6, 1, Modifiers::default());
	assert_eq!(ro.opened().len(), 1, "read-only: any click opens");
}

#[test]
fn a_task_box_toggles_with_a_one_byte_edit() {
	let mut a = app("- [ ] open\n- [x] done\n");
	let root = a.md().editor.root();
	let mut boxes = Vec::new();
	let mut stack = vec![root];
	while let Some(n) = stack.pop() {
		if a.ui.has_class(n, "cb") {
			boxes.push(n);
		}
		stack.extend(a.ui.children(n).iter().rev().copied());
	}
	assert_eq!(boxes.len(), 2);
	let edited = a.edited();
	let r = a.ui.rect_now(boxes[0]).raw();
	a.click(r.x + r.w / 2.0, r.y + r.h / 2.0);
	next(&mut a);
	assert_eq!(a.text(), "- [x] open\n- [x] done\n");
	assert_eq!(a.edited(), edited + 1, "one edit");
}

#[test]
fn untouched_syntax_keeps_its_bytes_through_edits_elsewhere() {
	let text = "Title\n=====\n\nA &amp; B \\* c, <b>raw</b>\n\nedit\n";
	let mut a = app(text);
	goto(&mut a, 2);
	next(&mut a);
	assert_eq!(a.md().summary(), "Heading 1 · Ln 1, Col 3", "a setext heading");
	goto(&mut a, text.len() - 1);
	typed(&mut a, "x");
	assert_eq!(a.text(), text.replace("edit\n", "editx\n"));
}
