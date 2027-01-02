//! Transactions: a transform plus selection, stored marks and metadata
//! (`ProseMirror`'s `transaction.ts`).

use std::{
	cell::Cell,
	ops::{Deref, DerefMut},
	sync::Arc,
};

use web_time::{SystemTime, UNIX_EPOCH};

use super::{selection::Selection, state::EditorState};
use crate::edit::{
	model::{Mark, MarkSet, MarkType, Node, Slice},
	transform::Transform,
};

/// What an input rule did, kept so Backspace right after can undo it
/// (the input-rule undo record): the rule's own transform, and the
/// typed text with the range it went to.
#[derive(Clone, Debug)]
pub struct RuleUndo {
	/// The rule's transform (its steps and the documents before each).
	pub transform: Transform,
	/// Where the typed text starts.
	pub from:      usize,
	/// Where the typed text ends (the range it ended up in before the
	/// rule ran).
	pub to:        usize,
	/// The typed text (`"\n"` for a rule triggered by Enter).
	pub text:      String,
}

/// Where a transaction's change came from, for the view and history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UiEvent {
	/// A paste.
	Paste,
	/// A cut.
	Cut,
	/// A drop.
	Drop,
}

/// Metadata a transaction carries (`ProseMirror`'s string-keyed
/// meta, typed).
#[derive(Clone, Debug, Default)]
pub struct Meta {
	/// `Some(false)`: keep the change out of the undo history.
	pub add_to_history:         Option<bool>,
	/// Start a new undo group with this change (`closeHistory`).
	pub close_history:          bool,
	/// Made by an input rule (Tiptap's `inputRule` meta).
	pub from_input_rule:        bool,
	/// The undo record of the input rule this transaction applies.
	pub input_rule:             Option<Arc<RuleUndo>>,
	/// The IME composition this change belongs to.
	pub composition:            Option<u32>,
	/// A selection change made with the pointer.
	pub pointer:                bool,
	/// A selection the host places (find, Source mode): it stays where it does
	/// not show (in a figure's source).
	pub host:                   bool,
	/// The user action that made it.
	pub ui_event:               Option<UiEvent>,
	/// Skip the clear-document rule for this change.
	pub prevent_clear_document: bool,
	/// Appended to another transaction by an append hook.
	pub appended:               bool,
	/// Run input rules over this text, inserted at this position, after
	/// the transaction applies (set by
	/// `insert_content_at`; the host runs them).
	pub apply_input_rules:      Option<(usize, String)>,
}

/// Bits of [`Transaction::updated`].
const UPDATED_SEL: u8 = 1;
/// Stored marks set explicitly.
const UPDATED_MARKS: u8 = 2;
/// Scroll requested.
const UPDATED_SCROLL: u8 = 4;

/// A change to an editor state: document steps (it dereferences to its
/// [`Transform`]), a selection, stored marks and metadata.
///
/// The selection is the start state's mapped through the steps until set;
/// stored marks clear whenever a step is added.
#[derive(Clone, Debug)]
pub struct Transaction {
	/// The document changes.
	transform:    Transform,
	/// When it was made, in milliseconds since the Unix epoch.
	time_ms:      u64,
	/// The selection (valid for `sel_for` steps).
	sel:          Cell<Selection>,
	/// The step count `sel` is valid for.
	sel_for:      Cell<usize>,
	/// `UPDATED_*` bits.
	updated:      u8,
	/// Stored marks (valid while the step count is `marks_for`).
	stored_marks: Option<MarkSet>,
	/// The step count the stored marks were set at.
	marks_for:    usize,
	/// The undo record of the state it started from.
	rule_undo:    Option<Arc<RuleUndo>>,
	/// Its metadata.
	pub meta:     Meta,
}

/// A transaction's state at one point, to roll back to
/// ([`Transaction::checkpoint`]).
#[derive(Clone, Debug)]
pub struct Checkpoint {
	/// The step count.
	steps:        usize,
	/// The selection and the step count it was valid for.
	sel:          (Selection, usize),
	/// The update bits.
	updated:      u8,
	/// The stored marks and their step count.
	stored_marks: (Option<MarkSet>, usize),
	/// The metadata.
	meta:         Meta,
}

