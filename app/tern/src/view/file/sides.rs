//! Side-by-side diffs (`tern diff`): two versions of a file in one block.
//!
//! The block's own file view is one side, with everything a file block has:
//! Vim mode, undo, saving, find, the language server. The other version
//! stands beside it in a code view of its own over a document the block
//! holds ([`DocHandle`]): it edits, undoes and saves too, and the block
//! counts as unsaved while either side is. The editor crate keeps both
//! aligned and scrolled together
//! ([`stencil_code::CodeHandle::compare`]); this module opens the other
//! side, and draws the captions, the change counter and, in the strip
//! between the sides, arrows at each change that put one side's lines in the
//! other's place.
//!
//! A side that is a temporary copy (git's) is read-only until its caption's
//! lock is clicked ([`unlock`]).
//!
//! In a block too narrow for two sides ([`SIDE_COLUMNS`]), or where the user
//! prefers it ([`toggle_layout`]), the file view has it whole and shows the
//! other version's lines inline ([`stencil_code::CodeHandle::unify`]); a
//! change is put back from the editor's own hover bar there.
//!
//! DOM, in the pane's body: `.tn-cmp` holding `.tn-cmp-head` (a caption per
//! side, the counter, the layout button) and `.tn-cmp-cols`
//! (`.tn-cmp-side.old`, `.tn-cmp-strip`, `.tn-cmp-side.new`), or
//! `.tn-cmp-note` in the sides' place when a side is no text.
//! `.tn-cmp.inline` shows the file view's side alone; `.edit-old` and
//! `.edit-new` say which sides can be edited.

use std::cell::RefCell;

use stencil_code::{ChangePlace, CodeAction, CodeHandle, Layout, Side, limits};
use stencil_i18n::tr;
use stencil_textbuf::EditKind;
use stencil_ui::{
	Tag,
	css::{Keyword as K, Property as P},
	ui,
};
use tern_icons::Icon;

use super::*;
use crate::{layout::Dir, session::file::FileDiff, view::commands::Command};

/// The diff's stylesheet.
const SIDES: Sheet = sheet!("../../../styles/file-sides.css");
/// The columns, gutter included, a side needs to stand beside the other.
const SIDE_COLUMNS: f32 = 45.0;
/// The side of an arrow's button (CSS px).
const ARROW: f32 = 20.0;

/// The diff's elements, on its file view's root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Nodes {
	/// `.tn-cmp`.
	root:  NodeId,
	/// `.tn-cmp-head`.
	head:  NodeId,
	/// `.tn-cmp-strip`.
	strip: NodeId,
	/// The side beside the file view's.
	other: NodeId,
	/// `.tn-cmp-note`.
	note:  NodeId,
}

/// Where the other side stands.
#[derive(Clone, Debug, PartialEq)]
enum Other {
	/// Not asked for yet.
	Waiting,
	/// Its document is opening.
	Reading,
	/// Mounted, over its text.
	Shown(CodeHandle),
	/// Nothing to show beside the file, and why.
	Failed(String),
}

/// A block's diff in the window.
pub(super) struct Sides {
	/// Its elements.
	nodes:  Nodes,
	/// The other side.
	other:  Other,
	/// Its file's document (`None` before it is asked for, or without a
	/// file).
	handle: Option<DocHandle>,
	/// The other side's text.
	text:   Option<Rc<RefCell<Document>>>,
	/// The version of it last compared with.
	seen:   u64,
	/// It had the keyboard at the last tick.
	typing: bool,
	/// The file view's code view the other side is aligned with, or inline
	/// in.
	paired: Option<CodeHandle>,
	/// The other side's lines are inline in the file view.
	inline: bool,
	/// The block is too narrow for two sides.
	narrow: bool,
	/// There is too much to show inline: the sides stay side by side.
	capped: bool,
	/// The file view's text settings, for the other side.
	prefs:  Option<stencil_editor::Prefs>,
	/// The settings the other side has.
	fed:    Option<stencil_editor::Prefs>,
	/// The strip's arrows, as many as ever showed.
	arrows: Vec<NodeId>,
	/// The changes they are placed at, and the row height.
	placed: (Vec<ChangePlace>, f32),
}

impl Sides {
	/// Whether both sides show: the changes are those between them.
	pub(super) const fn paired(&self) -> bool {
		self.paired.is_some()
	}

	/// Whether nothing is on its way: the other side shows, highlighted, or
	/// can't.
	pub(super) fn settled(&self) -> bool {
		match &self.other {
			Other::Waiting | Other::Reading => false,
			Other::Failed(_) => true,
			Other::Shown(_) => {
				self.paired()
					&& (self.inline
						|| self.text.as_ref().is_none_or(|text| {
							text.borrow().highlighter().is_none_or(|h| {
								let (known, lines) = h.progress();
								known >= lines
							})
						}))
			},
		}
	}

	/// Takes the file view's settings, which the other side follows.
	pub(super) fn set_prefs(&mut self, prefs: &stencil_editor::Prefs) {
		if self.prefs.as_ref() != Some(prefs) {
			self.prefs = Some(prefs.clone());
		}
	}
}

impl Files {
	/// The document of diff block `id`'s other side.
	pub(super) fn other_doc(&self, id: u64) -> Option<&Doc> {
		self.doc_of_handle(self.sides.get(&id)?.handle?)
	}

	/// The documents block `id` edits: its own, and a diff's other side's.
	pub(super) fn docs_of(&self, id: u64) -> impl Iterator<Item = u64> {
		let own = self.doc_of_block(id).map(|d| d.id);
		let other = self.other_doc(id).map(|d| d.id);
		own.into_iter().chain(other)
	}

	/// The documents whose text closing block `id` is about: its own, of a
	/// diff those with unsaved changes.
	pub(super) fn unsaved_docs(&self, id: u64) -> Vec<u64> {
		let diff = self.sides.contains_key(&id);
		self
			.docs_of(id)
			.filter(|&doc| !diff || self.client.dirty(doc))
			.collect()
	}

	/// The blocks editing document `doc`, a diff's either side.
	pub(super) fn blocks_of(&self, doc: u64) -> Vec<u64> {
		let own = self.blocks.iter().filter(|s| s.doc == doc).map(|s| s.id);
		let beside = self.sides.keys().copied();
		own.chain(beside.filter(|&id| self.other_doc(id).is_some_and(|d| d.id == doc)))
			.collect()
	}

