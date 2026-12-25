//! The combined Python interpreter and language server popup on file blocks.
//!
//! The toolbar chip shows the interpreter (`.venv`) and the language server
//! status together; a click opens this glass card anchored to the chip. It
//! reuses the widget card frame and lists interpreters and installed servers
//! as selectable rows, with the server controls in its foot.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use stencil_editor::file::PythonStatus;
use stencil_i18n::tr;
use stencil_kit::{Popover, PopoverAnchor, PopoverDismiss, PopoverFocus, PopoverHandle};
use stencil_lsp::registry::{ServerPreference, preferred_server};
use stencil_notebook::python::Interpreter;
use stencil_ui::{NodeId, Sheet, placement::Side, sheet, ui};
use tern_icons::Icon;

use super::*;
use crate::{
	python as py,
	view::{
		commands::Command,
		file::lsp::{self, Status},
		prefs::{self, Page},
	},
};

const FRAME: Sheet = sheet!("../../../styles/widget-cards.css");
const POPUP: Sheet = sheet!("../../../styles/language-pop.css");

/// Window-side state for the file blocks' language popup.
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
	language:     Option<String>,
	interpreters: Option<Result<Vec<Interpreter>, String>>,
	servers:      Option<Result<Vec<ServerCandidate>, String>>,
	painted:      Option<Model>,
}

/// One installed built-in server reported by the file's host.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(super) struct ServerCandidate {
	pub name: String,
	#[serde(default)]
	pub path: String,
}

#[derive(Clone, Debug)]
enum LanguageAction {
	Interpreter(PathBuf),
	Automatic,
	ChooseInterpreter,
	Server(String),
	Toggle(bool),
	Restart,
	Preferences,
	CopyError,
}

#[derive(Clone, PartialEq, Eq)]
struct Model {
	python:       Option<PythonStatus>,
	chosen:       Option<PathBuf>,
	interpreters: Option<Result<Vec<Interpreter>, String>>,
	server:       Option<ServerModel>,
	servers:      Option<Result<Vec<ServerCandidate>, String>>,
}

#[derive(Clone, PartialEq, Eq)]
struct ServerModel {
	host:          String,
	local:         bool,
	language:      String,
	server:        Option<String>,
	workspace:     Option<String>,
	error:         Option<String>,
	state:         Status,
	enabled:       bool,
	online:        bool,
	selected:      Option<String>,
	hint:          String,
	restart_label: String,
}

