//! [`ReplayView`]: the terminal recording player (`Mode::Replay`).
//!
//! A recording is played by a terminal, not shown as a film of one: a
//! [`Player`] writes it to a terminal and the host's own terminal view
//! ([`ReplayScreen`], from [`EditorPolicy::replay`]) draws that, so its text
//! is selected, copied and scrolled as in a live one. The screen has the
//! columns and rows it was recorded with; where they take more room than the
//! view has, it is scaled down whole. Nothing covers it: the transport is a
//! row docked under it (`.ed-replay-bar`): play, the time, the timeline,
//! speed and the switch that cuts idle time short.
//!
//! Over the timeline's track stand bars for how much was written when
//! ([`Recording::activity`]), and the recording's markers (the shell commands
//! that ran, the marks its author set) part the track. A label over the
//! pointer says the time there and the marker it comes after.
//!
//! Keys on the focused view: Space or K plays and pauses, ← → go 5 s and J L
//! 10 s back and on (as it plays: of idle time cut short, what is left of it),
//! `,` `.` to the previous and the next change, `[` `]` to the previous and the
//! next marker, Home and End to the ends.

#[cfg(test)]
mod tests;

use std::{cell::RefCell, ops::Range, rc::Rc, sync::Arc};

use stencil_cast::{Error, Marker, Player, Reading, Recording};
use stencil_code::{
	Kind,
	work::{self, Budget, Handle, Task},
};
use stencil_color::Rgba;
use stencil_i18n::tr;
use stencil_icons::Icon;
use stencil_kit::decorative_icon;
use stencil_math::{Rect, Vec2};
use stencil_term::Theme;
use stencil_textbuf::Rope;
use stencil_thread::Wake;
use stencil_ui::{
	BeforeInput, Document, EditCommand, EditContext, Event, EventKind, Key, NodeId, PaintCx,
	Painted, PointerButton, PointerType, VarColor,
	anim::AnimClass,
	css::{Length, Property as P, Transform},
	gfx::{self, Radii},
	ui,
};

use super::{format_rate, format_timecode, next_rate, set_button_icon};
use crate::{EditorPolicy, ReplayScreen, host::with_state};

/// The speeds it plays at: long recordings are skimmed, so they go further
/// up than sound and pictures bear.
const RATES: &[f32] = &[0.5, 1.0, 2.0, 4.0, 8.0];
/// How long a stretch without output lasts with idle time cut short (ms of
/// the recording).
const IDLE_MS: f64 = 2_000.0;
/// Most the clock goes on by between two frames (ms): a view that was not
/// drawn meanwhile (its window covered, the machine asleep) goes on from where
/// it was.
const LAPSE_MS: f64 = 1_000.0;
/// Longest a playing view waits for its next frame (ms), so that none of its
/// waits reads as a lapse.
const WAIT_MS: f64 = LAPSE_MS / 2.0;
/// What is due within a frame (ms) is drawn on the next one.
const FRAME_MS: f64 = 16.0;

/// How far the track stands in from the timeline's ends (px, as all below):
/// what the largest knob reaches past it.
const INSET: f32 = 7.0;
/// The tallest bar, the gap between the bars and the track, and the track.
const BARS: f32 = 14.0;
const BARS_GAP: f32 = 3.0;
const TRACK: f32 = 3.0;
/// From one bar to the next, and how much of that parts them.
const PITCH: f32 = 4.0;
const PITCH_GAP: f32 = 1.0;
/// Least distance between two marks, and from the track's ends.
const APART: f32 = 6.0;
/// What a mark parts the track by.
const MARK: f32 = 2.0;
/// How near a mark the pointer is on it.
const REACH: f32 = 4.0;
/// Least room between the label over the pointer and the view's edges.
const TIP_EDGE: f32 = 6.0;

/// Where a recording is read from.
enum Source {
	/// A file's bytes, gzipped or not.
	File(Arc<[u8]>),
	/// The text of an open document.
	Text(Rope),
}

/// How far a [`ReadTask`] is.
enum Stage {
	/// Nothing is read yet.
	New(Source),
	/// Part of it is.
	Begun(Reading),
	/// All of it is, or it could not be.
	Done,
}

/// Reads a recording off the UI thread.
struct ReadTask {
	/// How far it is.
	stage: Stage,
	/// What plays meanwhile.
	plays: Option<Arc<Recording>>,
}

/// What a [`ReadTask`] read.
struct Read {
	/// The recording.
	recording: Recording,
	/// It [extends](Recording::extends) the one that plays.
	extends:   bool,
}

impl ReadTask {
	/// Reads on until `budget` is over; the recording, once all of it is read.
	fn read(&mut self, budget: &Budget) -> Result<Option<Read>, Error> {
		let mut reading = match std::mem::replace(&mut self.stage, Stage::Done) {
			Stage::New(Source::File(file)) => Reading::new(file)?,
			Stage::New(Source::Text(text)) => Reading::new(text.text(0..text.len()).into_owned())?,
			Stage::Begun(reading) => reading,
			Stage::Done => return Ok(None),
		};
		if !reading.read(|| budget.over())? {
			self.stage = Stage::Begun(reading);
			return Ok(None);
		}
		let recording = reading.finish()?;
		let plays = self.plays.take();
		let extends = plays.is_some_and(|plays| recording.extends(&plays));
		Ok(Some(Read { recording, extends }))
	}
}

impl Task for ReadTask {
	type Out = Result<Read, Error>;