	/// Whether block `id` still waits on a save to go ([`Doc::leaving`]).
	pub(super) fn is_leaving(&self, id: u64) -> bool {
		self.docs_of(id).any(|doc| {
			self
				.doc(doc)
				.is_some_and(|d| d.leaving.iter().any(|&(block, _)| block == id))
		})
	}

	/// Block `id` stays, whatever save ends.
	pub(super) fn stay(&mut self, id: u64) {
		for d in &mut self.docs {
			d.leaving.retain(|&(block, _)| block != id);
		}
	}
}

/// Why a version's copy can't be edited.
pub(super) fn copy_reason() -> String {
	tr!("files_carly.file_sides.side_is_read_only").into_owned()
}

/// Mounts a diff's frame into pane body `body`; the element its file view
/// goes into. [`adopt`] ties the frame to the view.
pub(super) fn mount(ui: &mut UiDocument, body: NodeId, diff: &FileDiff) -> (NodeId, Frame) {
	let (mut head, mut old, mut strip, mut new, mut note) = (
		NodeId::default(),
		NodeId::default(),
		NodeId::default(),
		NodeId::default(),
		NodeId::default(),
	);
	let root = ui!(retain ui, body =>
		<div class="tn-cmp">
			<div ref={&mut head} class="tn-cmp-head"/>
			<div class="tn-cmp-cols">
				<div ref={&mut old} class="tn-cmp-side old" class:other={diff.side == Side::New}/>
				<div ref={&mut strip} class="tn-cmp-strip"/>
				<div ref={&mut new} class="tn-cmp-side new" class:other={diff.side == Side::Old}/>
			</div>
			<div ref={&mut note} class="tn-cmp-note" tabindex="-1"/>
		</div>
	);
	ui.attach_component_sheets(root, "tn-cmp", &[SIDES]);
	let (own, other) = match diff.side {
		Side::Old => (old, new),
		Side::New => (new, old),
	};
	(own, Frame(Nodes { root, head, strip, other, note }))
}

/// A diff's frame before its file view is in it ([`mount`]).
pub(super) struct Frame(Nodes);

/// Ties `frame` to the file view `handle` mounted in it, whose toolbar the
/// diff's head stands in for.
pub(super) fn adopt(ui: &mut UiDocument, handle: FileHandle, frame: Frame) {
	ui.set_state(handle.root(), frame.0);
	if let Some(bar) = handle.view(ui).map(FileView::toolbar) {
		ui.style(bar).set(P::Display, K::None);
	}
}

/// Whether block `id`'s diff has the keyboard outside its file view: in the
/// other side, given it back here when it had it last, or, given it here, in
/// the notice shown in the sides' place.
pub(super) fn keeps_focus(app: &mut Tern, id: u64) -> bool {
	let Some(sides) = app.files.sides.get(&id) else {
		return false;
	};
	if app.ui.has_class(sides.nodes.root, "noted") {
		app.ui.focus(sides.nodes.note);
		return true;
	}
	if focused_other(app, id).is_some() {
		return true;
	}
	let own = file_handle(app, id);
	if own
		.and_then(|h| h.view(&app.ui))
		.is_some_and(|v| v.holds_focus(&app.ui))
	{
		return false;
	}
	let diff = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.and_then(|b| b.diff.as_deref());
	let last = diff.is_some_and(|d| d.focused == Some(d.side.other()));
	match app.files.sides.get(&id) {
		Some(Sides { other: Other::Shown(other), inline: false, .. }) if last => {
			let other = *other;
			other.focus(&mut app.ui);
			true
		},
		_ => false,
	}
}

/// The focus moved to a block in direction `dir`: in a diff it goes to the
/// side it reaches first.
pub(in crate::view) fn enter(app: &mut Tern, dir: Dir) {
	let side = match dir {
		Dir::Left => Side::New,
		Dir::Right => Side::Old,
		Dir::Up | Dir::Down => return,
	};
	if let Some((id, ..)) = focused_pair(app) {
		app.session.set_diff_focused(id, Some(side));
	}
}

/// Block `id`'s other side, when it has the keyboard.
fn focused_other(app: &Tern, id: u64) -> Option<CodeHandle> {
	let Other::Shown(code) = app.files.sides.get(&id)?.other else {
		return None;
	};
	let node = app.ui.focused()?;
	app.ui
		.inclusive_ancestors(node)
		.any(|n| n == code.root())
		.then_some(code)
}

/// The views of the focused diff's sides, its own file's first, while both
/// show.
fn focused_pair(app: &Tern) -> Option<(u64, CodeHandle, CodeHandle)> {
	let id = app.session.focus_id()?;
	match app.files.sides.get(&id)? {
		Sides { paired: Some(own), other: Other::Shown(other), inline: false, .. } => {
			Some((id, *own, *other))
		},
		_ => None,
	}
}

/// Whether a diff showing two sides has the focus.
pub(in crate::view) fn focused(app: &Tern) -> bool {
	focused_pair(app).is_some()
}

/// Moves the keyboard to the side in direction `dir` of the focused diff.
/// False when the move goes on past it: it has no side there, or no diff has
/// the focus. One over the tab ([`crate::view::glimpse`]) keeps the focus.
pub(in crate::view) fn cross(app: &mut Tern, dir: Dir) -> bool {
	let Some((id, own, other)) = focused_pair(app) else {
		return false;
	};
	let Some(side) = side_of(app, id) else {
		return false;
	};
	let at = if focused_other(app, id).is_some() {
		side.other()
	} else {
		side
	};
	let to = match dir {
		Dir::Left => Side::Old,
		Dir::Right => Side::New,
		Dir::Up | Dir::Down => at,
	};
	if at == to {
		return app.session.glimpse().is_some_and(|g| g.pane == id);
	}
	let target = if to == side { own } else { other };
	target.focus(&mut app.ui);
	true
}

/// The version diff block `id`'s own file is.
fn side_of(app: &Tern, id: u64) -> Option<Side> {
	let block = app.session.pane(id).and_then(Pane::file)?;
	Some(block.diff.as_ref()?.side)
}

/// Runs `command` on block `id`'s other side when it has the keyboard;
/// whether it was this side's to run.
pub(super) fn command(app: &mut Tern, id: u64, command: Command) -> bool {
	if !matches!(command, Command::Save | Command::Revert) || focused_other(app, id).is_none() {
		return false;
	}
	let Some(doc) = app.files.other_doc(id).map(|d| d.id) else {
		return true;
	};
	if command == Command::Save {
		save_doc(app, doc);
	} else {
		app.files.client.revert(doc);
	}
	true
}