impl Transaction {
	/// A transaction starting at `state`.
	pub fn new(state: &EditorState) -> Self {
		let time_ms = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.map_or_default(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
		Self {
			transform: Transform::new(state.doc.clone()),
			time_ms,
			sel: Cell::new(state.selection),
			sel_for: Cell::new(0),
			updated: 0,
			stored_marks: state.stored_marks.clone(),
			marks_for: 0,
			rule_undo: state.rule_undo.clone(),
			meta: Meta::default(),
		}
	}

	/// Its transform.
	pub const fn transform(&self) -> &Transform {
		&self.transform
	}

	/// When it was made, in milliseconds since the Unix epoch.
	pub const fn time_ms(&self) -> u64 {
		self.time_ms
	}

	/// Sets its timestamp.
	pub const fn set_time(&mut self, time_ms: u64) -> &mut Self {
		self.time_ms = time_ms;
		self
	}

	/// The input-rule undo record of the state it started from (what
	/// `undo_input_rule` undoes).
	pub const fn rule_undo(&self) -> Option<&Arc<RuleUndo>> {
		self.rule_undo.as_ref()
	}

	/// The current selection: the start state's mapped through the steps,
	/// or the one set since.
	pub fn selection(&self) -> Selection {
		let n = self.transform.steps().len();
		if self.sel_for.get() < n {
			let mapped = self
				.sel
				.get()
				.map(self.transform.doc(), &self.transform.mapping().slice_from(self.sel_for.get()));
			self.sel.set(mapped);
			self.sel_for.set(n);
		}
		self.sel.get()
	}

	/// Sets the selection (which must point into the current document);
	/// clears stored marks.
	pub fn set_selection(&mut self, selection: Selection) -> &mut Self {
		debug_assert!(
			selection.to() <= self.transform.doc().content().size(),
			"selection {selection:?} outside the document"
		);
		self.sel.set(selection);
		self.sel_for.set(self.transform.steps().len());
		self.updated = (self.updated | UPDATED_SEL) & !UPDATED_MARKS;
		self.stored_marks = None;
		self
	}

	/// Whether the selection was set explicitly.
	pub const fn selection_set(&self) -> bool {
		self.updated & UPDATED_SEL != 0
	}

	/// The stored marks: what the next typed text gets (`None`: the marks
	/// at the caret). Any step clears them.
	pub fn stored_marks(&self) -> Option<&MarkSet> {
		if self.marks_for == self.transform.steps().len() {
			self.stored_marks.as_ref()
		} else {
			None
		}
	}

	/// Sets the stored marks.
	pub fn set_stored_marks(&mut self, marks: Option<MarkSet>) -> &mut Self {
		self.stored_marks = marks;
		self.marks_for = self.transform.steps().len();
		self.updated |= UPDATED_MARKS;
		self
	}

	/// Whether the stored marks were set explicitly (since the last step).
	pub fn stored_marks_set(&self) -> bool {
		self.updated & UPDATED_MARKS != 0 && self.marks_for == self.transform.steps().len()
	}

	/// Makes the stored marks (or, without them, the marks at the
	/// selection's start) equal `marks`.
	pub fn ensure_marks(&mut self, marks: MarkSet) -> &mut Self {
		let current = match self.stored_marks() {
			Some(m) => m.clone(),
			None => self.selection().rfrom(self.transform.doc()).marks(),
		};
		if !current.same(&marks) {
			self.set_stored_marks(Some(marks));
		}
		self
	}

	/// Adds `mark` to the stored marks (starting from the marks at the
	/// head).
	pub fn add_stored_mark(&mut self, mark: &Mark) -> &mut Self {
		let base = self.marks_at_head();
		self.ensure_marks(mark.add_to_set(&base))
	}

	/// Removes `mark` from the stored marks (starting from the marks at the
	/// head).
	pub fn remove_stored_mark(&mut self, mark: &Mark) -> &mut Self {
		let base = self.marks_at_head();
		self.ensure_marks(mark.remove_from_set(&base))
	}

	/// Removes marks of type `kind` from the stored marks.
	pub fn remove_stored_mark_type(&mut self, kind: MarkType) -> &mut Self {
		let base = self.marks_at_head();
		self.ensure_marks(base.without_type(kind))
	}

	/// The stored marks, or the marks at the selection head.
	fn marks_at_head(&self) -> MarkSet {
		match self.stored_marks() {
			Some(m) => m.clone(),
			None => self.selection().rhead(self.transform.doc()).marks(),
		}
	}

	/// Replaces the selection with `slice`.
	pub fn replace_selection(&mut self, slice: &Slice) -> &mut Self {
		self.selection().replace(self, slice);
		self
	}

	/// Replaces the selection with `node`; with `inherit_marks`, inline
	/// content takes the marks where it goes.
	pub fn replace_selection_with(&mut self, node: Node, inherit_marks: bool) -> &mut Self {
		let sel = self.selection();
		let node = if inherit_marks {
			node.mark(self.marks_for(sel.from(), sel.to()))
		} else {
			node
		};
		sel.replace_with(self, node);
		self
	}

	/// The marks content inserted over `from..to` gets: the stored marks,
	/// else the marks at `from` (across the range when it is not empty).
	fn marks_for(&self, from: usize, to: usize) -> MarkSet {
		if let Some(m) = self.stored_marks() {
			return m.clone();
		}
		let doc = self.transform.doc();
		let rf = doc.resolve(from);
		if to == from {
			rf.marks()
		} else {
			rf.marks_across(&doc.resolve(to)).unwrap_or_default()
		}
	}

	/// Deletes the selection.
	pub fn delete_selection(&mut self) -> &mut Self {
		self.selection().replace(self, &Slice::empty());
		self
	}

	/// Replaces `range` (or the selection, when `None`) with `text`, which
	/// takes the stored marks or the marks where it goes.
	pub fn insert_text(&mut self, text: &str, range: Option<(usize, usize)>) -> &mut Self {
		let Some((from, to)) = range else {
			if text.is_empty() {
				return self.delete_selection();
			}
			return self.replace_selection_with(Node::text_node(text, MarkSet::none()), true);
		};
		if text.is_empty() {
			if let Err(e) = self.transform.delete_range(from, to) {
				tracing::warn!("deleting {from}..{to} failed: {e}");
			}
			return self;
		}
		let marks = self.marks_for(from, to);
		if let Err(e) = self
			.transform
			.replace_range_with(from, to, Node::text_node(text, marks))
		{
			tracing::warn!("inserting text at {from}..{to} failed: {e}");
		}
		let sel = self.selection();
		if !sel.empty() && sel.to() == from + text.len() {
			let near = Selection::near(&sel.rto(self.transform.doc()), 1);
			self.set_selection(near);
		}
		self
	}

	/// Asks the view to scroll the selection into view.
	pub const fn scroll_into_view(&mut self) -> &mut Self {
		self.updated |= UPDATED_SCROLL;
		self
	}

	/// Whether [`Self::scroll_into_view`] was called.
	pub const fn scrolled_into_view(&self) -> bool {
		self.updated & UPDATED_SCROLL != 0
	}

	/// Whether it carries no metadata (and can safely be extended).
	pub const fn is_generic(&self) -> bool {
		let m = &self.meta;
		m.add_to_history.is_none()
			&& !m.close_history
			&& !m.from_input_rule
			&& m.input_rule.is_none()
			&& m.composition.is_none()
			&& !m.pointer
			&& !m.host
			&& m.ui_event.is_none()
			&& !m.prevent_clear_document
			&& !m.appended
			&& m.apply_input_rules.is_none()
	}

	/// A point to roll back to.
	pub fn checkpoint(&self) -> Checkpoint {
		Checkpoint {
			steps:        self.transform.steps().len(),
			sel:          (self.sel.get(), self.sel_for.get()),
			updated:      self.updated,
			stored_marks: (self.stored_marks.clone(), self.marks_for),
			meta:         self.meta.clone(),
		}
	}

	/// Rolls back to `cp`: drops the steps since and restores the
	/// selection, stored marks and metadata.
	pub fn rollback(&mut self, cp: Checkpoint) {
		self.transform.truncate(cp.steps);
		self.sel.set(cp.sel.0);
		self.sel_for.set(cp.sel.1);
		self.updated = cp.updated;
		self.stored_marks = cp.stored_marks.0;
		self.marks_for = cp.stored_marks.1;
		self.meta = cp.meta;
	}
}

impl Deref for Transaction {
	type Target = Transform;

	fn deref(&self) -> &Transform {
		&self.transform
	}
}

impl DerefMut for Transaction {
	fn deref_mut(&mut self) -> &mut Transform {
		&mut self.transform
	}
}
