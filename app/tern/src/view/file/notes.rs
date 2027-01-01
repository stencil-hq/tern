//! Notes: named by their first line, made new or seeded, closed with an Undo
//! and reopened.

use super::*;

/// Names every note block from its text's first heading or line, once
/// per change of the text ([`crate::session::file::note_title`]).
pub(super) fn name_notes(app: &mut Tern) {
	let Tern { files, session, .. } = app;
	for doc in &mut files.docs {
		if !doc.file.is_note() || doc.file.is_scratch() || doc.load != Load::Ready {
			continue;
		}
		let Some(text) = &doc.text else {
			continue;
		};
		let text = text.borrow();
		if doc.titled == Some(text.version) {
			continue;
		}
		doc.titled = Some(text.version);
		let title = crate::session::file::note_title(text.text.lines_at(0).map(|(_, line)| line));
		for shown in files.blocks.iter().filter(|s| s.doc == doc.id) {
			session.set_note_title(shown.id, title.clone());
		}
	}
}

/// Opens a new note beside the focused block (⌥⌘N, the palette, File ›
/// New Note): an empty Markdown block, rendered, its caret ready.
pub fn new_note(app: &mut Tern) {
	if app.session.new_note().is_some() {
		app.render();
	}
}

/// Opens a blank code editor beside the focused block, with no user file.
pub fn new_scratch(app: &mut Tern) {
	if app
		.session
		.new_scratch(app.session.current_host())
		.is_some()
	{
		// The palette can hand focus back to its opener while the new
		// document still loads. Don't let that pane claim the keyboard.
		app.ui.blur();
		app.render();
	}
}

/// Asks where to save an untitled editor on its host, proposing the chosen
/// syntax's extension and adding it to a name typed without one. The hub's
/// confirmation retargets the block only after the actual write.
pub(super) fn save_scratch_as(app: &mut Tern, id: u64) {
	use crate::view::pathask::{self, PathAsk, PathKind};
	let Some(pane) = app.session.pane(id) else {
		return;
	};
	let Some(block) = pane.file() else {
		return;
	};
	let from = block.file.clone();
	let exts: Vec<String> = block
		.syntax
		.as_deref()
		.and_then(stencil_highlight::extension)
		.into_iter()
		.collect();
	let mut name = stencil_i18n::tr!("files_carly.file_notes.untitled_editor").into_owned();
	if let Some(ext) = exts.first() {
		name.push('.');
		name.push_str(ext);
	}
	let ask = PathAsk {
		host:    from.host,
		dir:     Some(pane.dir.path.clone()),
		title:   stencil_i18n::tr!("files_carly.file_editor_host.save_as").into_owned(),
		// All files too: the syntax proposes a type, it doesn't require it.
		filters: pathask::filters(&exts, true),
		kind:    PathKind::Save { name, exts },
		button:  Some(stencil_i18n::tr!("files_carly.file_editor_host.save").into_owned()),
	};
	pathask::ask(app, ask, move |app, path| {
		if let Some(path) = path
			&& let Some(doc) = app.files.doc_of_block(id).filter(|d| d.file == from)
		{
			let doc = doc.id;
			super::editor_host::write(app, doc, Some(path.path));
			app.render();
		}
	});
}

/// Opens the searchable picker for the syntax file block `id`'s code view is
/// highlighted in. A file can go back to the detected one (Automatic); an
/// untitled editor has none to detect.
pub(in crate::view) fn choose_syntax(app: &mut Tern, id: u64) {
	use crate::view::picker::{self, Answer, Ask, Item, Question};
	let Some(block) = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.filter(|b| b.mode.is_code())
	else {
		return;
	};
	let file = block.file.clone();
	let untitled = file.is_scratch();
	let current = block.syntax.as_deref().or(untitled.then_some(""));
	let choices: Vec<Option<String>> = (!untitled)
		.then_some(None)
		.into_iter()
		.chain(stencil_highlight::editor_languages().into_iter().map(Some))
		.collect();
	let items = choices
		.iter()
		.map(|choice| Item {
			label:   match choice.as_deref() {
				None => stencil_i18n::tr!("prefs.pages.automatic").into_owned(),
				Some("") => stencil_i18n::tr!("core.settings_composer_text.plain_text").into_owned(),
				Some(lang) => lang.to_owned(),
			},
			detail:  String::new(),
			group:   String::new(),
			icon:    tern_icons::Icon::FileCode,
			current: choice.as_deref() == current,
		})
		.collect();
	let ask = Ask {
		placeholder: stencil_i18n::tr!("core.commands.change_syntax_language").into_owned(),
		icon:        tern_icons::Icon::Code,
		action:      String::new(),
		question:    Question::Items(items),
	};
	picker::ask(app, ask, move |app, answer| {
		if let Some(Answer::Item(index)) = answer
			&& let Some(choice) = choices.get(index)
		{
			app.session.set_syntax(&file, choice.as_deref());
			app.render();
		}
	});
}

/// Opens a new note as [`new_note`] does, holding `text` once it loads
/// (the launch's What's new); its block id. Like any note's text, the hub
/// keeps it and closing the note deletes it.
///
/// # Errors
///
/// Hands `text` back when the current host is not attached (nothing
/// opened).
pub fn seeded_note(app: &mut Tern, text: String) -> Result<u64, String> {
	let Some(id) = app.session.new_note() else {
		return Err(text);
	};
	if let Some(file) = app
		.session
		.pane(id)
		.and_then(Pane::file)
		.map(|b| b.file.clone())
	{
		app.files.seeds.push((file, text));
	}
	// The caret starts on the text's first line whether the view was made
	// before the seed went in (which would carry the caret past it) or after.
	if let Some(block) = app.session.pane_mut(id).and_then(Pane::file_mut) {
		block.goto = Some((0, 0));
	}
	app.render();
	Ok(id)
}