/// `:wq` in diff block `id`: writes what is unsaved on either side, then
/// closes it.
pub(super) fn write_quit(app: &mut Tern, id: u64) {
	if app.files.unsaved_docs(id).is_empty() {
		crate::view::guard::close(app, crate::view::guard::Target::Pane(id));
	} else {
		save_then(app, id, Leave::Close);
	}
}

/// Says that document `doc`, called `name`, was not written, when a diff's
/// other side shows it: a file view says so itself, but a diff hides its
/// toolbar.
pub(super) fn save_failed(app: &mut Tern, doc: u64, name: &str, why: &str) {
	let blocks = app.files.blocks_of(doc);
	if !blocks.iter().any(|&id| app.session.is_diff(id)) {
		return;
	}
	let title = tr!("files_carly.file_sides.cant_save", name = stencil_i18n::Arg::display(&name));
	stencil_kit::toast_level(&mut app.ui, stencil_kit::ToastLevel::Error, &title, why);
}

/// Says why typing in block `id` did nothing: its own file, or the `other`
/// side, is read-only.
pub(super) fn refused(app: &mut Tern, id: u64, other: bool) {
	let doc = if other {
		app.files.other_doc(id)
	} else {
		app.files.doc_of_block(id)
	};
	let hint = if doc.is_some_and(can_unlock) {
		tr!("files_carly.file_sides.unlock_hint").into_owned()
	} else {
		doc.and_then(|d| d.read_only.clone()).unwrap_or_default()
	};
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Info,
		&tr!("files_carly.file_sides.side_is_read_only"),
		&hint,
	);
}

/// Whether `doc` is a copy still locked that the hub would let change.
fn can_unlock(doc: &Doc) -> bool {
	doc.copy && !doc.unlocked && !doc.denied && doc.text.is_some()
}

/// Lets the copy on `side` of block `id` be edited, and focuses it.
fn unlock(app: &mut Tern, id: u64, side: Side) {
	let own = side_of(app, id) == Some(side);
	let doc = if own {
		app.files.doc_of_block(id)
	} else {
		app.files.other_doc(id)
	};
	let Some(doc) = doc.filter(|d| can_unlock(d)).map(|d| d.id) else {
		return;
	};
	if let Some(d) = app.files.doc_mut(doc) {
		d.unlocked = true;
		d.read_only = None;
		if let Some(text) = &d.text {
			text.borrow_mut().meta.read_only = None;
		}
	}
	let code = match app.files.sides.get(&id) {
		Some(Sides { other: Other::Shown(code), inline: false, .. }) if !own => Some(*code),
		_ => code_handle(app, id),
	};
	if let Some(code) = code {
		code.focus(&mut app.ui);
	}
	app.render();
}

/// Shows block `id`'s diff the other way: in one column, or side by side.
/// Where two sides fit that is how diffs open from now on; where they don't,
/// side by side lasts while they don't.
fn toggle_layout(app: &mut Tern, id: u64) {
	let Some(sides) = app.files.sides.get(&id) else {
		return;
	};
	let (inline, narrow) = (!sides.inline, sides.narrow);
	if narrow {
		app.files.sides_forced = !inline;
	} else {
		app.session.settings.git.file_diff_inline = inline;
		app.session.save_settings();
	}
	app.render();
}

/// The size limit of either side, past which nothing is highlighted or
/// diffed.
fn fits(size: u64) -> bool {
	limits::Tier::of(size).highlight()
}

/// Brings the diffs of blocks `visible` up to date after their file views'
/// tick: the other side read and mounted, both aligned, the head and the
/// arrows in step. Whether frames are needed.
pub(super) fn tick(app: &mut Tern, visible: &[u64], window: bool) -> bool {
	let Tern { session, files, .. } = app;
	files.sides.retain(|&id, _| session.is_diff(id));
	let mut frames = false;
	for &id in visible {
		if app.session.is_diff(id) {
			frames |= tick_one(app, id, window);
		}
	}
	frames
}

/// [`tick`] for block `id`.
fn tick_one(app: &mut Tern, id: u64, window: bool) -> bool {
	let Some((file, diff)) = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.and_then(|b| Some((b.file.clone(), b.diff.as_deref()?.clone())))
	else {
		return false;
	};
	let Some(handle) = file_handle(app, id) else {
		return false;
	};
	let Some(&nodes) = app.ui.state::<Nodes>(handle.root()) else {
		return false;
	};
	// A pane mounted anew starts over.
	if app.files.sides.get(&id).is_none_or(|s| s.nodes != nodes) {
		app.files.sides.insert(id, Sides {
			nodes,
			other: Other::Waiting,
			handle: None,
			text: None,
			seen: 0,
			typing: false,
			paired: None,
			inline: false,
			narrow: false,
			capped: false,
			prefs: None,
			fed: None,
			arrows: Vec::new(),
			placed: (Vec::new(), 0.0),
		});
		if let Some(pane) = app.stage.pane_root(id) {
			app.ui.add_class(pane, "tn-diff");
		}
		// The reaction that hands over the settings ran before this.
		app.render();
	}
	read(app, id, &file, &diff);
	pair(app, id, handle, diff.side);
	let now = app.ui.now;
	let mut frames = false;
	if let Some(Sides { other: Other::Shown(code), .. }) = app.files.sides.get(&id) {
		let code = *code;
		frames = code.tick(&mut app.ui, now, window);
	}
	sync_typing(app, id, diff.side);
	sync_note(app, id);
	sync_head(app, id, &file, &diff);
	sync_arrows(app, id, diff.side);
	frames
}

