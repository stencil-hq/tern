//! Notebook saves to a file another window has unsaved changes in: Save As,
//! Rename and Save in the close question ask before they overwrite them.
#![cfg(all(unix, hosts))]

use std::{
	fs::Permissions,
	os::unix::fs::PermissionsExt as _,
	path::{Path, PathBuf},
};

use stencil_editor::Load;
use stencil_textbuf::ChangeSet;
use stencil_ui::InputEvent;
use stencil_window::{Doc, system::DialogResult};
use tern::{
	daemon::client::{Client, Welcome},
	files::client::{FileEvent, Files},
	view::{
		Tern,
		commands::Command,
		file::{self, FileRef, Open, Where},
		guard::{self, Closing, Target},
		notebook::{
			self,
			world::{Script, Text},
		},
		palette, picker,
	},
};

use crate::daemon_window::{Daemon, Held, Removal, Window, cell, edit, leave_unsaved, read, until};

/// Save, in the close question.
const SAVE: usize = 0;
/// Don't Save, there.
const DONT_SAVE: usize = 1;
/// The overwrite question's buttons.
const OVERWRITE: usize = 0;
const RELOAD: usize = 1;
const CANCEL: usize = 2;

/// Another window's file.
struct Other {
	_client: Client,
	files:   Files,
	held:    Held,
}

impl Other {
	/// Opens `path` in a new window on `daemon`.
	fn open(daemon: &Daemon, path: &Path) -> Self {
		let (client, mut files) = daemon.files();
		let held = read(&mut files, path);
		Self { _client: client, files, held }
	}

	/// Replaces its text with `text`, unsaved.
	fn type_over(&mut self, text: &str) {
		let len = self.held.text.len();
		edit(&mut self.files, self.held.doc, &ChangeSet::replace(len, 0..len, text));
	}

	/// Waits until it has no unsaved text any more.
	fn is_clean(&mut self) {
		until("the other window's text to go", || {
			self.files.poll().for_each(drop);
			(!self.files.dirty(self.held.doc)).then_some(())
		});
	}
}

/// The state of notebook block `id`.
fn state_of(app: &Tern, id: u64) -> serde_json::Value {
	let blocks = notebook::state(app);
	let mut blocks = blocks.as_array().into_iter().flatten();
	blocks.find(|b| b["id"] == id).cloned().unwrap_or_default()
}

impl Window {
	/// One with notebook `a.ipynb`, saved as `mine` and changed since.
	fn with_notebook() -> Self {
		Self::with_notebook_after(|_, _| {})
	}

	/// The same, on a daemon that starts after `before` ran with the folder
	/// and that of the daemon's journals.
	fn with_notebook_after(before: impl FnOnce(&Path, &Path)) -> Self {
		let mut window = Self::on_daemon("a.ipynb", |root, journals| {
			std::fs::write(root.join("a.ipynb"), cell("mine")).expect("the notebook");
			before(root, journals);
		});
		let file = FileRef::local(&window.path);
		window.open_notebook(file);
		window.type_in_cell();
		window
	}

	/// Opens `file` in a notebook block, which the test is about from now on.
	fn open_notebook(&mut self, file: FileRef) {
		self.id = notebook::open_file(&mut self.app, file, Where::Beside).expect("a notebook block");
		self.is_ready();
	}

	/// Waits until the notebook loaded.
	fn is_ready(&mut self) {
		let id = self.id;
		self.play("the notebook", |app| (state_of(app, id)["phase"] == "ready").then_some(()));
	}

	/// The same as [`Self::with_notebook`], on a daemon that restored `typed`
	/// over `b.ipynb`, saved as `saved`: no window has that open.
	fn restored() -> (Self, PathBuf) {
		Self::restored_over(Some(&cell("saved")))
	}

	/// The same, with `disk` in `b.ipynb` (`None`: it is not on disk).
	fn restored_over(disk: Option<&str>) -> (Self, PathBuf) {
		let window = Self::with_notebook_after(|root, journals| {
			leave_unsaved(journals, &root.join("b.ipynb"), disk, &cell("typed"));
		});
		let path = window.root.join("b.ipynb");
		(window, path)
	}

	/// Types `new ` into the focused notebook's first cell.
	fn type_in_cell(&mut self) {
		for script in [Script::Select(0), Script::Edit, Script::Type(Text(String::from("new ")))] {
			assert!(script.run(&mut self.app).is_ok());
		}
		assert_eq!(self.state()["dirty"], true);
	}

