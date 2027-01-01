//! A notebook block's file: loading, saving (with the Jupyter checkpoint
//! on explicit saves), Save As and Rename, Revert to checkpoint, Reload,
//! exports, changes on disk, New and Open, the close guard, and the
//! message boxes these ask through. Where to open, save or export is a
//! host path ask ([`crate::view::pathask`]).
//!
//! The file goes through its host's file hub as a block document
//! ([`file::open_document`]): the hub watches the disk, and a save refuses
//! to silently overwrite a file another program changed since the
//! document last matched it ([`SaveState::Changed`]): it asks Overwrite /
//! Reload / Cancel. A change on disk while the notebook is clean reloads
//! it; with unsaved changes it asks. Unsaved edits stay in the window's
//! model: the hub's buffer only changes as a save writes it.

use std::path::{Path, PathBuf};

use stencil_editor::Load;
use stencil_i18n::tr;
use stencil_kit::ToastLevel;
#[cfg(desktop)]
use stencil_notebook::store;
use stencil_notebook::{Notebook, store::Export};
use stencil_textbuf::Rope;
use stencil_window::system::{DialogResult, FileFilter, MessageBox, MessageKind};

use super::{Phase, kernel, model::Model};
#[cfg(desktop)]
use crate::notebook::host;
use crate::{
	daemon::{
		client::Client,
		notebook::{NotebookReply, NotebookRequest},
	},
	files::wire::{EntryKind, Unsaved},
	notebook::checkpoint,
	session::{
		Pane,
		file::{FileRef, Where},
		hosts::{HostId, host_of, on_this_machine},
	},
	view::{
		Tern,
		file::{self, DocHandle, SaveState},
		guard,
		pathask::{self, PathAsk, PathKind},
	},
};

/// A loaded notebook's file as a block document, and what waits on it.
pub struct File {
	/// The block's document on it.
	handle:     DocHandle,
	/// The file.
	at:         FileRef,
	/// The text last loaded or saved here: a change on disk that differs
	/// from it is another program's.
	text:       Option<String>,
	/// What a save that didn't go through wrote into the document (still
	/// ours, not another window's unsaved typing).
	replaced:   Option<String>,
	/// The document's `disk_seq` as last seen.
	disk_seq:   u64,
	/// An explicit reload reverted the document: it holds the disk's text
	/// once `disk_seq` moves past this.
	reverting:  Option<u64>,
	/// The save in flight.
	saving:     Option<Saving>,
	/// The checkpoint's modification time (ns since the epoch), as last
	/// seen; `None`: there is none.
	checkpoint: Option<i64>,
	/// The checkpoint's document, read for a revert.
	revert:     Option<DocHandle>,
	/// The checkpoint's document while an explicit save writes it
	/// ([`poll_checkpoint`]).
	writing:    Option<DocHandle>,
	/// Its file is being read to reload a notebook never saved to it
	/// ([`poll_reload_unsaved`]).
	reading:    bool,
}

impl File {
	/// A file just opened as `handle`.
	const fn new(handle: DocHandle, file: FileRef) -> Self {
		Self {
			handle,
			at: file,
			text: None,
			replaced: None,
			disk_seq: 0,
			reverting: None,
			saving: None,
			checkpoint: None,
			revert: None,
			writing: None,
			reading: false,
		}
	}

	/// Whether the document's `text` was loaded or written here: any other is
	/// another window's, or was kept over a restart.
	fn ours(&self, text: &Rope) -> bool {
		[&self.text, &self.replaced]
			.into_iter()
			.flatten()
			.any(|ours| *text == ours.as_str())
	}

	/// Nothing waits on the hub: no save, checkpoint, revert or read in
	/// flight.
	pub const fn idle(&self) -> bool {
		self.saving.is_none()
			&& self.reverting.is_none()
			&& self.revert.is_none()
			&& self.writing.is_none()
			&& !self.reading
	}
}

/// What a save does besides writing the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Again {
	/// Write the Jupyter checkpoint too (an explicit save).
	checkpoint: bool,
	/// The block moves to this path (Save As, Rename).
	to:         Option<PathBuf>,
	/// `to` is another name of the file the block has: it is saved as Save
	/// does, so a change on disk asks.
	own:        bool,
	/// Rename: the old file, removed with its checkpoint once saved.
	rename:     Option<FileRef>,
	/// The document another window has unsaved changes in at `to`, when the
	/// user chose to overwrite them, and those they were asked about.
	replaces:   Option<(DocHandle, Option<Unsaved>)>,
}

/// A save in flight.
struct Saving {
	/// The text it writes.
	json:  String,
	/// What it does besides.
	again: Again,
}

/// The file a Save As or Rename goes to, while its document loads
/// ([`poll_target`]) and while the question about it is open.
pub struct Target {
	/// It, as the notebook's file.
	file:  File,
	/// What the save does besides.
	again: Again,
	/// The question about its unsaved changes is open.
	asked: bool,
	/// They are overwritten: the user chose so.
	over:  bool,
	/// Those they were asked about.
	about: Option<Unsaved>,
}

/// What the file a rename left behind waits for ([`remove_left`]).
pub enum Leaving {
	/// Its host, to tell whether it is another file than the new one.
	Asked,
	/// A worker here removing it, which drops the other end when done.
	#[cfg(desktop)]
	Here(flume::Receiver<()>),
	/// Its host's daemon removing it, while this says the connection it was
	/// asked on stands.
	There(Box<dyn Fn() -> bool>),
}

impl Target {
	/// Whether it waits for the user, not for its document.
	pub const fn asked(&self) -> bool {
		self.asked
	}
}

/// What a close question goes on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
	/// Closing.
	Close(guard::Target),
	/// Quitting.
	Quit,
}

/// What a native dialog asks.
pub enum Ask {
	/// Restart then go on.
	Restart(u64, kernel::After),
	/// The file changed on disk (or holds another window's unsaved
	/// changes): overwrite it with this save (over the disk content hash),
	/// reload it, or cancel.
	Overwrite(u64, Again, Option<u64>),
	/// The file a Save As or Rename goes to holds another window's unsaved
	/// changes: overwrite it, show it instead, or cancel.
	Replace(u64),
	/// The file changed on disk while there are unsaved changes: reload
	/// or keep.
	Changed(u64),
	/// Revert to the checkpoint.
	Revert(u64),
	/// Reload (dropping unsaved changes).
	Reload(u64),
	/// Save / Don't Save / Cancel before closing.
	Close {
		/// The dirty blocks, each with its [`Model::stamp`] as it asked.
		blocks: Vec<(u64, u64)>,
		/// What goes on.
		then:   Then,
	},
}

/// The notebook file types the dialogs list.
fn notebook_filters() -> Vec<FileFilter> {
	vec![
		FileFilter {
			name:       tr!("blocks.notebook.jupyter_notebooks_ipynb").into_owned(),
			extensions: vec![String::from("ipynb")],
		},
		FileFilter {
			name:       tr!("blocks.notebook.all_files").into_owned(),
			extensions: vec![String::from("*")],
		},
	]
}

/// Block `id`'s file and whether it is untitled (not saved yet).
fn file_of(app: &Tern, id: u64) -> Option<(FileRef, bool)> {
	app.session
		.pane(id)
		.and_then(Pane::notebook)
		.map(|b| (FileRef { host: host_of(id), path: b.path.clone() }, b.untitled))
}

/// Block `id`'s loaded file.
fn file_mut(app: &mut Tern, id: u64) -> Option<&mut File> {
	app.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)?
		.file
		.as_mut()
}

/// Whether block `id`'s notebook has a checkpoint.
pub fn has_checkpoint(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.is_some_and(|f| f.checkpoint.is_some())
}

/// Whether a save of block `id` is in flight, or waits for its target.
pub fn saving(app: &Tern, id: u64) -> bool {
	app.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| {
			v.looking || v.target.is_some() || v.file.as_ref().is_some_and(|f| f.saving.is_some())
		})
}

/// Whether closing block `id` waits: for a save of it to end, or for the
/// file a rename left behind to go ([`remove_left`]).
pub fn holds_close(app: &Tern, id: u64) -> bool {
	saving(app, id)
		|| app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.is_some_and(|v| v.leaving.is_some())
}

/// Block `id`'s document on `file`, opened unless it is open.
fn handle(app: &mut Tern, id: u64, file: &FileRef) -> DocHandle {
	if let Some(f) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.filter(|f| f.at == *file)
	{
		return f.handle;
	}
	let handle = file::open_document(app, id, file, false);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.file = Some(File::new(handle, file.clone()));
	}
	handle
}

