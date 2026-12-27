//! The agent: [`Inspector`] is what an inspected window's driver holds; it
//! applies the front-end's requests to the document and publishes the
//! [`Model`](crate::Model) through the [`Link`].
//!
//! Domains get a [`Cx`] in their `serve` (one request) and `publish` (bring
//! the model up to date) functions: the inspected document's [`Driver`],
//! the shared [`Core`] (selection, highlight, picking, the overlay, log
//! lines for the console) and the front-end's [`View`].

use std::{cell::RefCell, rc::Rc};

use stencil_thread::Wake;
use stencil_ui::{Document, InputEvent, Key, NodeId};
use stencil_window::Driver;

#[cfg(feature = "sources")]
use crate::sources;
use crate::{
	a11y, animations, application, audits, console, device,
	edits::Edits,
	elements, layers,
	link::{Highlight, Link, Request, Shared, View},
	memory,
	overlay::Overlay,
	perf, recorder, rendering, styles,
	target::FrameStats,
	view::Front,
};

/// Elements `$0`…`$4` remember.
const HISTORY: usize = 5;

/// The agent side of an open devtools window, held by the inspected
/// window's driver.
///
/// The driver calls [`Inspector::serve`] after every update of the
/// document and on every wake, [`Inspector::intercept`] before input
/// reaches the document, and [`Inspector::frame`] with each frame's timing;
/// once [`Inspector::closed`], [`Inspector::detach`] and drop it.
pub struct Inspector {
	/// The published model, shared directly only in a headless session.
	link:              Shared,
	#[cfg(any(target_os = "macos", linux_desktop, windows))]
	pub(crate) remote: Option<crate::remote::Session>,
	/// State every domain shares.
	core:              Core,
	/// Each domain's agent state.
	agent:             Agent,
}

impl Inspector {
	/// An agent and the devtools front-end it serves, for a window titled
	/// `title`.
	pub fn open(title: &str) -> (Self, Front) {
		let inspector = Self::new(title);
		let front = Front::new(Rc::clone(&inspector.link));
		(inspector, front)
	}

	fn new(title: &str) -> Self {
		let link = Link {
			model: crate::Model { title: title.to_owned(), ..Default::default() },
			..Default::default()
		};
		Self {
			link: Rc::new(RefCell::new(link)),
			#[cfg(any(target_os = "macos", linux_desktop, windows))]
			remote: None,
			core: Core::default(),
			agent: Agent::default(),
		}
	}

	/// Starts a front-end without constructing its document on the inspected
	/// thread.
	#[cfg(any(target_os = "macos", linux_desktop, windows))]
	pub(crate) fn desktop(title: &str, wake: Wake) -> std::io::Result<Self> {
		let mut inspector = Self::new(title);
		let mut remote = crate::remote::Session::spawn(wake)?;
		remote.publish(&inspector.link.borrow().model);
		inspector.remote = Some(remote);
		Ok(inspector)
	}

	/// Applies remote input before checking for a closed inspector or serving
	/// the target.
	#[cfg(any(target_os = "macos", linux_desktop, windows))]
	pub(crate) fn receive(&self) {
		if let Some(remote) = &self.remote {
			remote.receive(&mut self.link.borrow_mut());
		}
	}

	/// Mirrors only warnings and errors from the process log into the Console.
	pub(crate) const fn quiet_process_log(&mut self) {
		self.agent.console.quiet = true;
	}

	/// Sets how the front-end wakes the inspected driver.
	pub fn set_waker(&mut self, wake: Wake) {
		self.link.borrow_mut().wake_target = wake;
	}

	/// Whether the devtools window closed.
	pub fn closed(&self) -> bool {
		self.link.borrow().closed
	}

	/// Asks the devtools window to close (⌥⌘I again): the front-end sees it
	/// at its next refresh.
	pub fn close(&mut self) {
		let mut link = self.link.borrow_mut();
		link.closed = true;
		link.wake_front();
	}

