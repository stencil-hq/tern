//! The replay view mounted headless over a stand-in for its host's terminal
//! view: real reading on the work pool, real layout, synthetic input.

use std::{
	cell::Cell,
	fmt::Write as _,
	time::{Duration, Instant},
};

use stencil_cast::Step;
use stencil_code::{Document as Text, FileMeta, Mode};
use stencil_math::Size;
use stencil_term::Terminal;
use stencil_textbuf::encoding;
use stencil_ui::{InputEvent, Modifiers, Pointer, Tag, css::Keyword};

use super::*;
use crate::{FileHandle, FileView};

/// What the host was given and asked.
#[derive(Default)]
struct Told {
	/// The terminal its view shows, while one is mounted.
	terminal: RefCell<Option<Rc<RefCell<Terminal>>>>,
	/// How many of its views were mounted and not taken away again.
	mounted:  Cell<usize>,
	/// How often a view was told that its terminal shows another screen.
	replaced: Cell<usize>,
	/// The commands run on them.
	commands: RefCell<Vec<EditCommand>>,
}

/// A host's view of a terminal: a box.
struct Stand {
	/// The box.
	node: NodeId,
	/// Its host.
	told: Rc<Told>,
}

impl ReplayScreen for Stand {
	fn theme(&self, _doc: &Document) -> Theme {
		Theme::default()
	}

	fn tick(&mut self, _doc: &mut Document, step: Step) -> bool {
		let replaced = usize::from(step.replaced);
		self.told.replaced.update(|told| told + replaced);
		false
	}

	fn fit(&mut self, _doc: &mut Document) {}

	fn command(&self, _doc: &mut Document, command: EditCommand) -> bool {
		self.told.commands.borrow_mut().push(command);
		true
	}

	fn unmount(self: Box<Self>, doc: &mut Document) {
		doc.remove(self.node);
		self.told.mounted.update(|mounted| mounted - 1);
	}
}

/// A host of one mounted replay view, 800 × 600 at 2×.
struct App {
	/// The document.
	doc:  Document,
	/// The view.
	view: ReplayHandle,
	/// The file view it is in, if it is in one.
	file: Option<FileHandle>,
	/// What its host was told.
	told: Rc<Told>,
	/// The document's time (ms).
	now:  f64,
}

impl App {
	/// A view without a file whose host's terminal views are `size`; `None`:
	/// it has none.
	fn new(size: Option<Size>) -> Self {
		let mut doc = Document::new();
		stencil_kit::add_sheets(&mut doc, stencil_theme_geist::GEIST.tokens);
		stencil_kit::add_sheets(&mut doc, &[stencil_kit::sheets::BASE]);
		stencil_kit::add_sheets(&mut doc, stencil_kit::SHEETS);
		stencil_kit::add_sheets(&mut doc, crate::SHEETS);
		doc.set_viewport(800.0, 600.0, 2.0);
		let host = doc.create(Tag::Div);
		doc.set_style(host, "position:absolute;left:0;top:0;width:800px;height:600px;display:flex");
		let body = doc.body();
		doc.append(body, host);
		let told = Rc::<Told>::default();
		let stands = Rc::clone(&told);
		doc.provide(host, EditorPolicy {
			replay: size.map(|size| -> crate::MountReplay {
				Rc::new(move |doc, parent, terminal| {
					let node = doc.create(Tag::Div);
					doc.style(node)
						.set(P::Width, Length::Px(size.w))
						.set(P::Height, Length::Px(size.h));
					doc.append(parent, node);
					stands.terminal.replace(Some(terminal));
					stands.mounted.update(|mounted| mounted + 1);
					Box::new(Stand { node, told: Rc::clone(&stands) })
				})
			}),
			..EditorPolicy::default()
		});
		let view = ReplayHandle::mount(&mut doc, host, &Wake::Noop);
		Self { doc, view, file: None, told, now: 0.0 }
	}

	/// A file view of a recording whose text is `text`, showing what `open`
	/// gives it, read.
	fn in_file(
		text: &Rc<RefCell<Option<Text>>>,
		open: impl FnOnce(&mut Document, &mut FileView, Option<&mut Text>),
	) -> Self {
		let mut app = Self::new(Some(Size::new(400.0, 200.0)));
		let host = app.doc.parent(app.view.root()).expect("in its host");
		app.view.unmount(&mut app.doc);
		let (kind, source) = (Kind::Recording, Rc::clone(text));
		let file = FileHandle::mount(&mut app.doc, host, kind, Mode::Replay, false, source);
		app.view = file
			.with(&mut app.doc, |doc, view, text| {
				open(doc, view, text);
				view.replay().expect("a player")
			})
			.expect("mounted");
		app.file = Some(file);
		app.wait();
		app
	}