	/// Opens `path` of the daemon `client` reaches, as another machine's, in a
	/// notebook block and types in it.
	fn open_on_host(&mut self, (client, welcome): (Client, Welcome), path: PathBuf) {
		let session = &mut self.app.session;
		let host = session
			.attach_client("box", client, welcome)
			.expect("a host");
		self.app.render();
		self.open_notebook(FileRef { host, path });
		self.type_in_cell();
	}

	/// One with `a.ipynb` of a machine far away, typed in: what its hub answers
	/// never comes in the frame that asked.
	fn far_away() -> Self {
		let mut window = Self::on_daemon("a.ipynb", |root, _| {
			std::fs::write(root.join("a.ipynb"), cell("mine")).expect("the notebook");
		});
		let far = window.daemon.far();
		window.open_on_host(far, window.path.clone());
		window
	}

	/// Puts a new notebook, never saved and typed in, in place of `a.ipynb`.
	fn start_new(&mut self) {
		let path = self.path.clone();
		self.save_as(&path);
		self.lands(&path);
		let id = self.id;
		guard::close(&mut self.app, Target::Pane(id));
		self.play("the block closing", |app| app.session.pane(id).is_none().then_some(()));
		self.add_new();
	}

	/// Opens a new notebook, never saved, and types in it: the test is about
	/// that one from now on.
	fn add_new(&mut self) {
		notebook::new_notebook(&mut self.app);
		self.id = self.app.session.focus_id().expect("the new notebook");
		self.is_ready();
		self.type_in_cell();
	}

	/// The same as [`Self::with_notebook`], with `a.json` in a notebook block
	/// and, as text, in a file block, whose id and path it returns.
	fn shown_as_text() -> (Self, u64, PathBuf) {
		let mut window = Self::with_notebook();
		// It opens as text while it holds no notebook, and stays that way.
		let path = window.root.join("a.json");
		std::fs::write(&path, "{}\n").expect("the file");
		let open = Open::new(FileRef::local(&path), Where::Beside);
		let block = file::open(&mut window.app, open).expect("a file block");
		window.play("the block", |app| (file::load(app, block) == Some(Load::Ready)).then_some(()));
		let mut other = Other::open(&window.daemon, &path);
		other.type_over(&cell("mine"));
		other.files.save(other.held.doc, None, None);
		other.is_clean();
		window.play("the other window's text", |app| {
			(file::text(app, block).as_deref() == Some(cell("mine").as_str())).then_some(())
		});
		window.open_notebook(FileRef::local(&path));
		(window, block, path)
	}

	/// Makes folder `real` and `link`, a link to it: both.
	fn linked_folder(&self) -> [PathBuf; 2] {
		let [real, link] = ["real", "link"].map(|name| self.root.join(name));
		std::fs::create_dir(&real).expect("the folder");
		std::os::unix::fs::symlink(&real, &link).expect("the link");
		[real, link]
	}

	/// The path file block `block` shows.
	fn shown(&self, block: u64) -> Option<PathBuf> {
		Some(self.app.session.pane(block)?.file()?.file.path.clone())
	}

	/// The notebook's state.
	fn state(&self) -> serde_json::Value {
		state_of(&self.app, self.id)
	}

	/// `b.ipynb`, saved as `saved`, with `typed` over it in another window.
	fn target(&self) -> (PathBuf, Other) {
		let path = self.root.join("b.ipynb");
		std::fs::write(&path, cell("saved")).expect("the target");
		let mut other = Other::open(&self.daemon, &path);
		other.type_over(&cell("typed"));
		(path, other)
	}

	/// Another window types over the notebook's own file.
	fn typed_over(&mut self) -> Other {
		let mut other = Other::open(&self.daemon, &self.path);
		other.type_over(&cell("typed"));
		self.settle();
		other
	}

	/// Chooses Rename notebook… and `path`.
	fn rename(&mut self, path: &Path) {
		self.ask_rename();
		self.answer(DialogResult::Save(Some(path.to_path_buf())));
	}

	/// Chooses Rename notebook….
	fn ask_rename(&mut self) {
		let query = "Rename notebook";
		let found = palette::find(&mut self.app, palette::Scope::Commands, query);
		let rename = found
			.iter()
			.find(|f| f.label.starts_with(query))
			.expect("the command");
		palette::run_found(&mut self.app, rename, query);
	}