/// Loads block `id`'s notebook into its view (or the error card) once its
/// document has loaded; whether it settled.
pub fn load(app: &mut Tern, id: u64) -> bool {
	let Some((file, untitled)) = file_of(app, id) else {
		return false;
	};
	if untitled {
		let waker = crate::view::file::editor_host::waker(app);
		let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		else {
			return false;
		};
		let model = Model::new(Notebook::new(), &waker);
		// A new notebook is there to be written in: its empty cell takes
		// the keys (edit mode).
		view.refocus =
			Some(model.cells.first().map_or(super::Focus::List, |cell| {
				super::Focus::Editor(cell.key, super::Caret::Start)
			}));
		view.model = Some(model);
		view.phase = Phase::Ready;
		started(app, id);
		return true;
	}
	let h = handle(app, id, &file);
	let Some(state) = file::document(app, h) else {
		return false;
	};
	if matches!(state.load, Load::Opening | Load::Loading { .. }) {
		return false;
	}
	if let Some(f) = file_mut(app, id) {
		if f.reverting.is_some_and(|seq| seq == state.disk_seq) {
			return false;
		}
		f.reverting = None;
	}
	let _span = tracing::debug_span!("notebook_load", id, path = %file.path.display()).entered();
	let result = match (&state.load, &state.text) {
		(Load::Failed(failure), _) => Err(
			state
				.failed
				.as_ref()
				.map_or_else(|| failure.detail.clone(), ToString::to_string),
		),
		(_, None) => Err(state.failed.as_ref().map_or_else(
			|| tr!("blocks.notebook.the_file_isn_t_text").into_owned(),
			ToString::to_string,
		)),
		(_, Some(text)) => {
			let text = text.to_string();
			Notebook::parse(&text)
				.map(|nb| (nb, text))
				.map_err(|e| e.to_string())
		},
	};
	match result {
		Ok((nb, text)) => show(app, id, &file, nb, text, state.disk_seq),
		Err(message) => {
			tracing::warn!(id, path = %file.path.display(), error = %message, "notebook didn't open");
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
			{
				view.phase = Phase::Failed(message);
			}
			// There are no cells to save any more.
			cancel_target(app, id);
		},
	}
	true
}

/// Shows `nb`, read from `file` as `text`, in block `id`; its document was
/// at `disk_seq`.
fn show(app: &mut Tern, id: u64, file: &FileRef, nb: Notebook, text: String, disk_seq: u64) {
	let waker = crate::view::file::editor_host::waker(app);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	tracing::info!(id, path = %file.path.display(), cells = nb.cells.len(), "notebook opened");
	view.model = Some(Model::new(nb, &waker));
	// A file opens in command mode.
	view.refocus = Some(super::Focus::List);
	view.phase = Phase::Ready;
	if let Some(f) = &mut view.file {
		f.text = Some(text);
		f.replaced = None;
		f.disk_seq = disk_seq;
	}
	stat_checkpoint(app, id, file);
	started(app, id);
}

/// Block `id` loaded: its kernel starts when the setting says so.
fn started(app: &mut Tern, id: u64) {
	if app.session.settings.notebook.start_on_open {
		kernel::start(app, id);
	}
}

/// Notes whether `file`'s checkpoint exists, and when it was written.
fn stat_checkpoint(app: &mut Tern, id: u64, file: &FileRef) {
	let cp = FileRef { host: file.host, path: checkpoint(&file.path) };
	file::stat(app, &cp, move |app, stat| {
		if let Some(f) = file_mut(app, id) {
			f.checkpoint = stat
				.ok()
				.filter(|s| s.kind == EntryKind::File)
				.map(|s| s.mtime);
		}
		app.render();
	});
}

/// Try again on the error card.
pub fn retry(app: &mut Tern, id: u64) {
	let open = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|view| {
			view.phase = Phase::Loading;
			view.file.take()
		});
	if let Some(f) = open {
		file::close_document(app, f.handle);
	}
	app.render();
}

/// The notebook to write for block `id`: its cells, with the kernel's
/// `language_info` and a `kernelspec` when it ran.
fn notebook_of(app: &Tern, id: u64) -> Option<Notebook> {
	let view = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)?;
	let mut nb = view.model.as_ref()?.to_notebook();
	if let Some(info) = &view.kernel.info {
		nb.metadata.insert(
			String::from("language_info"),
			serde_json::Value::Object(info.language_info.clone()),
		);
		nb.metadata.entry("kernelspec").or_insert_with(
			|| serde_json::json!({ "display_name": "Python 3", "language": "python", "name": "python3" }),
		);
	}
	Some(nb)
}

/// Saves block `id` (`checkpoint`: an explicit save, which also writes
/// the Jupyter checkpoint; autosave doesn't). A file changed on disk, or
/// another window's unsaved changes to it, ask first; an untitled
/// notebook asks where to put it.
pub fn save(app: &mut Tern, id: u64, checkpoint_too: bool) {
	let Some((_, untitled)) = file_of(app, id) else {
		return;
	};
	if untitled {
		ask_save_as(app, id, false);
		return;
	}
	let Some(view) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	if view.phase != Phase::Ready || saving(app, id) {
		return;
	}
	let Some(f) = &view.file else {
		return;
	};
	let again = Again { checkpoint: checkpoint_too, ..Again::default() };
	if theirs(app, f) {
		ask_overwrite(
			app,
			id,
			again,
			None,
			&tr!("blocks.notebook.has_unsaved_changes_in_another_view_of_it"),
		);
		return;
	}
	write(app, id, again, None);
}

/// Whether the document of `f` holds unsaved text of another window (a text
/// block on it): that is never merged with the notebook's JSON unasked.
fn theirs(app: &Tern, f: &File) -> bool {
	file::document(app, f.handle)
		.is_some_and(|state| !state.clean && state.text.as_ref().is_some_and(|text| !f.ours(text)))
}

/// Writes block `id`'s notebook to its document and saves it (over the
/// disk content hash `over`); [`poll_file`] takes how it went. Whether
/// the save started.
fn write(app: &mut Tern, id: u64, again: Again, over: Option<u64>) -> bool {
	let Some(nb) = notebook_of(app, id) else {
		return false;
	};
	let Some((h, at)) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.map(|f| (f.handle, f.at.path.clone()))
	else {
		return false;
	};
	let (h, at) = if again
		.replaces
		.as_ref()
		.is_some_and(|(theirs, _)| *theirs == h)
	{
		// That document may go elsewhere with its text: one of its own, at a
		// name no file has, is saved there instead. The name is short, as the
		// file's may be as long as names get.
		let key = stencil_hash::stable_hash(at.as_os_str().as_encoded_bytes());
		let path = at.with_file_name(format!(".{key:016x}-{id}.new"));
		let new = FileRef { host: host_of(id), path };
		let h = file::open_document(app, id, &new, true);
		if let Some(f) = file_mut(app, id) {
			*f = File::new(h, new.clone());
		}
		(h, new.path)
	} else {
		(h, at)
	};
	let json = nb.to_json();
	let _span = tracing::debug_span!("notebook_save", id, bytes = json.len()).entered();
	let to = again.to.clone().filter(|to| !again.own && *to != at);
	file::replace_document(app, h, &json);
	file::save_document(app, h, to, over, false);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		// Saved as asked; a save that fails makes it dirty again.
		if let Some(model) = &mut view.model {
			model.mark_saved();
		}
		view.autosave_at = None;
		if let Some(f) = &mut view.file {
			f.saving = Some(Saving { json, again });
			f.reading = false;
			f.reverting = None;
		}
	}
	app.render();
	true
}

/// Block `id`'s save ended as `state`.
fn saved(app: &mut Tern, id: u64, state: SaveState) {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let Some(f) = &mut view.file else {
		return;
	};
	let Some(Saving { json, again }) = f.saving.take() else {
		return;
	};
	let h = f.handle;
	match state {
		SaveState::Saved { .. } => {
			if let Some(to) = &again.to {
				f.at.path.clone_from(to);
			}
			let target = f.at.clone();
			f.replaced = None;
			view.closing = None;
			if let Some(seq) = file::document(app, h).map(|s| s.disk_seq)
				&& let Some(f) = file_mut(app, id)
			{
				// Our own write is no change on disk to react to.
				f.disk_seq = seq;
			}
			if again.checkpoint {
				write_checkpoint(app, id, &target, &json);
			}
			if let Some(f) = file_mut(app, id) {
				f.text = Some(json);
			}
			if let Some((theirs, about)) = again.replaces {
				if let Some(about) = about {
					file::overwritten_document(app, theirs, about);
				}
				file::close_document(app, theirs);
			}
			tracing::info!(id, path = %target.path.display(), checkpoint = again.checkpoint, "notebook saved");
			if let Some(to) = again.to {
				moved(app, id, to, again.rename);
			}
		},
		SaveState::Failed(message) => {
			file::move_back(app, h);
			if let Some((theirs, _)) = again.replaces {
				file::close_document(app, theirs);
			}
			unsaved(app, id, json);
			tracing::warn!(id, error = %message, "notebook save failed");
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Error,
				&tr!("blocks.notebook.couldn_t_save_the_notebook"),
				&message,
			);
		},
		SaveState::Changed(disk) => {
			unsaved(app, id, json);
			ask_overwrite(
				app,
				id,
				again,
				Some(disk.hash),
				&tr!("blocks.notebook.changed_on_disk_since_it_was_opened"),
			);
		},
		SaveState::Idle | SaveState::Saving => {},
	}
}

