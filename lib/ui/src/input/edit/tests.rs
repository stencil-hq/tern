//! Edit contexts: focus, key and text routing to the node (not to fields),
//! IME composition, Tab, clipboard answers, the IME caret, the
//! accessibility text window, and document text geometry.

use std::{cell::RefCell, rc::Rc};

use accesskit::{Action, ActionData, ActionRequest, Role, TextPosition, TextSelection, TreeId};

use super::super::handle;
use crate::{
	AccessibleText, BeforeInput, Document, EditCommand, EditContext, ElementState, Event, EventKind,
	InputEvent, Key, Modifiers, NodeId, Pointer, PointerButton, Tag, TextPos, gfx, paint::Hits,
};

struct App {
	ui:   Document,
	/// What reached the edit context.
	got:  Rc<RefCell<Vec<BeforeInput>>>,
	/// Keys that reached it.
	keys: Rc<RefCell<Vec<Key>>>,
}

const EDITOR: EditContext = EditContext { multiline: true, read_only: false };

/// An app with an `<input>` and an edit-context `<div>` after it (logging and
/// handling what reaches it); the div is focused.
fn editor(context: EditContext) -> (App, NodeId, NodeId) {
	let mut app = App {
		ui:   Document::new(),
		got:  Rc::new(RefCell::new(Vec::new())),
		keys: Rc::new(RefCell::new(Vec::new())),
	};
	let errors = app
		.ui
		.add_sheet("t.css", "html, body { margin: 0 } div { width: 200px; height: 100px }");
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let field = app.ui.create(Tag::Input);
	app.ui.append(body, field);
	let node = app.ui.create(Tag::Div);
	app.ui.append(body, node);
	app.ui.set_edit_context(node, Some(context));
	let got = app.got.clone();
	app.ui
		.on(node, EventKind::BeforeInput, move |_, ev: &mut Event| {
			got.borrow_mut().extend(ev.before_input.clone());
			ev.prevent();
		});
	let keys = app.keys.clone();
	app.ui
		.on(node, EventKind::KeyDown, move |_, ev: &mut Event| {
			keys.borrow_mut().extend(ev.key);
		});
	app.ui.update(0.0);
	app.ui.focus(node);
	app.ui.update(16.0);
	(app, field, node)
}

fn send(app: &mut App, event: InputEvent, hit: Option<NodeId>) -> bool {
	handle(&mut app.ui, event, &move |_: &Document, _: f32, _: f32| Hits::both(hit))
}

fn key_with(key: Key, mods: Modifiers) -> InputEvent {
	InputEvent::KeyDown { key, mods, repeat: false, physical: Default::default() }
}

fn key(key: Key) -> InputEvent {
	key_with(key, Modifiers::default())
}

fn preedit(text: &str) -> InputEvent {
	InputEvent::Preedit { text: text.to_owned(), cursor: Some((0, text.len())) }
}

#[test]
fn text_input_goes_to_the_focused_edit_context_not_to_fields() {
	let (mut app, field, _) = editor(EDITOR);
	assert!(send(&mut app, InputEvent::Text("a".into()), None));
	assert!(send(&mut app, preedit("か"), None));
	assert!(send(&mut app, InputEvent::Text("家".into()), None));
	assert!(send(&mut app, InputEvent::Paste("x\ny".into()), None));
	let word = EditCommand::MoveWordLeft { extend: true };
	assert!(send(&mut app, InputEvent::Command(word), None), "a prevented command is handled");
	assert!(
		!send(&mut app, InputEvent::Command(EditCommand::Paste), None),
		"the host answers Paste with clipboard text"
	);
	assert_eq!(*app.got.borrow(), [
		BeforeInput::Insert("a".into()),
		BeforeInput::Preedit { text: "か".into(), cursor: Some((0, 3)) },
		BeforeInput::Insert("家".into()),
		BeforeInput::Paste("x\ny".into()),
		BeforeInput::Command(word),
	]);
	assert_eq!(app.ui.input_value(field), "", "the field got nothing");

	app.ui.focus(field);
	app.got.borrow_mut().clear();
	send(&mut app, InputEvent::Text("b".into()), None);
	assert_eq!(app.ui.input_value(field), "b", "a focused field still edits itself");
	assert!(app.got.borrow().is_empty());
}

