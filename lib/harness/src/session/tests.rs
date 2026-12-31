//! Session tests.

use std::{
	cell::{Cell, RefCell},
	rc::Rc,
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
};

use stencil_ui::{Document, DragData, DragOps, DropOp, EventKind, css::Property as P};
use stencil_window::{
	Action, App, Doc, GpuPolicy, Menu,
	grammar::{Form, Grammar, Token},
};

use super::*;
use crate::scenario::{NoWorld, World};

/// A document with a menu bar whose right clicks open a context menu,
/// logging what its menu hooks see.
struct Notes {
	/// The UI.
	ui:      Document,
	/// Its menus.
	menus:   Menus,
	/// A right-click context menu queued for [`Doc::menus`].
	pending: Rc<RefCell<Option<(Menu, f32, f32)>>>,
	/// Chosen action ids and `closed` per closed context menu.
	log:     Rc<RefCell<Vec<String>>>,
}

impl Doc for Notes {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn locale_changed(&mut self) {
		let root = self.ui.root();
		self
			.ui
			.set_attr(root, "data-locale", stencil_i18n::active_locale().to_string());
	}

	fn menus(&mut self) -> Option<&mut Menus> {
		if let Some((menu, x, y)) = self.pending.borrow_mut().take() {
			self.menus.popup(menu, x, y);
		}
		Some(&mut self.menus)
	}

	fn menu_action(&mut self, id: &str) {
		self.log.borrow_mut().push(id.to_owned());
	}

	fn menu_closed(&mut self) {
		self.log.borrow_mut().push("closed".to_owned());
	}
}

impl Harness for Notes {
	type World = NoWorld<Self>;
}

impl App for Notes {
	const ID: &'static str = "com.example.notes";
	const NAME: &'static str = "notes";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		let root = ui.root();
		let pending: Rc<RefCell<Option<(Menu, f32, f32)>>> = Rc::default();
		let open = Rc::clone(&pending);
		ui.on(root, EventKind::PointerDown, move |_, event| {
			if event.button == PointerButton::Secondary {
				let menu = Menu::new()
					.item(Action::new("cut", "Cut").keys("CmdOrCtrl+X"))
					.item(Action::new("paste", "Paste").enabled(false));
				*open.borrow_mut() = Some((menu, event.x, event.y));
			}
		});
		let view = Menu::new()
			.item(Action::new("wrap", "Wrap").checked(true))
			.item(Action::new("zoom", "Zoom").enabled(false));
		let mut menus = Menus::default();
		menus.set_bar(Some(Menu::new().submenu("View", view)));
		Ok(Self { ui, menus, pending, log: Rc::default() })
	}
}

