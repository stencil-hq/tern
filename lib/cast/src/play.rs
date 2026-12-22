//! Playing a [`Recording`] into a terminal.
//!
//! A screen is the sum of everything written before it, so going back means
//! starting from an earlier screen and writing again what followed. The
//! recording's keyframes are such screens, but it may hold only one, at its
//! start. The player keeps more on its way ([`Checkpoint`]), so that any
//! moment it has passed is a short way from one of them.

#[cfg(test)]
mod tests;

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use stencil_term::{
	Config, Corrupt, Inbox, RelayedBlob, Screen, Silent, SurfaceClock, Terminal, Theme,
};
use web_time::Instant;

use crate::{Recording, config, read::Held};

/// How long one [`Player::step`] writes before it leaves the rest to the
/// next: as long as a terminal parses a flood of live output before it lets
/// a frame through, about half a 60 Hz one.
const STEP: Duration = Duration::from_millis(8);
/// Least output between two checkpoints, in bytes: what a terminal parses in
/// a few milliseconds.
const APART: usize = 256 << 10;
/// How many times its own size in output a checkpoint is worth: together
/// they hold a quarter of the recording at most.
const WORTH: usize = 4;

/// What a [`Player::step`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
	/// The terminal shows another screen, not the last one written on:
	/// whatever its host keeps about the last (what it drew, where a view
	/// was scrolled to) starts over.
	pub replaced: bool,
	/// The terminal changed: draw it.
	pub changed:  bool,
	/// The moment sought is still ahead: step again.
	pub more:     bool,
}

/// Plays a [`Recording`] into a terminal it owns.
///
/// [`Player::seek`] names the moment to show and [`Player::step`] works
/// towards it a few milliseconds at a time, so that no seek holds up the
/// thread drawing it, however long the recording.
pub struct Player {
	/// What it plays.
	recording:   Arc<Recording>,
	/// How its screens are made.
	config:      Config,
	/// The terminal the recording is written to.
	term:        Rc<RefCell<Terminal>>,
	/// What the terminal has yet to take in.
	inbox:       Inbox,
	/// The event written next.
	next:        usize,
	/// How many of the recording's bytes were written: not all that the last
	/// event holds when it gained some since ([`Player::extend`]).
	written:     usize,
	/// The moment sought.
	at:          u32,
	/// The moment by which time alone, with no event, had changed the screen (a
	/// synchronized update nobody ended timed out): it was another before.
	lapsed:      Option<u32>,
	/// The screens kept on the way, in order.
	checkpoints: Vec<Checkpoint>,
	/// Least output between two of them ([`APART`]).
	least:       usize,
	/// Output to pass before trying to keep the next: the last one tried was
	/// worth this much.
	apart:       usize,
}

/// A screen kept to start from again.
struct Checkpoint {
	/// The event written next.
	next:    usize,
	/// The screen ([`Screen::save_live`]).
	screen:  Vec<u8>,
	/// Its scrollback ([`Screen::save_history`]).
	history: Vec<u8>,
	/// The images its surfaces name, held once however many checkpoints name
	/// them.
	blobs:   Vec<RelayedBlob>,
}

impl Checkpoint {
	/// `screen` before event `next` is written to it.
	fn of(screen: &Screen, next: usize) -> Self {
		Self {
			next,
			screen: screen.save_live(),
			history: screen.save_history(),
			blobs: screen.surface_blobs(),
		}
	}

	/// How much output there is to pass before it, for its size.
	const fn worth(&self) -> usize {
		(self.screen.len() + self.history.len()).saturating_mul(WORTH)
	}

	/// The screen again.
	fn screen(&self, config: Config) -> Result<Screen, Corrupt> {
		let mut screen = Screen::restore(&self.screen, config)?;
		screen.restore_history(&self.history)?;
		Ok(screen)
	}
}

impl Player {
	/// A player at the start of `recording`, its terminal still blank, in the
	/// colors of `theme`.
	pub fn new(recording: Arc<Recording>, theme: Theme) -> Self {
		let config = config(&theme);
		let inbox = Inbox::new();
		let screen = blank(&recording, &config);
		let term = Terminal::remote(screen, Silent, &inbox);
		Self {
			recording,
			config,
			term: Rc::new(RefCell::new(term)),
			inbox,
			next: 0,
			written: 0,
			at: 0,
			lapsed: None,
			checkpoints: Vec::new(),
			least: APART,
			apart: APART,
		}
	}

