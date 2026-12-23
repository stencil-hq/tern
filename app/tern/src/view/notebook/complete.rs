//! Kernel completion in code cells, as `JupyterLab`'s completer does it.
//!
//! ⇥ in a code cell's editor with something other than whitespace before
//! the caret on its line ([`wants_tab`]; else ⇥ indents as the editor
//! does) asks the kernel (starting it if it isn't running) for the matches
//! at the caret. A single match goes in at once; several open a
//! [`CompletionList`] at the caret: the kind's icon, the match with the typed
//! start marked, the kind on the right and the selected match's signature
//! in the line under the list. ↑ ↓ ⇞ ⇟ move, ⏎ or ⇥ insert (one undo step
//! replacing what the kernel said it completes), Esc closes. Typing
//! narrows the list; typing past the word (a `.`, a space) asks again, a
//! caret leaving it or the editor losing focus closes it. With the
//! `complete_while_typing` setting the list also opens by itself shortly
//! after an identifier character or a `.` is typed. Replies to requests a
//! newer one replaced are dropped.

use stencil_i18n::tr;
use stencil_kit::{Completion as CompletionList, ListboxAction, ListboxReveal, ListboxRow};
use stencil_notebook::{
	CellKind,
	kernel::{Completion, Completions, RequestId},
};
use stencil_textbuf::{ChangeSet, EditKind, Selections, Transaction};
use stencil_ui::{Document, Key, KeyPress, NodeId};
use tern_icons::Icon;

use super::{Phase, code_id, kernel};
use crate::view::Tern;

/// How long typing rests before the list opens by itself (ms; the
/// `complete_while_typing` setting).
const DEBOUNCE_MS: f64 = 200.0;

/// A block's completion: the request out, the open list.
#[derive(Default)]
pub struct Completer {
	/// The request waiting for its reply.
	asked: Option<Asked>,
	/// The open list.
	open:  Option<Open>,
	/// Counts edits: a typing pause that comes due after another edit was
	/// overtaken.
	typed: u64,
}

/// A request waiting for the kernel.
struct Asked {
	/// The request (`None`: the kernel is still starting).
	request:  Option<RequestId>,
	/// The kernel epoch when asked.
	epoch:    u64,
	/// The cell it completes in.
	cell:     u32,
	/// The cell's text when asked.
	code:     String,
	/// The caret then (chars, as the kernel counts).
	cursor:   usize,
	/// ⇥ asked (a single match goes in at once); typing asked otherwise.
	explicit: bool,
}

/// The open list.
struct Open {
	/// The cell.
	cell:    u32,
	/// Where the replaced text starts (bytes).
	start:   usize,
	/// The caret when the list opened (bytes).
	head:    usize,
	/// Bytes after the caret the kernel's range also replaces.
	tail:    usize,
	/// Every match the kernel gave.
	matches: Vec<Completion>,
	/// Indices of the matches listed (what's typed narrows them).
	shown:   Vec<usize>,
	/// The popover.
	list:    CompletionList,
}

impl Completer {
	/// Whether the list shows.
	pub const fn is_open(&self) -> bool {
		self.open.is_some()
	}

	/// Whether a request waits for the kernel.
	#[cfg(native)]
	pub const fn asking(&self) -> bool {
		self.asked.is_some()
	}

	/// The open list's first `n` completions (the phone's key row chips).
	pub fn matches(&self, n: usize) -> Vec<String> {
		self.open.as_ref().map_or_else(Vec::new, |o| {
			o.shown
				.iter()
				.take(n)
				.map(|&i| o.matches[i].text.clone())
				.collect()
		})
	}

	/// What `state` reports.
	pub fn state(&self, doc: &Document) -> serde_json::Value {
		let open = self.open.as_ref().map(|o| {
			serde_json::json!({
				"cell": o.cell,
				"items": o.shown.iter().take(20).map(|&i| serde_json::json!({
					"text": o.matches[i].text,
					"kind": o.matches[i].kind,
				})).collect::<Vec<_>>(),
				"count": o.shown.len(),
				"selected": o.shown.get(o.list.sel(doc)).map(|&i| o.matches[i].text.clone()),
			})
		});
		serde_json::json!({ "asking": self.asked.is_some(), "open": open })
	}
}

/// Whether `c` continues a Python identifier.
fn ident_char(c: char) -> bool {
	c.is_alphanumeric() || c == '_'
}