/// Opens the other side's document, and shows it once it loaded (again
/// after its hub opened it anew).
fn read(app: &mut Tern, id: u64, file: &FileRef, diff: &FileDiff) {
	let Some(sides) = app.files.sides.get(&id) else {
		return;
	};
	match sides.other {
		Other::Waiting => {
			let Some(path) = &diff.other else {
				mount_other(app, id, no_file(app, file));
				return;
			};
			let other = FileRef { host: file.host, path: path.clone() };
			let handle = if diff.other_copy {
				open_version(app, id, &other)
			} else {
				open_document(app, id, &other, false)
			};
			if let Some(sides) = app.files.sides.get_mut(&id) {
				sides.handle = Some(handle);
				sides.other = Other::Reading;
			}
		},
		Other::Reading => {
			let Some(doc) = app.files.other_doc(id) else {
				return;
			};
			let name = doc.file.name().to_owned();
			let failed = match (&doc.load, &doc.text) {
				(Load::Opening | Load::Loading { .. }, _) => return,
				(Load::Failed(_), _) => {
					tr!("files_carly.file_sides.cant_read", name = stencil_i18n::Arg::display(&name))
				},
				(Load::Ready, _) if !fits(doc.size) => {
					tr!("files_carly.file_sides.too_large", name = stencil_i18n::Arg::display(&name))
				},
				(Load::Ready, None) => tr!("files_carly.file_sides.binary").into_owned(),
				(Load::Ready, Some(text)) => {
					let text = text.clone();
					mount_other(app, id, text);
					return;
				},
			};
			set_other(app, id, Other::Failed(failed));
		},
		Other::Shown(code) => {
			let Some(doc) = app.files.other_doc(id) else {
				return;
			};
			let same = match (&doc.text, &sides.text) {
				(Some(now), Some(shown)) => Rc::ptr_eq(now, shown),
				_ => false,
			};
			if !same {
				app.ui.remove(code.root());
				if let Some(sides) = app.files.sides.get_mut(&id) {
					sides.other = Other::Reading;
					sides.text = None;
					sides.paired = None;
					sides.fed = None;
				}
			}
		},
		Other::Failed(_) => {},
	}
}

/// The text of a side without a file: empty, and staying so.
fn no_file(app: &Tern, file: &FileRef) -> Rc<RefCell<Document>> {
	let decoded = stencil_textbuf::encoding::decode(&[]);
	let path = file.path.to_string_lossy();
	let mut meta = FileMeta::new(path, Kind::Code, 0, decoded.meta, decoded.lossy);
	meta.read_only = Some(copy_reason());
	Rc::new(RefCell::new(Document::new(decoded.rope, meta, &app.files.waker)))
}

/// Notes which side of block `id`'s diff has the keyboard, its own file's
/// being `side`, and auto-saves the other one when it leaves that, as the
/// setting says ([`AutoSave::OnFocusChange`]).
fn sync_typing(app: &mut Tern, id: u64, side: Side) {
	let typing = focused_other(app, id).is_some();
	let Some(sides) = app.files.sides.get_mut(&id) else {
		return;
	};
	let own = sides.paired.filter(|_| !sides.inline);
	let focused = own.map(|own| {
		let inside = |node| app.ui.inclusive_ancestors(node).any(|n| n == own.root());
		let last = app
			.session
			.pane(id)
			.and_then(Pane::file)
			.and_then(|b| b.diff.as_ref()?.focused);
		if typing {
			side.other()
		} else if app.ui.focused().is_some_and(inside) {
			side
		} else {
			last.unwrap_or(side)
		}
	});
	app.session.set_diff_focused(id, focused);
	let left = std::mem::replace(&mut sides.typing, typing) && !typing;
	if left
		&& app.session.settings.files.auto_save == AutoSave::OnFocusChange
		&& let Some(doc) = app.files.other_doc(id).map(|d| d.id)
	{
		auto_save(app, doc);
	}
}

/// Moves block `id`'s other side on to `other`.
fn set_other(app: &mut Tern, id: u64, other: Other) {
	if let Some(sides) = app.files.sides.get_mut(&id) {
		sides.other = other;
	}
}

/// Mounts `doc` as block `id`'s other side.
fn mount_other(app: &mut Tern, id: u64, doc: Rc<RefCell<Document>>) {
	let Some(nodes) = app.files.sides.get(&id).map(|s| s.nodes) else {
		return;
	};
	let ui = &mut app.ui;
	let code = CodeHandle::mount(ui, nodes.other, doc.clone(), Layout::Block);
	let root = code.root();
	ui.provide(root, crate::view::keys::code_policy());
	ui.set_attr(root, "aria-label", tr!("files_carly.file_sides.other_side"));
	ui.on_action::<CodeAction>(root, move |doc, action| {
		let action = action.clone();
		crate::view::defer(doc, move |app| act(app, id, code, action));
		true
	});
	if let Some(sides) = app.files.sides.get_mut(&id) {
		sides.other = Other::Shown(code);
		sides.text = Some(doc);
	}
}

/// Hands an edit made in block `id`'s other side to its file's hub, and
/// shows it in the other blocks on that file.
fn edited(app: &mut Tern, id: u64, tx: &Transaction) {
	let Some(doc) = app.files.other_doc(id).map(|d| d.id) else {
		return;
	};
	app.files.client.edit(doc, &tx.changes);
	nav::remap_doc(app, doc, &tx.changes);
	let dirty = app.files.client.dirty(doc);
	edited_for_auto_save(app, doc, dirty);
	let known = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.and_then(|b| b.diff.as_ref())
		.is_some_and(|d| d.other_dirty == dirty);
	if known {
		code_host::repaint(app, doc, None);
	} else {
		mark_dirty(app, doc, dirty);
		app.render();
	}
}

/// What block `id`'s other side, `code`, asks of the window. Its edits and
/// saves are its own file's; closing goes to the block.
fn act(app: &mut Tern, id: u64, code: CodeHandle, action: CodeAction) {
	match action {
		CodeAction::Edited(tx) => edited(app, id, &tx),
		CodeAction::VimEx(stencil_vim::ExCommand::Write { path }) => {
			let to = path.map(|path| {
				linked_file(app, id, &path).map_or_else(|| PathBuf::from(&path), |f| f.path)
			});
			let Some(doc) = app.files.other_doc(id).map(|d| d.id) else {
				return;
			};
			if to.is_some() {
				app.files.client.save(doc, to, None);
			} else {
				save_doc(app, doc);
			}
		},
		CodeAction::VimEx(cmd) => code_host::vim_ex(app, id, cmd),
		CodeAction::FontSize(px) => code_host::set_font_size(app, id, px),
		CodeAction::Open { target, mods } => code_host::open(app, id, &target, mods),
		CodeAction::Feel(feel) => code_host::feel(app, feel),
		CodeAction::Refused => refused(app, id, true),
		CodeAction::Menu { x, y, at: MenuContext::Text { selection, read_only, .. } } => {
			use stencil_code::keys::Chord;
			use stencil_ui::EditCommand;

			use crate::view::menus;
			let command = |label: &str, keys: &str, cmd: EditCommand| {
				MenuItem::new(label)
					.sub(menus::spelled(keys))
					.on_click(move |doc: &mut UiDocument| code.command(doc, cmd))
			};
			let find = MenuItem::new(tr!("files_carly.file_sides.find"))
				.sub(menus::action(&crate::view::keymap::Action::Code(Chord::Find(false))))
				.on_click(move |doc: &mut UiDocument| code.run_chord(doc, Chord::Find(false)));
			let copy = selection
				.then(|| command(&tr!("files_carly.file_sides.copy"), "cmd+c", EditCommand::Copy));
			let cut = (selection && !read_only)
				.then(|| command(&tr!("files_carly.file_context_menu.cut"), "cmd+x", EditCommand::Cut));
			let paste = (!read_only).then(|| {
				command(&tr!("files_carly.file_context_menu.paste"), "cmd+v", EditCommand::Paste)
			});
			let all =
				command(&tr!("files_carly.file_sides.select_all"), "cmd+a", EditCommand::SelectAll);
			let edits = [cut, copy, paste].into_iter().flatten();
			let items = edits.chain([all, find]).collect();
			menus::open_at(app, x, y, items);
		},
		_ => {},
	}
}