/// Block `id`'s save of `json` didn't go through: it is dirty again, and a
/// close waiting on it stops.
fn unsaved(app: &mut Tern, id: u64, json: String) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		if let Some(model) = &mut view.model {
			model.changed = true;
		}
		view.let_go = None;
		if let Some(f) = &mut view.file {
			f.replaced = Some(json);
		}
	}
	cancel_close(app, id);
}

/// Block `id` was saved to `to` (Save As, Rename): it goes on there, and
/// a rename removes the old file and its checkpoint.
fn moved(app: &mut Tern, id: u64, to: PathBuf, rename: Option<FileRef>) {
	app.session.set_notebook_path(id, to.clone());
	let renamed = rename.is_some();
	if let Some(old) = rename {
		remove_left(app, id, old, to.clone());
	}
	let shown = to
		.file_name()
		.map_or_default(|n| n.to_string_lossy().into_owned());
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Info,
		&if renamed {
			tr!("blocks.notebook.renamed_to_name", name = &shown)
		} else {
			tr!("blocks.notebook.saved_as_name", name = &shown)
		},
		&crate::session::display_path(&to),
	);
}

/// Removes `old`, which block `id`'s rename to `to` left behind, unless both
/// name one file (through a linked folder): only its host can tell, now that
/// `to` exists. Closing the block waits until it is gone ([`holds_close`]),
/// as the window has to be there to take the answers, and so does the next
/// Save As or Rename ([`poll_target`]), which may go to `old`.
fn remove_left(app: &mut Tern, id: u64, old: FileRef, to: PathBuf) {
	set_leaving(app, id, Some(Leaving::Asked));
	let to = FileRef { host: old.host, path: to };
	file::locate(app, &old.clone(), move |app, was| {
		file::locate(app, &to, move |app, now| {
			set_leaving(app, id, None);
			match was.zip(now) {
				Some((was, now)) if was != now => remove(app, id, old),
				Some(_) => {},
				None => tracing::warn!(
					id,
					path = %old.path.display(),
					"renamed notebook not removed: its host did not find both names"
				),
			}
		});
	});
}

/// Notes what the file block `id`'s rename left behind waits for (`None`: it
/// is gone, or stays).
fn set_leaving(app: &mut Tern, id: u64, leaving: Option<Leaving>) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.leaving = leaving;
	}
}

/// Goes on once the file block `id`'s rename left behind was removed here, or
/// its host cannot answer any more; whether it did. The host's answer comes to
/// [`poll_hosts`].
fn poll_leaving(app: &mut Tern, id: u64) -> bool {
	let done = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.leaving.as_ref())
		.is_some_and(|leaving| match leaving {
			Leaving::Asked => false,
			#[cfg(desktop)]
			Leaving::Here(working) => working.is_disconnected(),
			Leaving::There(stands) => !stands(),
		});
	if done {
		set_leaving(app, id, None);
	}
	done
}

/// Removes the notebook block `id`'s rename left behind, with its checkpoint:
/// on a worker here, by its host's daemon elsewhere.
fn remove(app: &mut Tern, id: u64, old: FileRef) {
	#[cfg(desktop)]
	if kernel::runs_here(old.host) {
		let (working, done) = flume::bounded(0);
		let wake = app.notebooks.wake();
		let spawned =
			stencil_thread::Builder::new("notebook-remove", stencil_thread::Qos::Background).spawn(
				move || {
					if let Err(e) = host::remove(&old.path) {
						tracing::warn!(path = %old.path.display(), error = %e, "renamed notebook not removed");
					}
					drop(working);
					wake.wake();
				},
			);
		if let Err(e) = spawned {
			tracing::warn!(error = %e, "renamed notebook not removed");
		}
		set_leaving(app, id, Some(Leaving::Here(done)));
		return;
	}
	let path = old.path.to_string_lossy().into_owned();
	ask_host(app, old.host, HostAsk::Remove(id, old.path), |ticket| NotebookRequest::Remove {
		ticket,
		path,
	});
}

/// What a host ask's answer goes on with.
pub enum HostAsk {
	/// Block `id`'s interpreter picker opens with the list.
	Interpreters(u64),
	/// An export to this file was written (or not).
	Export(PathBuf),
	/// The notebook block `id`'s rename left behind at this path was removed
	/// (or not).
	Remove(u64, PathBuf),
	/// A new notebook on this host gets the name.
	Untitled(HostId),
}

/// Sends host `host`'s daemon the request `request` builds from its ticket,
/// through the window's notebook asks session with it; `ask` takes the
/// answer ([`poll_hosts`]). Whether it went: a host not attached, or one
/// running an older Tern, is toasted instead.
pub(super) fn ask_host(
	app: &mut Tern,
	host: HostId,
	ask: HostAsk,
	request: impl FnOnce(u64) -> NotebookRequest,
) -> bool {
	let Tern { session, notebooks, ui, stage, .. } = app;
	let name = if let Some(host) = session.host(host) {
		std::borrow::Cow::Borrowed(host.name.as_str())
	} else {
		tr!("blocks.notebook.the_host")
	};
	let Some(client) = session.screen_client(host) else {
		stencil_kit::toast_level(
			ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.name_isn_t_connected", name = &name),
			&tr!("blocks.notebook.reconnect_to_it_and_try_again"),
		);
		return false;
	};
	if !client.runs_notebooks() {
		let old = crate::view::hosts::too_old(&name, &tr!("blocks.notebook.run_notebooks_there"));
		stencil_kit::toast_level(ui, ToastLevel::Error, &old.title, &old.detail);
		return false;
	}
	let asks = notebooks
		.hosts
		.entry(host)
		.or_insert_with(|| client.notebook_session(0));
	notebooks.ticket += 1;
	let ticket = notebooks.ticket;
	if let HostAsk::Remove(id, _) = ask {
		// Sent after a reconnect, it could remove what was saved there since.
		let stands = asks.send_once(&request(ticket));
		if let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) {
			view.leaving = Some(Leaving::There(stands));
		}
	} else {
		asks.send(&request(ticket));
	}
	notebooks.tickets.insert(ticket, ask);
	true
}

/// Moves the window's notebook asks session and every kernel session with
/// `host` to its new connection `client` ([`crate::view::reconnect`]).
pub fn reattach(app: &mut Tern, host: HostId, client: &Client) {
	if let Some(asks) = app.notebooks.hosts.get(&host) {
		asks.reattach(client);
	}
	kernel::reattach(app, host, client);
}

/// Applies the host asks' answers that arrived; whether any did.
pub fn poll_hosts(app: &mut Tern) -> bool {
	let mut replies = Vec::new();
	for (&host, asks) in &app.notebooks.hosts {
		replies.extend(asks.take().into_iter().map(|reply| (host, reply)));
	}
	let landed = !replies.is_empty();
	for (host, reply) in replies {
		match reply {
			NotebookReply::Interpreters { ticket, found } => {
				if let Some(HostAsk::Interpreters(id)) = app.notebooks.tickets.remove(&ticket) {
					kernel::interpreters_found(app, id, found);
				}
			},
			NotebookReply::Done { ticket, result } => {
				match (app.notebooks.tickets.remove(&ticket), result) {
					(Some(HostAsk::Export(path)), result) => {
						exported(app, &path, result.map(drop).map_err(std::io::Error::other));
					},
					(Some(HostAsk::Remove(id, path)), result) => {
						if let Err(e) = result {
							tracing::warn!(path = %path.display(), error = %e, "renamed notebook not removed");
						}
						set_leaving(app, id, None);
					},
					(Some(HostAsk::Untitled(host)), Ok(Some(path))) => {
						open_untitled(app, FileRef { host, path: PathBuf::from(path) });
					},
					(Some(HostAsk::Untitled(_)), Err(e)) => stencil_kit::toast_level(
						&mut app.ui,
						ToastLevel::Error,
						&tr!("blocks.notebook.couldn_t_make_a_notebook"),
						&e,
					),
					_ => {},
				}
			},
			NotebookReply::Failed(why) => {
				tracing::warn!(host, error = %why, "notebook asks refused");
				// The session was, so nothing asked through it is answered.
				let refused = app
					.notebooks
					.tickets
					.extract_if(|_, ask| matches!(ask, HostAsk::Remove(id, _) if host_of(*id) == host));
				for (_, ask) in refused.collect::<Vec<_>>() {
					if let HostAsk::Remove(id, _) = ask {
						set_leaving(app, id, None);
					}
				}
				stencil_kit::toast_level(
					&mut app.ui,
					ToastLevel::Error,
					&tr!("blocks.notebook.notebook_request_refused"),
					&why,
				);
			},
			NotebookReply::Attached { .. }
			| NotebookReply::Started(_)
			| NotebookReply::Event { .. } => {},
		}
	}
	landed
}