	/// A view of the recording in `file`, read.
	fn of(file: &[u8]) -> Self {
		let mut app = Self::new(Some(Size::new(400.0, 200.0)));
		app.show(file);
		app
	}

	/// Shows `file` and waits until it is read.
	fn show(&mut self, file: &[u8]) {
		let file = Arc::from(file);
		self.with(|_, view| view.show(&file));
		self.wait();
	}

	/// Waits until what it was given is read.
	fn wait(&mut self) {
		let started = Instant::now();
		self.frame();
		while !self.view().settled() {
			assert!(started.elapsed() < Duration::from_secs(20), "timed out reading");
			std::thread::sleep(Duration::from_millis(1));
			self.frame();
		}
	}

	/// The view.
	fn view(&self) -> &ReplayView {
		self.view.get(&self.doc).expect("mounted")
	}

	/// Changes the view.
	fn with<R>(&mut self, f: impl FnOnce(&mut Document, &mut ReplayView) -> R) -> R {
		self.view.with(&mut self.doc, f).expect("mounted")
	}

	/// One frame as a window runs it: the view ticks before it is laid out.
	/// Whether it needs the next.
	fn frame(&mut self) -> bool {
		let frame = self.doc.begin_frame(self.now);
		let more = match self.file {
			Some(file) => file.tick(&mut self.doc, self.now, true),
			None => self.view.tick(&mut self.doc),
		};
		let scrolling = self.doc.advance_frame(frame);
		self.doc.finish_frame_time(scrolling);
		self.doc.run_callbacks();
		match self.file {
			Some(file) => file.with(&mut self.doc, |doc, view, text| view.fit(doc, text.as_deref())),
			None => self.view.with(&mut self.doc, |doc, view| view.fit(doc)),
		};
		more
	}

	/// Whether the last frame left something due to the next, as one on a busy
	/// machine may.
	fn behind(&self) -> bool {
		let playing = self.view().playing.as_ref();
		playing.is_some_and(|playing| playing.behind)
	}

	/// Goes on for `ms` with no more frames than are asked for, as a window
	/// does, and until everything due by then shows; how many that were.
	fn run(&mut self, ms: f64) -> usize {
		let end = self.now + ms;
		let mut frames = 1;
		let mut more = self.frame();
		loop {
			if self.now >= end && !self.behind() {
				return frames;
			}
			let next = if more {
				self.now + 16.0
			} else {
				self
					.doc
					.next_timer_due()
					.map_or(end, |due| due.max(self.now + 1.0))
			};
			self.now = next.min(end);
			more = self.frame();
			frames += 1;
		}
	}

	/// The terminal its host shows.
	fn terminal(&self) -> Rc<RefCell<Terminal>> {
		let terminal = self.told.terminal.borrow();
		Rc::clone(terminal.as_ref().expect("a screen"))
	}

	/// The text on the terminal, a line for each of its lines.
	fn text(&self) -> String {
		let terminal = self.terminal();
		let terminal = terminal.borrow();
		terminal.screen().scrollback_text().trim_end().to_owned()
	}

	/// The text of a part of the view.
	fn says(&self, part: impl FnOnce(&ReplayView) -> NodeId) -> String {
		self.doc.text_content(part(self.view()))
	}

	/// What the play button does next.
	fn plays(&self) -> bool {
		let title = self.doc.attr(self.view().play_btn, "title");
		title.and_then(|title| title.text()).as_deref() == Some("Pause")
	}

	/// Presses `key` with `mods`.
	fn press(&mut self, key: Key, mods: Modifiers) {
		let physical = Default::default();
		self
			.doc
			.handle_input(InputEvent::KeyDown { key, mods, repeat: false, physical });
		self
			.doc
			.handle_input(InputEvent::KeyUp { key, mods, physical });
		self.run(0.0);
	}

	/// Presses `key` and says what the time says then.
	fn key(&mut self, key: Key) -> String {
		self.press(key, Modifiers::default());
		self.says(|view| view.time)
	}

	/// Moves the pointer to `(x, y)`.
	fn point(&mut self, x: f32, y: f32) {
		let (pointer, mods) = (Pointer::default(), Modifiers::default());
		self
			.doc
			.handle_input(InputEvent::PointerMove { x, y, pointer, mods });
		self.run(0.0);
	}

	/// Presses the primary button at `(x, y)`, or lets go of it there.
	fn button(&mut self, down: bool, x: f32, y: f32) {
		self.contact(down, x, y, Pointer::default());
	}