/// Aligns block `id`'s sides once both texts are in, or shows the other's
/// lines inline where two don't fit or the user prefers it, keeps up with the
/// other's edits, and gives it the file view's text settings.
fn pair(app: &mut Tern, id: u64, handle: FileHandle, side: Side) {
	let prefers_inline = app.session.settings.git.file_diff_inline;
	let Tern { ui, files, .. } = app;
	let ready = files
		.doc_of_block(id)
		.is_some_and(|d| d.load == Load::Ready && d.text.is_some());
	let own = handle.view(ui).and_then(FileView::code);
	let Files { sides, sides_forced, .. } = files;
	let Some(sides) = sides.get_mut(&id) else {
		return;
	};
	let Other::Shown(other) = sides.other else {
		return;
	};
	if sides.fed != sides.prefs
		&& let Some(prefs) = &sides.prefs
	{
		other.with(ui, |ui, view, doc| {
			stencil_editor::file::apply_prefs(ui, view, doc, prefs, Kind::Code);
			view.show(ui, doc);
		});
		sides.fed = Some(prefs.clone());
	}
	let Some(own) = own.filter(|_| ready) else {
		return;
	};
	let Some((column, capped)) = own
		.view(ui)
		.map(|view| (view.column_width(), view.changes().capped()))
		.filter(|&(column, _)| column > 0.0)
	else {
		return;
	};
	let paired = sides.paired == Some(own);
	// Stays so: the first diff of a new pairing hasn't counted yet.
	sides.capped |= paired && capped;
	let root = sides.nodes.root;
	let width = ui.rect(root).raw().w / ui.current_zoom(root);
	sides.narrow = width < 2.0 * SIDE_COLUMNS * column;
	let wanted = if sides.narrow {
		!*sides_forced
	} else {
		*sides_forced = false;
		prefers_inline
	};
	let inline = wanted && !sides.capped;
	let version = sides.text.as_ref().map_or(0, |text| text.borrow().version);
	if paired && sides.inline == inline {
		if sides.seen != version && own.rebase(ui, other) {
			sides.seen = version;
		}
		return;
	}
	let done = if inline {
		own.unify(ui, other, side)
	} else {
		own.compare(ui, other, side)
	};
	if !done {
		return;
	}
	sides.paired = Some(own);
	sides.inline = inline;
	sides.seen = version;
	ui.toggle_class(sides.nodes.root, "inline", inline);
	// One scrollbar, on the right.
	let right = |code: CodeHandle| inline || (code == own) == (side == Side::New);
	for code in [own, other] {
		code.with_view(ui, |ui, view| view.set_railed(ui, right(code)));
	}
	// The hidden side can't keep the keys.
	let inside = |node| ui.inclusive_ancestors(node).any(|n| n == other.root());
	if inline && ui.focused().is_some_and(inside) {
		own.focus(ui);
	}
}

/// Shows why block `id`'s sides can't be compared, in their place.
fn sync_note(app: &mut Tern, id: u64) {
	let Tern { ui, files, session, .. } = app;
	let binary = files
		.doc_of_block(id)
		.is_some_and(|d| d.load == Load::Ready && d.text.is_none());
	let Some(sides) = files.sides.get(&id) else {
		return;
	};
	let note = match &sides.other {
		Other::Failed(why) => why.clone(),
		_ if binary => tr!("files_carly.file_sides.binary").into_owned(),
		_ => String::new(),
	};
	let nodes = sides.nodes;
	let shown = ui.has_class(nodes.root, "noted");
	if shown != note.is_empty() {
		return;
	}
	ui.toggle_class(nodes.root, "noted", !note.is_empty());
	ui.set_text(nodes.note, &note);
	// The hidden view can't take the keys (Esc closes the diff).
	if session.focus_id() == Some(id) {
		ui.focus(nodes.note);
	}
}

/// What a diff's head shows.
#[derive(Clone, PartialEq)]
struct Head {
	/// The caption of the old side, and of the new.
	captions: [Caption; 2],
	/// The changes, once both sides are aligned.
	changes:  Option<Counted>,
	/// It shows in one column (`None`: it can't be switched).
	inline:   Option<bool>,
	/// The language it is worded in.
	locale:   u64,
}

/// A side's caption.
#[derive(Clone, PartialEq)]
struct Caption {
	/// What the side is.
	name: String,
	/// The block's own file is on it.
	own:  bool,
	/// Whether it can be edited.
	lock: Lock,
}

/// Whether a side of a diff can be edited.
#[derive(Clone, PartialEq)]
enum Lock {
	/// It can.
	Open,
	/// It can: the user unlocked this temporary copy.
	Unlocked,
	/// A temporary copy a click unlocks.
	Copy,
	/// It can't, and why.
	Fixed(String),
	/// There is no file on this side.
	Missing,
}

/// A diff's changes as its head counts them.
#[derive(Clone, PartialEq)]
struct Counted {
	/// Lines only the new side has.
	added:   usize,
	/// Lines only the old side has.
	removed: usize,
	/// The change the caret is on or last passed.
	current: Option<usize>,
	/// How many there are.
	total:   usize,
	/// The sides are lined up (else there is too much to).
	aligned: bool,
}

/// Marker type memoizing a head's patch on `.tn-cmp-head`.
struct HeadMemo;