	/// Applies the queued requests to `target`'s document and republishes
	/// what the shown panels need, waking the devtools window when anything
	/// changed. Returns in how many ms to serve again when a throttled
	/// refresh is pending (the document changed faster than panels
	/// republish).
	pub fn serve(&mut self, target: &mut dyn Driver) -> Option<f64> {
		// The link is not borrowed while the target runs: a request can
		// resize its window, and the platform delivers the devtools window's
		// own events from inside that call (Windows sends them from
		// `SetWindowPos`), which read the link. The model is the agent's
		// until it is published back.
		let (requests, view, mut model) = {
			let mut link = self.link.borrow_mut();
			if link.closed {
				return None;
			}
			let model = std::mem::take(&mut link.model);
			// What the devtools window reads meanwhile keeps its title.
			link.model.title.clone_from(&model.title);
			link.model.version = model.version;
			(std::mem::take(&mut link.requests), link.view, model)
		};
		let generation = target.document().generation();
		let changed = generation != self.core.generation;
		let mut cx = Cx::new(target, &mut self.core, view, changed);
		for request in requests {
			self.agent.serve(&mut cx, &mut model, request);
		}
		self.agent.publish(&mut cx, &mut model);
		let highlight = cx.core.highlight.clone().or_else(|| {
			cx.core
				.picking
				.then_some(cx.core.pick_hover)
				.flatten()
				.map(Highlight::Node)
		});
		let doc = cx.target.document();
		cx.core.overlay.highlight(doc, highlight.as_ref());
		cx.core.generation = doc.generation();
		cx.core.selection_changed = false;
		let (published, again) = (cx.published, cx.again);
		// Requests the devtools window queued meanwhile wait for the next
		// serve.
		let mut link = self.link.borrow_mut();
		link.model = model;
		#[cfg(any(target_os = "macos", linux_desktop, windows))]
		if let Some(remote) = &mut self.remote {
			if published || remote.locale_changed() {
				remote.publish(&link.model);
			}
			return again;
		}
		if published {
			link.wake_front();
		}
		again
	}

	/// Input about to reach `target`'s document: while picking, pointer
	/// moves highlight the element under the pointer, a press selects it and
	/// ends picking, Esc cancels, and none of those reach the document; the
	/// recorder sees the rest, and while touch is emulated the mouse's goes
	/// to the document as fingers ([`device`]). Returns whether the input
	/// was swallowed. The driver serves at its next frame, which shows the
	/// change.
	pub fn intercept(&mut self, target: &mut dyn Driver, event: &InputEvent) -> bool {
		let core = &mut self.core;
		if !core.picking {
			if core.swallow_up && matches!(event, InputEvent::PointerUp { .. }) {
				core.swallow_up = false;
				return true;
			}
			let view = self.link.borrow().view;
			let mut cx = Cx::new(target, core, view, false);
			recorder::observe(&mut self.agent.recorder, &mut cx, event);
			return device::intercept(&mut self.agent.device, cx.target, event);
		}
		let doc = target.document();
		match event {
			InputEvent::PointerMove { x, y, .. } => {
				core.pick_hover = pick(doc, &core.overlay, *x, *y);
				true
			},
			InputEvent::PointerDown { x, y, .. } => {
				if let Some(node) = pick(doc, &core.overlay, *x, *y) {
					core.select(Some(node));
				}
				core.picking = false;
				core.pick_hover = None;
				core.swallow_up = true;
				true
			},
			InputEvent::PointerUp { .. } => true,
			InputEvent::KeyDown { key: Key::Escape, .. } => {
				core.picking = false;
				core.pick_hover = None;
				true
			},
			_ => false,
		}
	}

	/// One frame of the inspected window (Performance).
	pub fn frame(&mut self, stats: &FrameStats) {
		perf::frame(&mut self.agent.perf, stats);
		rendering::frame(&mut self.agent.rendering, stats);
	}

	/// Whether the inspected window is waiting for a click to pick an element.
	pub(crate) const fn picking(&self) -> bool {
		self.core.picking
	}

	/// The selected element (`$0`), as of the last serve or pick.
	pub const fn selected(&self) -> Option<NodeId> {
		self.core.selected
	}

	/// Undoes what the agent changed in `target` that should not outlive the
	/// devtools: the overlay, forced element states, emulated media, the
	/// slowed or frozen clock, the emulated viewport.
	pub fn detach(&mut self, target: &mut dyn Driver) {
		let mut cx = Cx::new(target, &mut self.core, View::default(), false);
		elements::detach(&mut self.agent.elements, &mut cx);
		styles::detach(&mut self.agent.styles, &mut cx);
		animations::detach(&mut self.agent.animations, &mut cx);
		rendering::detach(&mut self.agent.rendering, &mut cx);
		device::detach(&mut self.agent.device, &mut cx);
		let doc = cx.target.document();
		cx.core.overlay.clear(doc);
	}
}

