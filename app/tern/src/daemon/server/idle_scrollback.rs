//! Idle panes give up their oldest scrollback to save memory (Settings ›
//! Terminal › Scrolling › Idle scrollback limit; off by default).
//!
//! The daemon alone decides, at its idle scan ([`super::SCAN_EVERY`]), and
//! syncs the pane's mirrors afresh, as after a renumbering: each takes the
//! screen and pages in what scrollback is left. A pane is idle once all of
//! these are as long ago as the setting says:
//!
//! - its program last wrote,
//! - it last took input, typed, pasted, or sent by a script or plugin,
//! - a window last kept it whole ([`Client::keeps`]): showed it, or held it out
//!   of sight, scrolled back, with text selected or searched
//!   ([`super::Request::Held`]),
//! - the setting last changed.
//!
//! A pane that would still hold folded output, or lines set aside past a
//! command's budget, after the trim stays whole: the fresh screen its mirrors
//! take shows a fold's marker without what it holds, so no window could unfold
//! what the daemon kept ([`stencil_term::Screen::trim_scrollback`]).
//!
//! A program that runs without a word does not keep its pane busy, unless it
//! says that it works or waits on its user. The usual limit
//! (`scrollback_lines`) stays in force throughout, so a trimmed pane grows
//! again with new output; what was dropped does not come back.

use std::time::{Duration, Instant};

use super::{Client, Daemon, wire};
use crate::{attention::AttentionState, settings::Settings};

impl Client {
	/// Whether it keeps pane `pane` of window key `window` from being trimmed:
	/// a window that shows or holds it, is yet to say what it shows, or is too
	/// old to say what it holds.
	fn keeps(&self, pane: u64, window: &str) -> bool {
		self.conn.ready
			&& self.conn.kind.is_window()
			&& self.key.sees(window)
			&& (!self.view.said
				|| self.conn.version < wire::IDLE_SCROLLBACK_LEVEL
				|| self.view.shown.contains(&pane)
				|| self.view.held.contains(&pane))
	}
}

/// The user's limit on idle panes, read again at each idle scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct IdleScrollback {
	/// The newest lines an idle pane keeps (0: all).
	pub(super) lines: usize,
	/// How long a pane idles first.
	pub(super) after: Duration,
}

impl From<&Settings> for IdleScrollback {
	fn from(settings: &Settings) -> Self {
		Self {
			lines: settings.idle_scrollback_lines,
			after: Duration::from_secs(u64::from(settings.idle_scrollback_minutes) * 60),
		}
	}
}

impl Daemon {
	/// Applies the user's limit, read from the settings. A changed one counts
	/// idle time from now on: the panes idle by then do not lose lines while
	/// its number is still being picked.
	pub(super) fn limit_idle(&mut self, limit: IdleScrollback) {
		if self.defaults.idle_scrollback != limit {
			self.defaults.idle_scrollback = limit;
			self.defaults.idle_since = Instant::now();
		}
	}

	/// Client `id` is about to stop keeping panes whole, by leaving or by
	/// saying anew what it shows or holds: those it kept idle from now on.
	pub(super) fn restart_idle(&mut self, id: u64) {
		let Some(client) = self.clients.get(&id) else {
			return;
		};
		let now = Instant::now();
		for (&pane, p) in &mut self.panes {
			if client.keeps(pane, &p.window) {
				p.viewed_at = now;
			}
		}
	}