/// Captions of block `id`'s sides, the old one first.
fn captions(files: &Files, id: u64, file: &FileRef, diff: &FileDiff) -> [Caption; 2] {
	let copies = diff.copy || diff.other_copy || diff.other.is_none();
	[Side::Old, Side::New].map(|side| {
		let own = side == diff.side;
		let missing = !own && diff.other.is_none();
		let (copy, doc) = if own {
			(diff.copy, files.doc_of_block(id))
		} else {
			(diff.other_copy, files.other_doc(id))
		};
		let name = match (&diff.label, side) {
			(Some(_), _) if copies && !copy && !missing => {
				tr!("files_carly.file_sides.working_file").into_owned()
			},
			(Some(_), Side::Old) if copy || missing => tr!("files_carly.file_sides.old").into_owned(),
			(Some(_), Side::New) if copy || missing => tr!("files_carly.file_sides.new").into_owned(),
			(None, Side::Old) if missing => tr!("files_carly.file_sides.old").into_owned(),
			(None, Side::New) if missing => tr!("files_carly.file_sides.new").into_owned(),
			_ if own => file.name().to_owned(),
			_ => {
				let path = diff.other.clone().unwrap_or_default();
				FileRef { host: file.host, path }.name().to_owned()
			},
		};
		let lock = match doc {
			_ if missing => Lock::Missing,
			Some(d) if can_unlock(d) => Lock::Copy,
			Some(d) if d.unlocked && !d.denied => Lock::Unlocked,
			Some(Doc { read_only: Some(why), .. }) => Lock::Fixed(why.clone()),
			_ => Lock::Open,
		};
		Caption { name, own, lock }
	})
}

/// Patches block `id`'s head: the captions, the lines added and removed,
/// the change counter with its steps.
fn sync_head(app: &mut Tern, id: u64, file: &FileRef, diff: &FileDiff) {
	let Tern { ui, files, .. } = app;
	let Some(sides) = files.sides.get(&id) else {
		return;
	};
	let counted = sides.paired.and_then(|own| {
		let text = files.doc_of_block(id)?.text.as_ref()?.borrow();
		let view = own.view(ui)?;
		if !view.changes().settled(&text) {
			return None;
		}
		let hunks = view.hunks();
		let own_lines = hunks.iter().map(|h| h.new.len()).sum();
		let other_lines = hunks.iter().map(|h| h.old.len()).sum();
		let (added, removed) = match diff.side {
			Side::New => (own_lines, other_lines),
			Side::Old => (other_lines, own_lines),
		};
		Some(Counted {
			added,
			removed,
			current: view.current_change(&text),
			total: hunks.len(),
			aligned: sides.inline || view.aligned(&text),
		})
	});
	let captions = captions(files, id, file, diff);
	let root = sides.nodes.root;
	for (class, caption) in ["edit-old", "edit-new"].into_iter().zip(&captions) {
		let editable = matches!(caption.lock, Lock::Open | Lock::Unlocked);
		ui.toggle_class(root, class, editable);
	}
	let head = Head {
		captions,
		changes: counted,
		inline: (sides.paired() && !sides.capped).then_some(sides.inline),
		locale: stencil_i18n::revision(),
	};
	let bar = sides.nodes.head;
	// While an edit's diff runs the counter stands as it was.
	if head.changes.is_none() && sides.paired() {
		return;
	}
	ui.memo::<HeadMemo, _>(bar, head.clone(), move |ui, _| {
		let [old, new] = &head.captions;
		ui!(patch ui, bar =>
			<div class="tn-cmp-head">
				for (class, side, caption) in [
					("tn-cmp-cap old", Side::Old, old),
					("tn-cmp-cap new", Side::New, new),
				], key = class {
					<div class={class} class:own={caption.own}>
						<span class="tn-cmp-name">{caption.name.as_str()}</span>
						if caption.lock == Lock::Copy {
							<button class="tn-cmp-ro tn-cmp-lock" title={tr!("files_carly.file_sides.unlock")}
								on:click={move |doc, _| {
									crate::view::defer(doc, move |app| unlock(app, id, side));
								}}><i:lock/>{tr!("files_carly.file_sides.read_only")}</button>
						} else if caption.lock == Lock::Unlocked {
							<span class="tn-cmp-ro" title={tr!("files_carly.file_sides.temporary_title")}>
								{tr!("files_carly.file_sides.temporary")}</span>
						} else if caption.lock == Lock::Missing {
							<span class="tn-cmp-ro missing">{tr!("files_carly.file_sides.no_file")}</span>
						} else if let Lock::Fixed(why) = &caption.lock {
							<span class="tn-cmp-ro" title={why.as_str()}>
								{tr!("files_carly.file_sides.read_only")}</span>
						}
					</div>
				}
				if let Some(c) = &head.changes {
					<div class="tn-cmp-count">
						if c.total == 0 {
							<span class="tn-cmp-ro">{tr!("files_carly.file_sides.no_changes")}</span>
						} else {
							if !c.aligned {
								<span class="tn-cmp-ro">{tr!("files_carly.file_sides.too_large_to_align")}</span>
							}
							<span class="tn-cmp-add">{format!("+{}", c.added)}</span>
							<span class="tn-cmp-del">{format!("−{}", c.removed)}</span>
							<button class="icon-btn" title={tr!("files_carly.file_sides.previous_change")}
								aria-label={tr!("files_carly.file_sides.previous_change")}
								on:click={move |doc, _| {
									crate::view::defer(doc, move |app| step(app, id, true));
								}}><i:chev-up/></button>
							<span class="tn-cmp-at">{match c.current {
								Some(k) => format!("{}/{}", k + 1, c.total),
								None => format!("–/{}", c.total),
							}}</span>
							<button class="icon-btn" title={tr!("files_carly.file_sides.next_change")}
								aria-label={tr!("files_carly.file_sides.next_change")}
								on:click={move |doc, _| {
									crate::view::defer(doc, move |app| step(app, id, false));
								}}><i:chev/></button>
						}
					</div>
				}
				if let Some(inline) = head.inline {
					<button class="icon-btn tn-cmp-lay" title={layout_title(inline)}
						aria-label={layout_title(inline)} on:click={move |doc, _| {
							crate::view::defer(doc, move |app| toggle_layout(app, id));
						}}>
						if inline {
							<i:split/>
						} else {
							<i:unified/>
						}
					</button>
				}
			</div>
		);
	});
}