/// Writes `json` as `file`'s checkpoint through a document of its own,
/// creating `.ipynb_checkpoints/` on the first one; the checkpoint counts
/// once the save lands ([`poll_checkpoint`]).
fn write_checkpoint(app: &mut Tern, id: u64, file: &FileRef, json: &str) {
	let cp = FileRef { host: file.host, path: checkpoint(&file.path) };
	let h = file::open_document(app, id, &cp, true);
	file::replace_document(app, h, json);
	file::save_document(app, h, None, None, true);
	if let Some(f) = file_mut(app, id) {
		f.writing = Some(h);
	}
}

/// Block `id`'s checkpoint save ([`write_checkpoint`]) ended: written, it
/// is the checkpoint a revert goes back to; failed, the last one (if any)
/// stays. Its document closes either way. Whether it ended.
fn poll_checkpoint(app: &mut Tern, id: u64) -> bool {
	let Some(h) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.and_then(|f| f.writing)
	else {
		return false;
	};
	let stamp = match file::document_save_state(app, h) {
		SaveState::Idle | SaveState::Saving => return false,
		SaveState::Saved { .. } => i64::try_from(jiff::Timestamp::now().as_nanosecond()).ok(),
		SaveState::Failed(message) => {
			tracing::warn!(id, error = %message, "notebook checkpoint not written");
			None
		},
		SaveState::Changed(_) => {
			tracing::warn!(id, "notebook checkpoint changed on disk; not written");
			None
		},
	};
	file::close_document(app, h);
	if let Some(f) = file_mut(app, id) {
		f.writing = None;
		if stamp.is_some() {
			f.checkpoint = stamp;
		}
	}
	true
}

/// The file changed on disk, or holds another view's unsaved changes
/// (`what` says which), before a save: Overwrite / Reload / Cancel.
fn ask_overwrite(app: &mut Tern, id: u64, again: Again, over: Option<u64>, what: &str) {
	let message = overwrite_message(&name_of(app, id), what);
	ask_message(app, message, Ask::Overwrite(id, again, over));
}

/// The question whether to overwrite the file called `name`; `what` says why
/// it asks.
fn overwrite_message(name: &str, what: &str) -> MessageBox {
	MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("blocks.notebook.file_changed_on_disk").into_owned()),
		message:  tr!(
			"blocks.notebook.name_what",
			name = stencil_i18n::Arg::display(&name),
			what = stencil_i18n::Arg::display(&what)
		),
		detail:   Some(
			tr!("blocks.notebook.overwriting_replaces_what_the_other_program_wrote_reloading_drops")
				.into_owned(),
		),
		buttons:  vec![
			tr!("blocks.notebook.overwrite").into_owned(),
			tr!("blocks.notebook.reload").into_owned(),
			tr!("blocks.notebook.cancel").into_owned(),
		],
		default:  2,
		cancel:   Some(2),
		checkbox: None,
	}
}

/// The block's file name.
fn name_of(app: &Tern, id: u64) -> String {
	app.session
		.pane(id)
		.and_then(Pane::notebook)
		.map_or_default(|b| b.name().to_owned())
}

/// The folder dialogs on host `host` start in: the last one used there,
/// else block `id`'s (when it is on that host).
fn dialog_dir(app: &Tern, host: HostId, id: Option<u64>) -> Option<PathBuf> {
	app.notebooks
		.last_dir
		.as_ref()
		.filter(|d| d.host == host)
		.map(|d| d.path.clone())
		.or_else(|| {
			id.filter(|&id| host_of(id) == host)
				.and_then(|id| app.session.pane(id))
				.and_then(Pane::notebook)
				.and_then(|b| b.path.parent().map(Path::to_path_buf))
		})
}

/// Notes the folder of `file` for the next dialog on its host.
fn note_dir(app: &mut Tern, file: &FileRef) {
	app.notebooks.last_dir = Some(FileRef { host: file.host, path: file.dir() });
}

/// Save As… (`rename`: Rename…): asks where, on the block's host.
pub fn ask_save_as(app: &mut Tern, id: u64, rename: bool) {
	let name = name_of(app, id);
	let ask = PathAsk {
		host:    host_of(id),
		dir:     dialog_dir(app, host_of(id), Some(id)),
		title:   (if rename {
			tr!("blocks.notebook.rename_notebook")
		} else {
			tr!("blocks.notebook.save_notebook_as_2")
		})
		.into_owned(),
		kind:    PathKind::Save { name, exts: vec![String::from("ipynb")] },
		button:  rename.then(|| tr!("blocks.notebook.rename").into_owned()),
		filters: notebook_filters(),
	};
	pathask::ask(app, ask, move |app, file| {
		if let Some(file) = file {
			note_dir(app, &file);
			save_as(app, id, &file.path, rename);
		}
	});
}

/// Saves block `id` to `path` and goes on there; `rename` removes the old
/// file (and its checkpoint) instead of leaving it. Another window's unsaved
/// changes to `path` ask first, once its document loaded ([`poll_target`]).
fn save_as(app: &mut Tern, id: u64, path: &Path, rename: bool) {
	let Some((old, _)) = file_of(app, id) else {
		return;
	};
	let ready = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.phase == Phase::Ready);
	if !ready || saving(app, id) {
		return;
	}
	let path = if path.extension().is_none() {
		path.with_extension("ipynb")
	} else {
		path.to_path_buf()
	};
	let host = old.host;
	if !on_this_machine(host) {
		let path = file::resolve_at(host, &path, PathBuf::new);
		return open_target(app, id, path, rename);
	}
	// The name other blocks here have the file by: they share its document.
	// Its hub looks it up, as the disk may be slow.
	set_looking(app, id, true);
	file::locate(app, &FileRef { host, path: path.clone() }, move |app, found| {
		set_looking(app, id, false);
		let ready = app
			.stage
			.registered::<crate::view::notebook::NotebookView>(id)
			.is_some_and(|v| v.phase == Phase::Ready);
		if ready {
			open_target(app, id, found.unwrap_or_else(|| file::normalize(&path)), rename);
		}
		app.render();
	});
}

/// Opens `path`, where block `id`'s Save As or Rename goes, to see whether it
/// holds unsaved changes ([`poll_target`]).
fn open_target(app: &mut Tern, id: u64, path: PathBuf, rename: bool) {
	let Some((old, untitled)) = file_of(app, id) else {
		return;
	};
	let file = FileRef { host: old.host, path: path.clone() };
	let rename = (rename && !untitled && old.path != path).then_some(old);
	let again = Again { checkpoint: true, to: Some(path), rename, ..Again::default() };
	let mut replaced = None;
	if untitled
		&& let Some(f) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
			.and_then(|v| v.file.take())
	{
		// A save failed or was cancelled: its document closes first, as opening
		// the same path again would return it. Another view may keep it open,
		// with what that save wrote.
		if f.at == file {
			replaced = f.replaced;
		}
		file::close_document(app, f.handle);
	}
	let handle = file::open_document(app, id, &file, true);
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.target = Some(Target {
			file: File { replaced, ..File::new(handle, file) },
			again,
			asked: false,
			over: false,
			about: None,
		});
	}
	poll_target(app, id);
}