#[test]
fn keys_reach_the_node_first_and_unprevented_ones_go_on_to_text_input() {
	let (mut app, _, node) = editor(EDITOR);
	let cmd = Modifiers { primary: true, ..Modifiers::default() };
	assert!(!send(&mut app, key_with(Key::Char('d'), cmd), None), "unprevented: to the platform");
	assert!(!send(&mut app, key(Key::Enter), None), "Enter is the platform's insertNewline:");
	assert_eq!(*app.keys.borrow(), [Key::Char('d'), Key::Enter]);
	app.ui
		.on(node, EventKind::KeyDown, |_: &mut Document, ev: &mut Event| {
			if ev.key == Some(Key::Up) && ev.mods.alt {
				ev.prevent();
			}
		});
	let alt = Modifiers { alt: true, ..Modifiers::default() };
	assert!(send(&mut app, key_with(Key::Up, alt), None), "a prevented key makes no text");
}

#[test]
fn plain_keys_belong_to_the_ime_while_composing() {
	let (mut app, ..) = editor(EDITOR);
	send(&mut app, preedit("k"), None);
	assert!(!send(&mut app, key(Key::Enter), None));
	assert!(!send(&mut app, key(Key::Char('a')), None));
	assert!(app.keys.borrow().is_empty(), "the IME's keys are not dispatched");
	let cmd = Modifiers { primary: true, ..Modifiers::default() };
	send(&mut app, key_with(Key::Char('s'), cmd), None);
	assert_eq!(*app.keys.borrow(), [Key::Char('s')], "chords still reach the node");
	send(&mut app, InputEvent::Command(EditCommand::MoveLeft { extend: false }), None);
	assert_eq!(
		app.got.borrow().last(),
		Some(&BeforeInput::Command(EditCommand::MoveLeft { extend: false })),
		"commands arrive while composing"
	);

	send(&mut app, InputEvent::Text("か".into()), None);
	send(&mut app, key(Key::Enter), None);
	assert_eq!(*app.keys.borrow(), [Key::Char('s'), Key::Enter], "a commit ends the composition");
	send(&mut app, preedit("k"), None);
	send(&mut app, preedit(""), None);
	send(&mut app, key(Key::Left), None);
	assert_eq!(app.keys.borrow().last(), Some(&Key::Left), "so does an emptied one");
}

#[test]
fn tab_is_text_only_in_editable_multiline_contexts() {
	for (context, moves) in [
		(EDITOR, false),
		(EditContext { multiline: true, read_only: true }, true),
		(EditContext { multiline: false, read_only: false }, true),
	] {
		let (mut app, field, node) = editor(context);
		let handled = send(&mut app, key(Key::Tab), None);
		assert_eq!(handled, moves, "{context:?}");
		let focused = if moves { field } else { node };
		assert_eq!(app.ui.focused(), Some(focused), "{context:?}");
	}
}

#[test]
fn read_only_contexts_get_commands_and_expose_the_flag() {
	let read_only = EditContext { multiline: true, read_only: true };
	let (mut app, _, node) = editor(read_only);
	assert_eq!(app.ui.edit_context(node), Some(read_only));
	send(&mut app, InputEvent::Command(EditCommand::SelectAll), None);
	send(&mut app, InputEvent::Command(EditCommand::MoveDown { extend: true }), None);
	assert_eq!(*app.got.borrow(), [
		BeforeInput::Command(EditCommand::SelectAll),
		BeforeInput::Command(EditCommand::MoveDown { extend: true }),
	]);
}

#[test]
fn copy_is_answered_synchronously_through_copied_text() {
	let (mut app, _, node) = editor(EDITOR);
	app.ui
		.on(node, EventKind::BeforeInput, |doc: &mut Document, ev: &mut Event| {
			if matches!(
				ev.before_input,
				Some(BeforeInput::Command(EditCommand::Copy | EditCommand::Cut))
			) {
				doc.input.copied = Some("selected".into());
			}
		});
	assert!(send(&mut app, InputEvent::Command(EditCommand::Cut), None));
	assert_eq!(app.ui.input.copied.take().as_deref(), Some("selected"));
}

#[test]
fn an_unhandled_copy_copies_the_document_selection() {
	let mut app = App {
		ui:   Document::new(),
		got:  Rc::new(RefCell::new(Vec::new())),
		keys: Rc::new(RefCell::new(Vec::new())),
	};
	let body = app.ui.body();
	let node = app.ui.create(Tag::Div);
	app.ui.append(body, node);
	let para = app.ui.create(Tag::P);
	app.ui.append(node, para);
	app.ui.append_text(para, "rendered");
	app.ui
		.set_edit_context(node, Some(EditContext { multiline: true, read_only: true }));
	app.ui.update(0.0);
	app.ui.focus(node);
	assert!(!send(&mut app, InputEvent::Command(EditCommand::Copy), None), "nothing selected");
	let text = app.ui.children(para)[0];
	let (anchor, focus) = (TextPos::new(&app.ui, text, 0), TextPos::new(&app.ui, text, 8));
	super::super::select::set_selection(
		&mut app.ui,
		Some(super::super::Selection { anchor, focus }),
	);
	assert!(send(&mut app, InputEvent::Command(EditCommand::Copy), None));
	assert_eq!(app.ui.input.copied.as_deref(), Some("rendered"));
}