/// What the layout button does to a diff shown `inline`.
fn layout_title(inline: bool) -> std::borrow::Cow<'static, str> {
	if inline {
		tr!("files_carly.file_sides.side_by_side")
	} else {
		tr!("files_carly.file_sides.inline")
	}
}

/// Moves block `id`'s caret to the next change (`back`: the one before).
fn step(app: &mut Tern, id: u64, back: bool) {
	if let Some(handle) = file_handle(app, id) {
		stencil_editor::file::step_change(&mut app.ui, handle.root(), back);
		if let Some(code) = code_handle(app, id) {
			code.focus(&mut app.ui);
		}
	}
}

/// Puts arrows in the strip beside each change block `id` shows, on its
/// first row in view: one into each side that can be edited (the stylesheet
/// hides the other). `side`: the block's own.
fn sync_arrows(app: &mut Tern, id: u64, side: Side) {
	/// The change a slot's arrows take over.
	struct Reverts(usize);

	let Tern { ui, files, .. } = app;
	let Some(sides) = files.sides.get_mut(&id) else {
		return;
	};
	let Some(view) = sides.paired.and_then(|own| own.view(ui)) else {
		return;
	};
	let placed = (view.compared_changes(), view.row_height());
	if placed == sides.placed {
		return;
	}
	let row = placed.1;
	let strip = sides.nodes.strip;
	while sides.arrows.len() < placed.0.len() {
		let slot = ui.create(Tag::Div);
		ui.add_class(slot, "tn-cmp-arrow");
		ui.append(strip, slot);
		let take = move |doc: &mut UiDocument, into: Side| {
			let Some(change) = doc.state::<Reverts>(slot).map(|r| r.0) else {
				return;
			};
			crate::view::defer(doc, move |app| take_change(app, id, change, into == side));
		};
		let (left, right) =
			(tr!("files_carly.file_sides.copy_left"), tr!("files_carly.file_sides.copy_right"));
		ui!(retain ui, slot =>
			<div class="tn-cmp-take">
				<button class="icon-btn to-old" title={left.as_ref()} aria-label={left.as_ref()}
					on:click={move |doc, _| take(doc, Side::Old)}><i:{Icon::ArrowLeft}/></button>
				<button class="icon-btn to-new" title={right.as_ref()} aria-label={right.as_ref()}
					on:click={move |doc, _| take(doc, Side::New)}><i:{Icon::ArrowRight}/></button>
			</div>
		);
		sides.arrows.push(slot);
	}
	for (k, &slot) in sides.arrows.iter().enumerate() {
		let place = placed.0.get(k);
		ui.toggle_class(slot, "on", place.is_some());
		if let Some(place) = place {
			ui.set_state(slot, Reverts(place.index));
			// A change taller than the view keeps its arrow in sight.
			let last = (place.top + place.height - row).max(place.top);
			let top = place.top.max(0.0).min(last);
			ui.style(slot).set(P::Top, top + (row - ARROW) * 0.5);
		}
	}
	sides.placed = placed;
}

/// Puts one side's lines of change `change` of block `id` in the other's
/// place, as one undo step there: `into_own`, into the block's own file.
fn take_change(app: &mut Tern, id: u64, change: usize, into_own: bool) {
	let (Some(handle), Some(own)) = (file_handle(app, id), code_handle(app, id)) else {
		return;
	};
	let Some(Other::Shown(other)) = app.files.sides.get(&id).map(|s| &s.other) else {
		return;
	};
	let into = if into_own { own } else { *other };
	// The change is counted in the diff both sides show.
	let current = |ui: &mut UiDocument, code: CodeHandle| {
		code
			.with(ui, |_, view, doc| view.changes().settled(doc))
			.unwrap_or(false)
	};
	if !current(&mut app.ui, own) || !current(&mut app.ui, into) {
		return;
	}
	let changes = into
		.with(&mut app.ui, |_, view, doc| {
			(!doc.read_only())
				.then(|| view.revert_change(doc, change))
				.flatten()
		})
		.flatten();
	let Some(changes) = changes else {
		return;
	};
	if into_own {
		stencil_editor::apply_edit(&mut app.ui, handle.root(), changes, EditKind::Replace);
	} else {
		into.apply_changes(&mut app.ui, changes, EditKind::Replace);
	}
	into.focus(&mut app.ui);
}

#[cfg(all(test, native))]
mod tests {
	use std::time::{Duration, Instant};

	use super::*;
	use crate::{
		session::{Session, hosts::LOCAL},
		settings::Settings,
	};

	/// Polls `app` until the text of blocks `ids` is in.
	fn load(app: &mut Tern, ids: &[u64]) {
		let deadline = Instant::now() + Duration::from_secs(10);
		let ready = |app: &Tern, id| {
			app.files
				.doc_of_block(id)
				.is_some_and(|d| d.load == Load::Ready)
		};
		while !ids.iter().all(|&id| ready(app, id)) {
			assert!(Instant::now() < deadline, "gave up waiting for {ids:?}");
			poll(app);
			app.render();
			std::thread::sleep(Duration::from_millis(5));
		}
	}

	/// Shows `file` as a copy nothing can be edited in.
	fn copy_of(app: &mut Tern, file: &FileRef) -> u64 {
		let diff = FileDiff {
			side:        Side::Old,
			other:       None,
			copy:        true,
			other_copy:  false,
			label:       None,
			dirty:       false,
			other_dirty: false,
			focused:     None,
		};
		app.session.open_diff(file.clone(), diff).expect("a diff")
	}

	/// A window over a hub of its own, and its directory.
	fn window() -> (Tern, tempfile::TempDir) {
		let dir = tempfile::tempdir().expect("tmp");
		let hub = std::sync::Arc::new(crate::files::hub::Hub::start(None).expect("hub"));
		let session = Session::new(Settings::default(), dir.path().to_path_buf(), true);
		let mut app = Tern::new(session);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.files.client.in_process(LOCAL, &hub);
		app.files.linked.push((LOCAL, None));
		app.files.local = true;
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.render();
		// The terminal takes the focus before a diff opens over it.
		frame(&mut app);
		(app, dir)
	}

	/// Runs `app` until `done`.
	fn until(app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while !done(app) {
			assert!(Instant::now() < deadline, "gave up waiting for {what}");
			frame(app);
			std::thread::sleep(Duration::from_millis(5));
		}
	}

