//! The Help sheet: `JupyterLab`'s contextual help. While it shows, it
//! follows the edited code cell's caret: a short pause after the caret
//! moves or the text changes asks the kernel for the object there (`obj?`,
//! [`super::inspect`] routes the reply here) and the sheet shows the latest
//! help found, its ANSI headings kept; where nothing is found the last help
//! stays. With no code cell edited it shows how to use it, unless it holds
//! help asked for by name ([`inspect`]: the Variables sheet's Inspect);
//! with no kernel running, the button that starts one.
//!
//! ```text
//! .nb-pane.nb-help
//!   .nb-pane-head     Help  name
//!   .nb-help-text     .nbo-text (ANSI spans)
//!   .nb-pane-empty    ring · title · line · [Start kernel]
//! ```

use stencil_i18n::tr;
use stencil_kit::{Empty, EmptySkin};
use stencil_notebook::{MimeBundle, kernel::RequestId};
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, ui};
use tern_icons::Icon;

use super::{complete::caret, kernel, output::text};
use crate::{
	session::{Pane as SessionPane, notebook::Sheet},
	view::Tern,
};

/// How long the caret rests before the sheet asks (ms).
const DEBOUNCE_MS: f64 = 250.0;

/// A block's Help sheet.
#[derive(Default)]
pub struct Help {
	/// The mounted [`HelpPane`] root, once shown.
	pane:   Option<NodeId>,
	/// The spot last asked about: the cell, its text and caret (bytes).
	spot:   Option<(u32, String, usize)>,
	/// The request out.
	asked:  Option<RequestId>,
	/// The name asked about by [`inspect`] (waiting for the kernel to
	/// start while `asked` is `None`).
	name:   Option<String>,
	/// The kernel epoch for the in-flight or waiting inspection request.
	epoch:  u64,
	/// Counts caret moves: a pause that comes due after another move was
	/// overtaken.
	moves:  u64,
	/// A pause is running.
	due:    bool,
	/// The spot it is for.
	wanted: Option<(u32, String, usize)>,
	/// The help shown and where it came from.
	found:  Option<Found>,
}

/// Help the kernel found.
struct Found {
	/// Its `text/plain`.
	text:   String,
	/// Asked by name ([`inspect`]); else at a caret.
	named:  Option<String>,
	/// Counts answers (the pane re-renders when it changes).
	serial: u64,
}

/// What the Help pane renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
	Help,
	Hint,
	NoKernel,
}

/// Properties passed to [`HelpPane`].
#[derive(Clone, PartialEq)]
struct HelpProps {
	on:     bool,
	mode:   Mode,
	name:   Option<String>,
	text:   String,
	serial: u64,
}

/// Retained state of a mounted [`HelpPane`].
#[derive(Default)]
struct HelpPaneState {
	text:   Option<NodeId>,
	mode:   Option<Mode>,
	serial: u64,
	props:  Option<HelpProps>,
}

/// Action emitted by [`HelpPane`].
#[derive(Clone, Copy, Debug)]
enum HelpAction {
	StartKernel,
}

/// Contextual help pane.
struct HelpPane;

impl RetainedComponent for HelpPane {
	type Action = HelpAction;
	type Props<'a> = HelpProps;
	type State = HelpPaneState;

	fn mount(doc: &mut Document, parent: NodeId, props: HelpProps) -> (NodeId, HelpPaneState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		let mut state = HelpPaneState::default();
		Self::patch(doc, root, &mut state, props);
		(root, state)
	}