	/// Puts `pointer` down at `(x, y)`, or lifts it there.
	fn contact(&mut self, down: bool, x: f32, y: f32, pointer: Pointer) {
		let (button, mods) = (PointerButton::Primary, Modifiers::default());
		self.doc.handle_input(if down {
			InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods }
		} else {
			InputEvent::PointerUp { x, y, button, pointer, mods }
		});
		self.run(0.0);
	}

	/// Clicks in the middle of a part of the view.
	fn click(&mut self, part: impl FnOnce(&ReplayView) -> NodeId) {
		let rect = self.doc.rect_now(part(self.view())).raw();
		let (x, y) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
		self.point(x, y);
		self.button(true, x, y);
		self.button(false, x, y);
	}

	/// Where on the window the timeline shows `share` of the recording.
	fn on_track(&mut self, share: f32) -> (f32, f32) {
		self.with(|doc, view| {
			let rect = doc.rect_now(view.scrub).raw();
			let track = view.track(doc);
			(track.w.mul_add(share, track.x), rect.y + rect.h / 2.0)
		})
	}
}

/// The recording of a 20 × 4 terminal in asciinema's format: `events` with
/// their ms, code and data.
fn clip(events: &[(u32, char, &str)]) -> Vec<u8> {
	let mut file = String::from("{\"version\": 2, \"width\": 20, \"height\": 4}\n");
	for &(ms, code, data) in events {
		writeln!(file, "[{}, \"{code}\", {data:?}]", f64::from(ms) / 1000.0).expect("writes");
	}
	file.into_bytes()
}

/// The recording in `file` open as text.
fn opened(file: &[u8]) -> Rc<RefCell<Option<Text>>> {
	let text = Rope::from(str::from_utf8(file).expect("text"));
	let meta = FileMeta::new("demo.cast", Kind::Recording, 0, encoding::Meta::default(), false);
	Rc::new(RefCell::new(Some(Text::new(text, meta, &Wake::Noop))))
}

/// Two lines, half a minute of nothing, then two more.
fn quiet() -> Vec<u8> {
	clip(&[
		(0, 'o', "one\r\n"),
		(1_000, 'm', "Second"),
		(1_000, 'o', "two\r\n"),
		(31_000, 'm', "Third"),
		(31_000, 'o', "three\r\n"),
		(40_000, 'o', "four"),
	])
}

#[test]
fn a_recording_opens_paused_at_its_start() {
	let mut app = App::of(&quiet());
	app.run(5_000.0);
	assert_eq!(app.text(), "one");
	assert!(!app.plays());
	assert_eq!(app.says(|view| view.time), "00:00");
	assert_eq!(app.says(|view| view.total), "/ 00:40");
	assert_eq!(app.view().summary(), "20 × 4 · 00:40");
}

#[test]
fn it_plays_to_the_end_and_over_from_there() {
	let mut app = App::of(&quiet());
	app.with(|doc, view| view.focus(doc));
	app.press(Key::Space, Modifiers::default());
	assert!(app.plays());
	app.run(999.0);
	assert_eq!(app.text(), "one");
	app.run(1.0);
	assert_eq!(app.text(), "one\ntwo");
	app.run(29_999.0);
	assert_eq!((app.text().as_str(), app.says(|view| view.time).as_str()), ("one\ntwo", "00:30"));
	app.run(9_001.0);
	assert_eq!(app.text(), "one\ntwo\nthree\nfour");
	assert_eq!(app.says(|view| view.time), "00:40");
	assert!(!app.plays(), "it pauses at the end");
	app.press(Key::Space, Modifiers::default());
	assert_eq!((app.text().as_str(), app.plays()), ("one", true));
}

#[test]
fn speed_and_skipping_idle_time_shorten_it() {
	let mut app = App::of(&quiet());
	app.click(|view| view.skip_btn);
	app.click(|view| view.play_btn);
	// A second to the second line, two of the thirty that follow.
	app.run(2_999.0);
	assert_eq!(app.text(), "one\ntwo");
	app.run(1.0);
	assert_eq!(app.text(), "one\ntwo\nthree");
	// At twice the speed, one second of the last nine.
	app.click(|view| view.rate_btn);
	assert_eq!(app.says(|view| view.rate_btn), "2×");
	app.run(999.0);
	assert_eq!(app.text(), "one\ntwo\nthree");
	app.run(1.0);
	assert_eq!(app.text(), "one\ntwo\nthree\nfour");
}