/// Whether a caret at `head` in `code` still completes the word a list
/// opened at `opened` for the text from `start`: it didn't go back past
/// `start`, and what was typed since are identifier characters (or `/`,
/// going on in a path).
fn continues(code: &str, start: usize, opened: usize, head: usize) -> bool {
	head >= start
		&& (head <= opened
			|| code
				.get(opened..head)
				.is_some_and(|t| t.chars().all(|c| ident_char(c) || c == '/')))
}

/// The byte offset of char `chars` in `text` (its end when past it).
fn byte_of(text: &str, chars: usize) -> usize {
	text
		.char_indices()
		.nth(chars)
		.map_or(text.len(), |(i, _)| i)
}

/// The focused block's edited code cell: its key, text and caret (bytes),
/// when the editor holds one caret and no selection.
pub(super) fn caret(app: &Tern, id: u64) -> Option<(u32, String, usize)> {
	let view = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)?;
	if view.phase != Phase::Ready {
		return None;
	}
	let key = view.editing(&app.ui)?;
	let cell = view.model.as_ref()?.get(key)?;
	if cell.kind != CellKind::Code {
		return None;
	}
	let sels = view
		.views
		.get(key)?
		.code?
		.view(&app.ui)?
		.selections()
		.clone();
	let primary = sels.primary();
	if sels.len() != 1 || !primary.is_empty() {
		return None;
	}
	Some((key, cell.doc.borrow().text.to_string(), primary.head))
}

/// Whether ⇥ completes in the focused block: its edited code cell has
/// something other than whitespace before the caret on the caret's line
/// (`JupyterLab`; else ⇥ indents), or the list is open (⇥ inserts).
pub fn wants_tab(app: &Tern) -> bool {
	let Some(id) = super::focused(app) else {
		return false;
	};
	if app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.complete.is_open())
	{
		return true;
	}
	caret(app, id).is_some_and(|(_, code, head)| {
		let line = code[..head].rsplit('\n').next().unwrap_or("");
		!line.trim().is_empty()
	})
}

/// ⇥ in block `id`: inserts the selected match while the list is open,
/// else asks the kernel.
pub fn tab(app: &mut Tern, id: u64) {
	if app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.complete.is_open())
	{
		accept(app, id, None);
	} else {
		request(app, id, true);
	}
}

/// Asks block `id`'s kernel for the matches at the edited cell's caret
/// (`explicit`: ⇥ asked), starting the kernel when it isn't running.
pub fn request(app: &mut Tern, id: u64, explicit: bool) {
	let Some((cell, code, head)) = caret(app, id) else {
		return;
	};
	let cursor = code[..head].chars().count();
	if app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.kernel.kernel_mut().is_none())
	{
		if !explicit {
			// Typing never starts a kernel; ⇥ does.
			return;
		}
		kernel::start(app, id);
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let epoch = view.kernel.epoch;
	let request = view.kernel.kernel_mut().map(|k| k.complete(&code, cursor));
	tracing::debug!(id, cell, cursor, explicit, "notebook completion asked");
	view.complete.asked = Some(Asked { request, epoch, cell, code, cursor, explicit });
}

/// Sends a request that waited for the kernel to start and shows the
/// reply to the current one; whether anything changed.
pub fn poll(app: &mut Tern, id: u64) -> bool {
	let reply = {
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		else {
			return false;
		};
		let Some(asked) = view.complete.asked.as_mut() else {
			return false;
		};
		if asked.epoch != view.kernel.epoch {
			view.complete.asked = None;
			return false;
		}
		if asked.request.is_none() {
			if view.kernel.dead.is_some() {
				view.complete.asked = None;
				return false;
			}
			if let Some(kernel) = view.kernel.kernel_mut() {
				asked.request = Some(kernel.complete(&asked.code, asked.cursor));
			}
			return false;
		}
		match view.kernel.completions.take() {
			Some((request, completions)) if Some(request) == asked.request => completions,
			// A stale reply: its request was replaced.
			Some(_) | None => return false,
		}
	};
	let Some(asked) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.asked.take())
	else {
		return false;
	};
	answer(app, id, &asked, reply);
	true
}