/// Opens the language popup under `anchor` for file block `block`, or closes
/// it when the same chip is clicked again.
pub(super) fn chip_menu(app: &mut Tern, block: u64, anchor: NodeId) {
	if app
		.files
		.language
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
	close_popup(app);
	app.session.focus(block);
	let is_python = app
		.session
		.pane(block)
		.and_then(Pane::file)
		.is_some_and(|block| {
			!block.is_note()
				&& py::is_python_file(&block.file.path)
				&& crate::session::hosts::on_this_machine(block.file.host)
		});
	let server_info = lsp::server_for_block(app, block)
		.map(|server| (server.host, server.online, server.language.to_owned()));
	let title = if is_python {
		tr!("blocks.notebook.python").into_owned()
	} else {
		tr!("widgets.cards_lsp.title").into_owned()
	};
	app.files.language.seq += 1;
	let seq = app.files.language.seq;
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
					.language
					.popup
					.as_ref()
					.is_some_and(|popup| popup.seq == seq)
				{
					close_popup(app);
				}
			});
		});
	let root = handle.root;
	app.ui.add_class(root, "wgc");
	app.ui.add_class(root, "lng-pop");
	app.ui
		.attach_component_sheets(root, "tn-language-pop", &[FRAME, POPUP]);
	app.ui
		.on_action::<LanguageAction>(root, move |doc, action| {
			let action = action.clone();
			crate::view::defer(doc, move |app| {
				if app
					.files
					.language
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
	app.files.language.popup = Some(Popup {
		seq,
		block,
		file: file.clone(),
		anchor,
		handle,
		language: server_info
			.as_ref()
			.map(|(_, _, language)| language.clone()),
		interpreters: None,
		servers: None,
		painted: None,
	});
	let interpreters = if is_python {
		if python::request_interpreters(app, block) {
			None
		} else {
			Some(Err(tr!("blocks.notebook.couldn_t_list_the_interpreters").into_owned()))
		}
	} else {
		Some(Ok(Vec::new()))
	};
	let servers = match server_info {
		Some((host, true, language)) => {
			lsp::request_servers(app, block, host, &language, &file.path);
			None
		},
		_ => Some(Err(String::new())),
	};
	if let Some(popup) = app.files.language.popup.as_mut() {
		popup.interpreters = interpreters;
		popup.servers = servers;
	}
	refresh(app);
	app.render();
}

/// Closes the language popup, if one is open.
pub(super) fn close_popup(app: &mut Tern) {
	let Some(popup) = app.files.language.popup.take() else {
		return;
	};
	if app.ui.contains(popup.anchor) {
		app.ui.remove_attr(popup.anchor, "aria-expanded");
	}
	popup.handle.close(&mut app.ui);
}

/// Applies an interpreter listing that landed for `block`.
pub(super) fn interpreters_landed(
	app: &mut Tern,
	block: u64,
	found: Result<Vec<Interpreter>, String>,
) {
	let Some(popup) = app
		.files
		.language
		.popup
		.as_mut()
		.filter(|popup| popup.block == block)
	else {
		return;
	};
	popup.interpreters = Some(found);
	refresh(app);
}

/// Applies the installed-server listing that landed for `block`.
pub(super) fn servers_landed(
	app: &mut Tern,
	block: u64,
	language: &str,
	found: Result<Vec<ServerCandidate>, String>,
) {
	let Some(popup) = app.files.language.popup.as_mut().filter(|popup| {
		popup.block == block && popup.language.as_deref().is_none_or(|l| l == language)
	}) else {
		return;
	};
	popup.servers = Some(found);
	refresh(app);
}

/// Repaints the open popup when its file, interpreter or server status
/// changed, or closes it when its block or chip went away.
pub(super) fn refresh(app: &mut Tern) {
	let Some(popup) = app.files.language.popup.as_ref() else {
		return;
	};
	let (seq, block, file, anchor, handle) =
		(popup.seq, popup.block, popup.file.clone(), popup.anchor, popup.handle);
	let (interpreters, servers) = (popup.interpreters.clone(), popup.servers.clone());
	let Some(pane) = app.session.pane(block).and_then(Pane::file) else {
		close_popup(app);
		return;
	};
	if pane.file != file || !app.ui.contains(anchor) {
		close_popup(app);
		return;
	}
	let Some(model) = model(app, block, interpreters, servers) else {
		close_popup(app);
		return;
	};
	if app
		.files
		.language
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
		.language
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
	servers: Option<Result<Vec<ServerCandidate>, String>>,
) -> Option<Model> {
	let block_ref = app.session.pane(block)?.file()?;
	let python = python::file_status(&app.session, block_ref);
	let chosen = python
		.as_ref()
		.filter(|python| !python.automatic)
		.map(|python| PathBuf::from(&python.path));
	let server = lsp::server_for_block(app, block).map(|server| {
		let preferred = app
			.session
			.settings
			.lsp
			.preferred
			.get(server.language)
			.cloned();
		let selected = preferred
			.clone()
			.or_else(|| server.server.map(str::to_owned))
			.or_else(|| {
				app.files.client.lsp_config().and_then(|config| {
					match preferred_server(server.language, config)? {
						ServerPreference::Builtin(spec) => Some(spec.name.to_owned()),
						ServerPreference::Custom(_) => Some(format!("custom:{}", server.language)),
						ServerPreference::Disabled => None,
					}
				})
			});
		let host = app.session.host(server.host).map_or_else(
			|| tr!("widgets.cards_lsp.unknown_host").into_owned(),
			|host| host.name.clone(),
		);
		let hint = match server.state {
			Status::Off if server.enabled => tr!("widgets.cards_lsp.overrides_disabled").into_owned(),
			_ if !server.online => tr!("widgets.cards_lsp.reconnect").into_owned(),
			Status::Waiting => tr!("widgets.cards_lsp.wait_for_status").into_owned(),
			_ => String::new(),
		};
		let restart_label = match server.state {
			Status::Stopped => tr!("widgets.cards_lsp.start"),
			Status::Waiting | Status::Error => tr!("widgets.cards_lsp.retry"),
			_ => tr!("widgets.cards_lsp.restart"),
		}
		.into_owned();
		ServerModel {
			host,
			local: crate::session::hosts::on_this_machine(server.host),
			language: server.language.to_owned(),
			server: server.server.map(str::to_owned),
			workspace: server.workspace.map(str::to_owned),
			error: server
				.error
				.filter(|error| !error.trim().is_empty())
				.map(str::to_owned),
			state: server.state,
			enabled: server.enabled,
			online: server.online,
			selected,
			hint,
			restart_label,
		}
	});
	Some(Model { python, chosen, interpreters, server, servers })
}

fn paint(app: &mut Tern, root: NodeId, model: &Model) {
	let is_python = model.python.is_some();
	let title = if is_python {
		tr!("blocks.notebook.python").into_owned()
	} else {
		tr!("widgets.cards_lsp.title").into_owned()
	};
	let sub = model
		.server
		.as_ref()
		.and_then(|server| server.workspace.as_deref())
		.map(|workspace| crate::session::display_path(Path::new(workspace)))
		.or_else(|| model.python.as_ref().map(|python| python.label.clone()))
		.or_else(|| model.server.as_ref().map(|server| server.language.clone()));
	let servers_listed = matches!(&model.servers, Some(Ok(list)) if !list.is_empty());
	let show_host = model.server.as_ref().is_some_and(|server| !server.local);
	let show_language = model.server.is_some() && !is_python;
	let show_server = model.server.is_some() && !servers_listed;
	let has_facts = show_host || show_language || show_server;
	let ui = &mut app.ui;
	ui!(patch ui, root =>
		<div>
			<div class="wgc-head">
				<span class="wgc-ico" aria-hidden="true">
					if is_python {
						<i:mi-python/>
					} else {
						<i:code/>
					}
				</span>
				<span class="wgc-name">
					<span class="wgc-title">{title.clone()}</span>
					if let Some(sub) = sub.clone() {
						<span class="wgc-sub">{sub}</span>
					}
				</span>
			</div>
			if model.python.is_some() {
				<div class="wgc-sec lng-sec">
					<div class="wgc-sh">
						<span>{tr!("blocks.notebook.interpreter")}</span>
					</div>
					<div class="lng-list" role="listbox" aria-label={tr!("blocks.notebook.interpreter")}>
						if let Some(found) = &model.interpreters {
							match found {
								Ok(found) => {
									<button class="lng-pick" class:on={model.chosen.is_none()} role="option"
										aria-selected={if model.chosen.is_none() { "true" } else { "false" }}
										on:click={LanguageAction::Automatic}>
										<span class="lng-pick-main">
											<span class="lng-pick-label">{tr!("blocks.notebook.automatic")}</span>
										</span>
										<i:check class="lng-check"/>
									</button>
									for interp in found.iter(), key = interp.path.clone() {
										<button class="lng-pick" class:on={model.chosen.as_ref() == Some(&interp.path)}
											role="option"
											aria-selected={if model.chosen.as_ref() == Some(&interp.path) { "true" } else { "false" }}
											on:click={LanguageAction::Interpreter(interp.path.clone())}>
											<span class="lng-pick-main">
												<span class="lng-pick-label">{interp.label.clone()}</span>
												<span class="lng-pick-sub">{crate::session::display_path(&interp.path)}</span>
											</span>
											<i:check class="lng-check"/>
										</button>
									}
									if found.is_empty() {
										<div class="lng-empty">{tr!("blocks.notebook.no_interpreters_found")}</div>
									}
								},
								Err(why) => {
									<div class="lng-empty">{why.clone()}</div>
								},
							}
						} else {
							<div class="lng-empty" aria-hidden="true">"…"</div>
						}
						<button class="lng-pick lng-choose" on:click={LanguageAction::ChooseInterpreter}>
							<span class="lng-pick-main">
								<span class="lng-pick-label">{tr!("blocks.notebook.choose")}</span>
							</span>
							<i:folder-open class="lng-action-ico"/>
						</button>
					</div>
				</div>
			}
			if let Some(server) = &model.server {
				<div class="wgc-sec lng-sec">
					<div class="wgc-sh">
						<span>{tr!("widgets.cards_lsp.title")}</span>
					</div>
					<div class="lng-list" role="listbox" aria-label={tr!("widgets.cards_lsp.title")}>
						if let Some(found) = &model.servers {
							match found {
								Ok(found) => {
									for candidate in found.iter(), key = candidate.name.clone() {
										<button class="lng-pick"
											class:on={server.selected.as_deref() == Some(candidate.name.as_str())}
											role="option"
											aria-selected={if server.selected.as_deref() == Some(candidate.name.as_str()) { "true" } else { "false" }}
											on:click={LanguageAction::Server(candidate.name.clone())}>
											<span class="lng-pick-main">
												<span class="lng-pick-label">{candidate.name.clone()}</span>
												if !candidate.path.is_empty() {
													<span class="lng-pick-sub">{candidate.path.clone()}</span>
												}
											</span>
											<i:check class="lng-check"/>
										</button>
									}
								},
								Err(_) => {},
							}
						} else {
							<div class="lng-empty" aria-hidden="true">"…"</div>
						}
					</div>
					if has_facts {
						<div class="wgc-lsp-facts lng-facts">
							if show_host {
								<div class="wgc-row">
									<span class="wgc-k">{tr!("widgets.cards_lsp.host")}</span>
									<span class="wgc-v" title={server.host.clone()}>{server.host.clone()}</span>
								</div>
							}
							if show_language {
								<div class="wgc-row">
									<span class="wgc-k">{tr!("language.label")}</span>
									<span class="wgc-v">{server.language.clone()}</span>
								</div>
							}
							if show_server {
								<div class="wgc-row">
									<span class="wgc-k">{tr!("widgets.cards_lsp.server")}</span>
									<span class="wgc-v" title={server.server.clone().unwrap_or_default()}>
										{server.server.clone().unwrap_or_else(|| tr!("widgets.cards_lsp.not_reported").into_owned())}
									</span>
								</div>
							}
						</div>
					}
					if !server.hint.is_empty() {
						<div class="wgc-empty">{server.hint.clone()}</div>
					}
					if let Some(error) = &server.error {
						<div class="lng-error-sec">
							<div class="wgc-row">
								<span class="wgc-k">{tr!("widgets.cards_lsp.server_error")}</span>
								<button class="wgc-btn" on:click={LanguageAction::CopyError}>
									<i:copy/>{tr!("widgets.cards_lsp.copy_error")}
								</button>
							</div>
							<div class="wgc-lsp-error">{error.clone()}</div>
						</div>
					}
				</div>
				<div class="wgc-foot lng-foot">
					<button class="wgc-act"
						hidden={!server.online || !server.enabled || server.state == Status::Off}
						title={server.restart_label.clone()} aria-label={server.restart_label.clone()}
						on:click={LanguageAction::Restart}><i:refresh/></button>
					<button class="wgc-act" title={tr!("widgets.cards_lsp.settings")}
						aria-label={tr!("widgets.cards_lsp.settings")}
						on:click={LanguageAction::Preferences}><i:gear/></button>
					if server.enabled {
						<button class="wgc-act danger" title={tr!("widgets.cards_lsp.disable_all")}
							aria-label={tr!("widgets.cards_lsp.disable_all")}
							on:click={LanguageAction::Toggle(false)}><i:power/></button>
					} else {
						<button class="wgc-act" title={tr!("widgets.cards_lsp.enable_all")}
							aria-label={tr!("widgets.cards_lsp.enable_all")}
							on:click={LanguageAction::Toggle(true)}><i:power/></button>
					}
				</div>
			}
		</div>
	);
}

fn act(app: &mut Tern, block: u64, action: LanguageAction) {
	match action {
		LanguageAction::Interpreter(path) => {
			python::choose_interpreter(app, block, Some(path));
			refresh(app);
		},
		LanguageAction::Automatic => {
			python::choose_interpreter(app, block, None);
			refresh(app);
		},
		LanguageAction::ChooseInterpreter => {
			close_popup(app);
			python::choose_path(app, block);
		},
		LanguageAction::Server(name) => {
			choose_server(app, block, &name);
			refresh(app);
		},
		LanguageAction::Toggle(enabled) => {
			if app.session.settings.lsp.enabled != enabled {
				Command::ToggleLsp.run(app);
			}
			refresh(app);
		},
		LanguageAction::Restart => {
			let block = lsp::server_for_block(app, block)
				.filter(|server| server.enabled && server.online && server.state != Status::Off)
				.map(|server| server.block);
			if let Some(block) = block {
				lsp::restart(app, Some(block));
			}
			refresh(app);
		},
		LanguageAction::Preferences => {
			close_popup(app);
			prefs::open(app, Some(Page::Files));
		},
		LanguageAction::CopyError => {
			if let Some(error) = lsp::server_for_block(app, block)
				.and_then(|server| server.error)
				.filter(|error| !error.trim().is_empty())
			{
				let error = error.to_owned();
				app.ui.copy(error);
			}
		},
	}
}

/// Persists `name` as the preferred built-in server for the block's language,
/// clearing any language-level custom command that would shadow it, and lets
/// the host restart its servers.
fn choose_server(app: &mut Tern, block: u64, name: &str) {
	let Some(language) = app.files.doc_of_block(block).and_then(lsp::doc_language) else {
		return;
	};
	app.session.settings.lsp.choose_builtin(language, name);
	app.session.save_settings();
	#[cfg(native)]
	if !app.session.ephemeral()
		&& let Err(error) = app.session.settings.save_now()
	{
		tracing::warn!(error = %error, "cannot write the language server choice");
	}
	lsp::sync_config(app);
	app.render();
}