	fn run(&mut self, budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		out.extend(self.read(budget).transpose());
		matches!(self.stage, Stage::Done)
	}
}

/// The moment shown and how it goes on.
struct Clock {
	/// The moment, in ms from the recording's start.
	at:        f64,
	/// The moment the viewer last went to: it plays on from there.
	from:      f64,
	/// When it last went on (document ms), while it plays.
	last:      Option<f64>,
	/// How many ms of the recording one of playing takes.
	rate:      f32,
	/// Stretches without output are cut to [`IDLE_MS`].
	skip_idle: bool,
}

impl Clock {
	/// The moment in whole ms: an event shows once its time has come.
	const fn ms(&self) -> u32 {
		self.at as u32
	}

	/// Goes to moment `ms`.
	const fn go(&mut self, ms: f64) {
		self.at = ms;
		self.from = ms;
	}

	/// Where playing leaves `still`, a stretch without output: its end, or
	/// sooner with idle time cut short. It is never cut before the viewer saw
	/// [`IDLE_MS`] of it, wherever in it they went.
	fn cut(&self, still: &Range<u32>) -> f64 {
		let end = f64::from(still.end);
		if self.skip_idle {
			end.min(self.from.max(still.start.into()) + IDLE_MS)
		} else {
			end
		}
	}

	/// The moment of `recording` that is `ms` of playing after the one shown,
	/// or before it where `ms` is less than 0: a stretch cut short counts what
	/// is played of it.
	fn by(&self, recording: &Recording, ms: f64) -> f64 {
		if !self.skip_idle {
			return self.at + ms;
		}
		let back = ms < 0.0;
		let (mut at, mut left) = (self.at, ms.abs());
		loop {
			let near = if back {
				(at.ceil() as u32).saturating_sub(1)
			} else {
				at as u32
			};
			let still = recording.still(near);
			let (start, end) = (f64::from(still.start), f64::from(still.end));
			let cut = end.min(start + IDLE_MS);
			at = at.min(cut);
			let (edge, next) = if back { (start, start) } else { (cut, end) };
			let played = (edge - at).abs();
			if left <= played {
				return at + left.copysign(ms);
			}
			if next <= 0.0 || next >= recording.duration().into() {
				return next;
			}
			left -= played;
			at = next;
		}
	}

	/// Goes on to document time `now` while it plays, pausing at the end of
	/// `recording`.
	fn advance(&mut self, recording: &Recording, now: f64) {
		let Some(last) = &mut self.last else {
			return;
		};
		let passed = (now - std::mem::replace(last, now)).clamp(0.0, LAPSE_MS);
		self.at += passed * f64::from(self.rate);
		let still = recording.still(self.ms());
		if self.at >= self.cut(&still) {
			self.at = self.at.max(still.end.into());
		}
		let end = f64::from(recording.duration());
		if self.at >= end {
			self.at = end;
			self.last = None;
		}
	}

	/// How long (ms) until playing `recording` shows something else: its next
	/// event, another second, the knob one pixel on, `pixel` ms of it.
	fn wait(&self, recording: &Recording, pixel: f64) -> f64 {
		let mut next = self.cut(&recording.still(self.ms()));
		for step in [1000.0, pixel] {
			next = next.min(((self.at / step).floor() + 1.0) * step);
		}
		((next - self.at) / f64::from(self.rate)).clamp(0.0, WAIT_MS)
	}
}

/// What the timeline draws ([`TimelinePainted`]).
#[derive(Default)]
struct Timeline {
	/// The recording, once read.
	recording: Option<Arc<Recording>>,
	/// The moment shown, from 0 at the start to 1 at the end.
	at:        f32,
	/// The moment pointed at, likewise.
	pointed:   Option<f32>,
	/// The pointer drags the knob.
	dragged:   bool,
}

/// Where the timeline's track runs: the same for what draws it and for what
/// reads the pointer on it.
#[derive(Clone, Copy)]
struct Track {
	/// Its left end.
	x:    f32,
	/// How long it is.
	w:    f32,
	/// The timeline's zoom, which its px constants are multiplied by.
	zoom: f32,
}

impl Track {
	/// The track in a timeline that fills `bounds` under `zoom`.
	fn of(bounds: Rect, zoom: f32) -> Self {
		let inset = INSET * zoom;
		Self { x: bounds.x + inset, w: 2.0f32.mul_add(-inset, bounds.w).max(1.0), zoom }
	}

	/// The x of moment `ms` of `recording`.
	fn x_of(self, recording: &Recording, ms: u32) -> f32 {
		self.w.mul_add(share(recording, ms.into()), self.x)
	}

	/// The moment of `recording` at `x`.
	fn ms_at(self, recording: &Recording, x: f32) -> u32 {
		let share = ((x - self.x) / self.w).clamp(0.0, 1.0);
		(f64::from(share) * f64::from(recording.duration())).round() as u32
	}

	/// The markers `recording` shows on the track, in order, each with its x.
	///
	/// One too near the last or an end has none, and is passed over by
	/// search: a recording may hold hundreds of thousands.
	fn marks(self, recording: &Recording) -> impl Iterator<Item = (f32, &Marker)> {
		let markers = recording.markers();
		let apart = (APART * self.zoom).max(1.0);
		let end = self.x + self.w - apart;
		let mut from = self.x + apart;
		std::iter::from_fn(move || {
			let passed = markers.partition_point(|marker| self.x_of(recording, marker.at) < from);
			let marker = markers.get(passed)?;
			let x = self.x_of(recording, marker.at);
			from = x + apart;
			(x <= end).then_some((x, marker))
		})
	}
}

