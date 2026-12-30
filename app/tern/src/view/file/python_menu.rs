//! The Python interpreter selector anchored to the file editor's toolbar.

use std::path::{Path, PathBuf};

use stencil_i18n::tr;
use stencil_kit::{Popover, PopoverAnchor, PopoverDismiss, PopoverFocus, PopoverHandle};
use stencil_notebook::python::Interpreter;
use stencil_ui::{NodeId, Sheet, placement::Side, sheet, ui};
use tern_icons::Icon;

use super::*;

const POPUP: Sheet = sheet!("../../../styles/python-pop.css");

/// Window-side state for the file blocks' Python selector popup.
#[derive(Default)]
pub(in crate::view) struct ViewState {
	popup: Option<Popup>,
	seq:   u64,
}

struct Popup {
	seq:          u64,
	block:        u64,
	file:         FileRef,
	anchor:       NodeId,
	handle:       PopoverHandle,
	interpreters: Option<Result<Vec<Interpreter>, String>>,
	painted:      Option<Model>,
}

#[derive(Clone, Debug)]
enum Action {
	Interpreter(PathBuf),
	Automatic,
	Choose,
}

#[derive(Clone, PartialEq, Eq)]
struct Model {
	chosen:       Option<PathBuf>,
	interpreters: Option<Result<Vec<Interpreter>, String>>,
}

/// Opens the Python interpreter popup under `anchor` for file block `block`,
/// or closes it when the same selector is clicked again.
pub(in crate::view) fn chip_menu(app: &mut Tern, block: u64, anchor: NodeId) {
	if app
		.files
		.py_menu
		.popup
		.as_ref()
		.is_some_and(|popup| popup.block == block && popup.anchor == anchor)
	{
		close_popup(app);
		return;
	}
	let Some(file) = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.map(|block| block.file.clone())
	else {
		return;
	};
	if !python::is_python_block(app, block) {
		return;
	}
	app.session.focus(block);
	close_popup(app);
	app.files.py_menu.seq += 1;
	let seq = app.files.py_menu.seq;
	let title = tr!("blocks.notebook.python").into_owned();
	let handle = Popover::new()
		.anchor(PopoverAnchor::Node(anchor))
		.prefer(Side::Below)
		.dismiss(PopoverDismiss::Light { invoker: Some(anchor) })
		.focus(PopoverFocus::Keep)
		.role("dialog", title)
		.open_window_with(&mut app.ui, move |doc| {
			crate::view::defer(doc, move |app| {
				if app
					.files
					.py_menu
					.popup
					.as_ref()
					.is_some_and(|popup| popup.seq == seq)
				{
					close_popup(app);
				}
			});
		});
	let root = handle.root;
	app.ui.add_class(root, "py-pop");
	app.ui
		.attach_component_sheets(root, "tn-python-pop", &[POPUP]);
	app.ui.on_action::<Action>(root, move |doc, action| {
		let action = action.clone();
		crate::view::defer(doc, move |app| {
			if app
				.files
				.py_menu
				.popup
				.as_ref()
				.is_some_and(|popup| popup.seq == seq)
			{
				act(app, block, action);
			}
		});
		true
	});
	app.ui.set_attr(anchor, "aria-expanded", "true");
	let listed = match python::listed(app, block) {
		Some(Ok(found)) => Some(Ok(found)),
		Some(Err(_)) => {
			python::forget_interpreters(app, block);
			None
		},
		None => None,
	};
	app.files.py_menu.popup =
		Some(Popup { seq, block, file, anchor, handle, interpreters: listed.clone(), painted: None });
	if listed.is_none() {
		python::prepare(app, block);
	}
	refresh(app);
	app.render();
}

/// Closes the Python selector popup, if one is open.
fn close_popup(app: &mut Tern) {
	let Some(popup) = app.files.py_menu.popup.take() else {
		return;
	};
	if app.ui.contains(popup.anchor) {
		app.ui.remove_attr(popup.anchor, "aria-expanded");
	}
	popup.handle.close(&mut app.ui);
}