#[test]
fn a_moment_in_idle_time_can_be_gone_to_while_that_is_skipped() {
	let mut app = App::of(&quiet());
	app.click(|view| view.skip_btn);
	let (x, y) = app.on_track(0.5);
	app.point(x, y);
	app.button(true, x, y);
	app.button(false, x, y);
	app.press(Key::Space, Modifiers::default());
	// Two of the eleven seconds left until something happens.
	app.run(1_999.0);
	assert_eq!((app.text().as_str(), app.says(|view| view.time).as_str()), ("one\ntwo", "00:21"));
	app.run(1.0);
	assert_eq!(app.text(), "one\ntwo\nthree");
}

#[test]
fn keys_count_skipped_idle_time_as_it_plays() {
	// Ten seconds of output, fifty of nothing, ten of output.
	let events: Vec<_> = (0..=10)
		.chain(60..=70)
		.map(|second| (second * 1_000, 'o', "x"))
		.collect();
	let mut app = App::of(&clip(&events));
	app.with(|doc, view| {
		view.focus(doc);
		view.seek(doc, 62_000.0);
	});
	assert_eq!(app.key(Key::Left), "00:57");
	assert_eq!(app.key(Key::Right), "01:02");
	app.with(|doc, view| view.toggle_skip(doc));
	// Two seconds after it, two of it and one before it.
	assert_eq!(app.key(Key::Left), "00:09");
	assert_eq!(app.key(Key::Right), "01:02");
	assert_eq!(app.key(Key::Char('j')), "00:04");
	assert_eq!(app.key(Key::Char('l')), "01:02");
	assert_eq!(app.key(Key::Char('l')), "01:10");
	// From where playing never comes to.
	app.with(|doc, view| view.seek(doc, 30_000.0));
	assert_eq!(app.key(Key::Left), "00:07");
	app.with(|doc, view| view.seek(doc, 30_000.0));
	assert_eq!(app.key(Key::Right), "01:05");
	assert_eq!(app.key(Key::Home), "00:00");
	assert_eq!(app.key(Key::Left), "00:00");
}

#[test]
fn a_view_that_was_not_drawn_goes_on_from_where_it_was() {
	let mut app = App::of(&quiet());
	app.click(|view| view.play_btn);
	app.run(2_000.0);
	app.now += 600_000.0;
	app.run(1_000.0);
	assert_eq!(app.says(|view| view.time), "00:04", "a second of the ten minutes counts");
}

#[test]
fn out_of_sight_it_waits_until_it_is_shown_again() {
	let mut app = App::of(&quiet());
	let host = app.doc.parent(app.view.root()).expect("in its host");
	app.click(|view| view.play_btn);
	app.run(400.0);
	app.doc.style(host).set(P::Display, Keyword::None);
	let frames = app.run(60_000.0);
	assert!(frames < 5, "{frames} frames for nobody");
	app.doc.style(host).set(P::Display, Keyword::Flex);
	app.run(4_599.0);
	assert_eq!(app.says(|view| view.time), "00:04");
	app.run(1.0);
	assert_eq!(app.says(|view| view.time), "00:05");
}

#[test]
fn nothing_new_takes_few_frames() {
	// An hour in which nothing happens: the time each second, and the knob.
	let mut app = App::of(&clip(&[(0, 'o', "one"), (3_600_000, 'o', "two")]));
	app.click(|view| view.play_btn);
	let frames = app.run(60_000.0);
	assert_eq!(app.says(|view| view.time), "01:00");
	assert!(frames < 200, "{frames} frames in a minute");
}

#[test]
fn keys_go_to_moments_changes_and_markers() {
	let mut app = App::of(&quiet());
	app.with(|doc, view| view.focus(doc));
	assert_eq!(app.key(Key::Right), "00:05");
	assert_eq!(app.key(Key::Char('l')), "00:15");
	assert_eq!(app.key(Key::Char('j')), "00:05");
	assert_eq!(app.key(Key::Left), "00:00");
	assert_eq!(app.key(Key::Left), "00:00");
	assert_eq!(app.key(Key::Char('.')), "00:01");
	assert_eq!(app.key(Key::Char('.')), "00:31");
	assert_eq!(app.text(), "one\ntwo\nthree");
	assert_eq!(app.key(Key::Char(',')), "00:01");
	assert_eq!(app.text(), "one\ntwo");
	assert_eq!(app.key(Key::Char(']')), "00:31");
	assert_eq!(app.key(Key::Char('[')), "00:01");
	assert_eq!(app.key(Key::End), "00:40");
	assert_eq!(app.key(Key::Char('[')), "00:31");
	assert_eq!(app.key(Key::Home), "00:00");
	assert_eq!(app.text(), "one");
	// While it plays, the marker just passed is passed over.
	assert_eq!(app.key(Key::Char(']')), "00:01");
	app.press(Key::Char('k'), Modifiers::default());
	app.run(500.0);
	assert_eq!((app.key(Key::Char('[')).as_str(), app.plays()), ("00:00", true));
	// As quickly at eight times the speed, which has gone on by more.
	assert_eq!(app.key(Key::Char(']')), "00:01");
	app.with(|doc, view| {
		// Past 2x and 4x.
		for _ in 0..3 {
			view.cycle_rate(doc);
		}
		assert_eq!(doc.text_content(view.rate_btn), "8×");
	});
	app.run(500.0);
	assert_eq!(app.key(Key::Char('[')), "00:00");
}

