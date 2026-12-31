//! Closing file blocks and quitting: the asks about unsaved text and what their
//! answers do.

use super::*;
use crate::view::ask::Question;

/// Asks `message` about `ask`'s blocks. Only repeated closes can replace
/// one another: an overwrite authorizes one particular version on disk.
pub(super) fn ask_message(app: &mut Tern, message: impl Into<Question>, ask: Ask) {
	if !matches!(ask, Ask::Close(_) | Ask::CloseAll { .. }) {
		app.files.asking.extend_from_slice(ask.blocks());
		crate::view::ask::message_box_then(app, message, move |app, result| {
			answer(app, ask, &result);
		});
		return;
	}
	let blocks = ask.blocks().to_vec();
	let opened =
		crate::view::ask::message_box_once(app, &blocks, message, move |app: &mut Tern, result| {
			answer(app, ask, &result);
		});
	if opened {
		app.files.asking.extend(blocks);
	}
}

/// The app quits: notes closed within their Undo go for good, and an
/// in-process hub writes what is not on disk yet.
pub fn quit(app: &mut Tern) {
	if record(app, None) {
		app.session.publish();
	}
	for closed in std::mem::take(&mut app.files.closing) {
		app.files.client.delete_note(&closed.file);
	}
	#[cfg(native)]
	app.files.client.flush();
}

/// Closes pane `id`, asking first when it is a file block with unsaved
/// text (Save / Don't Save / Cancel); returns whether it closed now.
pub fn close_pane(app: &mut Tern, id: u64) -> bool {
	if !loses_text(app, id) {
		close_now(app, id);
		return true;
	}
	let names = unsaved_names(app, &[id]);
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(stencil_i18n::tr!("files_carly.file_close.close").into_owned()),
		message:  save_changes(&names),
		detail:   Some(
			stencil_i18n::tr!("files_carly.file_close.your_changes_are_lost_if_you_don_t_save_them")
				.into_owned(),
		),
		buttons:  vec![
			stencil_i18n::tr!("files_carly.file_close.save").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.don_t_save").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(2),
		checkbox: None,
	};
	ask_message(app, Question::safe(message), Ask::Close(id));
	false
}

/// The names of the unsaved files of `blocks`: a diff's may be either of its
/// files, or both.
fn unsaved_names(app: &Tern, blocks: &[u64]) -> Vec<String> {
	let mut names = Vec::new();
	for &id in blocks {
		if app.session.is_diff(id) {
			let dirty = app.files.unsaved_docs(id);
			let files = dirty.iter().filter_map(|&doc| app.files.doc(doc));
			names.extend(files.map(|d| d.file.name().to_owned()));
		} else if let Some(b) = app.session.pane(id).and_then(Pane::file) {
			names.push(b.file.name().to_owned());
		}
	}
	names
}

/// The question whether to save the files `names`.
fn save_changes(names: &[String]) -> String {
	match names {
		[name] => stencil_i18n::tr!(
			"files_carly.file_close.save_changes_to_name",
			name = stencil_i18n::Arg::display(&name)
		),
		many => stencil_i18n::tr!(
			"files_carly.file_close.count_plural_one_save_changes_to_file_other_save_change",
			count = many.len()
		),
	}
}

/// Closes block `id` without asking.
///
/// Carly's and scripts' closes, and [`close_pane`] once nothing would be
/// lost, come here: a canvas or a note goes as
/// [`crate::view::canvas::close_block`] or [`close_note`] says, any other
/// block at once, unsaved text with it.
pub fn close_now(app: &mut Tern, id: u64) {
	lsp::close_all_popups(app);
	if crate::view::canvas::close_block(app, id) {
		return;
	}
	if app
		.session
		.pane(id)
		.and_then(Pane::file)
		.is_some_and(crate::session::FileBlock::is_note)
	{
		close_note(app, id);
		return;
	}
	app.session.close_pane(id);
	app.render();
}

/// Whether file block `id` going loses text: it has unsaved changes no
/// other block on the same file keeps.
pub(in crate::view) fn loses_text(app: &Tern, id: u64) -> bool {
	!losing_text(app, &[id]).is_empty()
}

/// The blocks of `closing` whose unsaved text closing them all together
/// loses: no block outside them shows the same file. One block per file.
pub(super) fn losing_text(app: &Tern, closing: &[u64]) -> Vec<u64> {
	let files = &app.files;
	let mut docs = Vec::new();
	let mut losing = Vec::new();
	for &id in closing {
		if !app
			.session
			.pane(id)
			.and_then(Pane::file)
			.is_some_and(|b| b.dirty)
		{
			continue;
		}
		let mut unsaved = files.unsaved_docs(id);
		let unbound = unsaved.is_empty();
		unsaved.retain(|&doc| {
			!docs.contains(&doc)
				&& !files
					.blocks
					.iter()
					.any(|s| s.doc == doc && !closing.contains(&s.id))
		});
		if unbound || !unsaved.is_empty() {
			losing.push(id);
			docs.extend(unsaved);
		}
	}
	losing
}