/// The kernel answered `asked` with `reply`: inserts a single match (⇥),
/// lists several, or closes the list when nothing matches.
fn answer(app: &mut Tern, id: u64, asked: &Asked, reply: Completions) {
	close(app, id);
	let Some((cell, code, head)) = caret(app, id) else {
		return;
	};
	let start = byte_of(&asked.code, reply.start);
	let at = byte_of(&asked.code, asked.cursor);
	let end = byte_of(&asked.code, reply.end).max(at);
	// The reply still fits when the text up to its start is as it was and
	// the caret didn't go back past it.
	if cell != asked.cell || head < start || code.get(..start) != asked.code.get(..start) {
		return;
	}
	if !continues(&code, start, at, head) {
		return;
	}
	let typed = &code[start..head];
	let shown = narrow(&reply.matches, typed);
	if shown.is_empty() {
		return;
	}
	let tail = end - at;
	if asked.explicit && shown.len() == 1 && code == asked.code {
		let text = reply.matches[shown[0]].text.clone();
		insert(app, id, cell, start, head + tail, &text);
		return;
	}
	let Some(caret_box) = ({
		let Tern { ui, stage, .. } = &mut *app;
		stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
			.and_then(|v| {
				let cv = v.views.get_mut(cell)?;
				let doc = v.model.as_ref()?.get(cell)?.doc.borrow();
				cv.code?
					.with_view(ui, |ui, view| view.caret_box(ui, &doc))
					.flatten()
			})
	}) else {
		return;
	};
	let rows = rows(&reply.matches, &shown, typed);
	let list = CompletionList::mount(
		&mut app.ui,
		"nb-cmp",
		&tr!("blocks.notebook.completions"),
		&rows,
		caret_box,
	);
	hear(&mut app.ui, id, list.root());
	let open = Open { cell, start, head: at, tail, matches: reply.matches, shown, list };
	sync_doc(&mut app.ui, &open);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.complete.open = Some(open);
	}
	super::sync_assist(app, id);
}

/// The matches `typed` starts (ignoring case), by index, in the kernel's
/// order.
fn narrow(matches: &[Completion], typed: &str) -> Vec<usize> {
	let typed = typed.to_lowercase();
	matches
		.iter()
		.enumerate()
		.filter(|(_, m)| m.text.to_lowercase().starts_with(&typed))
		.map(|(i, _)| i)
		.collect()
}

/// The list's rows for `shown` of `matches`, `typed` marked.
fn rows(matches: &[Completion], shown: &[usize], typed: &str) -> Vec<ListboxRow> {
	let marked = typed.chars().count();
	shown
		.iter()
		.map(|&i| {
			let m = &matches[i];
			ListboxRow {
				icon: Some(icon(&m.kind, &m.text).any()),
				label: m.text.clone(),
				marks: Some((0..marked).collect()),
				detail: m.kind.clone(),
				..Default::default()
			}
		})
		.collect()
}

/// A match's icon by its kind (the kernel's and jedi's names).
fn icon(kind: &str, text: &str) -> Icon {
	match kind {
		"module" => Icon::Box,
		"class" => Icon::Layers,
		"function" => Icon::Braces,
		"property" => Icon::Sliders,
		"keyword" => Icon::Code,
		"param" => Icon::Tag,
		"key" => Icon::Key,
		"magic" => Icon::Wand,
		"path" if text.ends_with('/') => Icon::Folder,
		"path" => Icon::File,
		_ => Icon::Hash,
	}
}

/// Takes block `id`'s list's pointer picks and highlight changes.
fn hear(doc: &mut Document, id: u64, root: NodeId) {
	doc.attach_component_sheets(root, stencil_kit::COMPLETION_HOST, &[
		super::NOTEBOOK,
		super::PHONE,
	]);
	doc.on_action(root, move |doc, action: &ListboxAction| {
		let action = *action;
		crate::view::defer(doc, move |app| match action {
			ListboxAction::Select(_) => selected(app, id),
			ListboxAction::Activate(i, _) => accept(app, id, Some(i)),
		});
		true
	});
}

/// The highlight of block `id`'s list moved: its signature follows.
fn selected(app: &mut Tern, id: u64) {
	let Tern { ui, stage, .. } = app;
	if let Some(open) = stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.open.as_ref())
	{
		sync_doc(ui, open);
	}
}

/// Shows the selected match's signature under the list.
fn sync_doc(ui: &mut Document, open: &Open) {
	let signature = open
		.shown
		.get(open.list.sel(ui))
		.and_then(|&i| open.matches[i].signature.as_deref());
	open.list.set_doc(ui, signature);
}

/// Closes block `id`'s list and forgets its request.
pub fn close(app: &mut Tern, id: u64) {
	{
		let Tern { ui, stage, .. } = app;
		if let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) {
			view.complete.asked = None;
			if let Some(open) = view.complete.open.take() {
				open.list.remove(ui);
			}
		}
	}
	super::sync_assist(app, id);
}