#[test]
fn edit_contexts_take_focus_like_text_fields() {
	let (mut app, field, node) = editor(EDITOR);
	assert!(
		app.ui
			.node(node)
			.element_state
			.contains(ElementState::FOCUS_VISIBLE),
		"text targets always show focus"
	);
	app.ui.focus(field);
	let down = InputEvent::PointerDown {
		x:       5.0,
		y:       30.0,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers::default(),
	};
	send(&mut app, down, Some(node));
	assert_eq!(app.ui.focused(), Some(node), "a click focuses it");
	assert!(
		app.ui
			.node(node)
			.element_state
			.contains(ElementState::FOCUS_VISIBLE)
	);

	send(&mut app, key(Key::Tab), None);
	assert_eq!(app.ui.focused(), Some(node), "Tab is text in an editor");
	app.ui.set_edit_context(node, None);
	assert_eq!(app.ui.focused(), None, "without its context the div cannot hold focus");
	send(&mut app, InputEvent::Text("a".into()), None);
	assert!(app.got.borrow().is_empty());
}

#[test]
fn the_reported_caret_is_the_ime_rect_while_focused() {
	let (mut app, field, node) = editor(EDITOR);
	let first = app
		.ui
		.input
		.caret
		.expect("text input is on before any report");
	let top = app.ui.rect_now(node).raw().y;
	assert_eq!(first.origin(), gfx::Vec2::new(0.0, top), "at the element");

	let caret = gfx::Rect::new(40.0, 60.0, 2.0, 18.0);
	app.ui.set_edit_caret(node, caret);
	assert_eq!(app.ui.input.caret, Some(caret));
	app.ui.update(32.0);
	assert_eq!(app.ui.input.caret, Some(caret), "frames keep it");

	app.ui.focus(field);
	app.ui.update(48.0);
	assert_ne!(app.ui.input.caret, Some(caret), "the field's caret now");
	app.ui
		.set_edit_caret(node, gfx::Rect::new(1.0, 2.0, 2.0, 18.0));
	assert_ne!(
		app.ui.input.caret,
		Some(gfx::Rect::new(1.0, 2.0, 2.0, 18.0)),
		"unfocused reports wait"
	);
	app.ui.focus(node);
	assert_eq!(
		app.ui.input.caret,
		Some(gfx::Rect::new(1.0, 2.0, 2.0, 18.0)),
		"focus publishes the last one"
	);
	app.ui.blur();
	app.ui.update(64.0);
	assert_eq!(app.ui.input.caret, None, "no text input without focus");
}

/// The run node `id` of `update`.
fn run(update: &accesskit::TreeUpdate, id: accesskit::NodeId) -> &accesskit::Node {
	update
		.nodes
		.iter()
		.find(|(n, _)| *n == id)
		.map(|(_, node)| node)
		.expect("run exposed")
}