	fn patch(doc: &mut Document, root: NodeId, state: &mut HelpPaneState, props: HelpProps) {
		if !props.on && state.props.is_some() {
			doc.toggle_class(root, "on", false);
			if let Some(prev) = &mut state.props {
				prev.on = false;
			}
			return;
		}
		if state.props.as_ref() == Some(&props) {
			return;
		}
		let shown_mode = if props.on {
			Some(props.mode)
		} else {
			state.mode
		};
		let mode = props.mode;
		let text_ref = &mut state.text;
		let mut empty_node = None;
		let (title, body_text) = match mode {
			Mode::Hint => (
				tr!("blocks.notebook.help_follows_the_cursor"),
				tr!("blocks.notebook.put_the_cursor_on_a_function_or_object_in"),
			),
			_ => (
				tr!("blocks.notebook.no_kernel_running"),
				tr!("blocks.notebook.help_comes_from_the_kernel_start_it_then_put"),
			),
		};
		ui!(patch doc, root =>
			<div class="nb-pane nb-help" class:on={props.on} class:none={mode != Mode::Help}
				role="region" aria-label={tr!("blocks.notebook.contextual_help")}>
				<div class="nb-pane-head">
					<span class="nb-pane-t">{tr!("blocks.notebook.help")}</span>
					<span class="nb-pane-n nb-help-name">{props.name.as_deref().unwrap_or("")}</span>
				</div>
				<div ref={text_ref} class="nb-help-text nbo-text"/>
				<Empty ref={&mut empty_node} icon={Icon::Help}
					title={title} body={body_text}
					skin={EmptySkin {
						root: "nb-pane-empty",
						icon: "nb-pane-ring",
						title: "nb-pane-empty-t",
						body: "nb-pane-empty-s",
						..Default::default()
					}}/>
			</div>
		);
		if let Some(empty) = empty_node
			&& let Some(actions) = doc.component_state::<Empty>(empty).map(|s| s.actions)
		{
			ui!(patch doc, actions =>
				<div>
					<button class="btn sm nb-help-start" class:off={mode != Mode::NoKernel}
						on:click={HelpAction::StartKernel}>
						<i:play/>{tr!("blocks.notebook.start_kernel")}
					</button>
				</div>
			);
		}
		if props.on && mode == Mode::Help && state.serial != props.serial {
			state.serial = props.serial;
			if let Some(text_el) = state.text {
				text::set_spans(doc, text_el, &stencil_notebook::ansi::parse(props.text.trim_end()));
				doc.set_scroll(text_el, 0.0, 0.0);
			}
		}
		state.mode = shown_mode;
		state.props = Some(props);
	}
}

impl Help {
	/// Whether a request is under way: out to the kernel, or by name waiting
	/// for it to start (world commands wait).
	pub const fn asking(&self) -> bool {
		self.asked.is_some() || self.name.is_some()
	}

	/// Whether the pause after a caret move runs (world commands wait it out).
	#[cfg(native)]
	pub const fn pausing(&self) -> bool {
		self.due
	}

	/// Sends a request by name that waited for the kernel to start.
	pub fn send_waiting(&mut self, runner: &mut kernel::Runner) {
		if self.epoch != runner.epoch {
			self.name = None;
			self.asked = None;
			return;
		}
		if self.asked.is_some() {
			return;
		}
		let Some(name) = &self.name else {
			return;
		};
		if runner.dead.is_some() {
			self.name = None;
		} else if let Some(kernel) = runner.kernel_mut() {
			self.asked = Some(kernel.inspect(name, name.chars().count(), 0));
		}
	}

	/// What `state` reports.
	pub fn state(&self, doc: &Document) -> serde_json::Value {
		let shown = match self
			.pane
			.and_then(|root| doc.component_state::<HelpPane>(root))
			.and_then(|s| s.mode)
		{
			Some(Mode::Help) => "help",
			Some(Mode::Hint) => "hint",
			Some(Mode::NoKernel) => "no_kernel",
			None => "none",
		};
		serde_json::json!({
			"asking": self.due || self.asking(),
			"shown": shown,
			"named": self.found.as_ref().and_then(|f| f.named.clone()),
			"text": self.found.as_ref().map(|f| f.text.chars().take(200).collect::<String>()),
		})
	}
}

/// Whether block `id` shows the Help sheet.
fn showing(app: &Tern, id: u64) -> bool {
	app.session
		.pane(id)
		.and_then(SessionPane::notebook)
		.is_some_and(|b| b.sheet == Some(Sheet::Help))
}