/// Selects row `i` (`reveal`: scrolls it into view).
fn select(app: &mut Tern, id: u64, i: usize, reveal: bool) {
	let Tern { ui, stage, .. } = app;
	if let Some(open) = stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.open.as_mut())
		&& open.list.select(
			ui,
			i,
			if reveal {
				ListboxReveal::Nearest
			} else {
				ListboxReveal::None
			},
		) {
		sync_doc(ui, open);
	}
}

/// Moves the selection `by` rows.
fn step(app: &mut Tern, id: u64, by: isize) {
	if let Some(to) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.open.as_ref())
		.map(|o| o.list.step_to(&app.ui, by))
	{
		select(app, id, to, true);
	}
}

/// Inserts completion `i` of the open list (a key row chip on the phone).
pub fn pick(app: &mut Tern, id: u64, i: usize) {
	accept(app, id, Some(i));
	app.render();
}

/// Inserts row `i` (`None`: the selected one) over what it completes.
fn accept(app: &mut Tern, id: u64, i: Option<usize>) {
	let Some(open) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.open.take())
	else {
		return;
	};
	super::sync_assist(app, id);
	let text = open
		.shown
		.get(i.unwrap_or_else(|| open.list.sel(&app.ui)))
		.map(|&m| open.matches[m].text.clone());
	open.list.remove(&mut app.ui);
	let (Some(text), Some((cell, code, head))) = (text, caret(app, id)) else {
		return;
	};
	if cell != open.cell || head < open.start {
		return;
	}
	insert(app, id, cell, open.start, (head + open.tail).min(code.len()), &text);
}

/// Replaces bytes `start..end` of cell `cell` with `text` as one undo step,
/// the caret after it.
fn insert(app: &mut Tern, id: u64, cell: u32, start: usize, end: usize, text: &str) {
	let tx = {
		let Tern { ui, stage, .. } = app;
		let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
			return;
		};
		let (Some(cv), Some(model)) = (view.views.get_mut(cell), view.model.as_mut()) else {
			return;
		};
		let (Some(code), Some(c)) = (cv.code, model.get_mut(cell)) else {
			return;
		};
		let mut cell_doc = c.doc.borrow_mut();
		let len = cell_doc.text.len();
		let end = end.min(len);
		let start = start.min(end);
		let before = code
			.view(ui)
			.map_or_else(|| Selections::caret(len), |v| v.selections().clone());
		let tx = Transaction {
			changes: ChangeSet::replace(len, start..end, text),
			before,
			after: Selections::caret(start + text.len()),
			kind: EditKind::Replace,
			at_ms: ui.now,
		};
		code.with_data(ui, &mut *cell_doc, |ui, view, d| view.apply(ui, d, &tx));
		tx
	};
	super::edited(app, code_id(id, cell), &tx);
}

/// An edit in cell `cell` of block `id`: the open list narrows (or asks
/// again once the typing left the word); with the typing setting, typing
/// an identifier character or a `.` opens it after a pause.
pub fn edited(app: &mut Tern, id: u64, cell: u32, tx: &Transaction) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	view.complete.typed += 1;
	let typed_now = view.complete.typed;
	if let Some((start, opened)) = view.complete.open.as_ref().map(|o| (o.start, o.head)) {
		match caret(app, id) {
			Some((key, code, head)) if key == cell && continues(&code, start, opened, head) => {
				narrow_open(app, id, &code[start..head]);
			},
			Some((key, code, head)) if key == cell && code[..head].ends_with('.') => {
				// A `.` typed after the word: its attributes.
				close(app, id);
				request(app, id, false);
			},
			_ => close(app, id),
		}
		return;
	}
	// The phone's key row shows completions as chips, asked while typing.
	let while_typing =
		app.session.settings.notebook.complete_while_typing || crate::view::phone::on(app);
	if !while_typing || tx.kind != EditKind::Insert {
		return;
	}
	let opens = tx
		.changes
		.edits()
		.last()
		.and_then(|e| e.text.chars().last())
		.is_some_and(|c| ident_char(c) || c == '.');
	if opens
		&& let Some(root) = app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.map(|v| v.root)
	{
		app.ui.debounce(root, DEBOUNCE_MS, move |doc| {
			doc.emit(root, super::NotebookAction::Complete(typed_now));
		});
	}
}

/// Opens completion after typing rests, when no newer edit overtook it.
pub(super) fn due_complete(app: &mut Tern, id: u64, typed_now: u64) {
	let current = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.map(|v| v.complete.typed);
	if current == Some(typed_now)
		&& app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.is_some_and(|v| !v.complete.is_open())
	{
		request(app, id, false);
	}
}