#[test]
fn menu_commands_choose_and_dismiss_like_native_menus() {
	let mut session = Session::<Notes>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("menus", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let mut run = |line: &str| session.control(line).0;
	let log = |session: &mut Session<Notes>| std::mem::take(&mut *session.app().log.borrow_mut());

	run("menu wrap").expect("bar item");
	for missing in ["zoom", "nope", "cut"] {
		assert_eq!(run(&format!("menu {missing}")), Err(format!("no enabled menu item `{missing}`")));
	}
	assert_eq!(run("menu-close"), Err("menu-close: no open context menu".to_owned()));

	run("click 10 20 right").expect("right click");
	let menus = run("menus").expect("menus").expect("json");
	assert_eq!(menus["popup"]["at"], json!([10.0, 20.0]));
	assert_eq!(
		menus["popup"]["items"][0],
		json!({
			"id": "cut", "label": "Cut", "enabled": true, "accelerator": "CmdOrCtrl+X"
		})
	);
	assert_eq!(menus["bar"][0]["items"][0]["checked"], json!(true));
	assert_eq!(run("menu paste"), Err("no enabled menu item `paste`".to_owned()));
	run("menu cut").expect("popup item");
	assert_eq!(run("menus").expect("menus").expect("json")["popup"], Value::Null);

	run("click 10 20 right").expect("right click");
	run("click 30 40").expect("dismissing click");
	assert_eq!(run("menus").expect("menus").expect("json")["popup"], Value::Null);
	drop(run);
	assert_eq!(log(&mut session), ["wrap", "cut", "closed", "closed"]);
}

#[test]
fn locale_command_updates_every_hosted_document_and_restores_english() {
	let mut session = Session::<Notes>::new(Vec::new()).expect("a GPU");
	let companion = Notes::boot(&[], Mode::Headless).expect("a companion");
	session.open_companion(stencil_window::Opening::new(
		"other",
		Notes::window(),
		companion,
		Notes::extensions(),
	));
	for (command, lang, direction) in [
		("locale ja", "ja", "ltr"),
		("locale ar", "ar", "rtl"),
		("locale en-XA", "en-XA", "ltr"),
		("locale auto", "en", "ltr"),
	] {
		assert_eq!(session.control(command).0, Ok(None));
		for (_, doc) in session.documents() {
			for (attr, expected) in [("lang", lang), ("dir", direction), ("data-locale", lang)] {
				let value = doc
					.attr(doc.root(), attr)
					.and_then(stencil_ui::AttrValue::text);
				assert_eq!(value.as_deref(), Some(expected), "{command}: {attr}");
			}
		}
	}
}

/// A document whose wakes and updates move focus by app code, logging
/// the focus events its two focusable elements hear and its presses.
struct Relay {
	/// The UI.
	ui:        Document,
	/// The focusable elements.
	fields:    [stencil_ui::NodeId; 2],
	/// The element the next wake focuses.
	on_wake:   Option<stencil_ui::NodeId>,
	/// The element the next frame's fit focuses, after the frame's own
	/// delivery of queued events.
	on_update: Option<stencil_ui::NodeId>,
	/// `focus N`, `focusin N` and `down` as handlers run.
	log:       Rc<RefCell<Vec<String>>>,
}

impl Doc for Relay {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn fit(&mut self, _now_ms: f64) -> bool {
		if let Some(node) = self.on_update.take() {
			self.ui.focus(node);
		}
		false
	}

	fn refresh(&mut self) {
		if let Some(node) = self.on_wake.take() {
			self.ui.focus(node);
		}
	}
}

impl Harness for Relay {
	type World = NoWorld<Self>;
}

impl App for Relay {
	const ID: &'static str = "com.example.relay";
	const NAME: &'static str = "relay";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		ui.add_sheet("relay.css", "div{height:50px}");
		let body = ui.body();
		let log: Rc<RefCell<Vec<String>>> = Rc::default();
		let fields = [0, 1].map(|n| {
			let node = ui.create(stencil_ui::Tag::Div);
			ui.append(body, node);
			ui.set_attr(node, "tabindex", "0");
			let sink = Rc::clone(&log);
			ui.on(node, EventKind::Focus, move |_, _| {
				sink.borrow_mut().push(format!("focus {n}"));
			});
			let sink = Rc::clone(&log);
			ui.on(node, EventKind::FocusIn, move |_, _| {
				sink.borrow_mut().push(format!("focusin {n}"));
			});
			node
		});
		let root = ui.root();
		let sink = Rc::clone(&log);
		ui.on(root, EventKind::PointerDown, move |_, _| {
			sink.borrow_mut().push("down".to_owned());
		});
		Ok(Self { ui, fields, on_wake: None, on_update: None, log })
	}
}

/// Presses and releases the primary button at `[x, y]` as one input
/// turn each.
fn press_at(session: &mut Session<Relay>, at: platform::Vec2) {
	let (x, y) = (at.x, at.y);
	let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
	session.input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
	session.input(InputEvent::PointerUp { x, y, button, pointer, mods });
}

#[test]
fn focus_queued_by_a_wake_or_after_an_update_arrives_before_the_next_input() {
	let mut session = Session::<Relay>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("relay", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let below = platform::Vec2::new(200.0, 250.0);
	let log = |session: &mut Session<Relay>| std::mem::take(&mut *session.app().log.borrow_mut());

	// A wake moves focus; the next input comes before any frame.
	let [first, second] = session.app().fields;
	session.app().on_wake = Some(first);
	session.refresh();
	press_at(&mut session, below);
	assert_eq!(log(&mut session), ["focus 0", "focusin 0", "down"]);

	// Frozen frames and input turns still consume pending application wakes.
	session.clock.frozen = true;
	session.app().on_wake = Some(second);
	session.wake.tx.send(()).unwrap();
	session.frame();
	assert_eq!(session.app().ui.focused(), Some(second));
	assert_eq!(log(&mut session), ["focus 1", "focusin 1"]);
	session.app().on_wake = Some(first);
	session.wake.tx.send(()).unwrap();
	press_at(&mut session, below);
	assert_eq!(log(&mut session), ["focus 0", "focusin 0", "down"]);

	// App code after a frame's update moves focus; input follows.
	session.app().on_update = Some(second);
	session.frame();
	press_at(&mut session, below);
	assert_eq!(log(&mut session), ["focus 1", "focusin 1", "down"]);
}

/// A document with a drop zone taking files, a plain element and a drag
/// source, logging drops and drag ends.
struct Board {
	/// The UI.
	ui:  Document,
	/// `drop FILES OP`, `up` and `end OP` as they arrive.
	log: Rc<RefCell<Vec<String>>>,
}

impl Doc for Board {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}
}