	/// Pastes `path`, a file that exists, into the open browser of another
	/// host's files, and replaces it.
	fn replace_on_host(&mut self, path: &Path) {
		let typed = path.to_string_lossy().into_owned();
		Doc::ui(&mut self.app).handle_input(InputEvent::Paste(typed));
		self.play("the folder", |app| picker::settled(app).then_some(()));
		// Typed once more, the name has its Save row highlighted.
		let name = path.file_name().and_then(|name| name.to_str());
		picker::set_query(&mut self.app, name.expect("a name"));
		for _ in ["Save", "Replace"] {
			picker::choose_selected(&mut self.app, false);
		}
		assert!(picker::state(&self.app).is_none(), "it took the file");
	}

	/// Closes the notebook and answers Save.
	fn close_and_save(&mut self) {
		assert_eq!(guard::close(&mut self.app, Target::Pane(self.id)), Closing::Asking);
		self.press(SAVE);
	}

	/// Waits for the overwrite question and answers it.
	fn asked(&mut self, button: usize) {
		self.play("the overwrite question", |app| app.system.dialogs().next());
		self.press(button);
	}

	/// Waits until the notebook is saved at `path`; it asks nothing.
	fn lands(&mut self, path: &Path) {
		let id = self.id;
		self.play("the save", |app| {
			assert_eq!(app.system.dialogs().count(), 0, "it asks nothing");
			let state = state_of(app, id);
			let there = state["path"].as_str() == path.to_str() && state["dirty"] == false;
			// On disk, the hub may have yet to say so.
			(there && notebook::settled(app) && disk(path).contains("new ")).then_some(())
		});
	}

	/// The rename that landed at `path` removes nothing: a file left behind goes
	/// once the hub told both names apart, on a worker.
	fn stays(&mut self, path: &Path) {
		for _ in 0..4 {
			self.settle();
		}
		assert!(path.exists(), "it removed the file it saved");
	}

	/// Types in the notebook once more and saves it, at `path`.
	fn saves_again(&mut self, path: &Path) {
		self.app.session.focus(self.id);
		self.type_in_cell();
		let edits = disk(path).matches("new ").count() + 1;
		assert!(Script::Save.run(&mut self.app).is_ok());
		self.play("the next save", |app| {
			let saved = disk(path).matches("new ").count() == edits;
			(saved && notebook::settled(app)).then_some(())
		});
	}

	/// Waits for a notice that says `what`.
	fn notice(&mut self, what: &str) {
		self.play(what, |app| {
			let toasts = app.ui.query_all(".toast").expect("a selector");
			let mut texts = toasts.into_iter().map(|t| app.ui.text_content(t));
			texts.any(|t| t.contains(what)).then_some(())
		});
	}

	/// Waits for the notice that a save failed.
	fn save_fails(&mut self) {
		self.notice("save the notebook");
	}

	/// The notebook is the unsaved `a.ipynb` it was, and `path` holds `saved`
	/// on disk and `typed` for a window that opens it.
	fn kept(&mut self, path: &Path, saved: &str) {
		self.settle();
		assert_eq!(self.app.system.dialogs().count(), 0);
		let state = self.state();
		assert_eq!(state["path"].as_str(), self.path.to_str());
		assert_eq!(state["dirty"], true);
		assert!(state["cells"].to_string().contains("new "), "{state}");
		assert_eq!(disk(&self.path), cell("mine"));
		assert_eq!(disk(path), cell(saved));
		assert_eq!(Other::open(&self.daemon, path).held.text, cell("typed"));
	}
}

fn disk(path: &Path) -> String {
	std::fs::read_to_string(path).unwrap_or_default()
}

/// `path` holds the notebook's cells on disk.
fn assert_saved(path: &Path) {
	let text = disk(path);
	assert!(text.contains("new "), "{text}");
}

#[test]
fn save_as_over_unsaved_text_canceled_changes_nothing() {
	let mut window = Window::with_notebook();
	let (path, _other) = window.target();
	window.save_as(&path);
	window.asked(CANCEL);
	window.kept(&path, "saved");
}

#[test]
fn save_as_over_unsaved_text_overwrites_it() {
	let mut window = Window::with_notebook();
	let (path, mut other) = window.target();
	window.save_as(&path);
	window.asked(OVERWRITE);
	window.lands(&path);
	other.is_clean();
	assert_eq!(disk(&window.path), cell("mine"));
}

#[test]
fn rename_over_unsaved_text_canceled_changes_nothing() {
	let mut window = Window::with_notebook();
	let (path, _other) = window.target();
	window.rename(&path);
	window.asked(CANCEL);
	window.kept(&path, "saved");
}

