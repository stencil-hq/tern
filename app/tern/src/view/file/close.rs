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
	ask_message(app, Question::safe(message), Ask::Close(id));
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
	predict::prune_recent_edits(app);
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

/// Writes block `block`'s text; returns its document, unless it has none.
pub(super) fn save_block(app: &mut Tern, block: u64) -> Option<u64> {
	let doc = app.files.doc_of_block(block)?.id;
	app.files.client.save(doc, None, None);
	let now = app.ui.now;
	if let Some(d) = app.files.doc_mut(doc) {
		d.saving = Some(now);
		d.savers.push_back(None);
	}
	Some(doc)
}

/// Don't Save, as block `block` closes: text this window changed, typed or not
/// ([`Doc::rewritten`]), goes from every window. Any other goes only with the
/// last window that has the file, or a while after it when others went without
/// closing it ([`crate::files::client::Files::discard`]).
pub(super) fn discard(app: &mut Tern, block: u64) {
	let Some((doc, changed_here)) = app
		.files
		.doc_of_block(block)
		.map(|d| (d.id, d.edited || d.rewritten))
	else {
		return;
	};
	if changed_here {
		app.files.client.revert(doc);
	} else {
		app.files.client.discard(doc, true);
	}
}

/// Writes block `block`'s text; once written, the block leaves as `leave`
/// says.
pub(super) fn save_then(app: &mut Tern, block: u64, leave: Leave) {
	let Some(doc) = save_block(app, block) else {
		return;
	};
	if let Some(d) = app.files.doc_mut(doc) {
		d.leaving.push((block, leave));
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
				.filter(|&id| save_block(app, id).is_some())
				.collect();
			if saving.is_empty() {
				go_on(app, target);
			} else {
				app.files.settling.after_saves = Some((target, saving));
			}
		},
		1 => {
			for &id in blocks {
				discard(app, id);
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
			blocks
				.iter()
				.all(|&id| files.doc_of_block(id).is_none_or(|d| d.saving.is_none()))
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
	let Files { settling, blocks, .. } = &mut app.files;
	let waits = settling.after_saves.as_ref().is_some_and(|(_, waiting)| {
		blocks
			.iter()
			.any(|s| s.doc == doc && waiting.contains(&s.id))
	});
	if waits {
		settling.after_saves = None;
	}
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
					if d.file.is_note() {
						d.save_as_sent(to.clone());
					}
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
				// A note stays one until its hub has written the file
				// ([`note_became_file`]): the save may fail.
				if let Some(from) = from.filter(|from| !from.is_note())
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
			discard(app, block);
			app.session.close_pane(block);
		},
		// Save, then the table once it is written.
		(Ask::Table(block), DialogResult::Message { button: 0, .. }) => {
			save_then(app, block, Leave::Table);
		},
		(Ask::Table(block), DialogResult::Message { button: 1, .. }) => {
			discard(app, block);
			swap_to_table(app, block);
		},
		(Ask::Overwrite(block, hash), DialogResult::Message { button: 0, .. }) => {
			if let Some(doc) = app.files.doc_of_block(block).map(|d| d.id) {
				app.files.client.save(doc, None, Some(hash));
				if let Some(d) = app.files.doc_mut(doc) {
					d.saving = Some(app.ui.now);
					d.savers.push_back(None);
				}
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

#[cfg(all(test, unix))]
mod tests {
	use std::cell::RefCell;

	use super::{
		super::tests::{file_in, hub, play, press, window_on},
		*,
	};
	use crate::{
		files::hub::tests::Stepped,
		session::{
			hosts::LOCAL,
			sqlite::{Start, Target},
		},
		view::sqlite::{self, execute::Script},
	};

	const DONT_SAVE: usize = 1;

	/// A window whose files go to `hub`.
	fn window_at(hub: &Stepped, dir: &Path) -> Tern {
		// Its own block opens before the test steps the hub.
		let (mut app, _) = window_on(&self::hub(), dir);
		app.files.client.in_process(LOCAL, &hub.hub);
		app
	}

	/// Steps `hub` and polls `app` until `done`.
	fn step(hub: &mut Stepped, app: &mut Tern, what: &str, done: impl Fn(&Tern) -> bool) {
		let hub = RefCell::new(hub);
		play(app, what, |app| {
			hub.borrow_mut().step();
			done(app)
		});
	}

	/// Whether block `id` shows `want`, all of it known to the hub.
	fn shows(app: &Tern, id: u64, want: &str) -> bool {
		app.files
			.doc_of_block(id)
			.is_some_and(|d| d.load == Load::Ready && app.files.client.lsp_synced(d.id))
			&& text(app, id).as_deref() == Some(want)
	}

	/// A window that lost its link has the text typed there still, though the
	/// hub dropped it after Don't Save here: it puts it back once linked again,
	/// and still asks about it.
	#[test]
	fn dont_save_leaves_text_to_a_window_back_after_the_hub_dropped_it() {
		let dir = tempfile::tempdir().expect("tmp");
		let mut hub = Stepped::new(true);
		let mut away = window_at(&hub, dir.path());
		let mut app = window_at(&hub, dir.path());
		let file = file_in(dir.path(), "typed.txt", "saved\n");
		let [there, here] = [&mut away, &mut app].map(|app| {
			let id = open(app, Open::new(file.clone(), Where::Tab)).expect("a file block");
			step(&mut hub, app, "the text", |app| shows(app, id, "saved\n"));
			id
		});
		insert_snippet(&mut away, there, "typed ");
		step(&mut hub, &mut away, "the hub's answer", |app| shows(app, there, "typed saved\n"));
		step(&mut hub, &mut app, "the text typed there", |app| shows(app, here, "typed saved\n"));
		away.files.client.disconnect(LOCAL);

		assert_eq!(guard::close(&mut app, guard::Target::Pane(here)), guard::Closing::Asking);
		press(&mut app, DONT_SAVE);
		step(&mut hub, &mut app, "the close", |app| app.files.doc_of(&file).is_none());
		assert!(!hub.outlasts(&file), "the hub keeps text nobody may come back for");

		away.files.client.in_process(LOCAL, &hub.hub);
		step(&mut hub, &mut away, "the text put back", |app| {
			shows(app, there, "typed saved\n")
				&& app
					.files
					.doc_of_block(there)
					.is_some_and(|d| d.mine.is_none())
		});
		assert!(hub.outlasts(&file), "the window shows it");
		let again = open(&mut app, Open::new(file.clone(), Where::Tab)).expect("a file block");
		step(&mut hub, &mut app, "the text again", |app| shows(app, again, "typed saved\n"));
		assert_eq!(guard::close(&mut away, guard::Target::Pane(there)), guard::Closing::Asking);
		assert_eq!(std::fs::read_to_string(&file.path).expect("the file"), "saved\n");
	}

	/// A window typed in a file and quit. Its text stays for it, however long,
	/// after an SQL tab showing it went on in another file (Save As) and after
	/// `:q!`: only Don't Save in a file block lets it expire.
	#[test]
	fn text_a_window_left_outlasts_save_as_and_a_forced_vim_quit() {
		type Leave = fn(&mut Stepped, &mut Tern, &FileRef, &Path);
		let ways: [(&str, Leave); 2] = [
			("Save As", |hub, app, file, dir| {
				let path = dir.join("data.db");
				std::fs::write(&path, "").expect("an empty database");
				let target = Target::File { path, read_only: false };
				let id = app.session.new_sqlite(target, Start::Open, Where::Beside);
				let says = |app: &Tern, what: &str| sqlite::state(app).to_string().contains(what);
				step(hub, app, "the database", |app| says(app, r#""phase":"open""#));
				let sql = Script::Open(file.path.to_string_lossy().into_owned());
				assert!(sql.run(app, id).is_ok());
				step(hub, app, "the text left", |app| says(app, "typed saved"));
				let to = dir.join("b.sql").to_string_lossy().into_owned();
				assert!(Script::Save(to).run(app, id).is_ok());
				step(hub, app, "the new file", |app| says(app, r#""title":"b.sql""#));
			}),
			(":q!", |hub, app, file, _| {
				let id = open(app, Open::new(file.clone(), Where::Tab)).expect("a file block");
				step(hub, app, "the text left", |app| shows(app, id, "typed saved\n"));
				code_host::vim_ex(app, id, stencil_vim::ExCommand::Quit { force: true });
			}),
		];
		let mut lost = Vec::new();
		for (way, leave) in ways {
			let dir = tempfile::tempdir().expect("tmp");
			let mut hub = Stepped::new(true);
			let file = file_in(dir.path(), "a.sql", "saved\n");
			let mut gone = window_at(&hub, dir.path());
			let id = open(&mut gone, Open::new(file.clone(), Where::Tab)).expect("a file block");
			step(&mut hub, &mut gone, "the text", |app| shows(app, id, "saved\n"));
			insert_snippet(&mut gone, id, "typed ");
			step(&mut hub, &mut gone, "the hub's answer", |app| shows(app, id, "typed saved\n"));
			drop(gone);

			let mut app = window_at(&hub, dir.path());
			leave(&mut hub, &mut app, &file, dir.path());
			step(&mut hub, &mut app, "the close", |app| app.files.doc_of(&file).is_none());
			if !hub.outlasts(&file) {
				lost.push(way);
			}
		}
		assert!(lost.is_empty(), "the text left is gone after: {lost:?}");
	}
}