impl Harness for Board {
	type World = NoWorld<Self>;
}

impl App for Board {
	const ID: &'static str = "com.example.board";
	const NAME: &'static str = "board";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		ui.add_sheet("board.css", "div{height:50px}");
		let body = ui.body();
		let mut div = |class: &str| {
			let node = ui.create(stencil_ui::Tag::Div);
			ui.append(body, node);
			ui.add_class(node, class);
			node
		};
		let (zone, _plain, source) = (div("zone"), div("plain"), div("src"));
		let log: Rc<RefCell<Vec<String>>> = Rc::default();
		ui.on(zone, EventKind::DragOver, |_, event| {
			if event.kinds.files > 0 {
				event.set_drop_operation(Some(DropOp::Copy));
			}
		});
		let sink = Rc::clone(&log);
		ui.on(zone, EventKind::Drop, move |_, event| {
			let files = event.data.as_ref().map(|d| d.files.clone());
			sink
				.borrow_mut()
				.push(format!("drop {files:?} {:?}", event.drop_operation()));
		});
		ui.on(source, EventKind::PointerDown, |doc, _| {
			let data = DragData { text: Some("hi".to_owned()), ..DragData::default() };
			doc.start_drag(data, None, DragOps::COPY.with(DropOp::Move));
		});
		let sink = Rc::clone(&log);
		ui.on(source, EventKind::PointerUp, move |_, _| sink.borrow_mut().push("up".to_owned()));
		let sink = Rc::clone(&log);
		ui.on(source, EventKind::DragEnd, move |_, event| {
			sink
				.borrow_mut()
				.push(format!("end {:?}", event.drop_operation()));
		});
		Ok(Self { ui, log })
	}
}

#[test]
fn drop_and_drag_end_commands_play_the_system_drag() {
	let mut session = Session::<Board>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("drags", PathBuf::new(), viewport, false, "")
		.expect("boots");
	let mut run = |line: &str| session.control(line).0;

	let rejected = run("drop .plain file /tmp/a.png").expect_err("plain rejects");
	assert!(rejected.starts_with("drop: rejected at 200 83"), "{rejected}");
	assert!(run("drop .zone text hi").is_err(), "the zone takes files only");
	assert!(run("drop .zone file /tmp/a.png move").is_err(), "copy is not allowed");
	let dropped = run("drop .zone file /tmp/a.png")
		.expect("accepted")
		.expect("json");
	assert_eq!(dropped, json!({ "at": [200.0, 33.0], "op": "copy" }));

	assert_eq!(
		run("drag-end copy"),
		Err("drag-end: no drag out of the window in progress".to_owned())
	);
	run("hover .src").expect("hover");
	run("down").expect("press starts a drag out");
	let drag = run("stats").expect("stats").expect("json")["drag"].clone();
	assert_eq!(drag["source"], json!("div.src"));
	assert_eq!(drag["text"], json!("hi"));
	assert_eq!(drag["allowed"], json!(["copy", "move"]));
	run("drag-end copy").expect("ends the drag");
	assert_eq!(run("stats").expect("stats").expect("json")["drag"], Value::Null);
	drop(run);
	assert_eq!(&*session.app().log.borrow(), &[
		"drop Some([\"/tmp/a.png\"]) Some(Copy)",
		"up",
		"end Some(Copy)"
	]);
	assert_eq!(session.app().ui.input().pressed(), None, "the swallowed release was delivered");
}