#[test]
fn the_timeline_names_and_shows_the_moment_under_the_pointer() {
	let mut app = App::of(&quiet());
	let (x, y) = app.on_track(0.5);
	app.point(x, y);
	assert!(app.doc.has_class(app.view().tip, "on"));
	assert_eq!(app.says(|view| view.tip_time), "00:20");
	assert_eq!(app.says(|view| view.tip_name), "Second");
	assert_eq!(app.says(|view| view.time), "00:00", "pointing shows nothing yet");
	app.button(true, x, y);
	assert_eq!((app.says(|view| view.time).as_str(), app.text().as_str()), ("00:20", "one\ntwo"));
	// Dragged on to the end, over a playing recording.
	app.press(Key::Char('k'), Modifiers::default());
	let (end, _) = app.on_track(1.0);
	app.point(end + 200.0, y);
	app.run(700.0);
	assert_eq!(app.text(), "one\ntwo\nthree\nfour");
	let (x, _) = app.on_track(0.25);
	app.point(x, y);
	app.run(700.0);
	assert_eq!(app.says(|view| view.time), "00:10", "it waits while the knob is held");
	app.button(false, x, y);
	app.run(2_500.0);
	assert_eq!(app.says(|view| view.time), "00:12", "and goes on from there");
	app.point(x, 100.0);
	assert!(!app.doc.has_class(app.view().tip, "on"));
	// Let go beside the timeline, the pointer points at nothing on it.
	app.point(x, y);
	app.button(true, x, y);
	app.point(x, 100.0);
	assert!(app.doc.has_class(app.view().tip, "on"), "the knob is held");
	app.button(false, x, 100.0);
	assert!(!app.doc.has_class(app.view().tip, "on"));
}

#[test]
fn a_finger_that_rests_on_the_timeline_goes_on_dragging() {
	let mut app = App::of(&quiet());
	let menus = Rc::<Cell<usize>>::default();
	let opened = Rc::clone(&menus);
	let root = app.view.root();
	app.doc.on(root, EventKind::PointerDown, move |_, ev| {
		if ev.button == PointerButton::Secondary {
			opened.update(|opened| opened + 1);
		}
	});
	let finger = Pointer { kind: PointerType::Touch, id: 7, ..Pointer::default() };
	let (from, y) = app.on_track(0.25);
	app.contact(true, from, y, finger);
	app.run(2_000.0);
	assert_eq!(menus.get(), 0, "it opens no menu");
	assert!(app.doc.has_class(app.view().tip, "on"));
	let (x, _) = app.on_track(0.5);
	app.doc.handle_input(InputEvent::PointerMove {
		x,
		y,
		pointer: finger,
		mods: Modifiers::default(),
	});
	app.run(0.0);
	assert_eq!(app.says(|view| view.time), "00:20");
	app.contact(false, x, y, finger);
	assert!(!app.doc.has_class(app.view().tip, "on"), "a lifted finger points at nothing");
	app.contact(true, from, y, finger);
	assert_eq!(app.says(|view| view.time), "00:10", "it can be taken again");
}

#[test]
fn a_mark_is_easy_to_hit() {
	let mut app = App::of(&quiet());
	let (x, y) = app.on_track(31.0 / 40.0);
	app.point(x - 3.0, y);
	assert_eq!(app.says(|view| view.tip_name), "Third");
	app.button(true, x - 3.0, y);
	app.button(false, x - 3.0, y);
	assert_eq!(app.text(), "one\ntwo\nthree");
	app.point(x - 6.0, y);
	assert_eq!(app.says(|view| view.tip_name), "Second");
}

