//! Single-pane close history: saved panes and the short-lived Undo for drafts
//! and exited phone terminals, in the order the user closed them.

use stencil_kit::{ToastLevel, ToastSpec, close_toast};
use stencil_ui::{NodeId, TimerId};

use super::{Tern, commands::Command, keymap};
use crate::session::{ClosedPane, Session, closed::KEPT, file::FileRef};

/// Draft Undo lasts through the toast's six seconds and its fade.
const DRAFT_UNDO_MS: f64 = 6_500.0;

/// How long an exited phone terminal waits behind its Undo toast.
const PARKED_UNDO_MS: f64 = 5_000.0;

/// How a recently closed pane can come back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	Saved,
	Draft,
	Parked,
}

/// The state to reopen and, for drafts, the exact toast to dismiss.
struct Entry {
	pane:  ClosedPane,
	kind:  Kind,
	toast: Option<NodeId>,
	timer: Option<TimerId>,
}

impl Entry {
	fn dismiss(&self, doc: &mut stencil_ui::Document) {
		if let Some(timer) = self.timer {
			doc.cancel_timer_for(doc.body(), timer);
		}
		if let Some(toast) = self.toast {
			close_toast(doc, toast);
		}
	}

	fn available(&self, session: &Session) -> bool {
		if self.kind == Kind::Parked {
			session.parked(self.pane.id())
		} else {
			session.can_reopen_pane(&self.pane)
		}
	}
}

/// The window's recoverable single-pane closes, oldest first.
#[derive(Default)]
pub(super) struct History(Vec<Entry>);

impl History {
	/// Whether the window still has a draft whose Undo would be lost by closing
	/// it.
	pub(super) fn has_draft(&self) -> bool {
		self.0.iter().any(|entry| entry.kind == Kind::Draft)
	}

	fn trim(&mut self) {
		if self
			.0
			.iter()
			.filter(|entry| entry.kind == Kind::Saved)
			.count()
			> KEPT
			&& let Some(at) = self.0.iter().position(|entry| entry.kind == Kind::Saved)
		{
			self.0.remove(at);
		}
	}
}

/// Closes a pane from a user action, unless its whole tab is the record to
/// keep.
pub(super) fn close(app: &mut Tern, id: u64) {
	let pane = app.session.snapshot_pane_close(id);
	app.session.close_pane(id);
	if let Some(pane) = pane
		&& pane
			.tab()
			.is_none_or(|tab| app.session.tab_index(tab).is_some())
	{
		app.closed_panes
			.0
			.push(Entry { pane, kind: Kind::Saved, toast: None, timer: None });
		app.closed_panes.trim();
	}
}

/// Closes a note or canvas draft with a timed Undo instead of a saved tab.
pub(super) fn close_draft(app: &mut Tern, id: u64, title: &str, detail: &str) {
	let Some(pane) = app.session.snapshot_pane_close(id) else {
		return;
	};
	app.session.close_draft_pane(id);
	// A second close of the same draft replaces the first deadline.
	for old in app.closed_panes.0.extract_if(.., |entry| {
		entry.kind == Kind::Draft
			&& (pane
				.note()
				.is_some_and(|note| entry.pane.note() == Some(note))
				|| pane
					.canvas()
					.is_some_and(|canvas| entry.pane.canvas() == Some(canvas)))
	}) {
		old.dismiss(&mut app.ui);
	}
	let keys = keymap::shown_label(&keymap::Action::Run(Command::UndoPaneClose));
	let toast =
		ToastSpec { level: ToastLevel::Info, text: title, sub: detail, ..ToastSpec::default() }
			.action(
				&mut app.ui,
				&stencil_i18n::tr!("files_carly.file_notes.undo"),
				&keys,
				move |doc| {
					super::defer(doc, move |app| reopen_id(app, id));
				},
			);
	let timer = app.ui.after_for(app.ui.body(), DRAFT_UNDO_MS, move |doc| {
		super::defer(doc, move |app| {
			if let Some(at) = app
				.closed_panes
				.0
				.iter()
				.position(|entry| entry.pane.id() == id)
			{
				let entry = app.closed_panes.0.remove(at);
				delete_draft(app, &entry.pane);
				app.render();
			}
		});
	});
	app.closed_panes
		.0
		.push(Entry { pane, kind: Kind::Draft, toast, timer: Some(timer) });
	app.render();
}

