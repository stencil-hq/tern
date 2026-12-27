use std::ops::Range;

use crate::{Event, Key, TextInput, conventions};

pub(super) const MAX_TEXT_LENGTH: usize = 8 * 1024;

// The host's draft excludes the IME's own preview. Moving the field on
// screen must not report that preview back as an edit.
#[derive(Default)]
pub(super) struct SelectionSync {
	host:  Option<(String, (usize, usize))>,
	dirty: bool,
}

impl SelectionSync {
	pub(super) fn sync(&mut self, input: &TextInput, editor: &mut Editor) {
		editor.sync(input);
		let field = input.field.as_ref().filter(|_| !input.secret);
		let (text, selection) = field.map_or(("", (0, 0)), |f| (f.text.as_str(), f.selection));
		if self
			.host
			.as_ref()
			.is_some_and(|(s, r)| s == text && *r == selection)
		{
			return;
		}
		self.host = (editor.text.len() <= MAX_TEXT_LENGTH).then(|| (text.to_owned(), selection));
		self.dirty = true;
	}

	pub(super) fn restart(&mut self) {
		self.dirty = true;
	}

	pub(super) fn pending(&self, editor: &Editor) -> Option<(Vec<u16>, Range<usize>)> {
		(self.dirty && editor.text.len() <= MAX_TEXT_LENGTH)
			.then(|| (editor.text.clone(), editor.selection.clone()))
	}

	pub(super) fn sent(&mut self) {
		self.dirty = false;
	}
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Target {
	Terminal,
	Field,
	Secret,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Delete {
	Backward,
	Forward,
}

impl Target {
	pub(super) fn dispatch(self, event: Event, mut send: impl FnMut(Event) -> bool) {
		let Event::Key { key, down: true, .. } = event else {
			send(event);
			return;
		};
		if send(event) || self == Self::Terminal {
			return;
		}
		if let Some(conventions::Binding::Text(Some(command))) = conventions::binding(
			key,
			Default::default(),
			crate::Keymap::Pc,
			conventions::TextInput::On,
		) {
			send(Event::Command(command));
		}
	}

	pub(super) const fn of(input: &TextInput) -> Self {
		if input.secret {
			Self::Secret
		} else if input.field.is_some() {
			Self::Field
		} else {
			Self::Terminal
		}
	}
}

// All offsets here count UTF-16 units, including the preview in the IME's
// document.
#[derive(Default)]
pub(super) struct Editor {
	pub(super) multiline: bool,
	pub(super) text:      Vec<u16>,
	pub(super) selection: Range<usize>,
	reversed:             bool,
	preview:              Option<Range<usize>>,
}

fn boundary(text: &[u16], at: usize) -> bool {
	at <= text.len() && !matches!(text.get(at), Some(0xdc00..=0xdfff))
}

fn bytes(text: &[u16]) -> usize {
	char::decode_utf16(text.iter().copied())
		.map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER).len_utf8())
		.sum()
}

impl Editor {
	pub(super) fn new(multiline: bool) -> Self {
		Self { multiline, ..Self::default() }
	}

	pub(super) fn sync(&mut self, input: &TextInput) {
		let Some(field) = input.field.as_ref().filter(|_| !input.secret) else {
			return;
		};
		let (a, b) = field.selection;
		let offset = |byte| {
			field.text[..field.text.floor_char_boundary(byte)]
				.encode_utf16()
				.count()
		};
		let range = offset(a.min(b))..offset(a.max(b));
		let mut text = field.text.encode_utf16().collect::<Vec<_>>();
		if let Some(marked) = self.preview.as_mut() {
			text.splice(range.clone(), self.text[marked.clone()].iter().copied());
			let start = range.start + (self.selection.start - marked.start);
			self.selection = start..start + self.selection.len();
			*marked = range.start..range.start + marked.len();
		} else {
			self.selection = range;
			self.reversed = a > b;
		}
		self.text = text;
	}

	pub(super) const fn composing(&self) -> bool {
		self.preview.is_some()
	}

	pub(super) const fn caret(&self) -> usize {
		if self.reversed {
			self.selection.start
		} else {
			self.selection.end
		}
	}

	pub(super) fn surrounding(&self, left: bool, count: usize) -> &[u16] {
		let start = self.selection.start;
		let end = self.selection.end;
		if left {
			let from = start.saturating_sub(count);
			&self.text[from + usize::from(!boundary(&self.text, from))..start]
		} else {
			let to = end.saturating_add(count).min(self.text.len());
			&self.text[end..to - usize::from(!boundary(&self.text, to))]
		}
	}

	fn preedit(&self) -> Event {
		let Some(range) = &self.preview else {
			return Event::Preedit { text: String::new(), cursor: None };
		};
		let anchor = if self.reversed {
			self.selection.end
		} else {
			self.selection.start
		};
		let byte = |index| bytes(&self.text[range.start..index]);
		Event::Preedit {
			text:   String::from_utf16_lossy(&self.text[range.clone()]),
			cursor: Some((byte(anchor), byte(self.caret()))),
		}
	}

	pub(super) fn select(&mut self, start: i32, end: i32, emit: impl Fn(Event)) {
		let (a, b) = (start as usize, end as usize);
		if !boundary(&self.text, a) || !boundary(&self.text, b) {
			return;
		}
		let range = a.min(b)..a.max(b);
		if let Some(marked) = &self.preview {
			if range.start >= marked.start && range.end <= marked.end {
				self.selection = range;
				self.reversed = a > b;
				emit(self.preedit());
			}
		} else {
			self.selection = range;
			self.reversed = a > b;
			emit(Event::SelectText { anchor: bytes(&self.text[..a]), focus: bytes(&self.text[..b]) });
		}
	}