/// Goes on with block `id`'s Save As or Rename once its target's document
/// loaded, no other save runs and the last rename's old file is dealt with
/// (it may be the target): saves there, or asks about the unsaved changes it
/// holds. Whether it did.
fn poll_target(app: &mut Tern, id: u64) -> bool {
	let Some(view) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.filter(|v| v.leaving.is_none() && v.file.as_ref().is_none_or(|f| f.saving.is_none()))
	else {
		return false;
	};
	let Some(target) = view.target.as_ref().filter(|t| !t.asked) else {
		return false;
	};
	if file::document(app, target.file.handle)
		.is_some_and(|s| matches!(s.load, Load::Opening | Load::Loading { .. }))
	{
		return false;
	}
	if let Some(own) = &view.file
		&& file::same_document(app, own.handle, target.file.handle)
	{
		if target.over || !theirs(app, own) {
			let own = own.handle;
			if let Some(target) = take_target(app, id) {
				save_own(app, id, target, own);
			}
			return true;
		}
	} else if target.over || !theirs(app, &target.file) {
		if let Some(target) = take_target(app, id) {
			save_to(app, id, target);
		}
		return true;
	}
	let about = file::unsaved_document(app, target.file.handle);
	let message = overwrite_message(
		target.file.at.name(),
		&tr!("blocks.notebook.has_unsaved_changes_in_another_view_of_it"),
	);
	if let Some(target) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.target.as_mut())
	{
		target.asked = true;
		target.about = about;
	}
	ask_message(app, message, Ask::Replace(id));
	true
}

/// The file block `id`'s Save As or Rename waited for, which goes on.
fn take_target(app: &mut Tern, id: u64) -> Option<Target> {
	app.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)?
		.target
		.take()
}

/// Block `id`'s Save As or Rename stops, and a close waiting on it: the file
/// it was to go to keeps its unsaved changes.
fn cancel_target(app: &mut Tern, id: u64) {
	let Some(target) = take_target(app, id) else {
		return;
	};
	let h = target.file.handle;
	if file_mut(app, id).is_none_or(|f| f.handle != h) {
		file::close_document(app, h);
	}
	cancel_close(app, id);
}

/// Saves block `id` to `target`, the file it has as `own`, maybe by another
/// name, which it takes.
fn save_own(app: &mut Tern, id: u64, target: Target, own: DocHandle) {
	let Target { file, mut again, .. } = target;
	again.own = true;
	if file.handle != own {
		file::close_document(app, file.handle);
	}
	write(app, id, again, None);
}

/// Saves block `id` to `target`, another file than it has.
fn save_to(app: &mut Tern, id: u64, target: Target) {
	let Target { file, mut again, over, about, .. } = target;
	let (h, at) = (file.handle, file.at.clone());
	if over {
		again.replaces = Some((h, about));
	}
	if file_of(app, id).is_some_and(|(_, untitled)| untitled) {
		// Nothing was open: the document is the new file's.
		set_file(app, id, file);
		if over {
			return save_new_over(app, id, at, h, again);
		}
	} else if !over {
		file::close_document(app, h);
	}
	write(app, id, again, None);
}

/// Saves new notebook `id` over the unsaved changes document `h` has in the
/// file `at`; asks first when another program changed that file too.
fn save_new_over(app: &mut Tern, id: u64, at: FileRef, h: DocHandle, again: Again) {
	set_looking(app, id, true);
	file::stat(app, &at, move |app, stat| {
		set_looking(app, id, false);
		if stat.is_ok_and(|stat| file::changed_on_disk(app, h, &stat)) {
			cancel_close(app, id);
			ask_overwrite(
				app,
				id,
				again,
				None,
				&tr!("blocks.notebook.changed_on_disk_since_it_was_opened"),
			);
		} else {
			write(app, id, again, None);
		}
		app.render();
	});
}

/// Notes whether a file block `id`'s save goes to is being looked up.
fn set_looking(app: &mut Tern, id: u64, looking: bool) {
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.looking = looking;
	}
}

/// Makes `file` block `id`'s, closing the document it had.
fn set_file(app: &mut Tern, id: u64, file: File) {
	if let Some(old) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.and_then(|view| view.file.replace(file))
	{
		file::close_document(app, old.handle);
	}
}

/// Block `id` shows the file at `target` instead of saving over it, as Reload
/// does with its own.
fn show_target(app: &mut Tern, id: u64, target: Target) {
	let Target { mut file, .. } = target;
	let (h, at) = (file.handle, file.at.clone());
	let state = file::document(app, h);
	// What it holds now is no change on disk to ask about.
	let seq = state.as_ref().map_or_default(|state| state.disk_seq);
	file.disk_seq = seq;
	if let Some(text) = state
		.filter(|state| state.missing)
		.and_then(|state| state.text)
	{
		// Not on disk: its unsaved text is all there is to show.
		let text = text.to_string();
		match Notebook::parse(&text) {
			Ok(nb) => {
				set_file(app, id, file);
				app.session.set_notebook_path(id, at.path.clone());
				show(app, id, &at, nb, text, seq);
				// Closing asks before that text goes.
				if let Some(model) = app
					.stage
					.registered_mut::<crate::view::notebook::NotebookView>(id)
					.and_then(|view| view.model.as_mut())
				{
					model.changed = true;
				}
			},
			Err(e) => {
				file::close_document(app, h);
				not_reloaded(app, id, &at, &e.to_string());
			},
		}
		return;
	}
	set_file(app, id, file);
	// A new notebook does not show it until it was read.
	if reload_unsaved(app, id) {
		return;
	}
	app.session.set_notebook_path(id, at.path);
	reload(app, id);
}

/// Block `id` keeps its cells: `file` could not be shown instead.
fn not_reloaded(app: &mut Tern, id: u64, file: &FileRef, error: &str) {
	tracing::warn!(id, path = %file.path.display(), error, "notebook didn't reload");
	stencil_kit::toast_level(
		&mut app.ui,
		ToastLevel::Error,
		&tr!("blocks.notebook.couldn_t_open_name", name = stencil_i18n::Arg::display(&file.name())),
		error,
	);
}

/// Revert to checkpoint…: asks first.
pub fn ask_revert(app: &mut Tern, id: u64) {
	let Some(written) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.and_then(|f| f.checkpoint)
	else {
		stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!("blocks.notebook.no_checkpoint_yet"),
			&tr!("blocks.notebook.saving_s_writes_one", shortcut = super::save_label()),
		);
		return;
	};
	let modified = jiff::Timestamp::from_nanosecond(i128::from(written))
		.map_or_default(|t| t.strftime("%Y-%m-%d %H:%M").to_string());
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("blocks.notebook.revert_to_checkpoint").into_owned()),
		message:  tr!("blocks.notebook.revert_name_to_its_checkpoint", name = name_of(app, id)),
		detail:   Some(tr!(
			"blocks.notebook.the_checkpoint_from_modified_replaces_the_cells_save_to",
			modified = &modified
		)),
		buttons:  vec![
			tr!("blocks.notebook.revert").into_owned(),
			tr!("blocks.notebook.cancel").into_owned(),
		],
		default:  0,
		cancel:   Some(1),
		checkbox: None,
	};
	ask_message(app, message, Ask::Revert(id));
}

/// Opens block `id`'s checkpoint to replace its cells with
/// ([`poll_revert`]).
fn revert(app: &mut Tern, id: u64) {
	let Some((file, _)) = file_of(app, id) else {
		return;
	};
	let cp = FileRef { host: file.host, path: checkpoint(&file.path) };
	let h = file::open_document(app, id, &cp, false);
	if let Some(f) = file_mut(app, id) {
		f.revert = Some(h);
	} else {
		file::close_document(app, h);
	}
}

/// Replaces block `id`'s cells with its checkpoint's (dirty until saved)
/// once the checkpoint has loaded; whether it did anything.
fn poll_revert(app: &mut Tern, id: u64) -> bool {
	let Some(h) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.and_then(|f| f.revert)
	else {
		return false;
	};
	let Some(state) = file::document(app, h) else {
		if let Some(f) = file_mut(app, id) {
			f.revert = None;
		}
		return false;
	};
	let result = match (&state.load, &state.text) {
		(Load::Opening | Load::Loading { .. }, _) => return false,
		(Load::Failed(failure), _) => Err(
			state
				.failed
				.as_ref()
				.map_or_else(|| failure.detail.clone(), ToString::to_string),
		),
		(_, None) => Err(tr!("blocks.notebook.the_checkpoint_isn_t_text").into_owned()),
		(_, Some(text)) => Notebook::parse(&text.to_string()).map_err(|e| e.to_string()),
	};
	if let Some(f) = file_mut(app, id) {
		f.revert = None;
	}
	file::close_document(app, h);
	let waker = crate::view::file::editor_host::waker(app);
	match result {
		Ok(nb) => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
			{
				let mut model = Model::new(nb, &waker);
				model.changed = true;
				view.model = Some(model);
			}
			stencil_kit::toast_level(
				&mut app.ui,
				ToastLevel::Info,
				&tr!("blocks.notebook.reverted_to_the_checkpoint"),
				&tr!("blocks.notebook.save_s_to_keep_it", shortcut = super::save_label()),
			);
		},
		Err(e) => stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.couldn_t_read_the_checkpoint"),
			&e,
		),
	}
	true
}