/// A document whose body holds a focused edit context, logging the text
/// input it gets and answering Copy with `sel`.
struct Pad {
	/// The UI.
	ui:     Document,
	/// Text input as the edit context got it.
	log:    Rc<RefCell<Vec<stencil_ui::BeforeInput>>>,
	/// Virtual frames since opening.
	frames: usize,
}

impl GpuPolicy for Pad {
	fn render_options(&mut self) -> stencil_ui::gfx::RenderOptions {
		stencil_ui::gfx::RenderOptions { max_fps: Some(30), ..Default::default() }
	}
}

impl Doc for Pad {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn gpu(&mut self) -> Option<&mut dyn GpuPolicy> {
		Some(self)
	}

	fn frame_clock(&mut self, _now_ms: f64) {
		self.frames += 1;
	}
}

impl Harness for Pad {
	type World = NoWorld<Self>;
}

impl App for Pad {
	const ID: &'static str = "com.example.pad";
	const NAME: &'static str = "pad";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		#[expect(clippy::literal_string_with_formatting_args, reason = "test CSS contains braces")]
		ui.add_sheet("pad.css", "body{margin:0}div{height:80px}");
		let pad = ui.create(stencil_ui::Tag::Div);
		let body = ui.body();
		ui.append(body, pad);
		let context = stencil_ui::EditContext { multiline: true, read_only: false };
		ui.set_edit_context(pad, Some(context));
		let log: Rc<RefCell<Vec<stencil_ui::BeforeInput>>> = Rc::default();
		let sink = Rc::clone(&log);
		ui.on(pad, EventKind::BeforeInput, move |doc, event| {
			if let Some(input) = event.before_input.clone() {
				if input == stencil_ui::BeforeInput::Command(stencil_ui::EditCommand::Copy) {
					doc.copy("sel".to_owned());
				}
				sink.borrow_mut().push(input);
			}
			event.prevent();
		});
		ui.focus(pad);
		Ok(Self { ui, log, frames: 0 })
	}
}

#[test]
fn virtual_frames_ignore_the_window_frame_limit() {
	let mut session = Session::<Pad>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("pad", PathBuf::new(), viewport, false, "")
		.expect("boots");
	assert_eq!(Pane::render_options(session.app()).max_fps, Some(30));
	let start = session.clock.now;
	let frames = session.app().frames;
	let duration = 3.5 * FRAME_MS;
	session.advance(duration);
	assert_eq!(session.clock.now, start + duration);
	assert_eq!(session.app().frames, frames + 4);
	for (_, doc) in session.documents() {
		assert_eq!(doc.frame_policy().max_hz, None);
	}
}

/// The scenario harness's typing, IME and key commands reach an edit
/// context the way AppKit's text input would, clipboard included.
#[test]
fn scenario_text_input_drives_an_edit_context() {
	use stencil_ui::{BeforeInput, EditCommand};
	let mut session = Session::<Pad>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("pad", PathBuf::new(), viewport, false, "")
		.expect("boots");
	for line in [
		"type \"ab\"",
		"preedit \"か\"",
		"commit \"家\"",
		"key Enter",
		"key Alt+Left",
		"key Meta+c",
		"key Meta+v",
	] {
		session.control(line).0.expect(line);
	}
	assert_eq!(&*session.app().log.borrow(), &[
		BeforeInput::Insert("a".into()),
		BeforeInput::Insert("b".into()),
		BeforeInput::Preedit { text: "か".into(), cursor: Some((3, 3)) },
		BeforeInput::Insert("家".into()),
		BeforeInput::Command(EditCommand::InsertNewline),
		BeforeInput::Command(EditCommand::MoveWordLeft { extend: false }),
		BeforeInput::Command(EditCommand::Copy),
		BeforeInput::Paste("sel".into()),
	]);
}

/// A button counting its clicks and a box whose opacity transitions over
/// a second once the button is clicked, with world commands and the
/// [`Probe`] extension.
struct Lab {
	/// The UI.
	ui:       Document,
	/// Clicks the button heard.
	clicks:   Rc<Cell<u32>>,
	/// The fading box.
	fade:     NodeId,
	/// The sides `resize-pane` was given.
	resized:  Vec<Side>,
	/// Wakes the session from the worker.
	wake:     Wake,
	/// The last `work` worker answered.
	answered: Arc<AtomicBool>,
	/// The timer a click sets ([`LAB_TIMER_MS`] later) fired.
	timed:    Rc<Cell<bool>>,
}