/// Opens each text a note's hub had another one for ([`FileEvent::Draft`]) as
/// a note of its own; one whose host is away waits. Whether any opened.
pub(super) fn open_drafts(app: &mut Tern) -> bool {
	let mut opened = false;
	for (from, text) in std::mem::take(&mut app.files.drafts) {
		let scratch = from.is_scratch();
		let id = if scratch {
			app.session.new_scratch(from.host)
		} else {
			app.session.new_note_on(from.host)
		};
		let Some(file) = id
			.and_then(|id| app.session.pane(id))
			.and_then(Pane::file)
			.map(|b| b.file.clone())
		else {
			app.files.drafts.push((from, text));
			continue;
		};
		if scratch {
			let syntax = app
				.session
				.panes
				.iter()
				.filter_map(Pane::file)
				.find(|b| b.file == from)
				.and_then(|b| b.syntax.clone());
			app.session.set_syntax(&file, syntax.as_deref());
		}
		app.files.seeds.push((file, text.to_string()));
		opened = true;
	}
	opened
}

/// Closes note block `id`: an empty note goes at once (a session's or a
/// block's note starts empty again from its command). One with text that
/// a session or block names stays for its command to bring back; any other
/// hides with an Undo toast and goes for good when the Undo runs out.
/// Another block on the same note keeps it either way.
pub(super) fn close_note(app: &mut Tern, id: u64) {
	// Where it stood comes back with Undo.
	record(app, Some(id));
	let Some(block) = app.session.pane(id).and_then(Pane::file).cloned() else {
		return;
	};
	let shown = app.session.blocks_showing(&block.file).len() > 1;
	let attached = app.session.note_attached(&block.file);
	let empty = app
		.files
		.doc_of_block(id)
		.and_then(|d| d.text.as_ref().filter(|_| d.load == Load::Ready))
		.is_some_and(|t| {
			let t = t.borrow();
			if block.file.is_scratch() {
				t.text.is_empty()
			} else {
				t.text.chunks().all(|c| c.trim().is_empty())
			}
		});
	app.session.close_pane(id);
	app.render();
	if shown {
		return;
	}
	if empty {
		app.files.client.delete_note(&block.file);
		return;
	}
	if attached {
		return;
	}
	let file = block.file.clone();
	app.files.closing.retain(|c| c.file != file);
	app.files.closing.push(ClosedNote {
		file:   file.clone(),
		view:   block.view,
		mode:   block.mode,
		syntax: block.syntax.clone(),
	});
	let undo = file.clone();
	stencil_kit::toast_action(
		&mut app.ui,
		stencil_kit::ToastLevel::Info,
		&stencil_i18n::tr!(if file.is_scratch() {
			"files_carly.file_notes.editor_closed"
		} else {
			"files_carly.file_notes.note_closed"
		}),
		block.name(),
		&stencil_i18n::tr!("files_carly.file_notes.undo"),
		&crate::view::keymap::shown_label(&crate::view::keymap::Action::Run(
			crate::view::commands::Command::ReopenNote,
		)),
		move |doc| {
			let undo = undo.clone();
			crate::view::defer(doc, move |app| reopen_note(app, &undo));
		},
	);
	let owner = app.ui.body();
	app.ui.after_for(owner, NOTE_UNDO_MS, move |doc| {
		let file = file.clone();
		crate::view::defer(doc, move |app| {
			let at = app.files.closing.iter().position(|c| c.file == file);
			if let Some(at) = at {
				app.files.closing.remove(at);
				if app.session.blocks_showing(&file).is_empty() {
					app.files.client.delete_note(&file);
				}
			}
		});
	});
}

/// Whether a closed note can still come back (its Undo toast is up):
/// ⌘Z then reopens it, whatever has focus.
pub const fn note_undo_pending(app: &Tern) -> bool {
	!app.files.closing.is_empty()
}

/// ⌘Z while a closed note's Undo is up: the note closed last comes back
/// and its toast goes.
pub fn reopen_last_note(app: &mut Tern) {
	let Some(file) = app.files.closing.last().map(|c| c.file.clone()) else {
		return;
	};
	let body = app.ui.body();
	let toasts: Vec<_> = app
		.ui
		.children(body)
		.iter()
		.copied()
		.filter(|&n| app.ui.has_class(n, "toast"))
		.collect();
	for toast in toasts {
		app.ui.remove(toast);
	}
	reopen_note(app, &file);
}

/// Undo of closed note `file`: it comes back beside the focused block,
/// its caret where it was.
pub(super) fn reopen_note(app: &mut Tern, file: &FileRef) {
	let Some(at) = app.files.closing.iter().position(|c| &c.file == file) else {
		return;
	};
	let ClosedNote { view, mode, syntax, .. } = app.files.closing.remove(at);
	let open = Open { file: file.clone(), line: None, col: None, how: Where::Beside };
	if let Some(opened) = app.session.open_file(&open) {
		app.session.set_file_mode(opened.id, mode);
		app.session.set_file_view(opened.id, view);
		app.session.set_syntax(file, syntax.as_deref());
	}
	app.render();
}

/// The file name Save As offers for a note called `title`: the title
/// without characters file systems refuse, as Markdown.
pub(super) fn note_file_name(title: &str) -> String {
	let name: String = title
		.chars()
		.map(|c| {
			if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
				'-'
			} else {
				c
			}
		})
		.collect();
	let name = name.trim().trim_start_matches('.');
	format!("{}.md", if name.is_empty() { "Note" } else { name })
}