	/// Notes which panes are being viewed, and trims those idle past the
	/// user's limit. Panes that sleep, mirror tmux or belong to a plugin,
	/// those on the alternate screen or with a live surface (a chat's window
	/// keeps state a fresh screen lacks) and those an older window sees, which
	/// cannot say it holds them, stay whole.
	pub(super) fn trim_idle(&mut self) {
		let now = Instant::now();
		let IdleScrollback { lines, after } = self.defaults.idle_scrollback;
		let on = lines != 0 && lines < self.defaults.looks.scrollback && self.life.upgrade.is_none();
		let mut trimmed = Vec::new();
		for (&id, p) in &mut self.panes {
			if self.clients.values().any(|c| c.keeps(id, &p.window)) {
				p.viewed_at = now;
			}
			let active = p
				.wrote_at
				.max(p.last_input_at)
				.max(p.viewed_at)
				.max(self.defaults.idle_since);
			if !on
				|| now.duration_since(active) < after
				|| !p.sleep.is_awake()
				|| p.shadow.is_some()
				|| p.cc.is_some()
				|| p.plugin.is_some()
				|| matches!(p.attention.state(), AttentionState::Working | AttentionState::Waiting)
			{
				continue;
			}
			let screen = p.term.screen();
			if screen.alt_screen()
				// Mirrors get no fresh screen while an image is on its way.
				|| !screen.can_save_live()
				|| screen.surfaces().live().is_some()
				|| screen
					.status()
					.current()
					.is_some_and(|record| record.state.under_way())
			{
				continue;
			}
			let dropped = p.term.screen_mut().trim_scrollback(lines);
			if dropped > 0 {
				tracing::debug!(pane = id, dropped, "idle pane's scrollback trimmed");
				p.state_dirty = true;
				// A mirror away now takes the screen when it is back.
				p.sent.trimmed(p.seq);
				trimmed.push(id);
			}
		}
		self.saves.dirty |= !trimmed.is_empty();
		for pane in trimmed {
			let mirrors: Vec<u64> = self
				.clients
				.iter()
				.filter(|(_, c)| c.view.synced(pane))
				.map(|(&id, _)| id)
				.collect();
			for client in mirrors {
				self.sync(client, pane, self.epoch, None);
			}
		}
	}
}

#[cfg(all(test, desktop))]
mod tests {
	use std::{fmt::Write as _, path::Path};

	use super::{
		super::{
			ClientKind, Note, Reply, Request,
			state::Store,
			tests::{applied, fed_pane, heard, join, synced, welcomed, written},
		},
		*,
	};

	const AFTER: Duration = Duration::from_secs(60);

	/// A daemon trimming panes idle for [`AFTER`] to `lines`, with pane 7, 1000
	/// lines long and idle for twice that, and window 1, which shows pane 8.
	fn idle(lines: usize) -> (Daemon, super::super::tests::Frames) {
		let (_, notes) = super::super::channel().expect("channel");
		let mut daemon = Daemon::new(Path::new("daemon.sock"), Store::new(None), notes);
		daemon.defaults.idle_scrollback = IdleScrollback { lines, after: AFTER };
		fed_pane(&mut daemon, 7, "");
		output(&mut daemon, 0..1000);
		let window = welcomed(&mut daemon, 1);
		daemon.note(Note::Request(1, Request::Shown { panes: vec![8] }));
		rest(&mut daemon);
		heard(&window);
		(daemon, window)
	}