/// Records an exited phone terminal parked behind its existing Undo toast.
pub(super) fn parked(app: &mut Tern, pane: ClosedPane, toast: Option<NodeId>) {
	let id = pane.id();
	if let Some(at) = app
		.closed_panes
		.0
		.iter()
		.position(|entry| entry.pane.id() == id)
	{
		app.closed_panes.0.remove(at).dismiss(&mut app.ui);
	}
	let timer = app.ui.after_for(app.ui.body(), PARKED_UNDO_MS, move |doc| {
		super::defer(doc, move |app| expire_parked(app, id));
	});
	app.closed_panes
		.0
		.push(Entry { pane, kind: Kind::Parked, toast, timer: Some(timer) });
}

// End the parked terminal when its Undo times out, retaining the restart entry.
fn expire_parked(app: &mut Tern, id: u64) {
	let Some(at) = app
		.closed_panes
		.0
		.iter()
		.position(|entry| entry.pane.id() == id && entry.kind == Kind::Parked)
	else {
		return;
	};
	let entry = &mut app.closed_panes.0[at];
	entry.timer = None;
	if let Some(toast) = entry.toast.take() {
		close_toast(&mut app.ui, toast);
	}
	if app.session.parked(id) {
		app.session.close_pane(id);
		entry.kind = Kind::Saved;
		app.closed_panes.trim();
		app.render();
	} else {
		app.closed_panes.0.remove(at);
	}
}

/// Whether there is a pane the palette can reopen.
pub(super) fn available(app: &Tern) -> bool {
	app.closed_panes
		.0
		.iter()
		.any(|entry| entry.available(&app.session))
}

/// Whether the transient Undo chord applies, rather than the focused editor's
/// undo.
pub(super) fn undo_pending(app: &Tern) -> bool {
	app.closed_panes
		.0
		.iter()
		.any(|entry| entry.kind != Kind::Saved && entry.available(&app.session))
}

/// Reopens the newest available pane.
pub(super) fn reopen(app: &mut Tern) {
	reopen_matching(app, |_| true);
}

/// Undoes the newest pane close that is still in its grace period.
pub(super) fn undo(app: &mut Tern) {
	reopen_matching(app, |entry| entry.kind != Kind::Saved);
}

fn reopen_matching(app: &mut Tern, matches: impl Fn(&Entry) -> bool) {
	if let Some(at) = app
		.closed_panes
		.0
		.iter()
		.rposition(|entry| matches(entry) && entry.available(&app.session))
	{
		reopen_at(app, at);
	}
}

/// Reopens the pane named by an Undo toast, not a more recent close.
pub(super) fn reopen_id(app: &mut Tern, id: u64) {
	if let Some(at) = app.closed_panes.0.iter().position(|entry| {
		entry.pane.id() == id && entry.kind != Kind::Saved && entry.available(&app.session)
	}) {
		reopen_at(app, at);
	}
}

fn reopen_at(app: &mut Tern, at: usize) {
	let entry = app.closed_panes.0.remove(at);
	if entry.kind == Kind::Parked {
		if app.session.deal(entry.pane.id()) {
			super::touch::haptic(app, super::touch::Haptic::Success);
		}
	} else {
		app.session.reopen_pane(&entry.pane);
	}
	entry.dismiss(&mut app.ui);
	app.render();
}

/// Deletes closed drafts before the document services flush on window close.
pub(super) fn quit(app: &mut Tern) {
	for entry in std::mem::take(&mut app.closed_panes.0) {
		entry.dismiss(&mut app.ui);
		if entry.kind == Kind::Draft {
			delete_draft(app, &entry.pane);
		}
	}
}

fn delete_draft(app: &mut Tern, pane: &ClosedPane) {
	if let Some((host, id)) = pane.note() {
		let file = FileRef::note(host, id);
		if app.session.blocks_showing(&file).is_empty() {
			super::file::delete_note(app, &file);
		}
	} else if let Some((host, canvas)) = pane.canvas()
		&& app.session.canvas_blocks(host, canvas).is_empty()
	{
		app.canvases.client.delete(host, canvas);
	}
}
