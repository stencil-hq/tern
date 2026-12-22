//! Terminal recordings in the window's file views (`Mode::Replay`).
//!
//! The editor's player writes a recording to a terminal and leaves drawing it
//! to its host ([`EditorPolicy::replay`](stencil_editor::EditorPolicy::replay)):
//! [`mount`] gives it the pane every replayed terminal is drawn in
//! ([`tern_surface::replay::Pane`]), its cells and its TSP surfaces alike,
//! which reads as the window's live panes do ([`provide`]).
//!
//! The recorded program is long gone, so nothing its viewer does reaches it:
//! text is selected and copied, and a web link opens as one in any other file
//! would, or as the setting for programs' links says where its text need not
//! say where it leads ([`act`]). The paths on its screen are those of the
//! machine it ran on, so they open nothing.

use std::rc::Rc;

use stencil_cast::Step;
use stencil_code::{MenuContext, OpenTarget};
use stencil_editor::{EditorAction, MountReplay, ReplayScreen};
use stencil_term::Theme;
use stencil_termview::{Grid, GridHandle, TermAction, TouchSelect};
use stencil_ui::{Document, EditCommand, Modifiers, NodeId};
use tern_surface::replay::{Look, Pane};

use super::{Tern, ask, commands, defer, defer_tracked, file::is_web, stage::Faces};

/// How the window's panes read, for the recordings mounted in it.
#[derive(Clone, Default, PartialEq)]
struct Reads {
	/// What their settings say.
	look:   Look,
	/// Their terminals' fonts.
	faces:  Option<Rc<Faces>>,
	/// Their terminals' colors.
	theme:  Theme,
	/// The language of the surfaces' own words ([`stencil_i18n::revision`]).
	locale: u64,
}

impl Reads {
	/// Has the grid in `root` drawn in its fonts: a recording may stand
	/// outside the stage, which sets them on itself.
	fn dress(&self, doc: &mut Document, root: NodeId) {
		if let Some(faces) = &self.faces {
			faces.dress(doc, root);
		}
	}
}

/// Publishes how the window's panes read on its root, where the recordings
/// shown take it from as they tick.
pub(super) fn provide(app: &mut Tern) {
	let reads = Reads {
		look:   super::surface::replayed(app),
		faces:  app.stage.face(),
		theme:  *app.session.colors(),
		locale: stencil_i18n::revision(),
	};
	let root = app.ui.root();
	app.ui.provide(root, reads);
}

/// Mounts the pane a file view's recording is drawn in.
pub(super) fn mount() -> MountReplay {
	Rc::new(|doc, parent, term| {
		let reads = doc.context::<Reads>(parent).cloned().unwrap_or_default();
		let pane = Pane::mount(doc, parent, term, reads.look);
		reads.dress(doc, pane.root());
		let grid = pane.grid();
		// The keys are the player's.
		grid.with_grid(doc, |grid, doc| grid.set_keyless(doc, true));
		doc.on_action::<TermAction>(grid.root(), move |doc, action| {
			act(doc, grid, action);
			true
		});
		Box::new(Screen { pane, reads })
	})
}

/// The pane a recording is drawn in.
struct Screen {
	/// The pane.
	pane:  Pane,
	/// How it reads.
	reads: Reads,
}

impl Screen {
	/// Reads as the window's panes do now; whether that is another way.
	fn follow(&mut self, doc: &mut Document) -> bool {
		let root = self.pane.root();
		let now = doc.context::<Reads>(root);
		let Some(reads) = now.filter(|now| **now != self.reads).cloned() else {
			return false;
		};
		self.pane.set_look(doc, reads.look);
		reads.dress(doc, root);
		if self.reads.locale != reads.locale {
			self.pane.locale_changed(doc);
		}
		self.reads = reads;
		true
	}
}

impl ReplayScreen for Screen {
	fn theme(&self, doc: &Document) -> Theme {
		let now = doc.context::<Reads>(self.pane.root());
		now.unwrap_or(&self.reads).theme
	}

	fn tick(&mut self, doc: &mut Document, step: Step) -> bool {
		if step.replaced {
			self.pane.replaced(doc);
		}
		if self.follow(doc) || step.changed {
			self.pane.sync(doc);
		}
		self.pane.tick(doc)
	}

	fn fit(&mut self, doc: &mut Document) {
		self.pane.fit(doc);
	}

	fn command(&self, doc: &mut Document, command: EditCommand) -> bool {
		match command {
			EditCommand::Copy => self.pane.copy(doc),
			EditCommand::SelectAll => self.pane.select_all(doc),
			_ => false,
		}
	}

	fn unmount(self: Box<Self>, doc: &mut Document) {
		self.pane.unmount(doc);
	}
}

/// Answers what a viewer did on a recording's `grid`. What only a live
/// program or a pane of the stage could take is dropped.
fn act(doc: &mut Document, grid: GridHandle, action: &TermAction) {
	let root = grid.root();
	match action {
		TermAction::Menu(at) => {
			let link = at.link.as_ref().or(at.selection_url.as_ref());
			menu(doc, root, (at.x, at.y), at.selected, link);
		},
		// A finger's selection asks for its menu as it is made and changed.
		TermAction::TouchSelect(
			TouchSelect::Started | TouchSelect::Released | TouchSelect::Tapped,
		) => {
			if let Some(rows) = grid.get(doc).and_then(Grid::selection_anchor) {
				let rows = doc.rect(rows).raw();
				menu(doc, root, (rows.x + rows.w / 2.0, rows.y + rows.h), true, None);
			}
		},
		TermAction::Selected => defer_tracked(doc, move |app| {
			if app.session.settings.copy_on_select {
				grid.with(&mut app.ui, |grid, doc, term| grid.copy(doc, term.as_deref()));
			}
		}),
		TermAction::OpenUrl { url, mods } => open(doc, root, url, *mods),
		TermAction::OpenHyperlink { url, mods } if is_web(url) => {
			let (url, mods) = (url.clone(), *mods);
			defer(doc, move |app| {
				let link = url.clone();
				ask::hyperlink(app, &url, move |app| open(&mut app.ui, root, &link, mods));
			});
		},
		TermAction::Output(text) => {
			let text = text.clone();
			defer(doc, move |app| commands::open_output(app, 0, text));
		},
		_ => {},
	}
}

/// Opens `url`, clicked with `mods` in the recording at `root`, as a link of
/// its file, if it is one to the web.
fn open(doc: &mut Document, root: NodeId, url: &str, mods: Modifiers) {
	if is_web(url) {
		doc.emit(root, EditorAction::Open { target: OpenTarget::Url(url.to_owned()), mods });
	}
}

/// Asks for the menu of the recording at `root` at viewport `(x, y)`, with or
/// without text selected and over `link`, if any.
fn menu(
	doc: &mut Document,
	root: NodeId,
	(x, y): (f32, f32),
	selection: bool,
	link: Option<&String>,
) {
	let target = link.filter(|url| is_web(url)).cloned().map(OpenTarget::Url);
	let at = MenuContext::Text { selection, target, read_only: true, block: false, diagram: false };
	doc.emit(root, EditorAction::Menu { x, y, at });
}