#[test]
fn rename_over_unsaved_text_overwrites_it() {
	let mut window = Window::with_notebook();
	let (path, mut other) = window.target();
	window.rename(&path);
	window.asked(OVERWRITE);
	window.lands(&path);
	other.is_clean();
	until("the old file to go", || (!window.path.exists()).then_some(()));
}

/// The window is gone once it closes: it takes no answer from the hub then.
#[test]
fn closing_the_window_behind_a_rename_removes_the_old_file() {
	let mut window = Window::far_away();
	let (path, _other) = window.target();
	window.ask_rename();
	window.replace_on_host(&path);
	window.play("the overwrite question", |app| app.system.dialogs().next());
	assert_eq!(guard::close(&mut window.app, Target::Window), Closing::Asking);
	window.press(OVERWRITE);
	window.play("the window closing", |app| app.close_window.then_some(()));
	assert_saved(&path);
	until("the old file to go", || (!window.path.exists()).then_some(()));
}

#[test]
fn quitting_behind_a_rename_removes_the_old_file() {
	let mut window = Window::far_away();
	let path = window.root.join("b.ipynb");
	std::fs::write(&path, cell("saved")).expect("the target");
	window.ask_rename();
	window.replace_on_host(&path);
	Command::Quit.run(&mut window.app);
	assert!(!window.app.quit, "it waits for the rename");
	window.play("the quit", |app| app.quit.then_some(()));
	assert_saved(&path);
	until("the old file to go", || (!window.path.exists()).then_some(()));
}

#[test]
fn save_on_close_over_unsaved_text_canceled_keeps_the_notebook_open() {
	let mut window = Window::with_notebook();
	let _other = window.typed_over();
	window.close_and_save();
	window.asked(CANCEL);
	let path = window.path.clone();
	window.kept(&path, "mine");
	assert!(window.app.session.pane(window.id).is_some());
}

#[test]
fn save_on_close_over_unsaved_text_overwrites_it_and_closes() {
	let mut window = Window::with_notebook();
	let mut other = window.typed_over();
	window.close_and_save();
	window.asked(OVERWRITE);
	let id = window.id;
	window.play("the block closing", |app| app.session.pane(id).is_none().then_some(()));
	assert_saved(&window.path);
	other.is_clean();
}

#[test]
fn a_new_notebook_saved_over_unsaved_text_asks_too() {
	let mut window = Window::with_notebook();
	let (path, mut other) = window.target();
	window.start_new();
	let name = window.state()["path"].clone();
	window.save_as(&path);
	window.asked(CANCEL);
	window.settle();
	assert_eq!(window.state()["path"], name);
	assert_eq!(window.state()["dirty"], true);
	assert_eq!(disk(&path), cell("saved"));
	assert_eq!(Other::open(&window.daemon, &path).held.text, cell("typed"));

	// The other file block has focus.
	window.app.session.focus(window.id);
	window.save_as(&path);
	window.asked(OVERWRITE);
	window.lands(&path);
	other.is_clean();
}

/// A new notebook takes the place of what another window typed in `path`, and
/// goes on saving there.
fn overwrites_from_a_new_notebook(window: &mut Window, path: &Path) {
	let mut other = Other::open(&window.daemon, path);
	other.type_over(&cell("typed"));
	window.start_new();
	window.save_as(path);
	window.asked(OVERWRITE);
	window.lands(path);
	other.is_clean();
	window.saves_again(path);
}

/// Only the file itself can be written, not its folder.
#[test]
fn a_new_notebook_overwrites_a_file_in_a_folder_that_takes_no_new_ones() {
	let mut window = Window::with_notebook();
	let folder = window.root.join("shared");
	let path = folder.join("b.ipynb");
	std::fs::create_dir(&folder).expect("the folder");
	std::fs::write(&path, cell("saved")).expect("the target");
	let allow = |mode| {
		std::fs::set_permissions(&folder, Permissions::from_mode(mode)).expect("the folder's mode");
	};
	allow(0o555);
	overwrites_from_a_new_notebook(&mut window, &path);
	allow(0o755);
}

/// No longer name fits in the folder.
#[test]
fn a_new_notebook_overwrites_a_file_with_the_longest_name() {
	let mut window = Window::with_notebook();
	let path = window.root.join(format!("{}.ipynb", "b".repeat(249)));
	std::fs::write(&path, cell("saved")).expect("the target");
	overwrites_from_a_new_notebook(&mut window, &path);
}

