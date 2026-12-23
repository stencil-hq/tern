//! Single-line edit-in-place field with host-owned positioning and validation.

use std::marker::PhantomData;

use stencil_ui::{Document, EventKind, Handle, Key, NodeId, RetainedComponent, Tag};

/// What a retained [`InlineEdit`] bubbles ([`Document::emit`]): an edit, a
/// commit (Enter or blur), a cancel (Esc) or a Tab field-walk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineEditAction {
	/// The text after an edit.
	Input(String),
	/// The text on Enter.
	Commit(String),
	/// The text when the field loses focus.
	Blur(String),
	/// Esc was pressed.
	Cancel,
	/// Tab was pressed, with the field-walk direction.
	Move(String, InlineEditDirection),
}

/// Initial selection in an inline editor.
#[derive(Clone, Copy, Default)]
pub enum InlineSelection {
	/// Select the entire value.
	#[default]
	All,
	/// Select the part before the first non-leading dot.
	Stem,
	/// Select a caller-provided character range.
	Range(usize, usize),
}

/// Direction of a Tab move between inline fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineEditDirection {
	/// Move to the next field.
	Next,
	/// Move to the previous field.
	Previous,
}

/// A mounted inline editor; callers may position or style its input.
#[derive(Clone, Copy)]
pub struct InlineEditHandle {
	/// The editable input node.
	pub input: NodeId,
}

impl Handle for InlineEditHandle {
	fn root(&self) -> NodeId {
		self.input
	}
}

/// Edit a row or span in place; the host controls positioning and lifetime.
pub struct InlineEdit<A: 'static = ()> {
	value:          String,
	label:          String,
	class:          String,
	selection:      InlineSelection,
	focus_on_mount: bool,
	secret:         bool,
	walk:           bool,
	_marker:        PhantomData<fn() -> A>,
}

impl<A: 'static> Default for InlineEdit<A> {
	fn default() -> Self {
		Self {
			value:          String::new(),
			label:          String::new(),
			class:          String::new(),
			selection:      InlineSelection::All,
			focus_on_mount: true,
			secret:         false,
			walk:           false,
			_marker:        PhantomData,
		}
	}
}

impl<A: 'static> InlineEdit<A> {
	/// Sets the initial value.
	#[must_use]
	pub fn value(mut self, value: impl Into<String>) -> Self {
		self.value = value.into();
		self
	}

	/// Names the field for assistive technology.
	#[must_use]
	pub fn label(mut self, label: impl Into<String>) -> Self {
		self.label = label.into();
		self
	}

	/// Adds host-owned styling classes to the input.
	#[must_use]
	pub fn class(mut self, class: impl Into<String>) -> Self {
		self.class = class.into();
		self
	}

	/// Chooses the initial selection.
	#[must_use]
	pub const fn selection(mut self, selection: InlineSelection) -> Self {
		self.selection = selection;
		self
	}

	/// Controls whether mounting focuses the input and applies its initial
	/// selection.
	#[must_use]
	pub const fn focus_on_mount(mut self, focus: bool) -> Self {
		self.focus_on_mount = focus;
		self
	}

	/// Renders the field as a masked password input (`type="password"`).
	#[must_use]
	pub const fn secret(mut self, secret: bool) -> Self {
		self.secret = secret;
		self
	}

	/// Enables Tab / Shift+Tab field-walk emission ([`InlineEditAction::Move`]).
	#[must_use]
	pub const fn walk(mut self, walk: bool) -> Self {
		self.walk = walk;
		self
	}
}

/// Character offset ending the filename stem.
fn stem_end(value: &str) -> usize {
	let len = value.chars().count();
	if value.starts_with('.') {
		len
	} else {
		value.chars().position(|c| c == '.').unwrap_or(len)
	}
}

