//! omp's `@` file strip on a phone ([`crate::Env::phone`]).
//!
//! The strip is [`super::phone_sheet`]'s, docked over the composer: folders
//! come first and drill in place (omp completes `@src/` and lists inside
//! it), a crumb leads back up, and a long press on a file lifts its first
//! lines.
//!
//! - **Crumb** (`button.ph-crumb`, first in the card, shown inside a folder):
//!   `‹ surface/`, the folder the `@` path at the composer's caret stepped
//!   into. A tap replaces that path with its parent (`@lib/term/` → `@crates/`,
//!   `@src/` → `@`) through the composer's native editing, so omp hears the
//!   `edit` and lists the folder above; a selection haptic.
//! - **Peek**: a long press (a secondary press) on a file row lifts a card over
//!   the rows (`div.ph-peek`, a medium haptic) with the file's name and folder
//!   over its first [`PEEK_LINES`] lines, which the host reads
//!   ([`State::read_file`]: the row's folder and name, relative to omp's
//!   directory); a tap puts it down.
//!
//! A tapped file becomes omp's reference in the text, which the composer
//! deletes as one token ([`super::editor`]). Styles: `omp-phone.css`.

use std::{
	cell::RefCell,
	rc::{Rc, Weak},
};

use stencil_hash::HashMap;
use stencil_i18n::tr;
use stencil_term::{Document, Kind, Node};
use stencil_ui::{Document as UiDoc, EditCommand, Event, EventKind, NodeId, PointerButton, Tag};

use super::{editing::Op, editor};
use crate::{
	Haptic,
	props::Props,
	text::{self, Span},
	view::{Cx, Output, ReadId, State},
};

/// Where the crumb leads: the composer editor `editor`'s `@` path, UTF-16
/// `from..to`, the folder it is in (`lib/term/`) and the one above
/// (`crates/`, empty at the top).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Back {
	editor: String,
	from:   usize,
	to:     usize,
	dir:    String,
	parent: String,
}

/// What the strip's handlers read: the crumb's way back and each file
/// row's path by element.
#[derive(Default)]
struct Shared {
	back:  Option<Back>,
	/// File rows' paths by item id.
	files: HashMap<String, String>,
	/// The file read the peek waits for.
	read:  Option<ReadId>,
}

/// The peek card: `div.ph-peek > [div.ph-peek-h > (span.n, span.d),
/// pre.ph-peek-code]`, last in the strip's card (`.ph-peeking` on the card
/// while it shows, the rows under it hidden).
#[derive(Clone, Copy, Debug)]
struct Peek {
	card: NodeId,
	root: NodeId,
	name: NodeId,
	dir:  NodeId,
	code: NodeId,
}

/// A file strip's phone parts.
#[derive(Clone)]
pub struct Parts {
	crumb:  NodeId,
	label:  NodeId,
	peek:   Peek,
	shared: Rc<RefCell<Shared>>,
}