#[test]
fn marks_stand_apart_however_many_markers() {
	let marks = |markers: u32| {
		let mut events = vec![(0, 'o', "one")];
		events.extend((1..=markers).map(|at| (at * 40, 'm', "")));
		let recording = Recording::read(clip(&events)).expect("a recording");
		let track = Track { x: 10.0, w: 600.0, zoom: 1.0 };
		track.marks(&recording).map(|(x, _)| x).collect::<Vec<_>>()
	};
	assert_eq!(marks(3).len(), 2, "none at the end");
	let many = marks(20_000);
	assert!((90..=100).contains(&many.len()), "{} marks", many.len());
	assert!(
		many
			.windows(2)
			.all(|pair| pair[1] - pair[0] >= APART - 0.01)
	);
	assert!(many[0] >= 10.0 + APART && many[many.len() - 1] <= 610.0 - APART);
}

#[test]
fn a_clicked_button_leaves_the_keys_to_the_view() {
	let mut app = App::of(&quiet());
	app.click(|view| view.skip_btn);
	let skips = app.view().clock.skip_idle;
	assert!(skips);
	app.press(Key::Space, Modifiers::default());
	assert_eq!((app.plays(), app.view().clock.skip_idle), (true, skips));
	// Reached with Tab, a button takes them.
	app.press(Key::Tab, Modifiers::default());
	assert_eq!(app.doc.focused(), Some(app.view().play_btn));
	app.press(Key::Space, Modifiers::default());
	assert!(!app.plays());
}

#[test]
fn copy_and_select_all_reach_the_terminal() {
	let mut app = App::of(&quiet());
	app.with(|doc, view| view.focus(doc));
	for command in [EditCommand::SelectAll, EditCommand::Copy, EditCommand::Cut] {
		app.doc.handle_input(InputEvent::Command(command));
	}
	assert_eq!(*app.told.commands.borrow(), [
		EditCommand::SelectAll,
		EditCommand::Copy,
		EditCommand::Copy
	]);
	app.doc.handle_input(InputEvent::Text("typed".into()));
	assert_eq!(app.text(), "one");
}

#[test]
fn it_never_asks_for_a_phones_keyboard() {
	let mut app = App::of(&quiet());
	for part in [
		|view: &ReplayView| view.stage,
		|view: &ReplayView| view.play_btn,
		|view: &ReplayView| view.scrub,
	] {
		app.click(part);
		assert_eq!(app.doc.focused(), Some(app.view().root));
		assert_eq!(app.doc.input().caret(), None);
	}
}

#[test]
fn its_speed_is_read_out() {
	let mut app = App::of(&quiet());
	let names = |app: &App| {
		let tree = app.doc.accessibility_tree(None);
		tree
			.nodes
			.iter()
			.filter_map(|(_, node)| node.label().map(str::to_owned))
			.collect::<Vec<_>>()
	};
	assert!(names(&app).contains(&"1×".to_owned()));
	app.click(|view| view.rate_btn);
	assert!(names(&app).contains(&"2×".to_owned()));
}

#[test]
fn a_file_read_again_keeps_the_moment() {
	let mut app = App::of(&quiet());
	app.click(|view| view.play_btn);
	app.run(1_500.0);
	let mut longer = quiet();
	longer.extend_from_slice(b"[60, \"o\", \"five\"]\n");
	app.show(&longer);
	assert_eq!(app.says(|view| view.total), "/ 01:00");
	assert_eq!((app.text().as_str(), app.plays()), ("one\ntwo", true));
	// A shorter one ends at its end, on a screen of its own.
	let terminal = app.terminal();
	app.show(&clip(&[(0, 'o', "one"), (500, 'o', "\r\nend")]));
	app.run(0.0);
	assert_eq!((app.text().as_str(), app.plays()), ("one\nend", false));
	assert!(!Rc::ptr_eq(&app.terminal(), &terminal));
	assert_eq!(app.told.mounted.get(), 1, "the last screen went");
}

#[test]
fn a_recording_that_grows_keeps_its_screen() {
	let mut app = App::of(&quiet());
	app.with(|doc, view| view.focus(doc));
	assert_eq!(app.key(Key::Char('.')), "00:01");
	let (x, y) = app.on_track(0.25);
	app.point(x, y);
	assert_eq!(app.says(|view| view.tip_time), "00:10");
	let (terminal, replaced) = (app.terminal(), app.told.replaced.get());

	let mut longer = quiet();
	longer.extend_from_slice(b"[60, \"o\", \"five\"]\n");
	app.show(&longer);
	assert_eq!(app.says(|view| view.total), "/ 01:00");
	assert_eq!(app.says(|view| view.tip_time), "00:15", "the pointer is on another moment");
	assert_eq!(app.text(), "one\ntwo");
	assert!(Rc::ptr_eq(&app.terminal(), &terminal), "what is selected there stays");
	assert_eq!(app.told.replaced.get(), replaced, "and what it is scrolled to");
	assert_eq!(app.key(Key::End), "01:00");
	assert_eq!(app.text(), "one\ntwo\nthree\nfourfive");
}