/// Applies an interpreter listing that landed for the open popup.
pub(in crate::view) fn refresh(app: &mut Tern) {
	let Some(popup) = app.files.py_menu.popup.as_ref() else {
		return;
	};
	let (seq, block, file, anchor, handle, cached) = (
		popup.seq,
		popup.block,
		popup.file.clone(),
		popup.anchor,
		popup.handle,
		popup.interpreters.clone(),
	);
	let Some(pane) = app.session.pane(block).and_then(Pane::file) else {
		close_popup(app);
		return;
	};
	if pane.file != file || !app.ui.contains(anchor) {
		close_popup(app);
		return;
	}
	let fresh = python::listed(app, block);
	let interpreters = fresh.clone().or(cached);
	if fresh.is_some()
		&& let Some(popup) = app
			.files
			.py_menu
			.popup
			.as_mut()
			.filter(|popup| popup.seq == seq)
	{
		popup.interpreters.clone_from(&interpreters);
	}
	let Some(model) = model(app, block, interpreters) else {
		close_popup(app);
		return;
	};
	if app
		.files
		.py_menu
		.popup
		.as_ref()
		.and_then(|popup| popup.painted.as_ref())
		.is_some_and(|painted| painted == &model)
	{
		return;
	}
	paint(app, handle.root, &model);
	if let Some(popup) = app
		.files
		.py_menu
		.popup
		.as_mut()
		.filter(|popup| popup.seq == seq)
	{
		popup.painted = Some(model);
	}
}

fn model(
	app: &Tern,
	block: u64,
	interpreters: Option<Result<Vec<Interpreter>, String>>,
) -> Option<Model> {
	let status = python::file_status(app, block)?;
	let chosen = (!status.automatic).then(|| PathBuf::from(&status.path));
	Some(Model { chosen, interpreters })
}

fn paint(app: &mut Tern, root: NodeId, model: &Model) {
	let ui = &mut app.ui;
	ui!(patch ui, root =>
		<div class="py-card">
			<div class="py-list" role="listbox" aria-label={tr!("blocks.notebook.python")}>
				if let Some(found) = &model.interpreters {
					match found {
						Ok(found) => {
							for interp in found.iter(), key = interp.path.clone() {
								<button class="py-row" class:on={model.chosen.as_ref() == Some(&interp.path)}
									role="option"
									aria-selected={if model.chosen.as_ref() == Some(&interp.path) { "true" } else { "false" }}
									on:click={Action::Interpreter(interp.path.clone())}>
									<span class="py-lead" aria-hidden="true">
										if model.chosen.as_ref() == Some(&interp.path) {
											<i:check class="py-check"/>
										} else {
											<i:code/>
										}
									</span>
									<span class="py-label">{interp.label.clone()}</span>
									<span class="py-detail" title={crate::session::display_path(&interp.path)}>
										{detail(&interp.label, &interp.path).unwrap_or_default()}
									</span>
								</button>
							}
							if found.is_empty() {
								<div class="py-empty">{tr!("blocks.notebook.no_interpreters_found")}</div>
							}
						},
						Err(why) => <div class="py-empty">{why.clone()}</div>,
					}
				} else {
					<div class="py-empty" aria-hidden="true">"…"</div>
				}
			</div>
			<div class="py-sep" role="separator"/>
			<button class="py-row" class:on={model.chosen.is_none()} role="option"
				aria-selected={if model.chosen.is_none() { "true" } else { "false" }}
				on:click={Action::Automatic}>
				<span class="py-lead" aria-hidden="true">
					if model.chosen.is_none() {
						<i:check class="py-check"/>
					} else {
						<i:sparkle/>
					}
				</span>
				<span class="py-label">{tr!("blocks.notebook.use_automatic")}</span>
			</button>
			<button class="py-row" on:click={Action::Choose}>
				<span class="py-lead" aria-hidden="true"><i:folder-open class="py-folder"/></span>
				<span class="py-label">{tr!("blocks.notebook.choose")}</span>
			</button>
		</div>
	);
}

/// A secondary path for an interpreter row, omitted when the label already
/// shows the whole path.
fn detail(label: &str, path: &Path) -> Option<String> {
	let shown = crate::session::display_path(path);
	(shown != label).then_some(shown)
}

fn act(app: &mut Tern, block: u64, action: Action) {
	match action {
		Action::Interpreter(path) => {
			close_popup(app);
			python::choose_interpreter(app, block, Some(path));
		},
		Action::Automatic => {
			close_popup(app);
			python::choose_interpreter(app, block, None);
		},
		Action::Choose => {
			close_popup(app);
			python::choose_path(app, block);
		},
	}
}