#[test]
fn assistive_technologies_read_the_text_window_and_move_its_selection() {
	let (mut app, _, node) = editor(EDITOR);
	app.ui.set_attr(node, "aria-label", "main.rs, editor");
	let window = AccessibleText {
		text:       "fn main() {\n\tgo();\n}".into(),
		start_line: 41,
		selection:  (13, 17),
		line_rects: vec![
			gfx::Rect::new(0.0, 0.0, 200.0, 20.0),
			gfx::Rect::new(0.0, 20.0, 200.0, 20.0),
			gfx::Rect::new(0.0, 40.0, 200.0, 20.0),
		],
	};
	app.ui.set_edit_text(node, window.clone());
	app.ui.update(80.0);
	let update = app.ui.accessibility_tree(None);
	let id = crate::a11y::node_id(node);
	let n = run(&update, id);
	assert_eq!(n.role(), Role::MultilineTextInput);
	assert_eq!(n.label(), Some("main.rs, editor"));
	assert_eq!(n.value(), Some(window.text.as_str()));
	assert!(!n.is_read_only());
	assert_eq!(update.focus, id, "the focused text box has the tree's focus");
	let lines: Vec<_> = n
		.children()
		.iter()
		.map(|&r| run(&update, r).value())
		.collect();
	assert_eq!(lines, [Some("fn main() {\n"), Some("\tgo();\n"), Some("}")]);
	let second = run(&update, n.children()[1]);
	let top = f64::from(app.ui.rect_now(node).raw().y);
	assert_eq!(second.bounds().map(|b| b.y0), Some(top + 20.0), "the line's reported box");
	let sel = |at| TextPosition { node: n.children()[1], character_index: at };
	assert_eq!(n.text_selection(), Some(&TextSelection { anchor: sel(1), focus: sel(5) }));

	let reselect = TextSelection {
		anchor: TextPosition { node: n.children()[0], character_index: 3 },
		focus:  TextPosition { node: n.children()[2], character_index: 1 },
	};
	let request = ActionRequest {
		action:      Action::SetTextSelection,
		target_tree: TreeId::ROOT,
		target_node: id,
		data:        Some(ActionData::SetTextSelection(reselect)),
	};
	assert!(app.ui.accessibility_action(&request));
	assert_eq!(*app.got.borrow(), [BeforeInput::Select { anchor: 3, focus: 20 }]);

	app.ui
		.set_edit_text(node, AccessibleText { start_line: 42, ..window });
	let moved = app.ui.accessibility_tree(None);
	let n2 = run(&moved, id);
	assert_eq!(n2.children()[0], n.children()[1], "a line keeps its run id as the window scrolls");

	app.ui
		.set_edit_context(node, Some(EditContext { multiline: false, read_only: true }));
	let update = app.ui.accessibility_tree(None);
	let n = run(&update, id);
	assert_eq!(n.role(), Role::TextInput);
	assert!(n.is_read_only());
	let replace = ActionRequest {
		action:      Action::ReplaceSelectedText,
		target_tree: TreeId::ROOT,
		target_node: id,
		data:        Some(ActionData::Value("x".into())),
	};
	assert!(!app.ui.accessibility_action(&replace), "read-only takes no edits");
}

#[test]
fn unchanged_text_windows_leave_the_tree_alone() {
	let (mut app, _, node) = editor(EDITOR);
	let window = AccessibleText { text: "abc".into(), selection: (1, 1), ..Default::default() };
	app.ui.set_edit_text(node, window.clone());
	let generation = app.ui.generation();
	app.ui.set_edit_text(node, window);
	assert_eq!(app.ui.generation(), generation);
}

/// A laid-out document with two paragraphs of text.
fn prose() -> (App, NodeId, NodeId) {
	let mut app = App {
		ui:   Document::new(),
		got:  Rc::new(RefCell::new(Vec::new())),
		keys: Rc::new(RefCell::new(Vec::new())),
	};
	let css =
		"html, body { margin: 0 } p { margin: 0 0 10px 20px; font-size: 16px; line-height: 20px }";
	let errors = app.ui.add_sheet("t.css", css);
	assert!(errors.is_empty(), "{errors:?}");
	let body = app.ui.body();
	let mut texts = [body; 2];
	for (i, words) in ["hello world", "second line"].into_iter().enumerate() {
		let p = app.ui.create(Tag::P);
		app.ui.append(body, p);
		app.ui.append_text(p, words);
		texts[i] = app.ui.children(p)[0];
	}
	app.ui.update(0.0);
	(app, texts[0], texts[1])
}

#[test]
fn text_positions_round_trip_through_caret_rects() {
	let (app, first, second) = prose();
	for at in [
		TextPos::new(&app.ui, first, 0),
		TextPos::new(&app.ui, first, 6),
		TextPos::new(&app.ui, second, 11),
	] {
		let caret = app.ui.caret_rect(at).expect("laid out");
		assert_eq!(caret.w, 0.0);
		assert_eq!(caret.h, 20.0, "the line box");
		let middle = gfx::Vec2::new(caret.x, caret.y + caret.h * 0.5);
		assert_eq!(app.ui.text_position_at(middle), Some(at), "{at:?}");
	}
	let start = app.ui.caret_rect(TextPos::new(&app.ui, first, 0)).unwrap();
	assert_eq!(start.origin(), gfx::Vec2::new(20.0, 0.0), "the paragraph's content box");
	assert_eq!(
		app.ui.text_position_at(gfx::Vec2::new(500.0, 5.0)),
		Some(TextPos::new(&app.ui, first, 11)),
		"past a line's end: its end"
	);
	assert_eq!(
		app.ui.text_position_at(gfx::Vec2::new(0.0, 45.0)),
		Some(TextPos::new(&app.ui, second, 0)),
		"left of a line: its start"
	);
	assert_eq!(app.ui.caret_rect(TextPos::new(&app.ui, app.ui.body(), 0)), None, "not text");
}