	/// One turn of the window's loop.
	fn frame(app: &mut Tern) {
		poll(app);
		app.render();
		let shown: Vec<u64> = app.session.panes.iter().map(|p| p.id).collect();
		tick(app, &shown, true);
		crate::view::stage::tick(app);
		app.ui.run_callbacks();
		app.drain_deferred();
		app.ui.update(app.ui.now + 16.0);
	}

	/// The diff of `old` and `new` in `dir`, both files of the tree unless
	/// `locked`: then the old one is a copy.
	fn diff_of(app: &mut Tern, dir: &std::path::Path, locked: bool) -> (u64, [PathBuf; 2]) {
		let dir = dunce::canonicalize(dir).expect("canonical");
		let [old, new] = ["old.txt", "new.txt"].map(|name| {
			let path = dir.join(name);
			std::fs::write(&path, format!("same\n{name}\n")).expect("fixture");
			path
		});
		let diff = FileDiff {
			side:        Side::New,
			other:       Some(old.clone()),
			copy:        false,
			other_copy:  locked,
			label:       None,
			dirty:       false,
			other_dirty: false,
			focused:     None,
		};
		let file = FileRef::local(new.clone());
		let id = app.session.open_diff(file, diff).expect("a diff");
		until(app, "both sides", |app| app.files.docs_of(id).count() == 2);
		until(app, "the other side", |app| {
			matches!(app.files.sides.get(&id), Some(Sides { other: Other::Shown(_), .. }))
				&& app
					.files
					.doc_of_block(id)
					.is_some_and(|d| d.load == Load::Ready)
		});
		(id, [old, new])
	}

	/// Types `text` at the start of block `id`'s `side`, as its view would.
	fn type_into(app: &mut Tern, id: u64, side: Side, text: &str) {
		let own = side == Side::New;
		let doc = if own {
			app.files.doc_of_block(id)
		} else {
			app.files.other_doc(id)
		};
		let buffer = doc.and_then(|d| d.text.clone()).expect("text");
		let tx = {
			let mut buffer = buffer.borrow_mut();
			let changes = ChangeSet::insert(buffer.text.len(), 0, text);
			let caret = stencil_textbuf::Selections::caret(0);
			let after = caret.mapped(&changes);
			let kind = EditKind::Replace;
			let tx = Transaction { changes, before: caret, after, kind, at_ms: 0.0 };
			buffer.apply(&tx);
			tx
		};
		if own {
			code_host::edited(app, id, &tx);
		} else {
			edited(app, id, &tx);
		}
	}

	#[test]
	fn closing_a_diff_saves_the_edits_of_both_its_files() {
		let (mut app, dir) = window();
		let (id, [old, new]) = diff_of(&mut app, dir.path(), false);
		type_into(&mut app, id, Side::Old, "left ");
		assert!(loses_text(&app, id), "an edit on the other side alone counts");
		type_into(&mut app, id, Side::New, "right ");
		assert_eq!(app.files.unsaved_docs(id).len(), 2);

		save_then(&mut app, id, Leave::Close);
		until(&mut app, "the close", |app| app.session.pane(id).is_none());
		let read = |path: &PathBuf| std::fs::read_to_string(path).expect("written");
		assert_eq!(read(&old), "left same\nold.txt\n");
		assert_eq!(read(&new), "right same\nnew.txt\n");
	}

	#[test]
	fn the_keyboard_comes_back_to_the_side_it_left() {
		let (mut app, dir) = window();
		let (id, _) = diff_of(&mut app, dir.path(), false);
		let side = |app: &Tern| {
			let pane = app.session.pane(id).expect("the diff");
			crate::plugins::PaneInput::of(&app.session, pane).info()["diff_side"].clone()
		};
		until(&mut app, "two sides", |app| side(app) == "new");
		crate::view::stage::focus_grid(&mut app);
		assert!(focused_other(&app, id).is_none());

		assert!(cross(&mut app, Dir::Left));
		until(&mut app, "the left side", |app| side(app) == "old");
		app.ui.blur();
		crate::view::stage::focus_grid(&mut app);
		assert!(focused_other(&app, id).is_some(), "back where it was");

		assert!(cross(&mut app, Dir::Right));
		until(&mut app, "the right side", |app| side(app) == "new");
		app.ui.blur();
		enter(&mut app, Dir::Right);
		crate::view::stage::focus_grid(&mut app);
		assert!(focused_other(&app, id).is_some(), "from the left, the left side is first");

		app.session.settings.git.file_diff_inline = true;
		until(&mut app, "one column", |app| side(app).is_null());
	}

	#[test]
	fn a_copy_is_locked_until_unlocked() {
		let (mut app, dir) = window();
		let (id, _) = diff_of(&mut app, dir.path(), true);
		let locked = |app: &Tern| {
			let doc = app.files.other_doc(id).expect("bound");
			let text = doc.text.as_ref().expect("text").borrow().read_only();
			assert_eq!(doc.read_only.is_some(), text);
			text
		};
		assert!(locked(&app));
		unlock(&mut app, id, Side::New);
		assert!(locked(&app), "the file's own side has nothing to unlock");
		unlock(&mut app, id, Side::Old);
		assert!(!locked(&app));
	}

	#[test]
	fn a_copy_of_a_file_leaves_the_file_editable_in_other_blocks() {
		let (mut app, dir) = window();
		let locked = |app: &Tern, id| {
			let doc = app.files.doc_of_block(id).expect("bound");
			let text = doc.text.as_ref().expect("text").borrow().read_only();
			assert_eq!(doc.read_only.is_some(), text);
			text
		};
		let [first, second] = ["first.txt", "second.txt"].map(|name| {
			let path = dir.path().join(name);
			std::fs::write(&path, "text\n").expect("fixture");
			FileRef::local(dunce::canonicalize(path).expect("canonical"))
		});

		let block = open(&mut app, Open::new(first.clone(), Where::Default)).expect("a block");
		load(&mut app, &[block]);
		let copy = copy_of(&mut app, &first);
		load(&mut app, &[copy, block]);
		assert_eq!((locked(&app, copy), locked(&app, block)), (true, false), "file, then copy");
		app.session.close_pane(copy);

		let copy = copy_of(&mut app, &second);
		load(&mut app, &[copy]);
		let block = open(&mut app, Open::new(second, Where::Default)).expect("a block");
		load(&mut app, &[copy, block]);
		assert_eq!((locked(&app, copy), locked(&app, block)), (true, false), "copy, then file");
	}
}