#[test]
fn the_label_stays_with_the_pointer_as_a_recording_grows() {
	let mut file = quiet();
	let mut app = App::of(&file);
	// On a mark, which moves away from there by little each time.
	let (x, y) = app.on_track(31.0 / 40.0);
	app.point(x, y);
	for fifth in 201..=250 {
		let event = format!("[{}, \"o\", \"+\"]\n", f64::from(fifth) / 5.0);
		file.extend_from_slice(event.as_bytes());
		app.show(&file);
	}
	assert_eq!(app.says(|view| view.tip_time), "00:38");
}

#[test]
fn a_held_knob_keeps_the_timeline_as_it_is() {
	let mut app = App::of(&quiet());
	let (x, y) = app.on_track(0.5);
	app.point(x, y);
	app.button(true, x, y);
	let mut longer = quiet();
	longer.extend_from_slice(b"[60, \"o\", \"five\"]\n");
	let (woken, read) = flume::bounded(1);
	app.with(|_, view| {
		view.waker = Wake::Channel(woken);
		view.show(&Arc::from(longer));
	});
	read
		.recv_timeout(Duration::from_secs(20))
		.expect("it is read");
	let says = |app: &App| {
		let view = app.view();
		[view.total, view.tip_time, view.time].map(|part| app.doc.text_content(part))
	};
	assert!(app.run(1_000.0) < 5, "it needs no frames");
	assert_eq!(says(&app), ["/ 00:40", "00:20", "00:20"]);
	app.button(false, x, y);
	assert_eq!(says(&app), ["/ 01:00", "00:30", "00:20"], "until it is let go");
}

#[test]
fn another_button_lets_go_of_the_knob() {
	let mut app = App::of(&quiet());
	let (x, y) = app.on_track(0.5);
	// Pressed beside the timeline it takes the pointer over: neither release
	// reaches the timeline.
	let lose = |app: &mut App| {
		app.point(x, y);
		app.button(true, x, y);
		app.point(x, 100.0);
		let (pointer, mods, y) = (Pointer::default(), Modifiers::default(), 100.0);
		let (other, first) = (PointerButton::Secondary, PointerButton::Primary);
		for event in [
			InputEvent::PointerDown { x, y, button: other, clicks: 1, pointer, mods },
			InputEvent::PointerUp { x, y, button: other, pointer, mods },
			InputEvent::PointerUp { x, y, button: first, pointer, mods },
		] {
			app.doc.handle_input(event);
		}
	};
	lose(&mut app);
	let (from, _) = app.on_track(0.25);
	app.point(from, y);
	assert_eq!(app.says(|view| view.time), "00:20", "the pointer takes it nowhere");
	lose(&mut app);
	let mut longer = quiet();
	longer.extend_from_slice(b"[60, \"o\", \"five\"]\n");
	app.show(&longer);
	assert_eq!(app.says(|view| view.total), "/ 01:00");
	assert!(!app.doc.has_class(app.view().tip, "on"), "nothing is pointed at");
}

#[test]
fn text_added_under_a_held_knob_waits_without_frames() {
	let text = opened(&quiet());
	let mut app = App::in_file(&text, |doc, view, text| view.show(doc, text.as_deref()));
	let (x, y) = app.on_track(0.5);
	app.point(x, y);
	app.button(true, x, y);
	for more in ["[50, \"o\", \"five\"]\n", "[60, \"o\", \"six\"]\n"] {
		let more = Rope::from(more);
		text.borrow_mut().as_mut().expect("open").append(more);
		assert!(app.run(1_000.0) < 5, "it needs no frames");
		assert_eq!(app.says(|view| view.total), "/ 00:40");
	}
	app.button(false, x, y);
	app.wait();
	app.run(200.0);
	app.wait();
	assert_eq!(app.says(|view| view.total), "/ 01:00", "all of it shows then");
}

#[test]
fn what_cannot_be_played_says_why() {
	let mut app = App::new(Some(Size::new(400.0, 200.0)));
	let shown = |app: &App| {
		let view = app.view();
		let off = |node| app.doc.has_class(node, "ed-off");
		(!off(view.error_box), !off(view.bar))
	};
	assert_eq!(shown(&app), (false, false), "nothing is known yet");
	app.show(b"not a recording");
	assert_eq!(shown(&app), (true, false));
	assert_eq!(app.says(|view| view.error_detail), Error::Header.to_string());
	assert_eq!(app.view().summary(), "");
	// Mended, it plays.
	app.show(&quiet());
	assert_eq!((shown(&app), app.text().as_str()), ((false, true), "one"));
	// A host without a view of terminals can't, whatever the file.
	let mut app = App::new(None);
	app.show(&quiet());
	assert_eq!(shown(&app), (true, false));
}

