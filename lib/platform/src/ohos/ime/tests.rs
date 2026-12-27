use std::cell::RefCell;

use super::editor::{Delete, Editor, MAX_TEXT_LENGTH, SelectionSync, Target};
use crate::{Event, Key, TextField, TextInput};

fn utf16(text: &str) -> Vec<u16> {
	text.encode_utf16().collect()
}

fn field(text: &str, selection: (usize, usize)) -> TextInput {
	TextInput {
		field: Some(TextField { text: text.into(), selection, ..TextField::default() }),
		..TextInput::default()
	}
}

fn marked(text: &str, index: usize) -> Event {
	Event::Preedit { text: text.into(), cursor: (!text.is_empty()).then_some((index, index)) }
}

fn taps(events: &[Event]) -> Vec<Key> {
	events
		.chunks(2)
		.map(|pair| match pair {
			[Event::Key { key, down: true, .. }, Event::Key { key: up, down: false, .. }]
				if key == up =>
			{
				*key
			},
			_ => panic!("unexpected key sequence {pair:?}"),
		})
		.collect()
}

#[test]
fn candidate_replaces_pinyin_once_even_when_finish_follows_insert() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	assert!(e.preview(&utf16("ni"), -1, -1, send));
	assert!(e.preview(&utf16("hao"), 2, 2, send));
	e.insert(Target::Terminal, &utf16("你好"), send);
	e.finish(Target::Terminal, send);
	assert_eq!(events.take(), [
		marked("ni", 2),
		marked("nihao", 5),
		marked("", 0),
		Event::Text("你好".into())
	]);
	e.insert(Target::Terminal, &utf16("好"), send);
	e.insert(Target::Terminal, &utf16("好"), send);
	assert_eq!(events.take(), [Event::Text("好".into()), Event::Text("好".into())]);
}

#[test]
fn finish_commits_only_the_remaining_preview() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.sync(&field("😀。", (4, 4)));
	assert!(e.preview(&utf16("hao"), -1, -1, send));
	assert!(e.preview(&utf16("好"), 2, 5, send));
	e.sync(&field("😀。", (4, 4)));
	assert_eq!(e.surrounding(true, 3), utf16("😀好"));
	assert_eq!(e.surrounding(false, 2), utf16("。"));
	e.finish(Target::Field, send);
	e.finish(Target::Field, send);
	assert_eq!(events.take(), [
		marked("hao", 3),
		marked("好", 3),
		marked("", 0),
		Event::Text("好".into())
	]);
}

#[test]
fn deleting_or_cancelling_a_preview_does_not_edit_the_terminal() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	assert!(e.preview(&utf16("你😀"), -1, -1, send));
	assert!(!e.preview(&utf16("x"), 2, 2, send));
	assert!(!e.preview(&utf16("x"), -1, 1, send));
	e.move_cursor(3, send);
	e.delete(Target::Terminal, Delete::Forward, 1, send);
	assert!(e.preview(&[], -1, -1, send));
	e.finish(Target::Terminal, send);
	assert_eq!(events.take(), [
		marked("你😀", 7),
		marked("你😀", 3),
		marked("你", 3),
		marked("", 0)
	]);
	assert!(e.preview(&utf16("拼"), -1, -1, send));
	assert!(e.composing());
	e.cancel(send);
	assert!(!e.composing());
	e.finish(Target::Terminal, send);
	assert_eq!(events.take(), [marked("拼", 3), marked("", 0)]);
}