/// Asks Save / Don't Save / Cancel before closing tab or session `target`
/// loses unsaved text of its file blocks; whether it asked.
///
/// A block alone asks in [`close_pane`]. A fresh close starts over; one
/// going on after an answer keeps what was settled. The answer goes on with
/// the close ([`guard::perform`]).
pub fn guard_close(app: &mut Tern, target: guard::Target) -> bool {
	let settling = &mut app.files.settling;
	if !std::mem::take(&mut settling.continuing) {
		*settling = Settling::default();
	}
	let blocks = guard::blocks(app, target);
	let discarded = &app.files.settling.discarded;
	let unsaved: Vec<u64> = losing_text(app, &blocks)
		.into_iter()
		.filter(|id| !discarded.contains(id))
		.collect();
	let names = unsaved_names(app, &unsaved);
	if names.is_empty() {
		return false;
	}
	let message = save_changes(&names);
	let message = MessageBox {
		kind: MessageKind::Warning,
		title: Some(stencil_i18n::tr!("files_carly.file_close.close").into_owned()),
		message,
		detail: Some(
			stencil_i18n::tr!("files_carly.file_close.your_changes_are_lost_if_you_don_t_save_them")
				.into_owned(),
		),
		buttons: vec![
			stencil_i18n::tr!("files_carly.file_close.save").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.don_t_save").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.cancel").into_owned(),
		],
		default: 0,
		cancel: Some(2),
		checkbox: None,
	};
	ask_message(app, Question::safe(message), Ask::CloseAll { blocks: unsaved, target });
	true
}