#[test]
fn a_terminal_too_large_is_scaled_down_whole() {
	let placed = |size: Size| {
		let mut app = App::new(Some(size));
		app.show(&quiet());
		app.run(0.0);
		let view = app.view();
		(app.doc.rect_now(view.stage).raw(), app.doc.rect_now(view.screen).raw())
	};
	let (stage, small) = placed(Size::new(400.0, 200.0));
	assert_eq!((small.w, small.h), (400.0, 200.0));
	let middle = |rect: Rect| (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
	let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() <= 0.5 && (a.1 - b.1).abs() <= 0.5;
	assert!(near(middle(small), middle(stage)), "{small:?} in {stage:?}");
	let (stage, large) = placed(Size::new(1600.0, 800.0));
	assert!((large.w - stage.w).abs() < 0.5 && (large.h * 2.0 - large.w).abs() < 0.5);
	assert!(near(middle(large), middle(stage)), "{large:?} in {stage:?}");
}

#[test]
fn a_file_view_plays_its_text_and_what_is_added_to_it() {
	let text = opened(&quiet());
	let mut app = App::in_file(&text, |doc, view, text| view.show(doc, text.as_deref()));
	assert_eq!((app.text().as_str(), app.plays()), ("one", false));
	app.click(|view| view.play_btn);
	app.run(1_500.0);
	let terminal = app.terminal();
	// It grows, as one still being recorded does.
	let more = Rope::from("[60, \"o\", \"five\"]\n");
	text.borrow_mut().as_mut().expect("open").append(more);
	app.run(100.0);
	let total = app.says(|view| view.total);
	assert_eq!((app.view().reading(), total.as_str()), (false, "/ 00:40"), "it waits for more");
	app.run(100.0);
	app.wait();
	assert_eq!(app.says(|view| view.total), "/ 01:00");
	assert_eq!((app.text().as_str(), app.plays()), ("one\ntwo", true));
	assert!(Rc::ptr_eq(&app.terminal(), &terminal), "on the screen it had");
	// Its text in the player's place pauses it.
	let show = |app: &mut App, mode| {
		let file = app.file.expect("in a file view");
		file.with(&mut app.doc, |doc, view, text| view.set_mode(doc, text.as_deref(), mode));
		app.run(10_000.0);
	};
	show(&mut app, Mode::Text);
	show(&mut app, Mode::Replay);
	assert_eq!((app.text().as_str(), app.plays()), ("one\ntwo", false));
}

#[test]
fn a_toolbar_that_says_its_length_goes_on_doing_so() {
	let mut bytes = quiet();
	let shown = Arc::from(&*bytes);
	let mut app = App::in_file(&Rc::default(), |doc, view, _| view.show_bytes(doc, &shown));
	let file = app.file.expect("in a file view");
	let mut grown = |app: &mut App, event: &str| {
		bytes.extend_from_slice(event.as_bytes());
		let shown = Arc::from(&*bytes);
		file.with(&mut app.doc, |doc, view, _| view.show_bytes(doc, &shown));
		app.wait();
		let facts = app.doc.query_all(".ed-facts").expect("a selector")[0];
		app.doc.text_content(facts)
	};
	assert_eq!(grown(&mut app, "[60, \"o\", \"five\"]\n"), "", "its host says none");
	// All a host can say of one not read yet.
	file.with(&mut app.doc, |doc, view, _| view.set_facts(doc, ""));
	assert_eq!(grown(&mut app, "[70, \"o\", \"six\"]\n"), "20 × 4 · 01:10");
	assert_eq!(grown(&mut app, "[80, \"o\", \"seven\"]\n"), "20 × 4 · 01:20");
}

#[test]
fn only_a_file_with_text_offers_it() {
	let offers = |app: &App| {
		let switch = app.doc.query_all(".mode-seg").expect("a selector");
		!switch.is_empty()
	};
	let app = App::in_file(&opened(b"{}"), |doc, view, text| view.show(doc, text.as_deref()));
	assert!(offers(&app));
	// A compressed one comes as bytes.
	let bytes = Arc::from(quiet());
	let app = App::in_file(&Rc::default(), |doc, view, _| view.show_bytes(doc, &bytes));
	assert!(!offers(&app));
	assert_eq!(app.text(), "one");
}