/// Narrows the open list to the matches `typed` starts; closes it when
/// none does.
fn narrow_open(app: &mut Tern, id: u64, typed: &str) {
	let Some(open) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.open.take())
	else {
		return;
	};
	super::sync_assist(app, id);
	let shown = narrow(&open.matches, typed);
	open.list.remove(&mut app.ui);
	if shown.is_empty() {
		super::sync_assist(app, id);
		return;
	}
	let Some(caret_box) = ({
		let Tern { ui, stage, .. } = &mut *app;
		stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
			.and_then(|v| {
				let cv = v.views.get_mut(open.cell)?;
				let doc = v.model.as_ref()?.get(open.cell)?.doc.borrow();
				cv.code?
					.with_view(ui, |ui, view| view.caret_box(ui, &doc))
					.flatten()
			})
	}) else {
		super::sync_assist(app, id);
		return;
	};
	let rows = rows(&open.matches, &shown, typed);
	let list = CompletionList::mount(
		&mut app.ui,
		"nb-cmp",
		&tr!("blocks.notebook.completions"),
		&rows,
		caret_box,
	);
	hear(&mut app.ui, id, list.root());
	let open = Open { list, shown, ..open };
	sync_doc(&mut app.ui, &open);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.complete.open = Some(open);
	}
	super::sync_assist(app, id);
}

/// The caret moved in block `id`: a list whose word it left closes.
pub fn caret_moved(app: &mut Tern, id: u64) {
	let Some((cell, start, opened)) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.complete.open.as_ref())
		.map(|o| (o.cell, o.start, o.head))
	else {
		return;
	};
	let inside = caret(app, id)
		.is_some_and(|(key, code, head)| key == cell && continues(&code, start, opened, head));
	if !inside {
		close(app, id);
	}
}

/// Every sync: a list (or a request) whose cell's editor lost focus goes.
pub fn sync(app: &mut Tern, id: u64) {
	let Some(cell) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| {
			v.complete
				.open
				.as_ref()
				.map(|o| o.cell)
				.or_else(|| v.complete.asked.as_ref().map(|a| a.cell))
		})
	else {
		return;
	};
	if caret(app, id).is_none_or(|(key, ..)| key != cell) {
		close(app, id);
	}
}

/// Handles `key` while the completion list is open.
pub(super) fn handle_key(app: &mut Tern, id: u64, key: Key) {
	if app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_none_or(|v| !v.complete.is_open())
	{
		return;
	}
	match key {
		Key::Up => step(app, id, -1),
		Key::Down => step(app, id, 1),
		Key::PageUp => step(app, id, -8),
		Key::PageDown => step(app, id, 8),
		Key::Enter | Key::Tab => accept(app, id, None),
		Key::Escape => close(app, id),
		_ => {},
	}
}

/// Whether `press` belongs to an open completion list.
pub(super) fn takes_key(press: &KeyPress) -> bool {
	let m = press.mods;
	!(m.primary || m.secondary || m.alt || m.shift)
		&& matches!(
			press.key,
			Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Enter | Key::Tab | Key::Escape
		)
}

#[cfg(test)]
mod tests {
	use stencil_notebook::kernel::Completion;

	use super::{byte_of, continues, narrow};

	fn m(text: &str) -> Completion {
		Completion {
			text:      text.to_owned(),
			kind:      String::from("function"),
			signature: None,
		}
	}

	#[test]
	fn typing_narrows_by_start_ignoring_case() {
		let all = [m("os"), m("open"), m("OSError"), m("ord")];
		assert_eq!(narrow(&all, "o"), [0, 1, 2, 3]);
		assert_eq!(narrow(&all, "os"), [0, 2]);
		assert_eq!(narrow(&all, "osx"), Vec::<usize>::new());
		assert_eq!(narrow(&all, ""), [0, 1, 2, 3]);
	}

	#[test]
	fn the_list_follows_typing_within_the_word() {
		// `open("da` opened at 9, the replaced path starting at 6.
		let code = "open(\"data/fi";
		assert!(continues(code, 6, 9, 13), "typing on in a path continues it");
		assert!(continues(code, 6, 9, 7), "erasing back to the start continues it");
		assert!(!continues(code, 6, 9, 5), "the caret left the word");
		assert!(!continues("os.path.jo(", 8, 10, 11), "a `(` ends it");
	}

	#[test]
	fn the_kernel_counts_chars_not_bytes() {
		assert_eq!(byte_of("é = 1; é.", 9), "é = 1; é.".len());
		assert_eq!(byte_of("é = 1", 1), 2);
		assert_eq!(byte_of("ab", 5), 2);
	}
}