impl<A: 'static> InlineEdit<A> {
	/// The editor's canonical Document mount: the input, its host classes,
	/// initial value and initial selection; the typed [`InlineEditAction`]s
	/// bubble on edit.
	pub fn render(self, ui: &mut Document, parent: NodeId) -> InlineEditHandle {
		let input = ui.create(Tag::Input);
		for class in self.class.split_whitespace() {
			ui.add_class(input, class);
		}
		ui.set_attr(input, "type", if self.secret { "password" } else { "text" });
		ui.set_attr(input, "spellcheck", "false");
		ui.set_attr(input, "aria-label", self.label.clone());
		ui.append(parent, input);
		ui.set_input_value(input, &self.value);
		if self.focus_on_mount {
			let len = self.value.chars().count();
			let selection = match self.selection {
				InlineSelection::All => (0, len),
				InlineSelection::Stem => (0, stem_end(&self.value)),
				InlineSelection::Range(a, b) => (a.min(len), b.min(len)),
			};
			ui.focus(input);
			ui.select_input_range(input, selection.0, selection.1);
		}
		InlineEditHandle { input }
	}
}

/// Persistent state of a retained [`InlineEdit`].
pub struct InlineEditState {
	handle:  InlineEditHandle,
	walk:    bool,
	value:   String,
	applied: String,
}

impl<A: 'static> RetainedComponent for InlineEdit<A> {
	type Action = InlineEditAction;
	type Props<'a> = Self;
	type State = InlineEditState;

	const SHEET: Option<(&'static str, &'static stencil_ui::Sheet)> = None;

	fn mount(doc: &mut Document, parent: NodeId, props: Self) -> (NodeId, InlineEditState) {
		let value = props.value.clone();
		let walk = props.walk;
		let handle = props.render(doc, parent);
		let input = handle.input;
		doc.on_event(input, EventKind::Input, move |doc, _| {
			let value = doc.input_value(input).to_owned();
			doc.emit(input, InlineEditAction::Input(value));
		});
		doc.on_event(input, EventKind::Blur, move |doc, _| {
			let value = doc.input_value(input).to_owned();
			doc.emit(input, InlineEditAction::Blur(value));
		});
		doc.on_event(input, EventKind::KeyDown, move |doc, ev| match ev.key {
			Some(Key::Enter) => {
				ev.prevent();
				ev.stop();
				let value = doc.input_value(input).to_owned();
				doc.emit(input, InlineEditAction::Commit(value));
			},
			Some(Key::Escape) => {
				ev.prevent();
				ev.stop();
				doc.emit(input, InlineEditAction::Cancel);
			},
			Some(Key::Tab) if doc.component_state::<Self>(input).is_some_and(|s| s.walk) => {
				ev.prevent();
				ev.stop();
				let value = doc.input_value(input).to_owned();
				let direction = if ev.mods.shift {
					InlineEditDirection::Previous
				} else {
					InlineEditDirection::Next
				};
				doc.emit(input, InlineEditAction::Move(value, direction));
			},
			_ => ev.stop(),
		});
		(handle.input, InlineEditState { handle, walk, applied: value.clone(), value })
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut InlineEditState, props: Self) {
		doc.patch_attr(root, "type", if props.secret { "password" } else { "text" });
		doc.patch_attr(root, "aria-label", props.label);
		state.value = props.value;
		state.walk = props.walk;
	}

	fn render(doc: &mut Document, _root: NodeId, state: &mut InlineEditState) {
		if state.value != state.applied {
			doc.set_input_value(state.handle.input, &state.value);
			state.applied = state.value.clone();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::stem_end;

	#[test]
	fn stem_selection_stops_at_the_first_dot_except_for_dotfiles() {
		assert_eq!(stem_end("files.rs"), 5);
		assert_eq!(stem_end("a.tar.gz"), 1);
		assert_eq!(stem_end(".env"), 4);
		assert_eq!(stem_end("Makefile"), 8);
		assert_eq!(stem_end("é.txt"), 1);
	}
}
