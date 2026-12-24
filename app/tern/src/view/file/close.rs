//! Closing file blocks and quitting: the asks about unsaved text and what their
//! answers do.

use super::*;

/// Asks `message` about `ask`'s blocks; the answer goes to [`answer`].
pub(super) fn ask_message(app: &mut Tern, message: MessageBox, ask: Ask) {
	app.files.asking.extend_from_slice(ask.blocks());
	crate::view::ask::message_box_then(app, message, move |app: &mut Tern, result| {
		answer(app, ask, &result);
	});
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
	let name = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.map_or_default(|b| b.file.name().to_owned());
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(stencil_i18n::tr!("files_carly.file_close.close").into_owned()),
		message:  stencil_i18n::tr!(
			"files_carly.file_close.save_changes_to_name",
			name = stencil_i18n::Arg::display(&name)
		),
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
	ask_message(app, message, Ask::Close(id));
	false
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
		let doc = files.doc_of_block(id).map(|d| d.id);
		let kept = doc.is_some_and(|doc| {
			docs.contains(&doc)
				|| files
					.blocks
					.iter()
					.any(|s| s.doc == doc && !closing.contains(&s.id))
		});
		if !kept {
			losing.push(id);
			docs.extend(doc);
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
	let names: Vec<&str> = unsaved
		.iter()
		.filter_map(|&id| app.session.pane(id).and_then(Pane::file))
		.map(|b| b.file.name())
		.collect();
	let message = match names.as_slice() {
		[] => return false,
		[name] => stencil_i18n::tr!(
			"files_carly.file_close.save_changes_to_name",
			name = stencil_i18n::Arg::display(&name)
		),
		many => stencil_i18n::tr!(
			"files_carly.file_close.count_plural_one_save_changes_to_file_other_save_change",
			count = many.len()
		),
	};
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
	ask_message(app, message, Ask::CloseAll { blocks: unsaved, target });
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
	ask_message(app, message, Ask::Table(id));
}

/// Puts file block `id`'s file's table in its place now.
pub(super) fn swap_to_table(app: &mut Tern, id: u64) {
	if let Some(table) = app.session.swap_to_table(id) {
		tracing::debug!(id, table, "file shown as a table");
	}
	app.render();
}

/// Writes block `block`'s text; returns the save's number, unless it has no
/// document.
pub(super) fn save_block(app: &mut Tern, block: u64) -> Option<u64> {
	let doc = app.files.doc_of_block(block)?.id;
	Some(ask_save(app, doc, None, None, false, None))
}

/// Writes block `block`'s text; once written, the block leaves as `leave`
/// says.
pub(super) fn save_then(app: &mut Tern, block: u64, leave: Leave) {
	let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) else {
		return;
	};
	let save = ask_save(app, doc, None, None, false, None);
	if let Some(d) = app.files.doc_mut(doc) {
		d.leaving.push(Leaving { block, leave, save });
	}
}

/// The question about closing `target` answered `button` for `blocks`:
/// Save writes them and the close goes on once they are written
/// ([`poll_close`]); Don't Save drops their text, but for what another
/// window shows, and the close goes on.
pub(super) fn answer_close(app: &mut Tern, blocks: &[u64], target: guard::Target, button: usize) {
	match button {
		0 => {
			let saving: Vec<u64> = blocks
				.iter()
				.copied()
				.filter_map(|id| save_block(app, id))
				.collect();
			if saving.is_empty() {
				go_on(app, target);
			} else {
				app.files.settling.after_saves = Some((target, saving));
			}
		},
		1 => {
			for &id in blocks {
				if let Some(doc) = app.files.doc_of_block(id).map(|d| d.id) {
					app.files.client.discard(doc);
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

/// Goes on with the close waiting on saves once each was answered (a failed
/// one cancels it: [`cancel_close`]); whether it did.
pub(super) fn poll_close(app: &mut Tern) -> bool {
	let files = &app.files;
	let written = files
		.settling
		.after_saves
		.as_ref()
		.is_some_and(|(_, saves)| {
			let mut waiting = files.docs.iter().flat_map(|d| &d.savers);
			!waiting.any(|s| saves.contains(&s.save))
		});
	let Some((target, _)) = app.files.settling.after_saves.take_if(|_| written) else {
		return false;
	};
	go_on(app, target);
	true
}

/// A close waiting on one of `saves` stops: they failed, so its blocks stay
/// open with their text.
pub(super) fn cancel_close(app: &mut Tern, saves: &[u64]) {
	app.files
		.settling
		.after_saves
		.take_if(|(_, waiting)| waiting.iter().any(|save| saves.contains(save)));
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
				ask_save(app, doc, Some(to.clone()), None, false, None);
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
				if let Some(from) = from {
					moved(app, &from, &file);
				}
			}
		},
		// Save, then close once it is written (a new file is created).
		(Ask::Close(block), DialogResult::Message { button: 0, .. }) => {
			save_then(app, block, Leave::Close);
		},
		(Ask::Close(block), DialogResult::Message { button: 1, .. }) => {
			// Don't Save: the unsaved text goes with the block, unless
			// another window shows it.
			if let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) {
				app.files.client.discard(doc);
			}
			app.session.close_pane(block);
		},
		// Save, then the table once it is written.
		(Ask::Table(block), DialogResult::Message { button: 0, .. }) => {
			save_then(app, block, Leave::Table);
		},
		(Ask::Table(block), DialogResult::Message { button: 1, .. }) => {
			if let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) {
				app.files.client.discard(doc);
			}
			swap_to_table(app, block);
		},
		(Ask::Overwrite(block, hash), DialogResult::Message { button: 0, .. }) => {
			if let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) {
				ask_save(app, doc, None, Some(hash), false, None);
			}
		},
		(Ask::Overwrite(block, _), DialogResult::Message { button: 1, .. }) => {
			action(app, block, FileAction::Compare);
		},
		(Ask::CloseAll { blocks, target }, DialogResult::Message { button, .. }) => {
			answer_close(app, &blocks, target, *button);
		},
		_ => {},
	}
	app.render();
}