/// How long after a click [`Lab`]'s timer fires (ms of document time).
const LAB_TIMER_MS: f64 = 150.0;

impl Lab {
	/// The fading box's opacity.
	fn opacity(&self) -> f32 {
		let style = self.ui.node(self.fade).style();
		style.computed.number(P::Opacity).expect("an opacity")
	}
}

impl Doc for Lab {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}

	fn waker(&mut self, wake: Wake) {
		self.wake = wake;
	}
}

/// [`Lab`]'s world commands.
#[derive(Clone, Debug, PartialEq, Grammar)]
enum LabWorld {
	/// Resizes the pane towards a side (an app's word, beside the
	/// runtime's `resize W H`).
	#[op("resize-pane {side}")]
	ResizePane(Side),
	/// Starts a worker that answers after `ms` of real time and waits for
	/// the answer; `fade`: then for the box's fade to end.
	#[op("work {ms} [fade]")]
	Work {
		/// Real time (ms) the worker takes.
		ms:   u64,
		/// Wait for the fade too.
		fade: bool,
	},
}

/// Whether [`Lab`]'s worker answered.
fn answered(lab: &Lab) -> bool {
	lab.answered.load(Ordering::Acquire)
}

/// The worker's answer (background work), then the fade (the app's clock).
fn faded(lab: &Lab) -> Awaiting {
	if answered(lab) {
		Awaiting::clock(lab.opacity() >= 1.0)
	} else {
		Awaiting::Work
	}
}

/// A side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Grammar)]
enum Side {
	/// The left.
	#[op("left")]
	Left,
	/// The right.
	#[op("right")]
	Right,
}

impl World for LabWorld {
	type App = Lab;

	fn run(&self, lab: &mut Lab) -> Result<Settle<Lab>, CommandError> {
		match *self {
			Self::ResizePane(side) => {
				lab.resized.push(side);
				Ok(Settle::NONE)
			},
			Self::Work { ms, fade } => {
				lab.answered.store(false, Ordering::Release);
				let (flag, wake) = (Arc::clone(&lab.answered), lab.wake.clone());
				stencil_thread::Builder::new("lab-worker", stencil_thread::Qos::User)
					.spawn(move || {
						std::thread::sleep(Duration::from_millis(ms));
						flag.store(true, Ordering::Release);
						wake.wake();
					})
					.map_err(|e| CommandError::Failed(e.to_string()))?;
				Ok(if fade {
					Settle::Await { on: faded, then: 0.0 }
				} else {
					Settle::Until { done: answered, then: 0.0 }
				})
			},
		}
	}
}

/// A companion an extension opens.
struct Panel {
	/// The UI.
	ui: Document,
}

impl Doc for Panel {
	fn ui(&mut self) -> &mut Document {
		&mut self.ui
	}
}

/// The `probe` words.
const PROBE: stencil_window::grammar::CommandSet = stencil_window::grammar::CommandSet::new(
	"probe",
	&[Form::text("probe", "open|close|grab|served", "a test extension")],
);

/// A test extension: `probe open` and `probe close` open and close the
/// companion `probe`, `probe grab` takes the next press from the
/// document, `probe served` counts its serves.
#[derive(Default)]
struct Probe {
	/// The next press is its own.
	grab:   bool,
	/// Serves so far.
	served: u32,
}

impl<D: Doc> stencil_window::Extension<D> for Probe {
	fn commands(&self) -> Option<stencil_window::grammar::CommandSet> {
		Some(PROBE)
	}

	fn command(
		&mut self,
		driver: &mut dyn Driver,
		_line: &str,
		line: &[Token],
	) -> Result<Option<Value>, String> {
		match line.get(1).map(|t| t.text.as_str()) {
			Some("open") => {
				let panel = Panel { ui: Document::new() };
				let options = platform::WindowOptions::default();
				let opening = Opening::new("probe", options, panel, Extensions::default());
				driver.open(opening).map(|()| None)
			},
			Some("close") => {
				driver.close("probe");
				Ok(None)
			},
			Some("grab") => {
				self.grab = true;
				Ok(None)
			},
			Some("served") => Ok(Some(json!(self.served))),
			_ => Err("probe: expected open|close|grab|served".to_owned()),
		}
	}

	fn serve(&mut self, _: &mut dyn Driver) -> bool {
		self.served += 1;
		false
	}