#[test]
fn selection_and_replacement_use_field_bytes_and_surrounding_utf16() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.sync(&field("甲😀乙", (7, 7)));
	assert!(e.surrounding(true, 1).is_empty());
	e.select(3, 1, send);
	assert_eq!(e.caret(), 1);
	e.insert(Target::Field, &utf16("中"), send);
	assert_eq!(events.take(), [Event::SelectText { anchor: 7, focus: 3 }, Event::Text("中".into())]);
	assert_eq!(e.surrounding(true, 2), utf16("甲中"));
	assert_eq!(e.surrounding(false, 1), utf16("乙"));
	e.delete(Target::Field, Delete::Backward, 1, send);
	e.delete(Target::Field, Delete::Forward, 1, send);
	assert_eq!(taps(&events.take()), [Key::Backspace, Key::Delete]);
	assert_eq!(e.surrounding(true, 5), utf16("甲"));
	assert!(e.surrounding(false, 5).is_empty());
}

#[test]
fn deleting_multiple_units_selects_the_whole_range_before_one_backspace() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	e.sync(&field("甲😀乙", (10, 10)));
	e.delete(Target::Field, Delete::Backward, 3, |ev| events.borrow_mut().push(ev));
	let events = events.take();
	assert_eq!(events[0], Event::SelectText { anchor: 3, focus: 10 });
	assert_eq!(taps(&events[1..]), [Key::Backspace]);
	assert_eq!(e.surrounding(true, 10), utf16("甲"));
}

#[test]
fn backward_selection_inside_a_preview_keeps_the_focus_before_the_emoji() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	assert!(e.preview(&utf16("中😀"), -1, -1, send));
	e.select(3, 1, send);
	assert_eq!(e.caret(), 1);
	assert_eq!(events.take(), [marked("中😀", 7), Event::Preedit {
		text:   "中😀".into(),
		cursor: Some((7, 3)),
	}]);
}

#[test]
fn terminal_receives_key_pairs_and_multiline_paste_stays_text() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.delete(Target::Terminal, Delete::Backward, 1, send);
	e.delete(Target::Terminal, Delete::Forward, 1, send);
	e.move_cursor(4, send);
	e.insert(Target::Terminal, &utf16("\n"), send);
	assert_eq!(taps(&events.take()), [Key::Backspace, Key::Delete, Key::Right, Key::Enter]);
	for text in ["pwd\n", "pwd\r\n", "\r\n", "一\n二\n"] {
		e.insert(Target::Terminal, &utf16(text), send);
		assert_eq!(events.take(), [Event::Text(text.into())]);
	}
}

#[test]
fn a_field_commit_with_a_line_break_preserves_the_text_and_caret() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.sync(&field("甲乙", (3, 3)));
	assert!(e.preview(&utf16("ni"), -1, -1, send));
	e.insert(Target::Field, &utf16("你\n"), send);
	assert_eq!(events.take(), [marked("ni", 2), marked("", 0), Event::Text("你\n".into())]);
	assert_eq!(e.surrounding(true, 5), utf16("甲你\n"));
	assert_eq!(e.surrounding(false, 5), utf16("乙"));
}

#[test]
fn backspace_immediately_after_enter_removes_only_the_newline() {
	let mut e = Editor::new(true);
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.sync(&field("甲😀乙", (7, 7)));
	e.insert(Target::Field, &utf16("\n"), send);
	assert_eq!(e.caret(), 4);
	assert_eq!(e.surrounding(true, 4), utf16("甲😀\n"));
	e.delete(Target::Field, Delete::Backward, 1, send);
	assert_eq!(taps(&events.take()), [Key::Enter, Key::Backspace]);
	assert_eq!(e.caret(), 3);
	assert_eq!(e.surrounding(true, 4), utf16("甲😀"));
	assert_eq!(e.surrounding(false, 4), utf16("乙"));
}

#[test]
fn selection_after_enter_uses_the_new_byte_offsets() {
	let mut e = Editor::new(true);
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.sync(&field("甲乙😀", (6, 3)));
	e.insert(Target::Field, &utf16("\r"), send);
	assert_eq!(taps(&events.take()), [Key::Enter]);
	assert_eq!(e.caret(), 2);
	assert_eq!(e.surrounding(true, 2), utf16("甲\n"));
	e.select(4, 2, send);
	assert_eq!(events.take(), [Event::SelectText { anchor: 8, focus: 4 }]);
}