/// The other window's file was deleted and saved anew here; what it typed is
/// in another file by now.
#[test]
fn overwrite_drops_text_saved_as_another_file_since_its_own_was_replaced() {
	let mut window = Window::with_notebook();
	let (path, mut other) = window.target();
	std::fs::remove_file(&path).expect("the target");
	window.save_as(&path);
	window.asked(OVERWRITE);
	window.lands(&path);

	let to = window.root.join("c.ipynb");
	other.files.save(other.held.doc, Some(to.clone()), None);
	other.is_clean();
	assert_eq!(disk(&to), cell("typed"));
	let typed = ChangeSet::insert(cell("typed").len(), 0, " ");
	edit(&mut other.files, other.held.doc, &typed);

	window.app.session.focus(window.id);
	window.type_in_cell();
	window.save_as(&to);
	window.asked(OVERWRITE);
	window.lands(&to);
	other.is_clean();
}

/// Another window shows each target, without unsaved changes.
#[test]
fn targets_without_unsaved_text_ask_nothing() {
	let mut window = Window::with_notebook();
	let [first, second] = ["b.ipynb", "c.ipynb"].map(|name| window.root.join(name));
	for path in [&first, &second] {
		std::fs::write(path, cell("saved")).expect("the target");
	}
	let _others = [&first, &second].map(|path| Other::open(&window.daemon, path));
	window.save_as(&first);
	window.lands(&first);
	window.type_in_cell();
	window.rename(&second);
	window.lands(&second);
	window.type_in_cell();
	window.close_and_save();
	let id = window.id;
	window.play("the block closing", |app| {
		assert_eq!(app.system.dialogs().count(), 0, "it asks nothing");
		app.session.pane(id).is_none().then_some(())
	});
	assert_saved(&second);
}

#[test]
fn a_target_not_on_disk_asks_nothing() {
	let mut window = Window::with_notebook();
	let path = window.root.join("new.ipynb");
	window.save_as(&path);
	window.lands(&path);
	assert_eq!(disk(&window.path), cell("mine"));
}

#[test]
fn reload_instead_of_save_as_shows_the_target() {
	let mut window = Window::with_notebook();
	let (path, _other) = window.target();
	window.save_as(&path);
	window.asked(RELOAD);
	window.play("the target's cells", |app| {
		let state = &notebook::state(app)[0];
		(state["phase"] == "ready" && state["cells"].to_string().contains("saved")).then_some(())
	});
	assert_eq!(window.state()["path"].as_str(), path.to_str());
	assert_eq!(window.state()["dirty"], false);
	assert_eq!(disk(&path), cell("saved"));
	assert_eq!(disk(&window.path), cell("mine"));
}

/// The target's unsaved text is from before the daemon restarted: no window
/// shows it.
#[test]
fn save_as_over_restored_text_asks() {
	let (mut window, path) = Window::restored();
	window.save_as(&path);
	window.asked(CANCEL);
	window.kept(&path, "saved");
}

#[test]
fn save_as_over_restored_text_overwrites_it() {
	let (mut window, path) = Window::restored();
	window.save_as(&path);
	window.asked(OVERWRITE);
	window.lands(&path);
	window.settle();
	assert_eq!(Other::open(&window.daemon, &path).held.text, disk(&path));
}

/// Nothing else has the file open, before or after.
#[test]
fn restored_text_stays_when_the_notebook_closes_after_cancel() {
	let (mut window, path) = Window::restored();
	window.save_as(&path);
	window.asked(CANCEL);
	assert_eq!(guard::close(&mut window.app, Target::Pane(window.id)), Closing::Asking);
	window.press(DONT_SAVE);
	let id = window.id;
	window.play("the block closing", |app| app.session.pane(id).is_none().then_some(()));
	window.settle();
	assert_eq!(disk(&path), cell("saved"));
	assert_eq!(Other::open(&window.daemon, &path).held.text, cell("typed"));
}

/// The window that typed the text is gone without closing the file, as after a
/// crash.
#[test]
fn text_of_a_lost_window_stays_when_the_notebook_closes_after_cancel() {
	let mut window = Window::with_notebook();
	let (path, other) = window.target();
	drop(other);
	window.save_as(&path);
	window.asked(CANCEL);
	assert_eq!(guard::close(&mut window.app, Target::Pane(window.id)), Closing::Asking);
	window.press(DONT_SAVE);
	let id = window.id;
	window.play("the block closing", |app| app.session.pane(id).is_none().then_some(()));
	window.settle();
	assert_eq!(disk(&path), cell("saved"));
	assert_eq!(Other::open(&window.daemon, &path).held.text, cell("typed"));
}