impl Parts {
	/// Adds the crumb first in `card`.
	pub fn build(cx: &mut Cx<'_>, card: NodeId) -> Self {
		let ui = &mut *cx.ui;
		let crumb = ui.create(Tag::Button);
		for c in ["ph-crumb", "tp-press", "tp-btn", "sf-hidden"] {
			ui.add_class(crumb, c);
		}
		let chev = ui.create(Tag::Span);
		ui.add_class(chev, "chev");
		ui.set_text(chev, "‹");
		let label = ui.create(Tag::Span);
		ui.add_class(label, "t");
		ui.append(crumb, chev);
		ui.append(crumb, label);
		let first = ui.children(card).first().copied();
		ui.insert_before(card, crumb, first);
		let root = ui.create(Tag::Div);
		for c in ["ph-peek", "tp-press", "sf-hidden"] {
			ui.add_class(root, c);
		}
		ui.set_attr(root, "role", "dialog");
		ui.set_attr(root, "aria-label", tr!("mention_phone.file_preview"));
		let head = ui.create(Tag::Div);
		ui.add_class(head, "ph-peek-h");
		let name = ui.create(Tag::Span);
		ui.add_class(name, "n");
		let dir = ui.create(Tag::Span);
		ui.add_class(dir, "d");
		ui.append(head, name);
		ui.append(head, dir);
		let code = ui.create(Tag::Pre);
		ui.add_class(code, "ph-peek-code");
		ui.append(root, head);
		ui.append(root, code);
		ui.append(card, root);
		let peek = Peek { card, root, name, dir, code };
		let shared = Rc::new(RefCell::new(Shared::default()));
		let s = Rc::clone(&shared);
		cx.on(crumb, EventKind::Click, move |st: &mut State, ui, ev: &mut Event| {
			ev.stop();
			let Some(back) = s.borrow().back.clone() else {
				return;
			};
			go_up(st, ui, &back);
			st.out.push(Output::Haptic(Haptic::Selection));
		});
		// A tap on the card puts it down.
		let s = Rc::clone(&shared);
		cx.on(root, EventKind::Click, move |_st: &mut State, ui, ev: &mut Event| {
			ev.stop();
			s.borrow_mut().read = None;
			peek.hide(ui);
		});
		// A long press on a file row (the list draws its rows, `data-id` the
		// item's) lifts the peek; the card hears it first (capture), before
		// the row's own menu or the pane's.
		let (s, state) = (Rc::clone(&shared), Rc::downgrade(cx.rc));
		cx.on_capture(card, EventKind::PointerDown, move |st: &mut State, ui, ev: &mut Event| {
			if ev.button != PointerButton::Secondary {
				return;
			}
			let path = ui
				.closest(ev.target, "[data-id]")
				.and_then(|row| {
					ui.attr(row, "data-id")
						.and_then(|v| v.text())
						.map(|v| v.into_owned())
				})
				.and_then(|id| s.borrow().files.get(&id).cloned());
			let Some(path) = path else { return };
			ev.stop();
			ev.prevent();
			let id = st.read_file(&path, None);
			s.borrow_mut().read = Some(id);
			peek.lift(ui, &path);
			st.out.push(Output::Haptic(Haptic::Medium));
			wait_read(ui, state.clone(), Rc::clone(&s), peek, id, READ_TRIES);
		});
		Self { crumb, label, peek, shared }
	}

	/// Shows the parts for strip `node` (caret-anchored at editor `caret`):
	/// the crumb inside a folder, the long press on its file rows; none
	/// unless it lists `files`.
	pub fn show(&self, cx: &mut Cx<'_>, node: &Node, caret: &str, files: bool) {
		let doc = cx.doc();
		let back = files.then(|| back(doc, caret)).flatten();
		let ui = &mut *cx.ui;
		ui.toggle_class(self.crumb, "sf-hidden", back.is_none());
		if let Some(b) = &back {
			ui.set_text(self.label, &folder(b));
		}
		let mut rows = Vec::new();
		if files {
			let dir = back.as_ref().map_or("", |b| b.dir.as_str());
			file_rows(doc, node, dir, &mut rows);
		}
		// The file rows hold for a peek.
		for (id, _) in &rows {
			if let Some(el) = cx.st.nodes.get(id).map(|m| m.el) {
				cx.ui.add_class(el, "ph-file");
			}
		}
		{
			let mut shared = self.shared.borrow_mut();
			shared.back = back;
			shared.files = rows.into_iter().collect();
		}
		if !files {
			self.shared.borrow_mut().read = None;
			self.peek.hide(&mut *cx.ui);
		}
	}
}

impl Peek {
	/// Lifts the card for file `path`, its lines to come.
	fn lift(self, ui: &mut UiDoc, path: &str) {
		let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
		ui.set_text(self.name, name);
		ui.set_text(self.dir, dir);
		ui.set_text(self.code, &tr!("mention_phone.reading"));
		ui.add_class(self.code, "loading");
		ui.remove_class(self.root, "sf-hidden");
		ui.add_class(self.card, "ph-peeking");
	}

	/// Shows the file's first [`PEEK_LINES`] lines, or why it has none.
	fn fill(self, ui: &mut UiDoc, read: Result<String, String>) {
		ui.remove_class(self.code, "loading");
		ui.toggle_class(self.code, "failed", read.is_err());
		let text = match read {
			Ok(text) => first_lines(&text),
			Err(why) => why,
		};
		ui.set_text(self.code, &text);
	}

	/// Puts the card down.
	fn hide(self, ui: &mut UiDoc) {
		ui.add_class(self.root, "sf-hidden");
		ui.remove_class(self.card, "ph-peeking");
	}
}

/// How many lines the peek shows.
const PEEK_LINES: usize = 12;
/// How often (ms) the peek looks for its read's answer, and how many times.
const READ_EVERY: f64 = 50.0;
const READ_TRIES: u32 = 200;

/// The first [`PEEK_LINES`] lines of `text`.
fn first_lines(text: &str) -> String {
	text.lines().take(PEEK_LINES).collect::<Vec<_>>().join("\n")
}