#[test]
fn enter_key_only_advances_the_caret_in_a_multiline_field() {
	for multiline in [true, false] {
		let mut e = Editor::new(multiline);
		let events = RefCell::new(Vec::new());
		e.sync(&field("甲😀乙", (7, 7)));
		e.enter(Target::Field, |event| events.borrow_mut().push(event));
		assert_eq!(taps(&events.take()), [Key::Enter]);
		assert_eq!(e.caret(), if multiline { 4 } else { 3 });
		assert_eq!(e.surrounding(true, 4), utf16(if multiline { "甲😀\n" } else { "甲😀" }));
		assert_eq!(e.surrounding(false, 1), utf16("乙"));
	}
}

#[test]
fn secrets_are_never_read_back() {
	let mut e = Editor::default();
	let mut input = field("abc", (1, 1));
	input.secret = true;
	e.sync(&input);
	let events = RefCell::new(Vec::new());
	e.insert(Target::of(&input), &utf16("密"), |ev| events.borrow_mut().push(ev));
	assert_eq!(events.take(), [Event::Text("密".into())]);
	let send = |ev| events.borrow_mut().push(ev);
	e.insert(Target::of(&input), &utf16("\n"), send);
	e.move_cursor(3, send);
	e.delete(Target::of(&input), Delete::Backward, 2, send);
	assert_eq!(taps(&events.take()), [Key::Enter, Key::Left, Key::Backspace, Key::Backspace]);
	assert!(e.surrounding(true, 8).is_empty());
	assert!(e.surrounding(false, 8).is_empty());
}

#[test]
fn cursor_queries_follow_moves_and_empty_replacements_before_the_next_frame() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	e.sync(&field("中😀A", (7, 7)));
	e.move_cursor(3, send);
	assert_eq!(taps(&events.take()), [Key::Left]);
	assert_eq!(e.surrounding(true, 10), utf16("中"));
	e.select(1, 3, send);
	assert_eq!(events.take(), [Event::SelectText { anchor: 3, focus: 7 }]);
	e.insert(Target::Field, &[], send);
	assert_eq!(e.surrounding(false, 10), utf16("A"));
	assert_eq!(taps(&events.take()), [Key::Backspace]);
}

#[test]
fn only_unhandled_ime_presses_in_fields_run_editing_commands() {
	use crate::EditCommand::{DeleteBackward, DeleteForward, MoveLeft};

	for (target, handled) in [
		(Target::Field, false),
		(Target::Secret, false),
		(Target::Field, true),
		(Target::Terminal, false),
	] {
		let mut e = Editor::default();
		e.sync(&field("abc", (2, 2)));
		let events = RefCell::new(Vec::new());
		let emit = |ev| events.borrow_mut().push(ev);
		e.move_cursor(3, emit);
		e.delete(target, Delete::Backward, 1, emit);
		e.delete(target, Delete::Forward, 1, emit);
		let mut commands = Vec::new();
		let mut keys = Vec::new();
		for event in events.take() {
			target.dispatch(event, |ev| {
				match ev {
					Event::Command(command) => commands.push(command),
					key => keys.push(key),
				}
				handled
			});
		}
		assert_eq!(taps(&keys), [Key::Left, Key::Backspace, Key::Delete]);
		if handled || target == Target::Terminal {
			assert!(commands.is_empty());
		} else {
			assert_eq!(commands, [MoveLeft { extend: false }, DeleteBackward, DeleteForward]);
		}
	}
}

#[test]
fn backspace_removes_the_character_before_the_caret() {
	let mut e = Editor::default();
	e.sync(&field("a中b", (4, 4)));
	let events = RefCell::new(Vec::new());
	e.delete(Target::Field, Delete::Backward, 1, |ev| events.borrow_mut().push(ev));
	assert_eq!(e.surrounding(true, 4), utf16("a"));
	assert_eq!(e.surrounding(false, 4), utf16("b"));
	assert_eq!(taps(&events.take()), [Key::Backspace]);
}

