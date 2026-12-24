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

/// How long a save waits for a hub that may never answer it
/// ([`client::Files::give_up`]), in ms.
pub(super) const SAVE_PATIENCE: f64 = 30_000.0;

/// Saves document `doc` for a block, or for `handle` (and whether the file
/// was missing then), as [`client::Files::save`] says; returns the save's
/// number.
pub(super) fn ask_save(
	app: &mut Tern,
	doc: u64,
	to: Option<PathBuf>,
	over: Option<u64>,
	create_dirs: bool,
	handle: Option<(DocHandle, bool)>,
) -> u64 {
	let client = &mut app.files.client;
	let save = if create_dirs {
		client.save_creating(doc, to, over)
	} else {
		client.save(doc, to, over)
	};
	let answered = client.answers_saves(doc);
	let now = app.ui.now;
	if let Some(d) = app.files.doc_mut(doc) {
		// Only a block's save is one ([`auto_save`]), and shows as saving.
		let auto = handle.is_none() && std::mem::take(&mut d.auto);
		if handle.is_none() {
			d.saving = Some(now);
			d.save_failed = None;
		}
		d.savers.push(Saver { save, handle, auto });
	}
	if !answered {
		give_up_later(app, doc, save);
	}
	save
}

/// Fails save `save` of document `doc` unless its hub, an older one, answers
/// it in time.
fn give_up_later(app: &mut Tern, doc: u64, save: u64) {
	let owner = app.ui.body();
	app.ui.after_for(owner, SAVE_PATIENCE, move |ui| {
		crate::view::defer(ui, move |app| {
			if app.files.client.give_up(doc, save) {
				give_up_later(app, doc, save);
			}
			poll(app);
		});
	});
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
	let blocks: Vec<u64> = files
		.blocks
		.iter()
		.filter(|s| s.doc == doc)
		.map(|s| s.id)
		.collect();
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
	let Some(&block) = blocks.first().filter(|_| safe) else {
		return;
	};
	if let Some(d) = app.files.doc_mut(doc) {
		d.auto = true;
	}
	save(app, block);
}

/// Whether a save is under way (`file wait saved` waits for it).
pub fn saving(app: &Tern) -> bool {
	app.files.docs.iter().any(|d| d.saving.is_some())
}

/// Whether an auto-save delay is pending (`file wait saved` waits for it).
pub fn auto_save_pending(app: &Tern) -> bool {
	app.files.docs.iter().any(|d| d.auto_at.is_some())
}

#[cfg(all(test, unix))]
mod tests {
	use super::{
		super::tests::{choose_save, edited_tab, file_in, hub, until, window_on},
		*,
	};
	use crate::session::hosts::LOCAL;

	/// An older save that fails leaves a newer closing save alone: once that one
	/// wrote the text, the block or tab closes. Its own failure keeps it open.
	#[test]
	fn an_older_saves_failure_leaves_the_closing_save_alone() {
		for (whole_tab, fails) in [(false, false), (true, false), (false, true), (true, true)] {
			let when = format!("whole tab {whole_tab}, the closing save fails {fails}");
			let dir = tempfile::tempdir().expect("tmp");
			let hub = hub();
			let (mut app, _) = window_on(&hub, dir.path());
			let (_, block, _other) = edited_tab(&mut app, &hub, dir.path());
			let doc = app.files.doc_of_block(block).map(|d| d.id).expect("bound");
			let old = ask_save(&mut app, doc, None, None, false, None);
			if whole_tab {
				let tab = app.session.tab().map(|t| t.id).expect("the new tab");
				assert_eq!(guard::close(&mut app, guard::Target::Tab(tab)), guard::Closing::Asking);
			} else {
				assert!(!close_pane(&mut app, block), "unsaved text asks first");
			}
			choose_save(&mut app);
			let closing = app
				.files
				.doc(doc)
				.and_then(|d| d.savers.last())
				.map(|s| s.save)
				.expect("the closing save");
			let fail = |app: &mut Tern, save| {
				let failure = wire::SaveFailure::Error(wire::Error::Io(String::from("busy")));
				events::apply(app, FileEvent::SaveFailed { doc, failure, saves: vec![save] }, 0.0);
				poll_close(app);
			};
			fail(&mut app, old);
			assert!(app.session.pane(block).is_some(), "{when}");
			if fails {
				fail(&mut app, closing);
				until(&mut app, "the hub's answers", |app| !app.files.client.dirty(doc));
				assert!(app.session.pane(block).is_some(), "{when}");
			} else {
				until(&mut app, "the close", |app| app.session.pane(block).is_none());
			}
		}
	}

	/// An older daemon may never answer a save: the window gives up on it, so
	/// what waits for it ends, with the text kept.
	#[cfg(desktop)]
	#[test]
	fn a_save_an_older_daemon_dropped_ends() {
		let dir = tempfile::tempdir().expect("tmp");
		let (mut app, _) = window_on(&hub(), dir.path());
		let file = file_in(dir.path(), "a.md", "alpha\n");
		let block = open(&mut app, Open::new(file, Where::Beside)).expect("a file block");
		until(&mut app, "the load", |app| {
			app.files
				.doc_of_block(block)
				.is_some_and(|d| d.load == Load::Ready)
		});
		let doc = app.files.doc_of_block(block).map(|d| d.id).expect("bound");
		// The daemon it goes on with is an older one, which says nothing.
		let old = crate::daemon::wire::SAVE_ANSWERS_LEVEL - 1;
		let (client, sent) = crate::daemon::client::recording(old, None);
		app.files.client.connect(LOCAL, &client);
		let resumed = sent.lock().iter().find_map(|r| match r {
			crate::daemon::wire::Request::File(wire::Request::Resume { id, path, .. })
				if path.ends_with("a.md") =>
			{
				Some(*id)
			},
			_ => None,
		});
		client.hear(crate::daemon::wire::Reply::File(wire::Reply::Resumed {
			id:      resumed.expect("the document resumes"),
			handle:  0,
			version: 0,
		}));
		poll(&mut app);
		ask_save(&mut app, doc, None, None, false, None);
		assert!(saving(&app));
		let asked_at = app.ui.now;
		app.ui.update(asked_at + SAVE_PATIENCE + 1.0);
		app.ui.run_callbacks();
		app.drain_deferred();
		assert!(!saving(&app), "it waits for good");
		assert!(app.files.doc(doc).is_some_and(|d| d.save_failed.is_some()));
	}
}