/// How far into `recording` moment `ms` is, from 0 to 1.
fn share(recording: &Recording, ms: f64) -> f32 {
	let duration = f64::from(recording.duration().max(1));
	(ms / duration).clamp(0.0, 1.0) as f32
}

/// The timeline's colors: the bars ahead, the track, both of them up to the
/// pointer or passed, and the track up to the moment shown.
const TOKENS: [&str; 4] = ["--ed-av-bar", "--ed-av-track", "--ed-av-hover", "--ed-av-fill"];

/// Draws the timeline (`.ed-replay-scrub`).
struct TimelinePainted {
	/// What it draws.
	timeline: Rc<RefCell<Timeline>>,
	/// Its colors ([`TOKENS`]).
	tokens:   [VarColor; 4],
}

impl TimelinePainted {
	/// A painter of `timeline`.
	fn new(timeline: &Rc<RefCell<Timeline>>) -> Self {
		Self { timeline: Rc::clone(timeline), tokens: Default::default() }
	}
}

impl Painted for TimelinePainted {
	fn paint(&mut self, cx: &mut PaintCx<'_>) {
		let mut colors = [Rgba::TRANSPARENT; TOKENS.len()];
		for ((token, name), color) in self.tokens.iter_mut().zip(TOKENS).zip(&mut colors) {
			token.sync(cx.style, name);
			*color = token.get(Rgba::TRANSPARENT);
		}
		let [bar, empty, passed, fill] = colors;
		let timeline = self.timeline.borrow();
		let Some(recording) = &timeline.recording else {
			return;
		};
		let (bounds, zoom, scale) = (cx.content.raw(), cx.style.zoom(), cx.scale);
		let track = Track::of(bounds, zoom);
		let snap = |v: f32| (v * scale).round() / scale;
		let mut draw = |rect: Rect, radius: f32, color: Rgba| {
			if rect.w > 0.0 {
				cx.scene
					.fill(rect, Radii::all(radius), &gfx::Paint::Solid(color));
			}
		};
		let height = (BARS + BARS_GAP + TRACK) * zoom;
		let floor = snap(bounds.y + (bounds.h - height) / 2.0 + BARS * zoom);
		let line = floor + BARS_GAP * zoom;
		let end = track.x + track.w;
		let head = track.w.mul_add(timeline.at, track.x);

		let activity = recording.activity();
		let spans = activity.len() as f32 / track.w;
		let pitch = (PITCH * zoom).max(1.0);
		let start = snap(track.x);
		for index in 0..((end - start) / pitch).ceil() as usize {
			let x = pitch.mul_add(index as f32, start);
			let to = (x + pitch).min(end);
			let first = ((x - track.x).max(0.0) * spans) as usize;
			let after = (((to - track.x) * spans).ceil() as usize).min(activity.len());
			let most = activity[first.min(after)..after]
				.iter()
				.copied()
				.fold(0.0, f32::max);
			if most > 0.0 {
				let h = snap((most * BARS * zoom).max(1.0));
				let rect = Rect::new(x, floor - h, to - x - PITCH_GAP * zoom, h);
				draw(rect, zoom, if to <= head { passed } else { bar });
			}
		}

		let mut part = |from: f32, to: f32| {
			let reaches = [
				(end, empty),
				(
					timeline
						.pointed
						.map_or(from, |at| track.w.mul_add(at, track.x)),
					passed,
				),
				(head, fill),
			];
			for (reach, color) in reaches {
				let rect = Rect::new(from, line, to.min(reach) - from, TRACK * zoom);
				draw(rect, TRACK * zoom / 2.0, color);
			}
		};
		let mut from = track.x;
		for (mark, _) in track.marks(recording) {
			part(from, mark - MARK * zoom / 2.0);
			from = mark + MARK * zoom / 2.0;
		}
		part(from, end);

		let d = zoom
			* match (timeline.dragged, timeline.pointed) {
				(true, _) => 13.0,
				(_, Some(_)) => 11.0,
				_ => 8.0,
			};
		let middle = line + TRACK * zoom / 2.0;
		let knob = Rect::new(head - d / 2.0, middle - d / 2.0, d, d);
		draw(knob, d / 2.0, fill);
	}
}

/// Handle to a mounted [`ReplayView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplayHandle {
	/// `.ed-replay`.
	root: NodeId,
}

impl ReplayHandle {
	/// Mounts a [`ReplayView`] inside `parent`; `waker` wakes the window when
	/// a recording is read.
	pub fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> Self {
		ReplayView::mount(doc, parent, waker)
	}

	/// Wraps an already-mounted `.ed-replay` root node.
	#[must_use]
	pub const fn from_root(root: NodeId) -> Self {
		Self { root }
	}

	/// `.ed-replay`.
	#[must_use]
	pub const fn root(self) -> NodeId {
		self.root
	}

	/// Borrows the mounted [`ReplayView`].
	#[must_use]
	pub fn get(self, doc: &Document) -> Option<&ReplayView> {
		doc.state(self.root)
	}

	/// Borrows the mounted [`ReplayView`] mutably alongside `doc`.
	pub fn with<R>(
		self,
		doc: &mut Document,
		f: impl FnOnce(&mut Document, &mut ReplayView) -> R,
	) -> Option<R> {
		with_state::<ReplayView, R>(doc, self.root, f)
	}