#[test]
fn resync_during_pinyin_and_focus_loss_keep_unsent_field_text() {
	let mut e = Editor::default();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	let draft = field("草稿😀", (6, 6));
	e.sync(&draft);
	assert!(e.preview(&utf16("zhong"), -1, -1, send));
	e.sync(&draft);
	assert!(e.composing());
	assert_eq!(e.surrounding(true, 20), utf16("草稿zhong"));
	e.cancel(send);
	e.sync(&draft);
	e.finish(Target::Field, send);
	assert_eq!(events.take(), [marked("zhong", 5), marked("", 0)]);
	assert_eq!(e.surrounding(true, 20), utf16("草稿"));
	assert_eq!(e.surrounding(false, 20), utf16("😀"));
}

#[test]
fn moving_the_composer_does_not_echo_the_imes_preview_back_as_an_edit() {
	let mut e = Editor::default();
	let mut sync = SelectionSync::default();
	let mut draft = field("继续", (6, 6));
	sync.sync(&draft, &mut e);
	assert_eq!(sync.pending(&e), Some((utf16("继续"), 2..2)));
	sync.sent();
	let events = RefCell::new(Vec::new());
	let send = |ev| events.borrow_mut().push(ev);
	for words in ["听", "听写😀"] {
		assert!(e.preview(&utf16(words), -1, -1, send));
		draft.caret.y -= 24.0;
		let field = draft.field.as_mut().unwrap();
		field.frame.h += 24.0;
		field.live = !field.live;
		sync.sync(&draft, &mut e);
		assert!(sync.pending(&e).is_none());
		assert!(e.composing());
	}
	e.finish(Target::Field, send);
	assert_eq!(events.take(), [
		marked("听", 3),
		marked("听写😀", 10),
		marked("", 0),
		Event::Text("听写😀".into())
	]);
	sync.sync(&field("继续听写😀", (16, 16)), &mut e);
	assert_eq!(sync.pending(&e), Some((utf16("继续听写😀"), 6..6)));
}

#[test]
fn notify_real_changes_and_retry_unsent_or_reconnected_selections() {
	let mut e = Editor::default();
	let mut sync = SelectionSync::default();
	sync.sync(&field("中a", (3, 3)), &mut e);
	sync.sent();
	e.select(0, 1, |_| {});
	sync.sync(&field("中a", (0, 3)), &mut e);
	assert_eq!(sync.pending(&e), Some((utf16("中a"), 0..1)));
	sync.sent();
	sync.sync(&field("文a", (0, 3)), &mut e);
	assert_eq!(sync.pending(&e), Some((utf16("文a"), 0..1)));
	sync.sync(&field("文a", (0, 3)), &mut e);
	assert_eq!(sync.pending(&e), Some((utf16("文a"), 0..1)));
	sync.sent();
	sync.sync(&field("", (0, 0)), &mut e);
	assert_eq!(sync.pending(&e), Some((vec![], 0..0)));
	sync.sent();
	sync.restart();
	assert_eq!(sync.pending(&e), Some((vec![], 0..0)));
}

#[test]
fn resynchronizes_when_the_utf16_document_fits_again() {
	let mut e = Editor::default();
	let mut sync = SelectionSync::default();
	let text = "😀".repeat(MAX_TEXT_LENGTH / 2);
	let limit = field(&text, (0, 0));
	sync.sync(&limit, &mut e);
	assert_eq!(sync.pending(&e).unwrap().0.len(), MAX_TEXT_LENGTH);
	sync.sent();
	sync.sync(&field(&format!("{text}a"), (0, 0)), &mut e);
	assert!(sync.pending(&e).is_none());
	sync.sync(&limit, &mut e);
	assert_eq!(sync.pending(&e), Some((utf16(&text), 0..0)));
}