/// Brings block `id`'s pane up to date (`shown`: the Help sheet shows);
/// every sync.
pub fn sync(app: &mut Tern, id: u64, shown: bool) {
	if shown {
		follow(app, id);
	}
	let editing = caret(app, id).is_some();
	let Tern { ui, stage, .. } = app;
	let Some(view) = stage.registered_mut::<crate::view::notebook::NotebookView>(id) else {
		return;
	};
	if !shown {
		if let Some(root) = view.help.pane {
			ui.patch_component::<HelpPane>(root, HelpProps {
				on:     false,
				mode:   Mode::Hint,
				name:   None,
				text:   String::new(),
				serial: 0,
			});
		}
		return;
	}
	let running = view.kernel.started();
	let body = view.sheet_body(ui);
	let help = &mut view.help;
	let props = match &help.found {
		Some(found) if editing || found.named.is_some() => HelpProps {
			on:     true,
			mode:   Mode::Help,
			name:   found.named.clone(),
			text:   found.text.clone(),
			serial: found.serial,
		},
		_ if !running => HelpProps {
			on:     true,
			mode:   Mode::NoKernel,
			name:   None,
			text:   String::new(),
			serial: 0,
		},
		_ => HelpProps {
			on:     true,
			mode:   Mode::Hint,
			name:   None,
			text:   String::new(),
			serial: 0,
		},
	};
	if let Some(root) = help.pane {
		ui.patch_component::<HelpPane>(root, props);
	} else {
		let root = ui.mount_component::<HelpPane>(body, props);
		ui.on_action::<HelpAction>(root, move |doc, _| {
			crate::view::defer(doc, move |app| {
				kernel::start(app, id);
				app.render();
			});
			true
		});
		help.pane = Some(root);
	}
}

/// The caret moved or the text changed in block `id`: while the sheet
/// shows, the spot under the caret is asked about after a pause.
pub fn follow(app: &mut Tern, id: u64) {
	if !showing(app, id) {
		return;
	}
	let Some(spot) = caret(app, id) else {
		return;
	};
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	if view.help.spot.as_ref() == Some(&spot)
		|| view.help.due && view.help.wanted.as_ref() == Some(&spot)
	{
		return;
	}
	view.help.wanted = Some(spot);
	view.help.moves += 1;
	view.help.due = true;
	let moves = view.help.moves;
	let owner = view.root;
	app.ui.debounce(owner, DEBOUNCE_MS, move |doc| {
		doc.emit(owner, super::NotebookAction::HelpFollow(moves));
	});
}

/// A pause came due: asks about the spot under the caret if the caret
/// rested there.
pub(super) fn due(app: &mut Tern, id: u64, moves: u64) {
	let spot = caret(app, id);
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	if view.help.moves != moves {
		return;
	}
	view.help.due = false;
	let Some(spot) = spot else {
		return;
	};
	let cursor = spot.1[..spot.2].chars().count();
	let Some(kernel) = view.kernel.kernel_mut() else {
		return;
	};
	view.help.asked = Some(kernel.inspect(&spot.1, cursor, 0));
	view.help.name = None;
	view.help.epoch = view.kernel.epoch;
	view.help.spot = Some(spot);
}

/// Shows help for `name` (the Variables sheet's Inspect): opens the sheet
/// and asks the kernel.
pub fn inspect(app: &mut Tern, id: u64, name: &str) {
	super::set_sheet(app, id, Some(Sheet::Help));
	if app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
		.is_some_and(|v| v.kernel.kernel_mut().is_none())
	{
		kernel::start(app, id);
	}
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return;
	};
	let epoch = view.kernel.epoch;
	let help = &mut view.help;
	help.asked = None;
	help.name = Some(name.to_owned());
	help.epoch = epoch;
	help.spot = None;
	help.due = false;
	help.send_waiting(&mut view.kernel);
}

/// An inspection reply ([`super::inspect::poll`]); whether it was this
/// sheet's. Found help replaces what shows; nothing found keeps it.
pub fn answer(app: &mut Tern, id: u64, request: RequestId, found: bool, data: MimeBundle) -> bool {
	let Some(view) = app
		.stage
		.registered_mut::<crate::view::notebook::NotebookView>(id)
	else {
		return false;
	};
	if view.help.epoch != view.kernel.epoch {
		view.help.asked = None;
		view.help.name = None;
		return false;
	}
	if view.help.asked != Some(request) {
		return false;
	}
	view.help.asked = None;
	let text = data
		.text(stencil_filetype::mime::TEXT_PLAIN)
		.unwrap_or_default();
	let named = view.help.name.take();
	let serial = view.help.found.as_ref().map_or_default(|f| f.serial) + 1;
	if found && !text.trim().is_empty() {
		view.help.found = Some(Found { text, named, serial });
	} else if let Some(name) = named {
		// Asked by name and nothing found: say so instead of a blank pane.
		view.help.found = Some(Found {
			text: tr!(
				"blocks.notebook.no_help_found_for_name",
				name = stencil_i18n::Arg::display(&name)
			),
			named: Some(name),
			serial,
		});
	}
	true
}