	/// Window `id` of window key `window`.
	fn welcomed_as(daemon: &mut Daemon, id: u64, window: &str) {
		join(daemon, id);
		daemon.note(Note::Request(id, Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Window,
			window:   window.to_owned(),
			fresh:    false,
			every:    false,
			native:   false,
		}));
	}

	fn output(daemon: &mut Daemon, lines: std::ops::Range<usize>) {
		for n in lines {
			written(daemon, 7, format!("line {n}\r\n").as_bytes());
		}
	}

	/// Pane 7 last did anything, and the limit last changed, twice [`AFTER`]
	/// ago.
	fn rest(daemon: &mut Daemon) {
		let then = Instant::now()
			.checked_sub(AFTER * 2)
			.expect("the machine is up that long");
		daemon.defaults.idle_since = then;
		let p = daemon.panes.get_mut(&7).expect("the pane");
		(p.wrote_at, p.last_input_at, p.viewed_at) = (then, then, then);
	}

	fn kept(daemon: &Daemon) -> usize {
		daemon.panes[&7].term.screen().history_len()
	}

	#[test]
	fn an_idle_pane_keeps_its_newest_lines_and_grows_again() {
		let (mut daemon, _window) = idle(100);
		let whole = daemon.panes[&7].term.screen().scrollback_text();
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 100);
		assert!(whole.ends_with(&daemon.panes[&7].term.screen().scrollback_text()));
		output(&mut daemon, 1000..1500);
		assert_eq!(kept(&daemon), 600, "the usual limit is back");
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 600, "it just wrote");
	}

	#[test]
	fn off_or_at_the_usual_limit_nothing_goes() {
		let (mut daemon, _window) = idle(0);
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 997);
		daemon.defaults.idle_scrollback.lines = 500;
		daemon.defaults.looks.scrollback = 500;
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 997);
	}

	#[test]
	fn a_pane_in_use_is_left_alone() {
		type Use = fn(&mut Daemon);
		let uses: [(&str, Use); 9] = [
			("shown", |d| d.note(Note::Request(1, Request::Shown { panes: vec![7] }))),
			("held", |d| d.note(Note::Request(1, Request::Held { panes: vec![7] }))),
			("looked at between two scans", |d| {
				d.note(Note::Request(1, Request::Shown { panes: vec![7] }));
				d.note(Note::Request(1, Request::Shown { panes: vec![8] }));
			}),
			("typed in", |d| {
				d.panes.get_mut(&7).unwrap().last_input_at = Instant::now();
			}),
			("just hidden", |d| {
				d.panes.get_mut(&7).unwrap().viewed_at = Instant::now();
			}),
			("on the alternate screen", |d| {
				written(d, 7, b"\x1b[?1049h");
				rest(d);
			}),
			("receiving an image", |d| {
				written(d, 7, b"\x1b_Ga=t,f=24,s=10,v=10,m=1;AAAA\x1b\\");
				rest(d);
				assert!(!d.panes[&7].term.screen().can_save_live());
			}),
			("showing a live surface", |d| {
				let open = b"\x1b_tsp;o;{\"id\":\"s:1\",\"mode\":\"inline\"}\x1b\\";
				written(d, 7, open);
				rest(d);
				assert!(d.panes[&7].term.screen().surfaces().live().is_some());
			}),
			("seen by an older window", |d| {
				d.clients.get_mut(&1).unwrap().conn.version = wire::IDLE_SCROLLBACK_LEVEL - 1;
			}),
		];
		for (name, act) in uses {
			let (mut daemon, _window) = idle(100);
			act(&mut daemon);
			let before = kept(&daemon);
			daemon.trim_idle();
			assert_eq!(kept(&daemon), before, "{name}");
		}
	}

	/// Whatever kept the pane whole, its end starts the full delay: it does
	/// not count from the last scan that saw the protection.
	#[test]
	fn a_pane_no_longer_protected_idles_the_full_delay() {
		type Step = fn(&mut Daemon);
		let ends: [(&str, Step, Step); 7] = [
			(
				"hidden",
				|d| d.note(Note::Request(1, Request::Shown { panes: vec![7] })),
				|d| d.note(Note::Request(1, Request::Shown { panes: vec![8] })),
			),
			(
				"released",
				|d| d.note(Note::Request(1, Request::Held { panes: vec![7] })),
				|d| d.note(Note::Request(1, Request::Held { panes: vec![] })),
			),
			(
				"left by the window showing it",
				|d| d.note(Note::Request(1, Request::Shown { panes: vec![7] })),
				|d| d.note(Note::Gone(1)),
			),
			(
				"left by the window holding it",
				|d| d.note(Note::Request(1, Request::Held { panes: vec![7] })),
				|d| d.note(Note::Gone(1)),
			),
			(
				"left by an older window",
				|d| {
					d.clients.get_mut(&1).unwrap().conn.version = wire::IDLE_SCROLLBACK_LEVEL - 1;
				},
				|d| d.note(Note::Gone(1)),
			),
			(
				"seen by a window that now says what it shows",
				|d| d.clients.get_mut(&1).unwrap().view.said = false,
				|d| d.note(Note::Request(1, Request::Shown { panes: vec![] })),
			),
			(
				"moved to another window's sessions",
				|d| d.note(Note::Request(1, Request::Shown { panes: vec![7] })),
				|d| {
					welcomed_as(d, 2, "other");
					d.note(Note::Request(2, Request::Shown { panes: vec![] }));
					let layout = String::from(r#"{"panes":[{"id":7}]}"#);
					d.note(Note::Request(2, Request::Layout(layout)));
					assert_eq!(d.panes[&7].window, "other");
				},
			),
		];
		for (name, protect, end) in ends {
			let (mut daemon, _window) = idle(100);
			protect(&mut daemon);
			// As if the last scan were long ago.
			rest(&mut daemon);
			end(&mut daemon);
			daemon.trim_idle();
			assert_eq!(kept(&daemon), 997, "just {name}");
			rest(&mut daemon);
			daemon.trim_idle();
			assert_eq!(kept(&daemon), 100, "{name} for the whole delay");
		}
	}

	/// The limit counts from when it was set: panes long idle before do not
	/// lose lines while its number is still being picked.
	#[test]
	fn a_changed_limit_starts_the_delay_over() {
		let (mut daemon, _window) = idle(100);
		daemon.limit_idle(IdleScrollback { lines: 200, after: AFTER });
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 997);
		let since = daemon.defaults.idle_since;
		daemon.limit_idle(IdleScrollback { lines: 200, after: AFTER });
		assert_eq!(daemon.defaults.idle_since, since, "read again, not changed");
		daemon.defaults.idle_since = since.checked_sub(AFTER * 2).unwrap();
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 200);
	}

	/// A config that folds long output.
	fn folding() -> stencil_term::Config {
		stencil_term::Config {
			scrollback_lines: 20_000,
			fold_long_output: true,
			..stencil_term::Config::default()
		}
	}

	/// A blank 40×4 screen that folds output longer than 100 lines.
	fn folding_screen() -> stencil_term::Screen {
		let mut screen = stencil_term::Screen::with_config(40, 4, folding());
		screen.set_surface_env(stencil_term::SurfaceEnv {
			fold_lines: std::num::NonZeroU32::new(100),
			..screen.surface_env()
		});
		screen
	}

	/// Pane 7's shell runs a command printing `lines` lines.
	fn command(daemon: &mut Daemon, lines: usize) {
		let mut run = String::from("\x1b]133;A\x07$ \x1b]133;B\x07seq\r\n\x1b]133;C\x07");
		for n in 0..lines {
			let _ = write!(run, "line {n}\r\n");
		}
		run.push_str("\x1b]133;D;0\x07");
		written(daemon, 7, run.as_bytes());
	}

	/// Applies `replies` to `mirror` as a window does.
	fn mirrored(mirror: &mut stencil_term::Screen, replies: Vec<Reply>) {
		for reply in replies {
			match reply {
				Reply::Output { bytes, .. } => mirror.feed(&bytes),
				Reply::Snapshot { screen, .. } => {
					*mirror = stencil_term::Screen::restore(&screen, folding()).expect("restores");
				},
				_ => {},
			}
		}
	}

	/// Folded output the daemon keeps still unfolds in a window: a fresh
	/// screen would show its marker as text that does nothing. Once all of it
	/// is past the limit, it goes.
	#[test]
	fn a_fold_that_outlives_the_limit_still_unfolds_in_a_window() {
		let (mut daemon, window) = idle(200);
		let p = daemon.panes.get_mut(&7).expect("the pane");
		*p.term.screen_mut() = folding_screen();
		let epoch = daemon.epoch;
		synced(&mut daemon, &window, 1, 7, epoch, None);
		// As blank as the pane it mirrors.
		let mut mirror = folding_screen();
		command(&mut daemon, 90);
		command(&mut daemon, 500);
		mirrored(&mut mirror, applied(&mut daemon, &window, 1));
		rest(&mut daemon);
		daemon.trim_idle();
		mirrored(&mut mirror, applied(&mut daemon, &window, 1));
		assert!(!mirror.scrollback_text().contains("\nline 250\n"), "it is folded");
		assert!(mirror.toggle_fold_in_view(), "the fold opens");
		assert!(mirror.scrollback_text().contains("\nline 250\n"));

		command(&mut daemon, 90);
		command(&mut daemon, 90);
		command(&mut daemon, 90);
		rest(&mut daemon);
		daemon.trim_idle();
		assert_eq!(kept(&daemon), 200);
	}

	/// A mirror in sync gets the screen again, and one that was away does not
	/// resume over the trim: both page in only what the daemon kept.
	#[test]
	fn mirrors_follow_a_trim() {
		let (mut daemon, window) = idle(100);
		let epoch = daemon.epoch;
		synced(&mut daemon, &window, 1, 7, epoch, None);
		let seq = daemon.panes[&7].seq;
		daemon.trim_idle();
		let replies = applied(&mut daemon, &window, 1);
		let [Reply::Snapshot { screen, .. }, .., Reply::Synced { lines, generation, .. }] =
			&replies[..]
		else {
			panic!("a fresh screen: {replies:?}");
		};
		daemon.note(Note::Request(1, Request::HistoryPage {
			pane:       7,
			before:     *lines,
			max:        1 << 20,
			generation: *generation,
			request:    1,
		}));
		let pages = applied(&mut daemon, &window, 1);
		let [Reply::History { bytes, more: false, .. }] = &pages[..] else {
			panic!("one last page: {pages:?}");
		};
		let mut mirror =
			stencil_term::Screen::restore(screen, stencil_term::Config::default()).expect("restores");
		mirror.restore_history(bytes).expect("restores");
		assert_eq!(mirror.scrollback_text(), daemon.panes[&7].term.screen().scrollback_text());

		let back = synced(&mut daemon, &window, 1, 7, epoch, Some(seq));
		assert!(matches!(&back[..], [Reply::Snapshot { .. }, ..]), "{back:?}");
		daemon.trim_idle();
		assert_eq!(heard(&window), [], "nothing more to trim");
	}
}