	/// Goes on by a frame; see [`ReplayView::tick`].
	pub fn tick(self, doc: &mut Document) -> bool {
		self.with(doc, |doc, view| view.tick(doc)).unwrap_or(false)
	}

	/// Takes the view and the screen in it out of the document.
	pub fn unmount(self, doc: &mut Document) {
		if let Some(mut view) = doc.take_state::<ReplayView>(self.root) {
			view.close(doc);
			doc.remove(self.root);
		}
	}
}

/// What plays: the recording's player and the host's view of its terminal.
struct Playing {
	/// Writes the recording to its terminal.
	player: Player,
	/// Draws that terminal.
	screen: Box<dyn ReplayScreen>,
	/// Where the screen stands in the stage and how it is scaled.
	placed: Option<(Vec2, f32)>,
	/// The moment shown is still to be reached.
	behind: bool,
}

/// The terminal recording player (`Mode::Replay`; see the module docs).
pub struct ReplayView {
	/// `.ed-replay`.
	root:         NodeId,
	/// The room the screen has.
	stage:        NodeId,
	/// The host's screen as large as it is, placed in the stage.
	screen:       NodeId,
	bar:          NodeId,
	play_btn:     NodeId,
	time:         NodeId,
	total:        NodeId,
	scrub:        NodeId,
	tip:          NodeId,
	tip_time:     NodeId,
	tip_name:     NodeId,
	rate_btn:     NodeId,
	skip_btn:     NodeId,
	error_box:    NodeId,
	error_detail: NodeId,
	/// Wakes the window when a recording is read.
	waker:        Wake,
	/// The file shown or being read, unless it is a document's text.
	file:         Option<Arc<[u8]>>,
	/// The recording being read.
	reading:      Option<Handle<Result<Read, Error>>>,
	/// What plays, once read.
	playing:      Option<Playing>,
	/// The moment shown.
	clock:        Clock,
	/// Nobody saw it when it last ticked (its tab in the background).
	unseen:       bool,
	/// Where the pointer is on the timeline (its window x).
	pointer:      Option<f32>,
	/// What the timeline draws.
	timeline:     Rc<RefCell<Timeline>>,
	/// Whether the play button says Pause.
	shown_plays:  bool,
	/// The second the time says.
	shown_second: Option<u32>,
}

impl ReplayView {
	/// Mounts a [`ReplayView`] inside `parent`.
	fn mount(doc: &mut Document, parent: NodeId, waker: &Wake) -> ReplayHandle {
		let (mut stage, mut screen, mut bar, mut play_btn, mut time, mut total, mut scrub) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let (mut tip, mut tip_time, mut tip_name, mut rate_btn, mut skip_btn) = (
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
			NodeId::default(),
		);
		let (mut error_box, mut error_icon, mut error_detail) =
			(NodeId::default(), NodeId::default(), NodeId::default());
		let root = ui!(retain doc, parent =>
			<div class="ed-replay" tabindex="0" role="region" aria-label={Kind::Recording.label()}>
				<div ref={&mut stage} class="ed-replay-stage">
					<div ref={&mut screen} class="ed-replay-screen"/>
				</div>
				<div ref={&mut bar} class="ed-replay-bar ed-off">
					<button ref={&mut play_btn} class="icon-btn ed-replay-btn"/>
					<span class="ed-replay-time">
						<span ref={&mut time}/>
						<span ref={&mut total} class="ed-replay-total"/>
					</span>
					<div ref={&mut scrub} class="ed-replay-scrub" role="slider" aria-label={tr!("media_replay.position")} aria-valuemin="0">
						<div ref={&mut tip} class="ed-replay-tip" aria-hidden="true">
							<span ref={&mut tip_time} class="ed-replay-tip-time"/>
							<span ref={&mut tip_name} class="ed-replay-tip-name"/>
						</div>
					</div>
					<button ref={&mut rate_btn} class="ed-replay-rate" title={tr!("media_replay.speed")}/>
					<button ref={&mut skip_btn} class="icon-btn ed-replay-btn" title={tr!("media_replay.skip_idle")} aria-label={tr!("media_replay.skip_idle")} aria-pressed="false"/>
				</div>
				<div ref={&mut error_box} class="ed-av-error ed-off" role="alert">
					<span ref={&mut error_icon} class="ed-av-error-ic"/>
					<div class="ed-av-error-t">{tr!("media_replay.error")}</div>
					<div ref={&mut error_detail} class="ed-av-error-s"/>
				</div>
			</div>
		);
		decorative_icon(doc, Icon::FastForward, skip_btn);
		decorative_icon(doc, Icon::Warn, error_icon);

		// Read-only, so that the standard Copy and Select All reach the view: it
		// takes no text, so its keys are plain keys and a phone's keyboard stays
		// away.
		doc.set_edit_context(root, Some(EditContext { multiline: true, read_only: true }));
		doc.set_text_input(root, false);
		doc.on(root, EventKind::BeforeInput, move |doc, ev| on_command(doc, root, ev));
		doc.on(root, EventKind::KeyDown, move |doc, ev| on_key(doc, root, ev));
		// The keys stay with the view, whatever in it is clicked.
		for part in [stage, bar] {
			doc.on(part, EventKind::PointerDown, move |doc, ev| {
				if ev.button == PointerButton::Primary {
					ev.keep_focus();
					doc.focus(root);
				}
			});
		}
		doc.on(scrub, EventKind::PointerDown, move |doc, ev| on_scrub_down(doc, root, ev));
		doc.on(scrub, EventKind::PointerMove, move |doc, ev| on_scrub_move(doc, root, ev));
		doc.on(scrub, EventKind::PointerUp, move |doc, ev| on_scrub_up(doc, root, ev));
		doc.on(scrub, EventKind::PointerCancel, move |doc, _| on_scrub_leave(doc, root, true));
		doc.on(scrub, EventKind::PointerLeave, move |doc, _| on_scrub_leave(doc, root, false));
		let on_click = |doc: &mut Document, button: NodeId, act: fn(&mut Self, &mut Document)| {
			doc.on(button, EventKind::Click, move |doc, _| {
				ReplayHandle { root }.with(doc, |doc, view| act(view, doc));
			});
		};
		on_click(doc, play_btn, Self::toggle);
		on_click(doc, rate_btn, Self::cycle_rate);
		on_click(doc, skip_btn, Self::toggle_skip);

		let timeline = Rc::new(RefCell::new(Timeline::default()));
		doc.set_painted(scrub, TimelinePainted::new(&timeline));
		let clock = Clock {
			at:        0.0,
			from:      0.0,
			last:      None,
			rate:      1.0,
			skip_idle: false,
		};
		doc.set_text(rate_btn, &format_rate(clock.rate));
		let view = Self {
			root,
			stage,
			screen,
			bar,
			play_btn,
			time,
			total,
			scrub,
			tip,
			tip_time,
			tip_name,
			rate_btn,
			skip_btn,
			error_box,
			error_detail,
			waker: waker.clone(),
			file: None,
			reading: None,
			playing: None,
			clock,
			unseen: false,
			pointer: None,
			timeline,
			shown_plays: false,
			shown_second: None,
		};
		view.name_play(doc);
		doc.set_state(root, view);
		ReplayHandle { root }
	}