	pub(super) fn preview(
		&mut self,
		text: &[u16],
		start: i32,
		end: i32,
		emit: impl Fn(Event),
	) -> bool {
		let replace = if (start, end) == (-1, -1) {
			self
				.preview
				.clone()
				.unwrap_or_else(|| self.selection.clone())
		} else {
			start as usize..end as usize
		};
		if replace.start > replace.end
			|| !boundary(&self.text, replace.start)
			|| !boundary(&self.text, replace.end)
			|| char::decode_utf16(text.iter().copied()).any(|c| c.is_err())
		{
			return false;
		}
		let range = if let Some(marked) = &self.preview {
			if replace.start < marked.start || replace.end > marked.end {
				return false;
			}
			marked.start..marked.end - replace.len() + text.len()
		} else {
			if text.is_empty() {
				return true;
			}
			if replace != self.selection {
				self.select(start, end, &emit);
			}
			replace.start..replace.start + text.len()
		};
		let caret = replace.start + text.len();
		self.text.splice(replace, text.iter().copied());
		self.selection = caret..caret;
		self.preview = (!range.is_empty()).then_some(range);
		emit(self.preedit());
		true
	}

	pub(super) fn cancel(&mut self, emit: impl Fn(Event)) {
		if let Some(range) = self.preview.take() {
			self.selection = range.start..range.start;
			self.text.drain(range);
			emit(self.preedit());
		}
	}

	pub(super) fn finish(&mut self, target: Target, emit: impl Fn(Event)) {
		if let Some(range) = self.preview.take() {
			let text = String::from_utf16_lossy(&self.text[range.clone()]);
			self.selection = range.end..range.end;
			emit(self.preedit());
			emit(Event::Text(text));
			if target != Target::Field {
				*self = Self::default();
			}
		}
	}

	pub(super) fn enter(&mut self, target: Target, emit: impl Fn(Event)) {
		self.finish(target, &emit);
		self.insert(target, &[u16::from(b'\n')], emit);
	}

	pub(super) fn insert(&mut self, target: Target, text: &[u16], emit: impl Fn(Event)) {
		self.cancel(&emit);
		if text.is_empty() {
			if !self.selection.is_empty() {
				self.delete(target, Delete::Backward, 1, emit);
			}
			return;
		}
		let value = String::from_utf16_lossy(text);
		let enter = matches!(value.as_str(), "\n" | "\r");
		if target == Target::Field && (!enter || self.multiline) {
			let replacement = if enter { "\n" } else { &value };
			let end = self.selection.start + text.len();
			self
				.text
				.splice(self.selection.clone(), replacement.encode_utf16());
			self.selection = end..end;
		}
		if enter {
			tap(Key::Enter, emit);
		} else {
			emit(Event::Text(value));
		}
	}

	pub(super) fn delete(
		&mut self,
		target: Target,
		direction: Delete,
		count: i32,
		emit: impl Fn(Event),
	) {
		if count <= 0 {
			return;
		}
		let before = direction == Delete::Backward;
		let mut range = self.selection.clone();
		if range.is_empty() {
			if before {
				range.start = range.start.saturating_sub(count as usize);
				range.start -= usize::from(!boundary(&self.text, range.start));
			} else {
				range.end = (range.end + count as usize).min(self.text.len());
				range.end += usize::from(!boundary(&self.text, range.end));
			}
		}
		if let Some(marked) = &self.preview {
			let start = range.start.max(marked.start);
			let end = range.end.min(marked.end);
			if start < end {
				self.preview(&[], start as i32, end as i32, emit);
			}
			return;
		}
		let key = if before { Key::Backspace } else { Key::Delete };
		if target == Target::Field {
			if range != self.selection && range.len() > 1 {
				self.select(range.start as i32, range.end as i32, &emit);
			}
			self.selection = range.start..range.start;
			self.text.drain(range);
			tap(key, emit);
		} else {
			for _ in 0..(count as usize).min(MAX_TEXT_LENGTH) {
				tap(key, &emit);
			}
		}
	}

	pub(super) fn move_cursor(&mut self, direction: i32, emit: impl Fn(Event)) {
		let key = match direction {
			1 => Key::Up,
			2 => Key::Down,
			3 => Key::Left,
			4 => Key::Right,
			_ => return,
		};
		if matches!(key, Key::Left | Key::Right) {
			let bounds = self.preview.clone().unwrap_or(0..self.text.len());
			let step = usize::from(self.selection.is_empty());
			let mut index = match key {
				Key::Left => self.selection.start.saturating_sub(step).max(bounds.start),
				_ => (self.selection.end + step).min(bounds.end),
			};
			if !boundary(&self.text, index) {
				index = if key == Key::Left {
					index - 1
				} else {
					index + 1
				};
			}
			self.selection = index..index;
			if self.preview.is_some() {
				emit(self.preedit());
				return;
			}
		}
		if self.preview.is_none() {
			tap(key, emit);
		}
	}
}

fn tap(key: Key, emit: impl Fn(Event)) {
	let (code, unshifted) = key.us_physical();
	for down in [true, false] {
		emit(Event::Key {
			key,
			code,
			unshifted,
			chars: conventions::named_characters(key).map_or_default(String::from),
			mods: Default::default(),
			repeat: false,
			down,
		});
	}
}