/// A plugin closes a pane without the questions a user gets.
#[test]
fn restored_text_stays_when_the_pane_goes_during_the_question() {
	let (mut window, path) = Window::restored();
	window.save_as(&path);
	window.play("the overwrite question", |app| app.system.dialogs().next());
	window.app.session.close_pane(window.id);
	window.settle();
	window.press(OVERWRITE);
	window.settle();
	assert_eq!(disk(&path), cell("saved"));
	assert_eq!(Other::open(&window.daemon, &path).held.text, cell("typed"));
}

/// The target's unsaved text is all there is of it: it was never saved.
#[test]
fn reload_in_a_new_notebook_shows_a_target_not_on_disk() {
	let (mut window, path) = Window::restored_over(None);
	window.start_new();
	window.save_as(&path);
	window.asked(RELOAD);
	window.play("the target's cells", |app| {
		let cells = notebook::state(app)[0]["cells"].to_string();
		cells.contains("typed").then_some(())
	});
	assert_eq!(window.state()["path"].as_str(), path.to_str());
	assert!(!path.exists());
	// Closing would lose that text.
	assert_eq!(guard::close(&mut window.app, Target::Pane(window.id)), Closing::Asking);
}

/// What the target holds on disk is no notebook, so there is nothing to show.
#[test]
fn restored_text_stays_when_a_new_notebook_cannot_reload_the_target() {
	let (mut window, path) = Window::restored_over(Some("no notebook\n"));
	window.start_new();
	window.save_as(&path);
	window.asked(RELOAD);
	window.notice("Couldn't open b.ipynb");
	assert!(window.state()["cells"].to_string().contains("new "));

	window.save_as(&path);
	window.asked(CANCEL);
	window.settle();
	assert_eq!(disk(&path), "no notebook\n");
	assert_eq!(Other::open(&window.daemon, &path).held.text, cell("typed"));
}

/// The notebook was first saved through a link to its folder.
#[test]
fn rename_to_its_own_name_through_a_linked_folder_keeps_the_file() {
	let mut window = Window::with_notebook();
	let [real, link] = window
		.linked_folder()
		.map(|folder| folder.join("new.ipynb"));
	window.save_as(&link);
	window.lands(&link);
	for name in [link, real] {
		// The other file block has focus.
		window.app.session.focus(window.id);
		window.type_in_cell();
		let edits = disk(&name).matches("new ").count() + 1;
		window.rename(&name);
		window.play("the save", |app| {
			let saved = disk(&name).matches("new ").count() == edits;
			(saved && notebook::settled(app)).then_some(())
		});
		window.stays(&name);
	}
}

/// Only the host knows that both names are one file.
#[test]
fn rename_on_a_host_to_its_own_name_through_a_linked_folder_saves_the_file() {
	let mut window = Window::on_daemon("real/a.ipynb", |_, _| {});
	let [real, link] = window.linked_folder().map(|folder| folder.join("a.ipynb"));
	std::fs::write(&real, cell("mine")).expect("the notebook");
	// The daemon once more, as another machine's.
	let host = Client::connect_to(&window.daemon.socket).expect("the host");
	window.open_on_host(host, link);
	window.ask_rename();
	window.replace_on_host(&real);
	window.lands(&real);
	window.stays(&real);
	window.saves_again(&real);
}

/// The other notebook was first saved through a link to the folder, when its
/// file was not there to tell its real name.
#[test]
fn save_as_over_a_notebook_open_by_a_linked_name_leaves_that_one_working() {
	let mut window = Window::with_notebook();
	let [real, link] = window
		.linked_folder()
		.map(|folder| folder.join("new.ipynb"));
	window.add_new();
	let first = window.id;
	window.save_as(&link);
	window.lands(&link);

	// The same cells, so that the first has no change on disk to ask about.
	let copy = window.root.join("copy.ipynb");
	std::fs::copy(&real, &copy).expect("a copy");
	window.open_notebook(FileRef::local(&copy));
	window.save_as(&link);
	window.lands(&real);

	window.id = first;
	window.saves_again(&real);
}

#[test]
fn a_failed_save_as_puts_a_file_block_back_on_the_file() {
	let (mut window, block, path) = Window::shown_as_text();
	window.app.session.focus(window.id);
	window.save_as(&window.root.join("missing/b.ipynb"));
	window.save_fails();
	window.settle();
	assert_eq!(window.shown(block), Some(path));
}