	/// Gives the view keyboard focus.
	pub fn focus(&self, doc: &mut Document) {
		doc.focus(self.root);
	}

	/// Shows the recording in `file`, gzipped or not: read off the UI thread,
	/// then paused at its start, or at the moment shown of the one it takes
	/// the place of. One that has only grown since goes on in the same screen,
	/// with what was scrolled to and selected there. Cheap when it is shown
	/// already.
	pub fn show(&mut self, file: &Arc<[u8]>) {
		if self
			.file
			.as_ref()
			.is_some_and(|shown| Arc::ptr_eq(shown, file))
		{
			return;
		}
		self.file = Some(Arc::clone(file));
		self.read(Source::File(Arc::clone(file)));
	}

	/// Shows the recording written in `text`, as [`Self::show`] does a file's,
	/// read again at every call.
	pub fn show_text(&mut self, text: &Rope) {
		self.file = None;
		self.read(Source::Text(text.snapshot()));
	}

	/// Reads `source` off the UI thread; what was being read is dropped.
	fn read(&mut self, source: Source) {
		let playing = self.playing.as_ref();
		let plays = playing.map(|playing| Arc::clone(playing.player.recording()));
		let task = ReadTask { stage: Stage::New(source), plays };
		self.reading = Some(work::spawn(task, self.waker.clone()));
	}

	/// Goes on by a frame, before it is laid out: takes in a recording that
	/// was read, plays on and draws the moment. True when it needs the next
	/// frame; it asks for later ones itself.
	pub fn tick(&mut self, doc: &mut Document) -> bool {
		// The moments under a held knob stay where they are until it is let go.
		let held = self.holds(doc);
		if let Some(reading) = self.reading.as_ref().filter(|_| !held) {
			let mut read = None;
			let done = reading.drain(|recording| read = Some(recording));
			if done || read.is_some() {
				self.reading = None;
			} else {
				#[cfg(wasm)]
				work::drive(doc);
			}
			if let Some(recording) = read {
				self.open(doc, recording);
			}
		}
		let Some(playing) = &mut self.playing else {
			return self.reading.is_some();
		};
		let Playing { player, screen, behind, .. } = playing;
		let recording = Arc::clone(player.recording());
		self.unseen = !doc.rendered(self.root);
		if self.unseen || held {
			// It goes on once it is seen again, or the knob let go.
			self.clock.last = self.clock.last.map(|_| doc.now);
		} else {
			self.clock.advance(&recording, doc.now);
		}
		player.set_theme(screen.theme(doc));
		player.seek(self.clock.ms());
		let step = player.step();
		*behind = step.more;
		let mut more = step.more | screen.tick(doc, step);
		self.sync(doc, &recording);
		if self.clock.last.is_some() && !self.unseen {
			let track = doc.box_size(self.scrub).w.max(1.0) * doc.scale;
			let pixel = f64::from(recording.duration().max(1)) / f64::from(track);
			let wait = self.clock.wait(&recording, pixel);
			let paced = doc.frame_policy().next_tick(AnimClass::Repaint, doc.now);
			if wait <= FRAME_MS && paced.is_none() {
				more = true;
			} else {
				// On whole ms: asked for again by a frame in between, it is one
				// request still.
				let due = (doc.now + wait).ceil();
				doc.wake_at(paced.map_or(due, |at| at.max(due)));
			}
		}
		more || self.reading.is_some() && !held
	}