/// The topmost element at `(x, y)` outside the overlay.
fn pick(doc: &Document, overlay: &Overlay, x: f32, y: f32) -> Option<NodeId> {
	doc.hit_test(x, y)
		.filter(|node| !overlay.contains(doc, *node))
}

/// Each domain's agent state for one inspected document.
#[derive(Default)]
struct Agent {
	/// [`elements`].
	elements:    elements::State,
	/// [`styles`].
	styles:      styles::State,
	/// [`console`].
	console:     console::State,
	/// [`sources`].
	#[cfg(feature = "sources")]
	sources:     sources::State,
	/// [`perf`].
	perf:        perf::State,
	/// [`memory`].
	memory:      memory::State,
	/// [`application`].
	application: application::State,
	/// [`layers`].
	layers:      layers::State,
	/// [`a11y`].
	a11y:        a11y::State,
	/// [`audits`].
	audits:      audits::State,
	/// [`recorder`].
	recorder:    recorder::State,
	/// [`animations`].
	animations:  animations::State,
	/// [`rendering`].
	rendering:   rendering::State,
	/// [`device`].
	device:      device::State,
}

impl Agent {
	/// Applies one request.
	fn serve(&mut self, cx: &mut Cx<'_>, model: &mut crate::Model, request: Request) {
		match request {
			Request::Select(node) => cx.core.select(node),
			Request::Highlight(what) => cx.core.highlight = what,
			Request::Pick(on) => {
				cx.core.picking = on;
				cx.core.pick_hover = None;
			},
			Request::Elements(r) => elements::serve(&mut self.elements, cx, &mut model.elements, r),
			Request::Styles(r) => styles::serve(&mut self.styles, cx, &mut model.styles, r),
			Request::Console(r) => console::serve(&mut self.console, cx, &mut model.console, r),
			#[cfg(feature = "sources")]
			Request::Sources(r) => sources::serve(&mut self.sources, cx, &mut model.sources, r),
			Request::Perf(r) => perf::serve(&mut self.perf, cx, &mut model.perf, r),
			Request::Memory(r) => memory::serve(&mut self.memory, cx, &mut model.memory, r),
			Request::Application(r) => {
				application::serve(&mut self.application, cx, &mut model.application, r);
			},
			Request::Layers(r) => layers::serve(&mut self.layers, cx, &mut model.layers, r),
			Request::A11y(r) => a11y::serve(&mut self.a11y, cx, &mut model.a11y, r),
			Request::Audits(r) => audits::serve(&mut self.audits, cx, &mut model.audits, r),
			Request::Recorder(r) => recorder::serve(&mut self.recorder, cx, &mut model.recorder, r),
			Request::Animations(r) => {
				animations::serve(&mut self.animations, cx, &mut model.animations, r);
			},
			Request::Rendering(r) => {
				rendering::serve(&mut self.rendering, cx, &mut model.rendering, r);
			},
			Request::Device(r) => device::serve(&mut self.device, cx, &mut model.device, r),
		}
	}

	/// Brings every domain's model up to date, then the core part.
	fn publish(&mut self, cx: &mut Cx<'_>, model: &mut crate::Model) {
		elements::publish(&mut self.elements, cx, &mut model.elements);
		styles::publish(&mut self.styles, cx, &mut model.styles);
		console::publish(&mut self.console, cx, &mut model.console);
		#[cfg(feature = "sources")]
		sources::publish(&mut self.sources, cx, &mut model.sources);
		perf::publish(&mut self.perf, cx, &mut model.perf);
		memory::publish(&mut self.memory, cx, &mut model.memory);
		application::publish(&mut self.application, cx, &mut model.application);
		layers::publish(&mut self.layers, cx, &mut model.layers);
		a11y::publish(&mut self.a11y, cx, &mut model.a11y);
		audits::publish(&mut self.audits, cx, &mut model.audits);
		recorder::publish(&mut self.recorder, cx, &mut model.recorder);
		animations::publish(&mut self.animations, cx, &mut model.animations);
		rendering::publish(&mut self.rendering, cx, &mut model.rendering);
		device::publish(&mut self.device, cx, &mut model.device);
		let selected = cx
			.core
			.selected
			.filter(|n| cx.target.document().contains(*n));
		let title = cx.target.title();
		if model.selected != selected || model.picking != cx.core.picking || model.title != title {
			model.selected = selected;
			model.picking = cx.core.picking;
			model.title = title;
			cx.bump(&mut model.version);
		}
	}
}