	/// The recording it plays.
	pub const fn recording(&self) -> &Arc<Recording> {
		&self.recording
	}

	/// Goes on with `recording`, which is the one it plays and what was recorded
	/// since ([`Recording::extends`]): the terminal stays as it is, as do the
	/// screens kept on the way.
	pub fn extend(&mut self, recording: Arc<Recording>) {
		let last = std::mem::replace(&mut self.recording, recording);
		let count = last.count();
		if self.recording.offset(count) > last.offset(count) {
			// The last event gained output of its own moment: a screen kept after
			// it lacks that.
			self
				.checkpoints
				.pop_if(|checkpoint| checkpoint.next == count);
		}
	}

	/// The terminal it plays into: the same one as long as the player lives,
	/// for its host to draw and to scroll and select in.
	pub const fn terminal(&self) -> &Rc<RefCell<Terminal>> {
		&self.term
	}

	/// Makes `ms` the moment to show; [`Player::step`] goes there.
	pub const fn seek(&mut self, ms: u32) {
		self.at = ms;
	}

	/// The moment sought last.
	pub const fn at(&self) -> u32 {
		self.at
	}

	/// Shows the recording in the colors of `theme` from now on, but for those
	/// its program chose.
	pub fn set_theme(&mut self, theme: Theme) {
		if self.config.theme != theme {
			self.config.theme = theme;
			self.term.borrow_mut().screen_mut().set_theme_beneath(theme);
		}
	}

	/// Goes on towards the moment sought, for a few milliseconds.
	pub fn step(&mut self) -> Step {
		self.step_for(STEP)
	}

	/// Goes on towards the moment sought, for `time` and by one event at least:
	/// a step gets on however slow the machine is.
	fn step_for(&mut self, time: Duration) -> Step {
		let started = Instant::now();
		let due = self.recording.due(self.at);
		let mut step = Step { replaced: self.start(due), ..Step::default() };
		loop {
			step.more = self.next < due || self.gained() || self.term.borrow().backlogged();
			if !step.more || (step.changed && started.elapsed() >= time) {
				break;
			}
			step.changed = true;
			step.replaced |= self.write();
			self.keep();
		}
		let mut term = self.term.borrow_mut();
		if !step.more && pass(&mut term, self.at) {
			self.lapsed = Some(self.at);
			step.changed = true;
		}
		step.changed |= step.replaced;
		if step.changed {
			// Dropped: they are news of another time, for its own window.
			drop(term.events());
			// Clicks and the wheel are the viewer's, not the program's.
			term.set_local_navigation(true);
		}
		step
	}

	/// Starts from the latest screen at or before the first `due` events'
	/// end when that is nearer than going on from here; true when it shows
	/// one.
	fn start(&mut self, due: usize) -> bool {
		let kept = self
			.checkpoints
			.partition_point(|checkpoint| checkpoint.next <= due)
			.checked_sub(1)
			.map(|index| &self.checkpoints[index]);
		let checkpoint = kept.map_or(0, |checkpoint| checkpoint.next);
		let keyframe = self.recording.keyframe(due).map_or(0, |index| index + 1);
		let passed = self.next > due || self.lapsed.is_some_and(|lapsed| self.at < lapsed);
		if !passed && checkpoint.max(keyframe) <= self.next {
			return false;
		}
		if keyframe > checkpoint {
			self.next = keyframe - 1;
			// What the last screen has left to take in goes with it.
			self.show(blank(&self.recording, &self.config), 0);
			return self.write();
		}
		let mut blobs = Vec::new();
		let screen = match kept {
			Some(kept) => {
				blobs.clone_from(&kept.blobs);
				self.restored(kept.screen(self.config.clone()))
			},
			None => blank(&self.recording, &self.config),
		};
		self.next = checkpoint;
		let at = checkpoint
			.checked_sub(1)
			.map_or(0, |last| self.recording.time(last));
		self.show(screen, at);
		for blob in blobs {
			self.inbox.push_blob(blob);
		}
		self.term.borrow_mut().pump();
		true
	}