	fn intercept(&mut self, _: &mut dyn Driver, event: &InputEvent) -> bool {
		let press = matches!(event, InputEvent::PointerDown { .. } | InputEvent::PointerUp { .. });
		let took = self.grab && press;
		if matches!(event, InputEvent::PointerUp { .. }) {
			self.grab = false;
		}
		took
	}
}

impl Harness for Lab {
	type World = LabWorld;
}

impl App for Lab {
	const ID: &'static str = "com.example.lab";
	const NAME: &'static str = "lab";

	fn window() -> platform::WindowOptions {
		platform::WindowOptions::default()
	}

	fn boot(_: &[String], _: Mode) -> Result<Self, String> {
		let mut ui = Document::new();
		ui.add_sheet(
			"lab.css",
			".go{position:absolute;left:10px;top:10px;width:100px;height:40px}.fade{position:\
			 absolute;left:10px;top:80px;width:100px;height:40px;opacity:0;transition:opacity 1000ms \
			 linear}.fade.on{opacity:1}",
		);
		let body = ui.body();
		let go = ui.create(stencil_ui::Tag::Div);
		ui.add_class(go, "go");
		ui.append(body, go);
		let fade = ui.create(stencil_ui::Tag::Div);
		ui.add_class(fade, "fade");
		ui.append(body, fade);
		let clicks = Rc::new(Cell::new(0));
		let timed = Rc::new(Cell::new(false));
		let click_count = Rc::clone(&clicks);
		let timed_flag = Rc::clone(&timed);
		ui.on(go, EventKind::Click, move |doc, _| {
			click_count.set(click_count.get() + 1);
			doc.add_class(fade, "on");
			let fired = Rc::clone(&timed_flag);
			doc.after_for(go, LAB_TIMER_MS, move |_| fired.set(true));
		});
		let answered = Arc::default();
		Ok(Self { ui, clicks, fade, resized: Vec::new(), wake: Wake::Noop, answered, timed })
	}

	fn extensions<D: Doc>() -> Extensions<D> {
		Extensions::default().with(Probe::default())
	}
}

/// A session of [`Lab`] writing shots to `out`.
fn lab(out: &Path) -> Session<Lab> {
	let mut session = Session::<Lab>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 400.0, height: 300.0, scale: 1.0 };
	session
		.open("lab", out.to_owned(), viewport, false, "")
		.expect("boots");
	session
}

#[test]
fn an_extensions_words_open_and_close_its_companion_and_it_sees_input_first() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let run = |session: &mut Session<Lab>, line: &str| session.control(line).0.expect(line);

	run(&mut session, "probe open");
	assert_eq!(session.names(), "main, probe");
	run(&mut session, "target probe");
	run(&mut session, "target main");
	run(&mut session, "probe grab");
	run(&mut session, "click .go");
	assert_eq!(session.app.clicks.get(), 0, "the extension took the press");
	run(&mut session, "click .go");
	assert_eq!(session.app.clicks.get(), 1, "then input reaches the app again");
	let served = run(&mut session, "probe served").expect("a count");
	assert!(served.as_u64().is_some_and(|n| n > 0), "served after the frames: {served}");
	assert_eq!(
		session.control("probe nope").0,
		Err("probe: expected open|close|grab|served".to_owned())
	);

	run(&mut session, "probe close");
	assert_eq!(session.names(), "main");
	assert!(session.control("target probe").0.is_err());
}

#[test]
fn a_world_word_runs_over_the_control_path_beside_the_runtimes_resize() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	// Control lines once tried the control commands first, so a control
	// word's argument error came back for a world line (`resize left`).
	// Each word has one owner now: the world's lines reach the world.
	assert_eq!(session.control("resize-pane left").0, Ok(None));
	assert_eq!(session.control("resize-pane right").0, Ok(None));
	assert_eq!(session.app.resized, [Side::Left, Side::Right]);
	let error = session
		.control("resize-pane up")
		.0
		.expect_err("no such side");
	assert!(error.contains("resize-pane"), "the world's own error: {error}");
	assert_eq!(session.control("resize 320 200").0, Ok(None));
	assert_eq!(session.docs[0].slot.viewport.width, 320.0);
	assert_eq!(session.control("resize left").0, Err("resize: expected W H (positive)".to_owned()));
	let app = stencil_window::grammar::CommandSet::new(
		"app",
		Vec::leak(vec![Form::text("resize", "<dir>", "")]),
	);
	let collision = Commands::new(std::iter::empty(), app).expect_err("`resize` is taken");
	assert_eq!((collision.first, collision.second), ("control", "app"));
}