/// Reload from disk: asks first while there are unsaved changes.
pub fn ask_reload(app: &mut Tern, id: u64) {
	if !app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.is_some_and(super::NotebookView::dirty)
	{
		reload(app, id);
		return;
	}
	let message = MessageBox {
		kind:     MessageKind::Warning,
		title:    Some(tr!("blocks.notebook.reload_notebook").into_owned()),
		message:  tr!("blocks.notebook.reload_name_from_disk", name = name_of(app, id)),
		detail:   Some(tr!("blocks.notebook.your_unsaved_changes_are_lost").into_owned()),
		buttons:  vec![
			tr!("blocks.notebook.reload").into_owned(),
			tr!("blocks.notebook.cancel").into_owned(),
		],
		default:  1,
		cancel:   Some(1),
		checkbox: None,
	};
	ask_message(app, message, Ask::Reload(id));
}

/// Reads block `id`'s file again: a document holding a save that didn't go
/// through (or unsaved changes from elsewhere) goes back to the disk's
/// text first.
fn reload(app: &mut Tern, id: u64) {
	let open = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.map(|f| f.handle);
	let reverting = open.and_then(|h| {
		let state = file::document(app, h).filter(|state| !state.clean)?;
		file::revert_document(app, h);
		Some(state.disk_seq)
	});
	if let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	{
		view.phase = Phase::Loading;
		if let Some(f) = &mut view.file {
			f.reverting = reverting;
		}
	}
	app.render();
}

/// What [`reload_unsaved`]'s reads come back under, before the path.
const RELOAD: &str = "reload:";

/// Reloads block `id` from the file its first save asked about; whether it
/// is such a notebook.
///
/// It isn't that file's yet, and its cells are nowhere else: they stay until
/// the file was read as a notebook ([`poll_reload_unsaved`]).
fn reload_unsaved(app: &mut Tern, id: u64) -> bool {
	if !file_of(app, id).is_some_and(|(_, untitled)| untitled) {
		return false;
	}
	// The save the user chose is under way: it decides what the file holds.
	if saving(app, id) {
		return true;
	}
	let Some(f) = file_mut(app, id) else {
		return false;
	};
	f.reading = true;
	let file = f.at.clone();
	let key = format!("{RELOAD}{}", file.path.display());
	file::fetch_bytes(app, id, &file, key);
	true
}

/// Takes the file [`reload_unsaved`] read for block `id`: the block shows
/// that notebook and goes on there, or keeps its cells when it is none.
/// Whether it did anything.
///
/// The cells shown are the ones read here. The document gets their text at
/// once, so a save right after changes that and not what it held before, and
/// then reads the file in the encoding found here: it may have opened it in
/// another.
fn poll_reload_unsaved(app: &mut Tern, id: u64) -> bool {
	let mut landed = false;
	for (key, bytes) in file::fetched_bytes_under(app, id, RELOAD) {
		let Some(f) = file_mut(app, id)
			.filter(|f| f.reading && key[RELOAD.len()..] == *f.at.path.to_string_lossy())
		else {
			continue;
		};
		f.reading = false;
		let (h, file) = (f.handle, f.at.clone());
		landed = true;
		let read = bytes.and_then(|bytes| {
			let decoded = stencil_textbuf::encoding::decode(&bytes);
			let text = decoded.rope.to_string();
			Notebook::parse(&text)
				.map(|nb| (nb, text, decoded.meta.encoding))
				.map_err(|e| e.to_string())
		});
		match read {
			Ok((nb, text, encoding)) => {
				let seq = file::document(app, h).map_or_default(|state| state.disk_seq);
				file::replace_document(app, h, &text);
				file::reopen_document(app, h, encoding.name());
				if let Some(f) = file_mut(app, id) {
					f.reverting = Some(seq);
				}
				app.session.set_notebook_path(id, file.path.clone());
				show(app, id, &file, nb, text, seq);
			},
			Err(e) => not_reloaded(app, id, &file, &e),
		}
	}
	landed
}

/// Export as…: asks where, on the block's host.
pub fn ask_export(app: &mut Tern, id: u64, what: Export) {
	let name = app
		.session
		.pane(id)
		.and_then(Pane::notebook)
		.and_then(|b| b.path.file_stem().map(|s| s.to_string_lossy().into_owned()))
		.unwrap_or_else(|| String::from("notebook"));
	let (title, kind) = match what {
		Export::Python => (tr!("blocks.notebook.export_as_python"), tr!("blocks.notebook.python")),
		Export::Markdown => {
			(tr!("blocks.notebook.export_as_markdown"), tr!("blocks.notebook.markdown"))
		},
		Export::Html => (tr!("blocks.notebook.export_as_html"), tr!("blocks.notebook.html")),
	};
	let ext = what.extension();
	let ask = PathAsk {
		host:    host_of(id),
		dir:     dialog_dir(app, host_of(id), Some(id)),
		title:   title.into_owned(),
		kind:    PathKind::Save { name: format!("{name}.{ext}"), exts: vec![String::from(ext)] },
		button:  Some(tr!("blocks.notebook.export").into_owned()),
		filters: vec![FileFilter {
			name:       tr!("blocks.notebook.kind_ext", kind = &kind, ext = ext),
			extensions: vec![String::from(ext)],
		}],
	};
	pathask::ask(app, ask, move |app, file| {
		if let Some(file) = file {
			note_dir(app, &file);
			export(app, id, what, &file.path);
		}
	});
}

/// Writes block `id`'s export to `path` on its host: on a worker here
/// ([`poll_exports`] reports how it went), by the host's daemon elsewhere
/// ([`poll_hosts`]). The cells export as they show, saved or not.
fn export(app: &mut Tern, id: u64, what: Export, path: &Path) {
	let Some(nb) = notebook_of(app, id) else {
		return;
	};
	let host = host_of(id);
	if kernel::runs_here(host) {
		#[cfg(desktop)]
		export_here(app, nb, what, path);
	} else {
		let notebook = nb.to_json();
		let to = path.to_string_lossy().into_owned();
		ask_host(app, host, HostAsk::Export(path.to_path_buf()), |ticket| NotebookRequest::Export {
			ticket,
			what,
			to,
			notebook,
		});
	}
}

/// Writes `nb`'s export to `path` on this machine, on a worker.
#[cfg(desktop)]
fn export_here(app: &mut Tern, nb: Notebook, what: Export, path: &Path) {
	let (tx, rx) = flume::bounded(1);
	let wake = app.notebooks.wake();
	let target = path.to_path_buf();
	let spawned =
		stencil_thread::Builder::new("notebook-export", stencil_thread::Qos::User).spawn(move || {
			let _ = tx.send(store::export_to(&nb, what, &target));
			wake.wake();
		});
	match spawned {
		Ok(_) => app.notebooks.exports.push((path.to_path_buf(), rx)),
		Err(e) => exported(app, path, Err(e)),
	}
}

/// Reports the exports that finished; whether any did.
pub fn poll_exports(app: &mut Tern) -> bool {
	let mut done = Vec::new();
	app.notebooks
		.exports
		.retain(|(path, rx)| match rx.try_recv() {
			Ok(result) => {
				done.push((path.clone(), result));
				false
			},
			Err(flume::TryRecvError::Empty) => true,
			Err(flume::TryRecvError::Disconnected) => false,
		});
	let landed = !done.is_empty();
	for (path, result) in done {
		exported(app, &path, result);
	}
	landed
}

/// Toasts how the export to `path` went.
fn exported(app: &mut Tern, path: &Path, result: std::io::Result<()>) {
	match result {
		Ok(()) => stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Info,
			&tr!(
				"blocks.notebook.exported_name",
				name = path.file_name().map_or_default(|n| n.to_string_lossy())
			),
			&crate::session::display_path(path),
		),
		Err(e) => stencil_kit::toast_level(
			&mut app.ui,
			ToastLevel::Error,
			&tr!("blocks.notebook.couldn_t_export_the_notebook"),
			&e.to_string(),
		),
	}
}

/// New notebook: an unsaved `Untitled.ipynb` (`Untitled1.ipynb`, … when
/// taken) in the focused pane's folder on its host, opened beside it;
/// nothing is written until it is saved.
pub fn new_notebook(app: &mut Tern) {
	let host = app.session.current_host();
	let dir = app
		.session
		.focused()
		.filter(|p| host_of(p.id) == host)
		.map(|p| p.dir.path.clone());
	#[cfg(native)]
	let dir = dir.filter(|d| !on_this_machine(host) || d.is_dir());
	// Another host's home is `~`, which its hub expands.
	let dir = dir.unwrap_or_else(|| {
		if on_this_machine(host) {
			crate::session::home_dir()
		} else {
			PathBuf::from("~")
		}
	});
	create_in(app, FileRef { host, path: dir });
}