	/// Whether the last event written holds more by now.
	fn gained(&self) -> bool {
		self.written < self.recording.offset(self.next)
	}

	/// Writes the rest of the last event or else the next one; true when it
	/// replaced the screen.
	fn write(&mut self) -> bool {
		if self.term.borrow().backlogged() {
			self.term.borrow_mut().pump();
			return false;
		}
		if self.gained() {
			let end = self.recording.offset(self.next);
			self
				.inbox
				.push_bytes(self.recording.held(self.written..end));
			self.written = end;
			self.term.borrow_mut().pump();
			return false;
		}
		let (at, event) = self.recording.event(self.next);
		self.next += 1;
		self.written = self.recording.offset(self.next);
		self.lapsed = None;
		match event {
			Held::Output(bytes) => {
				let mut term = self.term.borrow_mut();
				pass(&mut term, at);
				self.inbox.push_bytes(bytes);
				term.pump();
				false
			},
			Held::Resize(cols, rows) => {
				let mut term = self.term.borrow_mut();
				pass(&mut term, at);
				term.resize(cols, rows);
				false
			},
			Held::Keyframe(bytes) => {
				let screen = self.restored(Screen::restore_public(&bytes, self.config.clone()));
				self.show(screen, at);
				true
			},
		}
	}

	/// A screen brought back, or a blank one should it not come back: keyframes
	/// were tried as the recording was read.
	fn restored(&self, screen: Result<Screen, Corrupt>) -> Screen {
		screen.unwrap_or_else(|error| {
			tracing::warn!(%error, "recorded screen not restored");
			blank(&self.recording, &self.config)
		})
	}

	/// Shows `screen`, as it was `at` ms from the start with every event before
	/// the next one written, in place of the last.
	fn show(&mut self, screen: Screen, at: u32) {
		self.written = self.recording.offset(self.next);
		self.inbox = Inbox::new();
		let mut term = self.term.borrow_mut();
		let cell = term.screen().cell_size();
		let (cols, rows) = (screen.cols(), screen.rows());
		*term = Terminal::remote(screen, Silent, &self.inbox);
		pass(&mut term, at);
		term.resize_pixels(cols, rows, cell);
		self.lapsed = None;
	}

	/// Keeps the screen as a checkpoint when enough was written since the last
	/// place to start from, and output can go on from a copy of it.
	fn keep(&mut self) {
		let here = self.recording.offset(self.next);
		let index = self
			.checkpoints
			.partition_point(|checkpoint| checkpoint.next <= self.next);
		let (before, after) = self.checkpoints.split_at(index);
		let last = before.last().map_or(0, |checkpoint| checkpoint.next);
		let keyframe = self
			.recording
			.keyframe(self.next)
			.map_or(0, |index| index + 1);
		let passed = here - self.recording.offset(last.max(keyframe));
		// The next one stays worth its size, too.
		let room = after.first().is_none_or(|checkpoint| {
			self.recording.offset(checkpoint.next) - here >= checkpoint.worth().max(self.least)
		});
		if passed < self.apart || !room {
			return;
		}
		let term = self.term.borrow();
		let screen = term.screen();
		// A copy knows neither when a synchronized update began nor of more than
		// one cursor.
		if term.backlogged()
			|| self.gained()
			|| screen.mid_sequence()
			|| screen.synchronized()
			|| !screen.can_save_live()
			|| !screen.extra_cursors().is_empty()
		{
			return;
		}
		let checkpoint = Checkpoint::of(screen, self.next);
		drop(term);
		self.apart = checkpoint.worth().max(self.least);
		if passed >= checkpoint.worth() {
			self.checkpoints.insert(index, checkpoint);
		}
	}
}

/// Lets time go on to `ms` in `term`; true when that alone changed what it
/// shows.
fn pass(term: &mut Terminal, ms: u32) -> bool {
	term.set_surface_clock(SurfaceClock::Recorded(ms));
	term.pump()
}

/// The blank screen `recording` starts with.
fn blank(recording: &Recording, config: &Config) -> Screen {
	let (cols, rows) = recording.size();
	Screen::with_config(cols, rows, config.clone())
}