	/// Places the screen once the frame is laid out: in the middle of the
	/// stage, scaled down whole where that has less room.
	pub fn fit(&mut self, doc: &mut Document) {
		if self.unseen && self.clock.last.is_some() && doc.rendered(self.root) {
			doc.wake_at(doc.now);
		}
		let Some(playing) = &mut self.playing else {
			return;
		};
		playing.screen.fit(doc);
		let (room, size) = (doc.box_size(self.stage), doc.box_size(self.screen));
		if room.w <= 0.0 || room.h <= 0.0 || size.w <= 0.0 || size.h <= 0.0 {
			return;
		}
		let scale = (room.w / size.w).min(room.h / size.h).min(1.0);
		// On whole device pixels: text at its own size stays sharp.
		let middle = |room: f32, size: f32| {
			let start = size.mul_add(-scale, room) / 2.0;
			(start * doc.scale).round() / doc.scale
		};
		let at = Vec2::new(middle(room.w, size.w), middle(room.h, size.h));
		if playing.placed != Some((at, scale)) {
			playing.placed = Some((at, scale));
			doc.style(self.screen)
				.set(P::Transform, [Transform::translate(at.x, at.y), Transform::scale(scale)]);
		}
	}

	/// Whether the pointer holds the knob: nothing read is taken in meanwhile.
	///
	/// Another button pressed while it is held takes the pointer over, and the
	/// timeline hears of no release.
	pub(crate) fn holds(&mut self, doc: &mut Document) -> bool {
		if doc.input().pressed() == Some(PointerButton::Primary) {
			return self.timeline.borrow().dragged;
		}
		if std::mem::take(&mut self.timeline.borrow_mut().dragged) {
			self.point(doc, None);
		}
		false
	}

	/// Whether a recording is being read.
	pub const fn reading(&self) -> bool {
		self.reading.is_some()
	}

	/// Whether the recording was read (or could not be) and shows its moment.
	pub fn settled(&self) -> bool {
		self.reading.is_none() && self.playing.as_ref().is_none_or(|playing| !playing.behind)
	}

	/// What the toolbar says of the recording: `"100 × 30 · 02:14"`.
	pub fn summary(&self) -> String {
		self.playing.as_ref().map_or_default(|playing| {
			let recording = playing.player.recording();
			let (cols, rows) = recording.size();
			let duration = format_timecode(f64::from(recording.duration()) / 1000.0);
			format!("{cols} × {rows} · {duration}")
		})
	}

	/// Runs `command` (Copy, Select All) on the screen; whether it did.
	pub fn command(&self, doc: &mut Document, command: EditCommand) -> bool {
		self
			.playing
			.as_ref()
			.is_some_and(|playing| playing.screen.command(doc, command))
	}

	/// Stops playing.
	pub const fn pause(&mut self) {
		self.clock.last = None;
	}

	/// Takes in what reading the file came to: what plays goes on in its screen
	/// when it has only grown, and gives way to any other recording.
	fn open(&mut self, doc: &mut Document, read: Result<Read, Error>) {
		let read = match (read, &mut self.playing) {
			(Ok(Read { recording, extends: true }), Some(playing)) => {
				let recording = Arc::new(recording);
				playing.player.extend(Arc::clone(&recording));
				self.measure(doc, recording);
				return;
			},
			(read, _) => read.map(|read| read.recording),
		};
		self.close(doc);
		let mount = doc
			.context::<EditorPolicy>(self.root)
			.and_then(|policy| policy.replay.clone());
		let error = match (read, mount) {
			(Ok(recording), Some(mount)) => {
				let recording = Arc::new(recording);
				let end = f64::from(recording.duration());
				self.clock.at = self.clock.at.min(end);
				self.clock.from = self.clock.from.min(end);
				self.measure(doc, Arc::clone(&recording));
				let player = Player::new(recording, Theme::default());
				let screen = mount(doc, self.screen, Rc::clone(player.terminal()));
				self.playing = Some(Playing { player, screen, placed: None, behind: true });
				None
			},
			(Ok(_), None) => {
				tracing::warn!("this view's host shows no terminals to replay in");
				Some(String::new())
			},
			(Err(error), _) => Some(error.to_string()),
		};
		doc.toggle_class(self.bar, "ed-off", error.is_some());
		doc.toggle_class(self.error_box, "ed-off", error.is_none());
		doc.set_text(self.error_detail, &error.unwrap_or_default());
	}

	/// Lays the timeline out for `recording` and says how long it is.
	fn measure(&mut self, doc: &mut Document, recording: Arc<Recording>) {
		let duration = recording.duration();
		doc.set_attr(self.scrub, "aria-valuemax", duration / 1000);
		let total = format_timecode(f64::from(duration) / 1000.0);
		doc.set_text(self.total, &format!("/ {total}"));
		self.timeline.borrow_mut().recording = Some(recording);
		doc.mark_paint(self.scrub);
		// The pointer rests on another moment now.
		if self.pointer.is_some() {
			self.point(doc, self.pointer);
		}
	}

	/// Takes the screen shown out of the document.
	fn close(&mut self, doc: &mut Document) {
		if let Some(playing) = self.playing.take() {
			playing.screen.unmount(doc);
		}
		self.shown_second = None;
		self.timeline.borrow_mut().recording = None;
		self.point(doc, None);
	}