#[test]
fn boot_settle_uses_only_bounded_durations() {
	let default = boot_settle_ms(None);
	assert_eq!(default, LOAD_MS + BOOT_MS);
	for setting in ["", "-1", "NaN", "inf", "-inf", "1e20", "600001", &"9".repeat(310)] {
		assert_eq!(boot_settle_ms(Some(setting)), default, "{setting}");
	}
	assert_eq!(boot_settle_ms(Some("0")), 0.0);
	assert_eq!(boot_settle_ms(Some("12.5")), 12.5);
	assert_eq!(boot_settle_ms(Some("600000")), scenario::MAX_ADVANCE_MS);
}

#[test]
fn display_frames_reach_the_target_even_below_clock_precision() {
	let now = (1_u64 << 57) as f64;
	let target = now + 64.0;
	assert_eq!(frames::next_frame(now, target), target);
	assert_eq!(frames::next_frame(0.0, 20.0), FRAME_MS);
	assert_eq!(frames::next_frame(0.0, 2.0), 2.0);
}

#[test]
fn invalid_times_leave_the_session_clock_and_timeline_untouched() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let now = session.clock.now;
	let frames = session.clock.frames;
	for op in [Op::Wait(f64::INFINITY), Op::Advance(1e20), Op::MotionAt(f64::NAN)] {
		assert!(session.exec(&Command::Op(op)).is_err());
	}
	assert!(!session.advance(f64::NAN));
	assert!(!session.clock.frozen);
	assert_eq!(session.clock.now, now);
	assert_eq!(session.clock.frames, frames);
	session
		.control("wait 0")
		.0
		.expect("a frame at the current time");
	assert_eq!(session.clock.now, now);
	assert!(session.clock.frames > frames);
	session.control("wait 12.5").0.expect("a fractional wait");
	assert_eq!(session.clock.now, now + 12.5);
}

#[test]
fn a_wait_for_background_work_holds_app_time_still() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let run = |session: &mut Session<Lab>, line: &str| session.control(line).0.expect(line);
	run(&mut session, "click .go");
	run(&mut session, "wait 100");
	let (now, opacity) = (session.clock.now, session.app.opacity());
	assert!(opacity > 0.0 && opacity < 0.5, "the fade runs: {opacity}");

	// Real time passes while the worker works; app time does not, so
	// the fade stands where it was.
	run(&mut session, "work 100");
	assert!(answered(&session.app), "the wait lasted until the answer");
	assert_eq!(session.clock.now, now, "no app time passed");
	assert_eq!(session.app.opacity(), opacity, "the fade stood still");

	// Once the work is in, the app's own clock runs to the fade's end:
	// the rest of its second, however long the work took.
	run(&mut session, "work 100 fade");
	assert_eq!(session.app.opacity(), 1.0);
	let ran = session.clock.now - now;
	assert!((900.0 - 2.0 * FRAME_MS..=900.0 + 2.0 * FRAME_MS).contains(&ran), "ran {ran} ms");
}

#[test]
fn the_timeline_rate_slows_transitions() {
	let opacity_after = |rate: f64| {
		let out = tempfile::tempdir().expect("a temp dir");
		let mut session = lab(out.path());
		SessionDriver { session: &mut session }.timeline(Timeline::Run { rate });
		let run = |session: &mut Session<Lab>, line: &str| session.control(line).0.expect(line);
		run(&mut session, "click .go");
		run(&mut session, "wait 400");
		let fade = session.app.fade;
		let opacity = session
			.app
			.doc()
			.node(fade)
			.style()
			.computed
			.number(P::Opacity);
		opacity.expect("an opacity")
	};
	let (normal, slow) = (opacity_after(1.0), opacity_after(0.25));
	assert!((0.3..0.5).contains(&normal), "400 of 1000 ms at full speed: {normal}");
	assert!((0.05..0.15).contains(&slow), "100 of 1000 ms at a quarter: {slow}");
}