/// Looks for read `id`'s answer every [`READ_EVERY`] ms (`tries` more
/// times) and fills the peek with it, unless the peek went down meanwhile.
fn wait_read(
	ui: &mut UiDoc,
	state: Weak<RefCell<State>>,
	shared: Rc<RefCell<Shared>>,
	peek: Peek,
	id: ReadId,
	tries: u32,
) {
	ui.after_for(peek.card, READ_EVERY, move |ui| {
		let Some(rc) = state.upgrade() else { return };
		if shared.borrow().read != Some(id) {
			return;
		}
		let answer = rc.try_borrow_mut().ok().and_then(|mut st| st.take_read(id));
		match answer {
			Some(read) => {
				shared.borrow_mut().read = None;
				peek.fill(ui, read);
			},
			None if tries > 0 => wait_read(ui, state, shared, peek, id, tries - 1),
			None => {
				shared.borrow_mut().read = None;
				peek.fill(ui, Err(tr!("mention_phone.no_preview").into_owned()));
			},
		}
	});
}

/// The crumb's way back from the `@` path at editor `caret`'s cursor, when
/// that path is inside a folder (`src/`, `lib/term/fr`).
fn back(doc: &Document, caret: &str) -> Option<Back> {
	let p = Props(doc.get(caret)?.props());
	let text = p.str("text")?;
	let units: Vec<u16> = text.encode_utf16().collect();
	let cursor = p.count("cursor").unwrap_or(units.len()).min(units.len());
	let before = String::from_utf16_lossy(&units[..cursor]);
	let (at, path) = before.rsplit_once('@')?;
	if path.contains(char::is_whitespace) {
		return None;
	}
	let (dir, _) = path.rsplit_once('/')?;
	let parent = dir.rsplit_once('/').map_or("", |(up, _)| up);
	let from = at.encode_utf16().count() + 1;
	Some(Back {
		editor: caret.to_owned(),
		from,
		to: cursor,
		dir: format!("{dir}/"),
		parent: if parent.is_empty() {
			String::new()
		} else {
			format!("{parent}/")
		},
	})
}

/// The folder `b` leads out of, as the crumb names it (`term/`).
fn folder(b: &Back) -> String {
	let inner = b.dir.trim_end_matches('/');
	let leaf = inner.rsplit_once('/').map_or(inner, |(_, l)| l);
	format!("{leaf}/")
}

/// File rows (`item`s with the `file` icon) under `node` as `(id, path)`:
/// the row's folder (its detail, else `dir`, the folder listed) and name.
fn file_rows(doc: &Document, node: &Node, dir: &str, out: &mut Vec<(String, String)>) {
	for kid in doc.children(node) {
		if kid.kind() != Kind::Item {
			file_rows(doc, kid, dir, out);
			continue;
		}
		let p = Props(kid.props());
		if p.str("icon") != Some("file") {
			continue;
		}
		let name = p
			.get("label")
			.map_or_default(|v| text::plain(&Span::parse(v)));
		if name.is_empty() {
			continue;
		}
		let detail = p.str("detail").unwrap_or_default().trim_end_matches('/');
		let path = if detail.is_empty() {
			format!("{dir}{name}")
		} else {
			format!("{detail}/{name}")
		};
		out.push((kid.id().to_owned(), path));
	}
}

/// Replaces the `@` path `back` names with its parent folder in the
/// composer, natively, sending omp the `edit`s.
fn go_up(st: &mut State, ui: &mut UiDoc, back: &Back) {
	if st.host.hibernated && !crate::view::replayable_field(ui, st, &back.editor) {
		st.event(serde_json::json!({ "ev": "action", "id": back.editor }));
		return;
	}
	let Some(m) = st.nodes.get_mut(&back.editor) else {
		return;
	};
	let mut events = Vec::new();
	events.extend(editor::select(ui, m, &back.editor, back.from, back.to).and_then(|e| e.event));
	let op = if back.parent.is_empty() {
		Op::Command(EditCommand::DeleteBackward)
	} else {
		Op::Insert(&back.parent)
	};
	let drafting = editor::drafting(m);
	let edited = editor::edit(ui, m, &back.editor, op, st.host.hibernated || drafting);
	if st.host.hibernated && edited.is_some() {
		st.editing.local_draft_dirty = true;
	}
	if drafting {
		editor::drafted(m);
	} else {
		events.extend(edited.and_then(|e| e.event));
	}
	for ev in events {
		st.event(ev);
	}
	st.refit.push(back.editor.clone());
	st.dirty = true;
}
