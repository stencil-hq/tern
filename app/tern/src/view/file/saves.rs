//! Saving file blocks: by hand, and by the auto-save setting after a delay or
//! when the window loses focus.

use super::*;

/// Saves file block `id` (⌘S): runs Format on Save first when enabled, then
/// writes its text, or asks where for a new file on this machine that has no
/// name yet.
pub fn save(app: &mut Tern, id: u64) {
	if format::format_before_save(app, id) {
		return;
	}
	save_now(app, id);
}

/// Immediately dispatches the save for file block `id` without re-triggering
/// Format on Save.
pub(super) fn save_now(app: &mut Tern, id: u64) {
	let _span = tracing::debug_span!("file_save", id).entered();
	let version = app
		.files
		.doc_of_block(id)
		.and_then(|d| d.text.as_ref())
		.map_or_default(|t| t.borrow().version);
	super::editor_host::save(app, id, SaveRequest { version, as_path: None, ask: false });
}

/// A local edit changed document `doc` (`dirty`: it now differs from the
/// disk): with [`AutoSave::AfterDelay`] the delay starts over.
pub(super) fn edited_for_auto_save(app: &mut Tern, doc: u64, dirty: bool) {
	let Some(d) = app.files.doc_mut(doc) else {
		return;
	};
	// Undone back to the saved text: nothing of this window's to write.
	d.edited = dirty;
	if !dirty {
		d.auto_at = None;
		return;
	}
	if let AutoSave::AfterDelay(ms) = app.session.settings.files.auto_save {
		auto_save_later(app, doc, ms);
	}
}

/// Document `doc` saves by itself `ms` from now, unless typing moves the
/// deadline again.
pub(super) fn auto_save_later(app: &mut Tern, doc: u64, ms: u32) {
	let at = app.ui.now + f64::from(ms);
	if let Some(d) = app.files.doc_mut(doc) {
		d.auto_at = Some(at);
	}
	arm_auto_save(app, f64::from(ms));
}

/// Sets the one auto-save timer to fire `ms` from now, unless it is set:
/// a timer per delay, not per keystroke (when it fires early for a
/// deadline typing moved, it sets itself again for the rest).
pub(super) fn arm_auto_save(app: &mut Tern, ms: f64) {
	if std::mem::replace(&mut app.files.auto_timer, true) {
		return;
	}
	let owner = app.ui.body();
	app.ui.after_for(owner, ms, |doc| {
		crate::view::defer(doc, |app| {
			app.files.auto_timer = false;
			auto_save_due(app);
		});
	});
}

/// The auto-save timer fired: saves the documents whose delay ran out and
/// sets the timer for the next deadline.
pub(super) fn auto_save_due(app: &mut Tern) {
	if !matches!(app.session.settings.files.auto_save, AutoSave::AfterDelay(_)) {
		for d in &mut app.files.docs {
			d.auto_at = None;
		}
		return;
	}
	let now = app.ui.now;
	let due: Vec<u64> = app
		.files
		.docs
		.iter_mut()
		.filter(|d| d.auto_at.is_some_and(|at| at <= now + 0.5))
		.map(|d| {
			d.auto_at = None;
			d.id
		})
		.collect();
	for doc in due {
		auto_save(app, doc);
	}
	if let Some(next) = app
		.files
		.docs
		.iter()
		.filter_map(|d| d.auto_at)
		.reduce(f64::min)
	{
		arm_auto_save(app, (next - now).max(1.0));
	}
}

/// The window lost key focus: with [`AutoSave::OnFocusChange`] every
/// document this window edited saves (the focused block lost focus with
/// the window).
pub fn window_blurred(app: &mut Tern) {
	if app.session.settings.files.auto_save != AutoSave::OnFocusChange {
		return;
	}
	let edited: Vec<u64> = app
		.files
		.docs
		.iter()
		.filter(|d| d.edited)
		.map(|d| d.id)
		.collect();
	for doc in edited {
		auto_save(app, doc);
	}
}

/// Saves document `doc` by itself ([`AutoSave`]) when that is safe: this
/// window changed its text, it loaded and may be written, the disk shows
/// what the buffer was based on (no conflict or deletion bar, so an
/// outside change is never overwritten), no save or question about it is
/// under way, and it has a path (a note saves itself; a new file without a
/// name waits for Save As). Unsaved text otherwise stays safe in the
/// hot-exit journal.
pub(super) fn auto_save(app: &mut Tern, doc: u64) {
	let files = &app.files;
	let Some(d) = files.doc(doc) else {
		return;
	};
	let blocks = files.blocks_of(doc);
	let asking = files.asking.iter().any(|id| blocks.contains(id));
	let safe = d.edited
		&& d.text.is_some()
		&& d.load == Load::Ready
		&& !d.file.is_note()
		&& !d.file.path.is_empty()
		&& d.read_only.is_none()
		&& d.bar == Bar::None
		&& d.save_failed.is_none()
		&& d.saving.is_none()
		&& d.leaving.is_empty()
		&& !asking
		&& files.client.dirty(doc);
	if !safe || blocks.is_empty() {
		return;
	}
	let own = files.blocks.iter().find(|s| s.doc == doc).map(|s| s.id);
	if let Some(d) = app.files.doc_mut(doc) {
		d.auto = true;
	}
	match own {
		Some(block) => save(app, block),
		// A diff's other side.
		None => save_doc(app, doc),
	}
}

/// Whether a save is under way (`file wait saved` waits for it).
pub fn saving(app: &Tern) -> bool {
	app.files.docs.iter().any(|d| d.saving.is_some())
}

/// Whether an auto-save delay is pending (`file wait saved` waits for it).
pub fn auto_save_pending(app: &Tern) -> bool {
	app.files.docs.iter().any(|d| d.auto_at.is_some())
}