#[test]
fn captured_utf8_boundary_rejects_replaced_text() {
	let (mut app, first, _) = prose();
	app.ui.set_text(first, "日本");
	app.ui.update(1.0);
	let start = TextPos::new(&app.ui, first, 0);
	let end = TextPos::new(&app.ui, first, 3);
	assert!(!app.ui.text_rects(start, end).is_empty());
	assert!(app.ui.caret_rect(TextPos::new(&app.ui, first, 1)).is_none());
	app.ui.set_text(first, "ab");
	app.ui.set_text(first, "日本");
	app.ui.update(2.0);
	assert!(app.ui.caret_rect(end).is_none());
	assert!(app.ui.text_rects(start, end).is_empty());
}

#[test]
fn text_rects_cover_a_range_one_rect_per_line() {
	let (app, first, second) = prose();
	let caret = |node, at| app.ui.caret_rect(TextPos::new(&app.ui, node, at)).unwrap();
	let (a, b) = (TextPos::new(&app.ui, first, 6), TextPos::new(&app.ui, second, 6));
	let rects = app.ui.text_rects(a, b);
	assert_eq!(rects.len(), 2, "{rects:?}");
	assert_eq!(rects[0].x, caret(first, 6).x);
	assert!((rects[0].x + rects[0].w - caret(first, 11).x).abs() < 0.01);
	assert_eq!(rects[1].x, caret(second, 0).x);
	assert!((rects[1].x + rects[1].w - caret(second, 6).x).abs() < 0.01);
	assert_eq!(app.ui.text_rects(b, a), rects, "either order");
	assert!(app.ui.text_rects(a, a).is_empty(), "collapsed");
	let word = app
		.ui
		.text_rects(TextPos::new(&app.ui, first, 0), TextPos::new(&app.ui, first, 5));
	assert_eq!(word.len(), 1);
	assert_eq!((word[0].y, word[0].h), (0.0, 20.0));
}

#[test]
fn text_geometry_across_an_inline_box_follows_tree_order() {
	let mut ui = Document::new();
	let errors = ui.add_sheet("t.css", ".chip { display: inline-block; padding: 0 4px }");
	assert!(errors.is_empty(), "{errors:?}");
	let line = ui.create(Tag::Div);
	ui.append(ui.body(), line);
	let last = ui.create_text("c");
	let first = ui.append_text(line, "a");
	let chip = ui.create(Tag::Span);
	ui.add_class(chip, "chip");
	ui.append(line, chip);
	let inside = ui.append_text(chip, "b");
	ui.append(line, last);
	ui.update(0.0);

	let start = TextPos::new(&ui, first, 0);
	let end = TextPos::new(&ui, last, 1);
	let rects = ui.text_rects(start, end);
	assert_eq!(rects.len(), 3, "{rects:?}");
	assert!(rects.is_sorted_by_key(|r| r.x));
	assert_eq!(ui.text_rects(end, start), rects);

	let chars = ui.char_rects(end, start);
	assert!(
		chars
			.iter()
			.map(|(node, ..)| *node)
			.eq([first, inside, last])
	);
}

#[test]
#[ignore = "timing regression; run in isolation"]
fn text_rects_scale_with_wrapped_inline_runs() {
	use std::time::{Duration, Instant};

	let mut ui = Document::new();
	ui.set_viewport(640.0, 480.0, 1.0);
	let paragraph = ui.create(Tag::P);
	ui.append(ui.body(), paragraph);
	let first = ui.append_text(paragraph, "run ");
	for _ in 1..12_000 {
		let run = ui.create(Tag::Span);
		ui.append(paragraph, run);
		ui.append_text(run, "run ");
	}
	let last = ui.append_text(paragraph, "end");
	ui.update(0.0);
	let start = TextPos::new(&ui, first, 0);
	let end = TextPos::new(&ui, last, 3);

	// Home/End availability probes in the composer request this same range
	// several times in one refresh. Measure queries, not building the layout.
	let now = Instant::now();
	for _ in 0..8 {
		let rects = ui.text_rects(start, end);
		assert!(rects.len() > 2);
		assert!(rects[0].y < rects.last().unwrap().y);
	}
	let elapsed = now.elapsed();
	assert!(elapsed < Duration::from_millis(150), "8 range queries took {elapsed:?}");
	println!("8 range queries took {elapsed:?}");
}
