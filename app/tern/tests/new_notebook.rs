//! Reload in a new notebook, before and after its first save, in a headless
//! window with its own file hub.

use stencil_harness::{Session, Viewport};
use stencil_platform::DialogResult;
use stencil_window::{
	Json,
	system::{DialogId, answer_dialog},
};
use tern::view::{Tern, commands::Command};

const RELOAD: &str = "Reload notebook from disk";

/// A window with a new notebook holding `mine = 1`, and a folder to save
/// into.
struct NewNotebook {
	session: Session<Tern>,
	dir:     tempfile::TempDir,
}

impl NewNotebook {
	fn open(name: &str) -> Self {
		let dir = tempfile::tempdir().expect("a folder");
		let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
		let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
		let viewport = Viewport { width: 1280.0, height: 800.0, scale: 1.0 };
		session
			.open(name, dir.path().join("shots"), viewport, false, "")
			.expect("tern boots");
		let mut new = Self { session, dir };
		new.run("ready");
		Command::NewNotebook.run(new.session.app());
		new.run("notebook wait");
		new.run("notebook type mine = 1");
		new
	}

	fn run(&mut self, line: &str) -> Option<Json> {
		let (result, _) = self.session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"))
	}

	/// The source of each cell.
	fn cells(&mut self) -> Vec<String> {
		let state = self.run("state").expect("a state");
		let cells = state["notebook_blocks"][0]["cells"].as_array();
		cells
			.expect("cells")
			.iter()
			.map(|cell| cell["source"].as_str().expect("a source").to_owned())
			.collect()
	}

	fn dialogs(&mut self) -> Vec<DialogId> {
		self.session.app().system.dialogs().collect()
	}

	/// Answers the only open system dialog.
	#[track_caller]
	fn answer(&mut self, result: DialogResult) {
		let [id] = self.dialogs()[..] else {
			panic!("one open dialog");
		};
		answer_dialog(self.session.app(), id, result);
	}

	/// Whether the ⋯ menu's Reload can be chosen.
	fn menu_reloads(&mut self) -> bool {
		self.run("click \"button[aria-label='Notebook menu']\"");
		let ui = &self.session.app().ui;
		let rows = ui.query_all(".mi").expect("a selector");
		let row = rows
			.into_iter()
			.find(|&row| ui.text_content(row).contains(RELOAD))
			.expect("a Reload row");
		let enabled = !ui.has_class(row, "dis");
		self.run("key Escape");
		enabled
	}

	/// Whether the palette lists Reload.
	fn palette_reloads(&mut self) -> bool {
		self.run(&format!("palette {RELOAD}"));
		let ui = &self.session.app().ui;
		let rows = ui.query_all("[role=option]").expect("a selector");
		let listed = rows
			.into_iter()
			.any(|row| ui.text_content(row).contains(RELOAD));
		self.run("key Escape");
		listed
	}
}

#[test]
fn a_notebook_never_saved_has_no_reload() {
	let mut new = NewNotebook::open("new-notebook-reload");
	assert!(!new.menu_reloads());
	assert!(!new.palette_reloads());
	// As a key bound to it would.
	new.run("plugins run notebook.reload");
	assert_eq!(new.dialogs().len(), 0);
	assert_eq!(new.cells(), ["mine = 1"]);
}

#[test]
fn a_new_notebook_reloads_once_saved() {
	let mut new = NewNotebook::open("new-notebook-saved-reload");
	let path = new.dir.path().join("a.ipynb");
	new.run("notebook save");
	new.answer(DialogResult::Save(Some(path)));
	new.run("notebook wait");
	assert!(new.menu_reloads());
	assert!(new.palette_reloads());

	new.run("notebook edit");
	new.run("notebook type more");
	assert_ne!(new.cells(), ["mine = 1"]);
	new.run("plugins run notebook.reload");
	new.answer(DialogResult::Message { button: 0, checked: false });
	new.run("notebook wait");
	assert_eq!(new.cells(), ["mine = 1"]);
}