/// The file was renamed under the notebook, which goes by its old name; a file
/// block showing it followed.
#[test]
fn a_failed_save_as_leaves_a_renamed_file_where_it_is() {
	let (mut window, block, from) = Window::shown_as_text();
	let to = window.root.join("c.json");
	std::fs::rename(&from, &to).expect("the rename");
	file::moved(&mut window.app, &FileRef::local(&from), &FileRef::local(&to));
	window.settle();
	assert_eq!(window.shown(block).as_ref(), Some(&to));

	window.app.session.focus(window.id);
	window.save_as(&window.root.join("missing/b.ipynb"));
	window.save_fails();
	window.settle();
	assert_eq!(window.shown(block), Some(to));
}

/// A save asked for meanwhile does not get mixed up with the one that waits.
#[test]
fn a_save_while_the_question_is_open_does_nothing() {
	let mut window = Window::with_notebook();
	let (path, _other) = window.target();
	window.save_as(&path);
	window.play("the overwrite question", |app| app.system.dialogs().next());
	assert!(Script::Save.run(&mut window.app).is_ok());
	window.settle();
	assert_eq!(disk(&window.path), cell("mine"));
	window.press(OVERWRITE);
	window.lands(&path);
	assert_eq!(disk(&window.path), cell("mine"));
}

#[test]
fn save_as_asks_when_it_goes_where_one_failed() {
	let mut window = Window::with_notebook();
	let path = window.root.join("later/b.ipynb");
	window.save_as(&path);
	window.save_fails();
	std::fs::create_dir(window.root.join("later")).expect("the folder");
	std::fs::write(&path, cell("saved")).expect("the target");
	let mut other = Other::open(&window.daemon, &path);
	other.type_over(&cell("typed"));
	window.save_as(&path);
	window.asked(OVERWRITE);
	window.lands(&path);
	other.is_clean();
	assert_eq!(disk(&window.path), cell("mine"));
}

/// Another window renames the picked file while the question is open: what it
/// typed goes along, and the notebook is saved at the picked name.
fn keeps_text_renamed_during_the_question(window: &mut Window) {
	let (path, mut other) = window.target();
	window.app.session.focus(window.id);
	window.save_as(&path);
	window.play("the overwrite question", |app| app.system.dialogs().next());
	let to = window.root.join("c.ipynb");
	std::fs::rename(&path, &to).expect("the rename");
	other
		.files
		.moved(&FileRef::local(&path), &FileRef::local(&to));
	until("the other window's file to follow", || {
		other
			.files
			.poll()
			.any(|e| matches!(&e, FileEvent::Moved { to: at, .. } if Path::new(at) == to))
			.then_some(())
	});
	window.settle();
	window.press(OVERWRITE);
	window.lands(&path);
	window.settle();
	assert_eq!(disk(&to), cell("saved"));
	assert_eq!(Other::open(&window.daemon, &to).held.text, cell("typed"));
	assert_eq!(Other::open(&window.daemon, &path).held.text, disk(&path));
}

#[test]
fn overwrite_keeps_text_renamed_during_the_question() {
	keeps_text_renamed_during_the_question(&mut Window::with_notebook());
}

#[test]
fn overwrite_by_a_new_notebook_keeps_text_renamed_during_the_question() {
	let mut window = Window::with_notebook();
	window.start_new();
	keeps_text_renamed_during_the_question(&mut window);
}

impl Window {
	/// One with `a.ipynb` of another machine renamed to `b.ipynb`, whose old
	/// file is about to be removed there.
	fn removing() -> (Self, PathBuf, Removal) {
		let mut window = Self::on_daemon("a.ipynb", |root, _| {
			std::fs::write(root.join("a.ipynb"), cell("mine")).expect("the notebook");
		});
		let (host, removal) = window.daemon.holding();
		window.open_on_host(host, window.path.clone());
		let path = window.root.join("b.ipynb");
		std::fs::write(&path, cell("saved")).expect("the target");
		window.ask_rename();
		window.replace_on_host(&path);
		window.play("the removal", |_| removal.asked.try_recv().ok());
		(window, path, removal)
	}

	/// Renames the notebook back to `a.ipynb`, which still has to wait.
	fn rename_back(&mut self) {
		self.app.session.focus(self.id);
		self.type_in_cell();
		let path = self.path.clone();
		self.ask_rename();
		self.replace_on_host(&path);
		for _ in 0..3 {
			self.settle();
		}
		assert_eq!(disk(&path), cell("mine"), "it waits for the removal");
	}