/// Opens an unsaved notebook beside the focused pane, named for the next
/// `Untitled.ipynb` free in folder `dir` (on its host) and among the open
/// notebooks there: named here on this machine, by the host's daemon
/// elsewhere (the block opens when the name arrives).
pub fn create_in(app: &mut Tern, dir: FileRef) {
	let taken = app.session.notebook_paths(dir.host);
	#[cfg(desktop)]
	if kernel::runs_here(dir.host) {
		let path = host::untitled(&dir.path, &taken);
		open_untitled(app, FileRef { host: dir.host, path });
		return;
	}
	if on_this_machine(dir.host) {
		// An iPhone or iPad's own folder: no daemon names it, so the first
		// name no open notebook holds (saving asks before replacing).
		// `taken` holds fewer names than the candidates tried, so one is free.
		let path = (0..=taken.len())
			.map(|n| match n {
				0 => dir.path.join("Untitled.ipynb"),
				n => dir.path.join(format!("Untitled{n}.ipynb")),
			})
			.find(|p| !taken.contains(p))
			.unwrap_or_else(|| dir.path.join("Untitled.ipynb"));
		open_untitled(app, FileRef { host: dir.host, path });
		return;
	}
	let request_dir = dir.path.to_string_lossy().into_owned();
	let taken = taken
		.iter()
		.map(|p| p.to_string_lossy().into_owned())
		.collect();
	ask_host(app, dir.host, HostAsk::Untitled(dir.host), |ticket| NotebookRequest::Untitled {
		ticket,
		dir: request_dir,
		taken,
	});
}

/// Opens the unsaved notebook named `file` beside the focused pane.
fn open_untitled(app: &mut Tern, file: FileRef) {
	tracing::info!(host = file.host, path = %file.path.display(), "new notebook");
	app.session.new_untitled_notebook(file);
	app.render();
}

/// Open notebook…: asks which, on the focused host.
pub fn open_dialog(app: &mut Tern) {
	let host = app.session.current_host();
	let ask = PathAsk {
		host,
		dir: dialog_dir(app, host, super::focused(app)),
		title: tr!("blocks.notebook.open_notebook").into_owned(),
		kind: PathKind::Open { exts: vec![String::from("ipynb")] },
		button: None,
		filters: notebook_filters(),
	};
	pathask::ask(app, ask, |app, file| {
		if let Some(file) = file {
			note_dir(app, &file);
			super::open_file(app, file, Where::Default);
		}
	});
}

/// Applies what block `id`'s document did: the load landing, a save
/// ending, the checkpoint read for a revert, a change on disk (another
/// program's write reloads a clean notebook and asks about one with
/// unsaved changes; our own saves change nothing). Whether it did
/// anything.
pub fn poll_file(app: &mut Tern, id: u64) -> bool {
	let Some(phase) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.map(|v| v.phase.clone())
	else {
		return false;
	};
	let mut landed = poll_leaving(app, id);
	match phase {
		Phase::Loading => return load(app, id) | landed,
		Phase::Failed(_) => return landed,
		Phase::Ready => {},
	}
	landed |= poll_target(app, id);
	let Some((h, in_flight)) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
		.map(|f| (f.handle, f.saving.is_some()))
	else {
		return landed;
	};
	if in_flight {
		let state = file::document_save_state(app, h);
		if !matches!(state, SaveState::Idle | SaveState::Saving) {
			saved(app, id, state);
			landed = true;
		}
	}
	landed |= poll_checkpoint(app, id);
	landed |= poll_revert(app, id);
	landed |= poll_reload_unsaved(app, id);
	landed | poll_disk(app, id, h)
}

/// Whether every notebook has taken up its document's last change from the
/// disk ([`poll_disk`]: reloaded, or asking about it).
#[cfg(native)]
pub(super) fn disks_taken(app: &Tern) -> bool {
	app.stage
		.registered_views::<crate::view::notebook::NotebookView>()
		.all(|v| {
			v.file.as_ref().is_none_or(|f| {
				file::document(app, f.handle).is_none_or(|state| state.disk_seq == f.disk_seq)
			})
		})
}

/// Block `id`'s document (`h`) changed from the disk; whether it did
/// anything about it.
fn poll_disk(app: &mut Tern, id: u64, h: DocHandle) -> bool {
	let Some(state) = file::document(app, h) else {
		return false;
	};
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return false;
	};
	if view.looking {
		return false;
	}
	let dirty = view.dirty();
	let Some(f) = &mut view.file else {
		return false;
	};
	if f.reverting.is_some_and(|seq| seq != state.disk_seq) {
		f.reverting = None;
	}
	if state.disk_seq == f.disk_seq || f.saving.is_some() || state.load != Load::Ready {
		return false;
	}
	f.disk_seq = state.disk_seq;
	let same = state
		.text
		.as_ref()
		.zip(f.text.as_ref())
		.is_some_and(|(text, ours)| *text == ours.as_str());
	if same || view.asking_disk {
		return false;
	}
	if dirty {
		view.asking_disk = true;
		let name = name_of(app, id);
		let message = MessageBox {
			kind:     MessageKind::Warning,
			title:    Some(tr!("blocks.notebook.file_changed_on_disk").into_owned()),
			message:  tr!(
				"blocks.notebook.name_changed_on_disk",
				name = stencil_i18n::Arg::display(&name)
			),
			detail:   Some(
				tr!("blocks.notebook.reload_it_dropping_your_unsaved_changes_or_keep_yours")
					.into_owned(),
			),
			buttons:  vec![
				tr!("blocks.notebook.reload").into_owned(),
				tr!("blocks.notebook.keep_mine").into_owned(),
			],
			default:  1,
			cancel:   Some(1),
			checkbox: None,
		};
		ask_message(app, message, Ask::Changed(id));
	} else {
		tracing::info!(id, "notebook changed on disk, reloading");
		view.phase = Phase::Loading;
	}
	true
}

/// The notebook blocks closing `target` closes.
pub fn blocks_of(app: &Tern, target: guard::Target) -> Vec<u64> {
	guard::blocks(app, target)
		.into_iter()
		.filter(|id| {
			app.stage
				.registered::<crate::view::notebook::NotebookView>(*id)
				.is_some()
		})
		.collect()
}

/// Forgets what earlier closes of `blocks` settled.
pub fn start_over(app: &mut Tern, blocks: &[u64]) {
	for &id in blocks {
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		{
			view.let_go = None;
			view.closing = None;
		}
	}
}

/// Asks Save / Don't Save / Cancel about `blocks` with unsaved changes
/// before `then`; whether it asked (or waits). A fresh close starts over;
/// one going on after an answer keeps what was settled until it is edited,
/// as does a quit (`super::start_quit` starts those over). Saves and renames
/// in flight end first: the close goes on once they have ([`poll_close`]).
pub fn ask_close(app: &mut Tern, blocks: &[u64], then: Then) -> bool {
	let continuing = std::mem::take(&mut app.notebooks.continuing) || then == Then::Quit;
	if !continuing {
		start_over(app, blocks);
	}
	let in_flight: Vec<u64> = blocks
		.iter()
		.copied()
		.filter(|&id| holds_close(app, id))
		.collect();
	if !in_flight.is_empty() {
		app.notebooks.after_saves = Some((in_flight, then));
		return true;
	}
	let dirty: Vec<((u64, u64), String)> = blocks
		.iter()
		.filter_map(|&id| {
			let view = app
				.stage
				.registered::<crate::view::notebook::NotebookView>(id)
				.filter(|v| v.loses())?;
			Some(((id, view.model.as_ref()?.stamp()), name_of(app, id)))
		})
		.collect();
	if dirty.is_empty() {
		return false;
	}
	let (message, detail) = match dirty.as_slice() {
		[(_, name)] => (
			tr!(
				"blocks.notebook.save_the_changes_to_name_before_closing",
				name = stencil_i18n::Arg::display(&name)
			),
			tr!("blocks.notebook.your_changes_are_lost_if_you_don_t_save").into_owned(),
		),
		many => (
			tr!(
				"blocks.notebook.count_plural_one_notebook_has_unsaved_changes_save_it",
				count = many.len()
			),
			tr!("blocks.notebook.your_changes_are_lost_if_you_don_t_save").into_owned(),
		),
	};
	let message = MessageBox {
		kind: MessageKind::Warning,
		title: Some(tr!("blocks.notebook.unsaved_changes").into_owned()),
		message,
		detail: Some(detail),
		buttons: vec![
			tr!("blocks.notebook.save").into_owned(),
			tr!("blocks.notebook.don_t_save").into_owned(),
			tr!("blocks.notebook.cancel").into_owned(),
		],
		default: 0,
		cancel: Some(2),
		checkbox: None,
	};
	let blocks: Vec<(u64, u64)> = dirty.iter().map(|(block, _)| *block).collect();
	let ids: Vec<u64> = blocks.iter().map(|(id, _)| *id).collect();
	for &id in &ids {
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		{
			view.closing = Some(then);
		}
	}
	let question = crate::view::ask::Question::safe(message);
	crate::view::ask::message_box_once(app, &ids, question, move |app: &mut Tern, result| {
		answer(app, Ask::Close { blocks, then }, &result);
	});
	true
}