	/// Shows the moment on the bar, where it changed.
	fn sync(&mut self, doc: &mut Document, recording: &Recording) {
		let plays = self.clock.last.is_some();
		if self.shown_plays != plays {
			self.shown_plays = plays;
			self.name_play(doc);
		}
		let at = share(recording, self.clock.at);
		if std::mem::replace(&mut self.timeline.borrow_mut().at, at) != at {
			doc.mark_paint(self.scrub);
		}
		let second = self.clock.ms() / 1000;
		if self.shown_second.replace(second) != Some(second) {
			let time = format_timecode(second.into());
			doc.set_attr(self.scrub, "aria-valuenow", second);
			doc.set_attr(self.scrub, "aria-valuetext", time.clone());
			doc.set_text(self.time, &time);
			doc.mark_paint(self.scrub);
		}
	}

	/// Names the play button for what it does next.
	fn name_play(&self, doc: &mut Document) {
		let (icon, name) = if self.shown_plays {
			(Icon::Pause, tr!("media_replay.pause"))
		} else {
			(Icon::Play, tr!("media_replay.play"))
		};
		set_button_icon(doc, self.play_btn, icon);
		doc.set_attr(self.play_btn, "title", name.clone());
		doc.set_attr(self.play_btn, "aria-label", name);
	}

	/// Plays, from the start again at the end, or pauses.
	fn toggle(&mut self, doc: &mut Document) {
		let Some(playing) = &self.playing else {
			return;
		};
		if self.clock.last.take().is_none() {
			if self.clock.at >= f64::from(playing.player.recording().duration()) {
				self.clock.go(0.0);
			}
			self.clock.last = Some(doc.now);
		}
		doc.wake_at(doc.now);
	}

	/// Shows moment `ms`, and plays on from there if it plays.
	fn seek(&mut self, doc: &mut Document, ms: f64) {
		if let Some(playing) = &self.playing {
			let end = f64::from(playing.player.recording().duration());
			self.clock.go(ms.clamp(0.0, end));
			doc.wake_at(doc.now);
		}
	}

	/// Goes on by `ms` of playing, or back where that is less than 0.
	fn seek_by(&mut self, doc: &mut Document, ms: f64) {
		if let Some(playing) = &self.playing {
			let to = self.clock.by(playing.player.recording(), ms);
			self.seek(doc, to);
		}
	}

	/// Pauses at the next change, or `back` at the previous one.
	fn step(&mut self, doc: &mut Document, back: bool) {
		let Some(playing) = &self.playing else {
			return;
		};
		let recording = playing.player.recording();
		let still = recording.still(self.clock.ms());
		let to = if back {
			recording.still(still.start.saturating_sub(1)).start
		} else {
			still.end
		};
		self.pause();
		self.seek(doc, to.into());
	}

	/// Goes to the next marker or the end, or `back` to the previous one or the
	/// start.
	fn skip(&mut self, doc: &mut Document, back: bool) {
		let Some(playing) = &self.playing else {
			return;
		};
		let recording = playing.player.recording();
		let markers = recording.markers();
		let at = self.clock.ms();
		let to = if back {
			// While it plays, twice within a second goes to the one before.
			let before = if self.clock.last.is_some() {
				at.saturating_sub((1000.0 * self.clock.rate) as u32)
			} else {
				at
			};
			let passed = markers.partition_point(|marker| marker.at < before);
			passed.checked_sub(1).map_or(0, |index| markers[index].at)
		} else {
			let passed = markers.partition_point(|marker| marker.at <= at);
			markers
				.get(passed)
				.map_or_else(|| recording.duration(), |marker| marker.at)
		};
		self.seek(doc, to.into());
	}

	/// Plays at the next speed.
	fn cycle_rate(&mut self, doc: &mut Document) {
		self.clock.rate = next_rate(RATES, self.clock.rate);
		doc.set_text(self.rate_btn, &format_rate(self.clock.rate));
		doc.wake_at(doc.now);
	}

	/// Cuts idle time short from now on, or no longer.
	fn toggle_skip(&mut self, doc: &mut Document) {
		let on = !self.clock.skip_idle;
		self.clock.skip_idle = on;
		doc.toggle_class(self.skip_btn, "on", on);
		doc.set_attr(self.skip_btn, "aria-pressed", if on { "true" } else { "false" });
		doc.wake_at(doc.now);
	}

	/// The moment under window `x` on the timeline: a marker's where the
	/// pointer is on its mark.
	fn moment(&self, doc: &mut Document, x: f32) -> Option<u32> {
		let track = self.track(doc);
		let timeline = self.timeline.borrow();
		let recording = timeline.recording.as_ref()?;
		let on = track
			.marks(recording)
			.map(|(mark, marker)| ((mark - x).abs(), marker.at))
			.filter(|&(away, _)| away <= REACH * track.zoom)
			.min_by(|a, b| a.0.total_cmp(&b.0));
		Some(on.map_or_else(|| track.ms_at(recording, x), |(_, at)| at))
	}

	/// The timeline's track, in window px.
	fn track(&self, doc: &mut Document) -> Track {
		let zoom = doc.zoom_of(self.scrub).factor();
		Track::of(doc.rect_now(self.scrub).raw(), zoom)
	}