#[test]
fn advance_runs_the_app_clock_while_style_motion_holds() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let run = |session: &mut Session<Lab>, line: &str| session.control(line).0.expect(line);
	run(&mut session, "freeze-anims");
	run(&mut session, "click .go");
	let opacity = session.app.opacity();
	run(&mut session, "wait 300");
	assert!(!session.app.timed.get(), "a stopped timeline fires no timers");
	run(&mut session, "advance 100");
	assert!(!session.app.timed.get(), "100 of {LAB_TIMER_MS} ms");
	run(&mut session, "advance 100");
	assert!(session.app.timed.get(), "the app's timer fired once its time came");
	assert_eq!(session.app.opacity(), opacity, "the fade held where it stood");
	assert!(session.clock.frozen, "the timeline stays stopped");
}

#[test]
fn motion_at_brings_the_app_clock_to_the_frame() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let run = |session: &mut Session<Lab>, line: &str| session.control(line).0.expect(line);
	run(&mut session, "freeze-anims");
	run(&mut session, "click .go");
	let clicked = session.clock.doc_now;
	run(&mut session, "motion-at 100");
	assert!(!session.app.timed.get(), "100 ms after the click");
	let fade = session.app.opacity();
	assert!((0.05..0.15).contains(&fade), "the fade 100 of 1000 ms in: {fade}");
	run(&mut session, "motion-at 400");
	assert!(session.app.timed.get(), "the app's timer fired on the way");
	let fade = session.app.opacity();
	assert!((0.35..0.45).contains(&fade), "the fade 400 of 1000 ms in: {fade}");
	let ran = session.clock.doc_now - clicked;
	assert!((399.9..=400.0 + 2.0 * FRAME_MS).contains(&ran), "the clocks ran {ran} ms");
	// Back in the run: the fade goes back, the app's clock stays.
	run(&mut session, "motion-at 100");
	let fade = session.app.opacity();
	assert!((0.05..0.15).contains(&fade), "the fade back at 100 ms: {fade}");
	assert!(session.clock.doc_now - clicked >= 399.9, "the clocks only move forward");
}

#[test]
fn a_shot_lets_motion_finish_unless_the_timeline_stands_still() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let run = |session: &mut Session<Lab>, line: &str| session.control(line).0.expect(line);
	run(&mut session, "click .go");
	run(&mut session, "shot settled");
	assert_eq!(session.app.opacity(), 1.0, "the fade finished before the shot");
	assert!(session.app.timed.get(), "and the timer due during it fired");

	let mut session = lab(out.path());
	run(&mut session, "freeze-anims");
	run(&mut session, "click .go");
	run(&mut session, "motion-at 300");
	let held = session.app.opacity();
	run(&mut session, "shot held");
	assert_eq!(session.app.opacity(), held, "a stopped timeline shoots the frame it holds");
}

#[test]
fn battery_and_a_stopped_timeline_set_the_pace() {
	use stencil_ui::anim::Pace;
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let pace = |session: &mut Session<Lab>| session.app.doc().frame_policy().pace;
	assert_eq!(pace(&mut session), Pace::Ambient, "a window's pace by default");
	session.control("battery on").0.expect("battery on");
	assert_eq!(pace(&mut session), Pace::Saving);
	session.control("freeze-anims").0.expect("freeze-anims");
	assert_eq!(pace(&mut session), Pace::Full, "a stopped timeline samples exactly");
	session.control("thaw").0.expect("thaw");
	assert_eq!(pace(&mut session), Pace::Saving);
	session.control("battery off").0.expect("battery off");
	assert_eq!(pace(&mut session), Pace::Ambient);
}

#[test]
fn emulated_media_override_the_system_until_released() {
	let out = tempfile::tempdir().expect("a temp dir");
	let mut session = lab(out.path());
	let reduced = |session: &mut Session<Lab>| session.app.doc().reduced_motion;
	session
		.control("reduce-motion on")
		.0
		.expect("reduce-motion");
	assert!(reduced(&mut session));
	let off = Emulation { reduce_motion: Some(false), ..Emulation::default() };
	SessionDriver { session: &mut session }.emulate(&off);
	assert!(!reduced(&mut session), "the override wins");
	session
		.control("reduce-motion on")
		.0
		.expect("reduce-motion");
	assert!(!reduced(&mut session), "and outlives system changes");
	SessionDriver { session: &mut session }.emulate(&Emulation::default());
	assert!(reduced(&mut session), "the system's setting is back");
}