/// The close question answered with `button`. `blocks`: those it was about,
/// each with its [`Model::stamp`] as it asked. `over`: those to save over
/// another window's unsaved changes; about any other's it asks before anything
/// is written.
fn answer_close(
	app: &mut Tern,
	blocks: Vec<(u64, u64)>,
	then: Then,
	button: usize,
	mut over: Vec<u64>,
) {
	if button > 1 {
		return stay(app, &blocks);
	}
	let unasked = blocks.iter().map(|&(id, _)| id).find(|&id| {
		button == 0
			&& !over.contains(&id)
			&& file_of(app, id).is_some_and(|(_, untitled)| !untitled)
			&& app
				.stage
				.registered::<crate::view::notebook::NotebookView>(id)
				.and_then(|v| v.file.as_ref())
				.is_some_and(|f| theirs(app, f))
	});
	if let Some(id) = unasked {
		let message = overwrite_message(
			&name_of(app, id),
			&tr!("blocks.notebook.has_unsaved_changes_in_another_view_of_it"),
		);
		// A quit waits for this answer too.
		crate::view::ask::message_box_once(app, &[id], message, move |app: &mut Tern, result| {
			match result {
				DialogResult::Message { button: 0, .. } => {
					over.push(id);
					answer_close(app, blocks, then, 0, over);
				},
				DialogResult::Message { button: 1, .. } => {
					stay(app, &blocks);
					reload(app, id);
				},
				_ => stay(app, &blocks),
			}
			app.render();
		});
		return;
	}
	let blocks = blocks.as_slice();
	let mut saves = Vec::new();
	for &(id, asked) in blocks {
		if button == 0 {
			let Some(untitled) = app
				.session
				.pane(id)
				.and_then(Pane::notebook)
				.map(|b| b.untitled)
			else {
				return stay(app, blocks);
			};
			if untitled {
				// Where to save is a dialog of its own: the block stays open
				// until it is answered and closing is asked for again.
				ask_save_as(app, id, false);
				return stay(app, blocks);
			}
			let again = Again { checkpoint: true, ..Again::default() };
			if !write(app, id, again, None) {
				return stay(app, blocks);
			}
			// The save has the notebook as it is now; an edit while it runs
			// asks again, what a run puts out meanwhile does not.
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
			{
				view.let_go = view.model.as_ref().map(Model::stamp);
			}
			saves.push(id);
		} else if let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		{
			view.let_go = Some(asked);
			view.closing = None;
			discard(app, id);
		}
	}
	if saves.is_empty() {
		go_on(app, then);
	} else {
		// The saves settle the blocks; the close goes on once they have
		// ([`poll_close`]); a failed one keeps the blocks open.
		app.notebooks.after_saves = Some((saves, then));
	}
}

/// The user lets go of block `id`'s notebook: the unsaved changes its file had
/// when it loaded go too. Others stay (kept over a restart while the block
/// went on with its own cells): its user was not asked about those.
fn discard(app: &mut Tern, id: u64) {
	let Some(f) = app
		.stage
		.registered::<crate::view::notebook::NotebookView>(id)
		.and_then(|v| v.file.as_ref())
	else {
		return;
	};
	let h = f.handle;
	if file::unsaved_text(app, h).is_some_and(|text| f.ours(&text)) {
		file::discard_document(app, h);
	}
}

/// The close that asked about `blocks` stops: none of them waits on it any
/// more.
fn stay(app: &mut Tern, blocks: &[(u64, u64)]) {
	for &(id, _) in blocks {
		if let Some(view) = app
			.stage
			.registered_mut::<crate::view::notebook::NotebookView>(id)
		{
			view.closing = None;
		}
	}
}

/// A close waiting on block `id`'s save stops (the save failed).
fn cancel_close(app: &mut Tern, id: u64) {
	if !app
		.notebooks
		.after_saves
		.as_ref()
		.is_some_and(|(blocks, _)| blocks.contains(&id))
	{
		return;
	}
	if let Some((blocks, _)) = app.notebooks.after_saves.take() {
		for id in blocks {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(id)
			{
				view.closing = None;
			}
		}
	}
}

/// Goes on with the close waiting for saves and renames once none is in
/// flight; whether it did.
pub fn poll_close(app: &mut Tern) -> bool {
	let waiting = app
		.notebooks
		.after_saves
		.as_ref()
		.is_some_and(|(blocks, _)| blocks.iter().all(|&id| !holds_close(app, id)));
	if !waiting {
		return false;
	}
	let Some((_, then)) = app.notebooks.after_saves.take() else {
		return false;
	};
	go_on(app, then);
	true
}

/// Goes on with the close or quit `then` once its question was settled.
fn go_on(app: &mut Tern, then: Then) {
	app.notebooks.continuing = true;
	match then {
		Then::Close(target) => {
			guard::close(app, target);
		},
		Then::Quit => crate::view::windows::quit::go_on(app),
	}
	app.notebooks.continuing = false;
	app.render();
}

/// Shows `message`; its answer goes on as `ask` says ([`answer`]).
pub fn ask_message(app: &mut Tern, message: MessageBox, ask: Ask) {
	crate::view::ask::message_box_then(app, message, move |app: &mut Tern, result| {
		answer(app, ask, &result);
	});
}

/// The message box asking `ask` answered `result`.
fn answer(app: &mut Tern, ask: Ask, result: &DialogResult) {
	match (ask, result) {
		(Ask::Restart(block, after), DialogResult::Message { button: 0, checked }) => {
			if *checked {
				app.session.settings.notebook.ask_restart = false;
				app.session.save_settings();
			}
			kernel::restart(app, block, after);
		},
		(Ask::Overwrite(block, again, over), DialogResult::Message { button, .. }) => match button {
			0 => {
				write(app, block, again, over);
			},
			1 => {
				if !reload_unsaved(app, block) {
					reload(app, block);
				}
			},
			_ => {},
		},
		(Ask::Replace(block), DialogResult::Message { button: 0, .. }) => {
			if let Some(target) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(block)
				.and_then(|v| v.target.as_mut())
			{
				target.asked = false;
				target.over = true;
			}
			poll_target(app, block);
		},
		(Ask::Replace(block), DialogResult::Message { button: 1, .. }) => {
			if let Some(target) = take_target(app, block) {
				cancel_close(app, block);
				let own = file_mut(app, block).map(|f| f.handle);
				if own.is_some_and(|own| file::same_document(app, own, target.file.handle)) {
					if own != Some(target.file.handle) {
						file::close_document(app, target.file.handle);
					}
					reload(app, block);
				} else {
					show_target(app, block, target);
				}
			}
		},
		(Ask::Replace(block), _) => cancel_target(app, block),
		(Ask::Changed(block), DialogResult::Message { button, .. }) => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(block)
			{
				view.asking_disk = false;
			}
			// Kept: the next save asks before overwriting.
			if *button == 0
				&& !reload_unsaved(app, block)
				&& let Some(view) = app
					.stage
					.registered_mut::<crate::view::notebook::NotebookView>(block)
			{
				view.phase = Phase::Loading;
			}
		},
		(Ask::Changed(block), _) => {
			if let Some(view) = app
				.stage
				.registered_mut::<crate::view::notebook::NotebookView>(block)
			{
				view.asking_disk = false;
			}
		},
		(Ask::Revert(block), DialogResult::Message { button: 0, .. }) => revert(app, block),
		(Ask::Reload(block), DialogResult::Message { button: 0, .. }) => reload(app, block),
		(Ask::Close { blocks, then }, DialogResult::Message { button, .. }) => {
			answer_close(app, blocks, then, *button, Vec::new());
		},
		(Ask::Close { blocks, then }, _) => answer_close(app, blocks, then, 2, Vec::new()),
		_ => {},
	}
	app.render();
}