/// Table (a CSV file's Table / Text switch): file block `id`'s file as a
/// table, in a SQLite block in its place. Unsaved text asks first (Save /
/// Don't Save / Cancel), the table reading the file as saved.
pub fn show_table(app: &mut Tern, id: u64) {
	let Some(name) = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.map(|b| b.file.name().to_owned())
	else {
		return;
	};
	if !loses_text(app, id) {
		swap_to_table(app, id);
		return;
	}
	// Text shows until the answer.
	if let Some(handle) = file_handle(app, id) {
		handle.with_view(&mut app.ui, |ui, view| view.reset_mode_control(ui));
	}
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(stencil_i18n::tr!("files_carly.file_close.show_as_table").into_owned()),
		message:  stencil_i18n::tr!(
			"files_carly.file_close.save_changes_to_name",
			name = stencil_i18n::Arg::display(&name)
		),
		detail:   Some(
			stencil_i18n::tr!("files_carly.file_close.the_table_shows_the_file_as_saved").into_owned(),
		),
		buttons:  vec![
			stencil_i18n::tr!("files_carly.file_close.save").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.don_t_save").into_owned(),
			stencil_i18n::tr!("files_carly.file_close.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(2),
		checkbox: None,
	};
	ask_message(app, Question::safe(message), Ask::Table(id));
}

/// Puts file block `id`'s file's table in its place now.
pub(super) fn swap_to_table(app: &mut Tern, id: u64) {
	if let Some(table) = app.session.swap_to_table(id) {
		tracing::debug!(id, table, "file shown as a table");
	}
	app.render();
}

/// Writes document `doc`'s text.
pub(super) fn save_doc(app: &mut Tern, doc: u64) {
	let now = app.ui.now;
	let over = app.files.doc_mut(doc).and_then(|d| {
		d.saving = Some(now);
		d.savers.push_back(None);
		d.save_failed = None;
		d.over.take()
	});
	app.files.client.save(doc, None, over);
}

/// Writes block `block`'s text (a diff's unsaved files); returns its
/// documents.
pub(super) fn save_block(app: &mut Tern, block: u64) -> Vec<u64> {
	let docs = app.files.unsaved_docs(block);
	for &doc in &docs {
		save_doc(app, doc);
	}
	docs
}

/// Writes block `block`'s text; once written, the block leaves as `leave`
/// says.
pub(super) fn save_then(app: &mut Tern, block: u64, leave: Leave) {
	for doc in save_block(app, block) {
		if let Some(d) = app.files.doc_mut(doc) {
			d.leaving.push((block, leave));
		}
	}
}

/// The question about closing `target` answered `button` for `blocks`:
/// Save writes them and the close goes on once they are written
/// ([`poll_close`]); Don't Save drops their text and the close goes on.
pub(super) fn answer_close(app: &mut Tern, blocks: &[u64], target: guard::Target, button: usize) {
	match button {
		0 => {
			let saving: Vec<u64> = blocks
				.iter()
				.copied()
				.filter(|&id| !save_block(app, id).is_empty())
				.collect();
			if saving.is_empty() {
				go_on(app, target);
			} else {
				app.files.settling.after_saves = Some((target, saving));
			}
		},
		1 => {
			for &id in blocks {
				for doc in app.files.unsaved_docs(id) {
					app.files.client.revert(doc);
				}
			}
			app.files.settling.discarded.extend_from_slice(blocks);
			go_on(app, target);
		},
		_ => {},
	}
}

/// Goes on with closing `target` once its question was settled.
pub(super) fn go_on(app: &mut Tern, target: guard::Target) {
	app.files.settling.continuing = true;
	guard::perform(app, target);
	app.files.settling.continuing = false;
}

/// Goes on with the close waiting on saves once they all ended; whether it
/// did.
pub(super) fn poll_close(app: &mut Tern) -> bool {
	let files = &app.files;
	let written = files
		.settling
		.after_saves
		.as_ref()
		.is_some_and(|(_, blocks)| {
			blocks.iter().all(|&id| {
				files
					.docs_of(id)
					.all(|doc| files.doc(doc).is_none_or(|d| d.saving.is_none()))
			})
		});
	let Some((target, _)) = app.files.settling.after_saves.take_if(|_| written) else {
		return false;
	};
	go_on(app, target);
	true
}

/// A close waiting on document `doc`'s save stops: the save failed, so its
/// blocks stay open with their text.
pub(super) fn cancel_close(app: &mut Tern, doc: u64) {
	let shown = app.files.blocks_of(doc);
	app.files
		.settling
		.after_saves
		.take_if(|(_, waiting)| shown.iter().any(|id| waiting.contains(id)));
}

/// The dialog asking `ask` answered `result`.
pub(super) fn answer(app: &mut Tern, ask: Ask, result: &DialogResult) {
	for id in ask.blocks() {
		if let Some(at) = app.files.asking.iter().position(|b| b == id) {
			app.files.asking.remove(at);
		}
	}
	match (ask, result) {
		(Ask::SaveAs(block), DialogResult::Save(Some(path))) => {
			if let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) {
				let to = path.clone();
				app.files.client.save(doc, Some(to.clone()), None);
				if let Some(d) = app.files.doc_mut(doc) {
					d.saving = Some(app.ui.now);
					d.savers.push_back(None);
				}
				let host = app
					.session
					.pane(block)
					.and_then(Pane::file)
					.map_or_default(|b| b.file.host);
				let file = FileRef { host, path: to };
				let from = app
					.session
					.pane(block)
					.and_then(Pane::file)
					.map(|b| b.file.clone());
				if let Some(from) = from
					&& follow(app, &from, &file)
				{
					app.render();
				}
			}
		},
		// Save, then close once it is written (a new file is created).
		(Ask::Close(block), DialogResult::Message { button: 0, .. }) => {
			save_then(app, block, Leave::Close);
		},
		(Ask::Close(block), DialogResult::Message { button: 1, .. }) => {
			// Don't Save: the unsaved text goes with the block.
			for doc in app.files.unsaved_docs(block) {
				app.files.client.revert(doc);
			}
			app.session.close_pane(block);
		},
		// Save, then the table once it is written.
		(Ask::Table(block), DialogResult::Message { button: 0, .. }) => {
			save_then(app, block, Leave::Table);
		},
		(Ask::Table(block), DialogResult::Message { button: 1, .. }) => {
			if let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) {
				app.files.client.revert(doc);
			}
			swap_to_table(app, block);
		},
		(Ask::Overwrite { doc, hash, .. }, DialogResult::Message { button: 0, .. }) => {
			if let Some(d) = app.files.doc_mut(doc) {
				d.over = Some(hash);
				save_doc(app, doc);
			}
		},
		(Ask::Overwrite { block, doc, .. }, DialogResult::Message { button: 1, .. })
			if app.files.doc_of_block(block).is_some_and(|d| d.id == doc) =>
		{
			action(app, block, FileAction::Compare);
		},
		(Ask::CloseAll { blocks, target }, DialogResult::Message { button, .. }) => {
			answer_close(app, &blocks, target, *button);
		},
		_ => {},
	}
	app.render();
}