/// How serious a [`Log`] line is.
#[derive(
	Clone,
	Copy,
	Debug,
	Default,
	PartialEq,
	Eq,
	PartialOrd,
	Ord,
	Hash,
	serde::Serialize,
	serde::Deserialize,
)]
pub enum Level {
	/// `tracing::debug!` and finer.
	Debug,
	/// `tracing::info!`, `print`.
	#[default]
	Info,
	/// `tracing::warn!`, a stylesheet edit's parse errors.
	Warn,
	/// `tracing::error!`, a failed request.
	Error,
}

/// A line any domain logs for the console ([`Cx::log`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
	/// Severity.
	pub level:  Level,
	/// Where it comes from (`theme.css`, `elements`).
	pub source: String,
	/// The message.
	pub text:   String,
}

/// Agent state every domain shares.
#[derive(Debug, Default)]
pub struct Core {
	/// The highlight overlay in the inspected document.
	pub overlay:           Overlay,
	/// The selected element (`$0`).
	pub selected:          Option<NodeId>,
	/// Elements selected before, newest first (`$0`…`$4`).
	pub history:           Vec<NodeId>,
	/// The selection changed in this serve.
	pub selection_changed: bool,
	/// What the front-end asked to highlight.
	pub highlight:         Option<Highlight>,
	/// Picking is on.
	pub picking:           bool,
	/// The element under the pointer while picking.
	pub pick_hover:        Option<NodeId>,
	/// Lines for the console, drained by [`console::publish`].
	pub logs:              Vec<Log>,
	/// Stylesheet edits made through the devtools.
	pub edits:             Edits,
	/// The document's generation after the last serve (the agent's own
	/// writes included, so they do not count as changes).
	generation:            u64,
	/// The release of a press that picked an element is swallowed too.
	swallow_up:            bool,
}

impl Core {
	/// Selects `node` (`$0`), pushing the previous selection into the
	/// history.
	pub fn select(&mut self, node: Option<NodeId>) {
		if self.selected == node {
			return;
		}
		self.selected = node;
		self.selection_changed = true;
		if let Some(node) = node {
			self.history.retain(|n| *n != node);
			self.history.insert(0, node);
			self.history.truncate(HISTORY);
		}
	}
}

/// What a domain's `serve` and `publish` work with.
pub struct Cx<'a> {
	/// The inspected window.
	pub target:  &'a mut dyn Driver,
	/// Shared agent state.
	pub core:    &'a mut Core,
	/// What the front-end shows.
	pub view:    View,
	/// The driver's clock in ms ([`Driver::now`]): throttles and timings.
	pub now:     f64,
	/// The document changed since the last serve (by the app, or by a
	/// request applied in this serve).
	pub changed: bool,
	/// A domain republished.
	published:   bool,
	/// When to serve again, in ms from now.
	again:       Option<f64>,
}

impl<'a> Cx<'a> {
	/// A context over `target` and `core` at the driver's current time.
	fn new(target: &'a mut dyn Driver, core: &'a mut Core, view: View, changed: bool) -> Self {
		let now = target.now();
		Self { target, core, view, now, changed, published: false, again: None }
	}

	/// The inspected document.
	pub fn doc(&mut self) -> &mut Document {
		self.target.document()
	}

	/// Selects `node` (`$0`).
	pub fn select(&mut self, node: Option<NodeId>) {
		self.core.select(node);
	}

	/// The selected element, while it still exists.
	pub fn selected(&mut self) -> Option<NodeId> {
		let node = self.core.selected?;
		self.target.document().contains(node).then_some(node)
	}

	/// Logs a line to the console.
	pub fn log(&mut self, level: Level, source: impl Into<String>, text: impl Into<String>) {
		self
			.core
			.logs
			.push(Log { level, source: source.into(), text: text.into() });
	}