	/// Points out the moment under window `x` on the timeline, the label over it
	/// saying its time and the marker it comes after; `None`: none.
	fn point(&mut self, doc: &mut Document, x: Option<f32>) -> Option<u32> {
		self.pointer = x;
		let at = x.and_then(|x| self.moment(doc, x));
		let recording = self.timeline.borrow().recording.clone();
		let pointed = recording.as_ref().zip(at);
		self.timeline.borrow_mut().pointed =
			pointed.map(|(recording, at)| share(recording, at.into()));
		doc.mark_paint(self.scrub);
		doc.toggle_class(self.tip, "on", pointed.is_some());
		let (recording, at) = pointed?;
		let markers = recording.markers();
		let name = markers
			.partition_point(|marker| marker.at <= at)
			.checked_sub(1)
			.map_or("", |last| &markers[last].label);
		doc.set_text(self.tip_time, &format_timecode(f64::from(at) / 1000.0));
		doc.set_text(self.tip_name, name);
		// Lays the label out with that text, which its place takes the width of.
		let track = self.track(doc);
		let (view, scrub) = (doc.rect_now(self.root).raw(), doc.rect_now(self.scrub).raw());
		let edge = TIP_EDGE * track.zoom;
		let width = doc.box_size(self.tip).w;
		let last = (view.x + view.w - edge - width).max(view.x + edge);
		let x = (track.x_of(recording, at) - width / 2.0).clamp(view.x + edge, last);
		doc.style(self.tip)
			.set(P::Left, Length::Px((x - scrub.x) / track.zoom));
		Some(at)
	}
}

/// Runs `f` on the view at `root`.
fn with_view(doc: &mut Document, root: NodeId, f: impl FnOnce(&mut Document, &mut ReplayView)) {
	with_state::<ReplayView, _>(doc, root, f);
}

/// Copy, Cut (which copies) and Select All go to the screen; nothing here is
/// typed into.
fn on_command(doc: &mut Document, root: NodeId, ev: &mut Event) {
	let Some(input) = &ev.before_input else {
		return;
	};
	if let &BeforeInput::Command(command) = input {
		let command = match command {
			EditCommand::Cut => EditCommand::Copy,
			other => other,
		};
		with_view(doc, root, |doc, view| {
			view.command(doc, command);
		});
	}
	ev.prevent();
}

/// The player's keys (see the module docs).
fn on_key(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if ev.mods.primary || ev.mods.alt || ev.mods.secondary {
		return;
	}
	// Space presses the button Tab went to.
	let on_button = ev.target != root;
	let act: fn(&mut ReplayView, &mut Document) = match ev.key.map(Key::lowercase) {
		Some(Key::Space) if on_button => return,
		Some(Key::Space | Key::Char('k')) => ReplayView::toggle,
		Some(Key::Left) => |view, doc| view.seek_by(doc, -5_000.0),
		Some(Key::Right) => |view, doc| view.seek_by(doc, 5_000.0),
		Some(Key::Char('j')) => |view, doc| view.seek_by(doc, -10_000.0),
		Some(Key::Char('l')) => |view, doc| view.seek_by(doc, 10_000.0),
		Some(Key::Char(',')) => |view, doc| view.step(doc, true),
		Some(Key::Char('.')) => |view, doc| view.step(doc, false),
		Some(Key::Char('[')) => |view, doc| view.skip(doc, true),
		Some(Key::Char(']')) => |view, doc| view.skip(doc, false),
		Some(Key::Home) => |view, doc| view.seek(doc, 0.0),
		Some(Key::End) => |view, doc| view.seek(doc, f64::INFINITY),
		_ => return,
	};
	with_view(doc, root, |doc, view| act(view, doc));
	ev.prevent();
	ev.stop();
}

/// Takes the knob to the pointer.
fn on_scrub_down(doc: &mut Document, root: NodeId, ev: &mut Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	// A finger that rests on the knob goes on holding it: no menu opens.
	ev.prevent();
	let (x, target) = (ev.x, ev.current);
	with_view(doc, root, |doc, view| {
		let Some(at) = view.point(doc, Some(x)) else {
			return;
		};
		doc.set_pointer_capture(target);
		view.timeline.borrow_mut().dragged = true;
		view.seek(doc, at.into());
	});
}

/// Points out the moment under the pointer; a drag shows it.
fn on_scrub_move(doc: &mut Document, root: NodeId, ev: &Event) {
	let x = ev.x;
	with_view(doc, root, |doc, view| {
		let held = view.holds(doc);
		if let Some(at) = view.point(doc, Some(x)).filter(|_| held) {
			view.seek(doc, at.into());
		}
	});
}

/// Lets go of the knob. A finger lifted points at nothing any more, nor does
/// a pointer that let go beside the timeline.
fn on_scrub_up(doc: &mut Document, root: NodeId, ev: &Event) {
	let (touch, at) = (ev.pointer.kind == PointerType::Touch, Vec2::new(ev.x, ev.y));
	with_view(doc, root, |doc, view| {
		if std::mem::take(&mut view.timeline.borrow_mut().dragged) {
			doc.release_pointer_capture();
			doc.mark_paint(view.scrub);
			doc.wake_at(doc.now);
		}
		if touch || !doc.rect_now(view.scrub).raw().contains(at) {
			view.point(doc, None);
		}
	});
}

/// The pointer left the timeline, or a drag was `canceled`.
fn on_scrub_leave(doc: &mut Document, root: NodeId, canceled: bool) {
	with_view(doc, root, |doc, view| {
		if canceled && std::mem::take(&mut view.timeline.borrow_mut().dragged) {
			doc.release_pointer_capture();
			doc.wake_at(doc.now);
		}
		if !view.timeline.borrow().dragged {
			view.point(doc, None);
		}
	});
}