	/// Saves the notebook as `c.ipynb`, which waits for the removal, and lets
	/// that go on: its answer is all the window hears, and the save lands.
	fn saves_once_removed(&mut self, removal: &Removal) {
		let path = self.root.join("c.ipynb");
		std::fs::write(&path, cell("saved")).expect("the target");
		self.app.session.focus(self.id);
		self.type_in_cell();
		assert!(notebook::menu_action(&mut self.app, "notebook.save_as"));
		self.replace_on_host(&path);
		for _ in 0..3 {
			self.settle();
		}
		assert_eq!(disk(&path), cell("saved"), "it waits for the removal");
		removal.go.send(()).expect("the removal");
		self.hear("the save", |_| disk(&path).contains("new ").then_some(()));
		self.lands(&path);
	}
}

#[test]
fn a_save_as_goes_on_as_soon_as_the_old_file_is_gone() {
	let (mut window, _, removal) = Window::removing();
	window.saves_once_removed(&removal);
	assert!(!window.path.exists());
}

#[test]
fn a_save_as_goes_on_as_soon_as_the_removal_fails() {
	let (mut window, _, removal) = Window::removing();
	std::fs::remove_file(&window.path).expect("the old file");
	window.saves_once_removed(&removal);
}

#[test]
fn a_rename_back_waits_until_the_old_file_is_gone() {
	let (mut window, _, removal) = Window::removing();
	window.rename_back();
	removal.go.send(()).expect("the removal");
	let path = window.path.clone();
	window.lands(&path);
	assert_saved(&path);
}

/// The old file went by another hand meanwhile.
#[test]
fn a_rename_back_goes_on_when_the_removal_fails() {
	let (mut window, _, removal) = Window::removing();
	window.rename_back();
	let path = window.path.clone();
	std::fs::remove_file(&path).expect("the old file");
	removal.go.send(()).expect("the removal");
	window.lands(&path);
	assert_saved(&path);
}

#[test]
fn a_lost_link_ends_the_wait_for_the_removal() {
	let (mut window, path, removal) = Window::removing();
	let id = window.id;
	assert_eq!(guard::close(&mut window.app, Target::Pane(id)), Closing::Asking);
	window.settle();
	assert!(window.app.session.pane(id).is_some(), "it waits for the removal");
	drop(removal.go);
	window.play("the block closing", |app| app.session.pane(id).is_none().then_some(()));
	assert_saved(&path);
	assert_eq!(disk(&window.path), cell("mine"));
}

/// Auto-save saves the same way.
#[test]
fn a_save_while_the_question_about_its_own_file_is_open_asks_nothing() {
	let mut window = Window::with_notebook();
	let mut other = window.typed_over();
	window.app.session.focus(window.id);
	let path = window.path.clone();
	window.save_as(&path);
	window.play("the overwrite question", |app| app.system.dialogs().next());
	assert!(Script::Save.run(&mut window.app).is_ok());
	window.settle();
	assert_eq!(window.app.system.dialogs().count(), 1);
	assert_eq!(disk(&path), cell("mine"));
	window.press(OVERWRITE);
	window.lands(&path);
	other.is_clean();
}

#[test]
fn canceling_one_of_two_overwrites_saves_neither_and_closes_nothing() {
	let mut window = Window::with_notebook();
	let _first = window.typed_over();
	let first = window.id;
	let path = window.root.join("b.ipynb");
	std::fs::write(&path, cell("mine")).expect("the second notebook");
	window.open_notebook(FileRef::local(&path));
	window.type_in_cell();
	let mut second = Other::open(&window.daemon, &path);
	second.type_over(&cell("typed"));
	window.settle();
	assert_eq!(guard::close(&mut window.app, Target::Window), Closing::Asking);
	window.press(SAVE);
	window.asked(OVERWRITE);
	window.asked(CANCEL);
	window.settle();
	assert_eq!(window.app.system.dialogs().count(), 0);
	assert!(!window.app.close_window);
	for (id, path) in [(first, &window.path), (window.id, &path)] {
		assert_eq!(disk(path), cell("mine"));
		assert!(window.app.session.pane(id).is_some());
		assert_eq!(state_of(&window.app, id)["dirty"], true);
		assert_eq!(Other::open(&window.daemon, path).held.text, cell("typed"));
	}
}