	/// Replaces stylesheet `name` with `source` through [`Core::edits`]
	/// (the Changes drawer shows it), logging its parse errors as console
	/// warnings. Returns whether it parsed cleanly.
	pub fn replace_sheet(&mut self, name: &str, source: &str) -> bool {
		let errors = self
			.core
			.edits
			.replace(self.target.document(), name, source);
		for e in &errors {
			let text = format!("{}:{}: {}", e.line, e.column, e.message);
			self.log(Level::Warn, name, text);
		}
		errors.is_empty()
	}

	/// Marks a model part republished: bumps its `version` so the front-end
	/// renders it, and wakes the front-end after this serve.
	pub const fn bump(&mut self, version: &mut u64) {
		*version += 1;
		self.published = true;
	}

	/// Asks the driver to serve again within `ms`.
	pub fn again(&mut self, ms: f64) {
		self.again = Some(self.again.map_or(ms, |a| a.min(ms)));
	}

	/// Throttle: whether at least `every` ms passed since `*last` (then
	/// `*last` becomes now). When not, asks to serve again once they have.
	pub fn due(&mut self, last: &mut f64, every: f64) -> bool {
		let wait = *last + every - self.now;
		if wait <= 0.0 {
			*last = self.now;
			true
		} else {
			self.again(wait);
			false
		}
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Key, Modifiers, Physical, Pointer, PointerButton, Tag};
	use stencil_window::Driver as _;

	use crate::{Request, testing::Pair};

	#[test]
	fn stale_front_edits_leave_replacement_nodes_alone() {
		let mut p = Pair::default();
		let doc = p.target.document();
		let old = doc.create(Tag::Div);
		doc.append(doc.body(), old);
		p.send(Request::Elements(crate::elements::Request::SetText {
			node: old,
			text: "stale".into(),
		}));
		let doc = p.target.document();
		doc.remove(old);
		let new = doc.create(Tag::Div);
		doc.set_text(new, "replacement");
		doc.append(doc.body(), new);
		p.settle();
		assert_eq!(p.target.document().text_content(new), "replacement");
	}

	#[test]
	fn picking_selects_the_element_under_the_press_and_keeps_it_from_the_app() {
		let mut p = Pair::default();
		let doc = p.target.document();
		let body = doc.body();
		let card = doc.create(Tag::Div);
		doc.set_style(card, "position:absolute;left:10px;top:10px;width:100px;height:50px");
		doc.append(body, card);
		p.send(Request::Pick(true));
		p.settle();
		assert!(p.front.model().picking);

		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		let moved = InputEvent::PointerMove { x: 20.0, y: 20.0, pointer, mods };
		assert!(p.inspector.intercept(&mut p.target, &moved), "moves stay with the picker");
		p.settle();
		let overlay = p
			.target
			.document()
			.query_all("[data-devtools=overlay] > div")
			.unwrap();
		assert!(!overlay.is_empty(), "the hovered element is highlighted");

		let button = PointerButton::Primary;
		let down = InputEvent::PointerDown { x: 20.0, y: 20.0, button, clicks: 1, pointer, mods };
		let up = InputEvent::PointerUp { x: 20.0, y: 20.0, button, pointer, mods };
		assert!(p.inspector.intercept(&mut p.target, &down));
		assert!(p.inspector.intercept(&mut p.target, &up), "the press's release is the picker's");
		let later = InputEvent::PointerUp { x: 20.0, y: 20.0, button, pointer, mods };
		assert!(!p.inspector.intercept(&mut p.target, &later), "then input reaches the app again");
		p.settle();
		let model = p.front.model();
		assert_eq!(model.selected, Some(card));
		assert!(!model.picking);
	}

	#[test]
	fn escape_cancels_picking_without_selecting() {
		let mut p = Pair::default();
		p.send(Request::Pick(true));
		p.settle();
		let esc = InputEvent::KeyDown {
			key:      Key::Escape,
			mods:     Modifiers::default(),
			repeat:   false,
			physical: Physical::default(),
		};
		assert!(p.inspector.intercept(&mut p.target, &esc));
		p.settle();
		let model = p.front.model();
		assert!(!model.picking);
		assert_eq!(model.selected, None);
	}
}
