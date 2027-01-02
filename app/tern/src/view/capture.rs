//! The pointer captured for the program in the focused pane.
//!
//! Private mode 7502 asks for it ([`stencil_term::Screen::pointer_capture`]),
//! as games read a mouse: the window locks it in place and the program hears
//! its travel.
//!
//! A program only asks. The pointer is its own once the user clicked in it
//! ([`stencil_term::Screen::allow_pointer`]) and the system locked it, and
//! until the release chord ([`Command::ReleaseScreen`]), the pane or the
//! window losing the focus, or the program letting go or ending. After a
//! release the user's next click there gives it back; a program that turned
//! the mode off itself (a game's menu) gets it back by asking again.

use stencil_i18n::Arg;
use stencil_platform::Event;
use stencil_termview::Grid;

use super::{
	Tern,
	commands::Command,
	keymap::{self, Action},
	keys,
};

/// How far a trackpad scrolls, in points, for what one notch of a wheel is.
const TRACKPAD_NOTCH: f64 = 40.0;

/// The window's hold on the pointer for a program.
#[derive(Debug, Default)]
pub struct Capture {
	/// The pane whose program has it.
	pane: Option<u64>,
	/// The pane whose user was told how to get it back, until its program
	/// needs another click: a game that lets go for its menu and captures
	/// again does not repeat it.
	told: Option<u64>,
}

/// Whether a program has the pointer.
pub const fn held(app: &Tern) -> bool {
	app.capture.pane.is_some()
}

/// The pane whose program is to have the pointer: the focused one's, when it
/// asks and the user let it.
pub fn wanted(app: &mut Tern) -> Option<u64> {
	app.stage.reclaim_terms(&mut app.session);
	if let Some(id) = app.capture.told
		&& !on_grid(app, id, |_, _, term| {
			term.is_some_and(|t| t.with_screen_summary(|s| s.may_capture))
		})
		.unwrap_or(false)
	{
		app.capture.told = None;
	}
	let id = app
		.session
		.focus_id()
		.filter(|_| app.session.window_focused && !super::screen::grabbing(app))?;
	on_grid(app, id, |grid, doc, term| {
		grid.focused(doc) && term.is_some_and(|t| t.with_screen_summary(|s| s.captures))
	})
	.unwrap_or(false)
	.then_some(id)
}

/// Gives the pointer, locked by now, to pane `pane`'s program, and takes it
/// back from one that no longer is to have it.
pub fn give(app: &mut Tern, pane: Option<u64>) {
	if app.capture.pane == pane {
		return;
	}
	if let Some(id) = std::mem::replace(&mut app.capture.pane, pane) {
		on_grid(app, id, |grid, _, term| grid.capture_pointer(term, false));
	}
	if let Some(id) = pane {
		on_grid(app, id, |grid, _, term| grid.capture_pointer(term, true));
		if app.capture.told.replace(id) != Some(id) {
			tell(app);
		}
	}
	// The release chord applies only meanwhile.
	keys::publish(app);
}

/// Tells the user, whose pointer just went, how to get it back.
fn tell(app: &mut Tern) {
	let chord = keymap::shown_label(&Action::Run(Command::ReleaseScreen));
	let back = if chord.is_empty() {
		String::new()
	} else {
		stencil_i18n::tr!("widgets.screen.pointer_captured_release", value = Arg::display(&chord))
	};
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Info,
		&stencil_i18n::tr!("widgets.screen.pointer_captured"),
		&back,
	);
	app.render();
}

/// The user, or the system, takes the pointer back.
pub fn release(app: &mut Tern) {
	if let Some(id) = app.capture.pane {
		give(app, None);
		refuse(app, id);
	}
}

/// Pane `id`'s program needs another click to capture the pointer.
pub fn refuse(app: &mut Tern, id: u64) {
	app.stage.reclaim_terms(&mut app.session);
	on_grid(app, id, |_, _, term| {
		if let Some(term) = term {
			term.screen_mut().allow_pointer(false);
		}
	});
}

/// A pointer event of the window while the pointer is locked for a program;
/// whether it was the program's.
#[expect(clippy::cast_possible_truncation, reason = "a wheel event's notches")]
pub fn event(app: &mut Tern, event: &Event) -> bool {
	let Some(id) = app.capture.pane else {
		return false;
	};
	let scale = app.ui.scale;
	on_grid(app, id, |grid, _, term| {
		let Some(term) = term else {
			return false;
		};
		match *event {
			Event::PointerDelta { dx, dy, mods } => grid.move_captured(term, (dx, dy), scale, mods),
			Event::PointerMove { .. } => {},
			Event::PointerDown { button, mods, .. } => {
				return grid.press_captured(term, button, true, mods);
			},
			Event::PointerUp { button, mods, .. } => {
				return grid.press_captured(term, button, false, mods);
			},
			Event::Scroll { dy, precise, notches, mods, .. } => {
				let turned = if precise {
					dy / TRACKPAD_NOTCH
				} else {
					notches
				};
				grid.wheel_captured(term, turned as f32, mods);
			},
			_ => return false,
		}
		true
	})
	.unwrap_or(false)
}

/// Runs `f` on pane `id`'s grid with its terminal.
fn on_grid<R>(
	app: &mut Tern,
	id: u64,
	f: impl FnOnce(&mut Grid, &mut stencil_ui::Document, Option<&mut stencil_term::Terminal>) -> R,
) -> Option<R> {
	let handle = app.stage.grid_handle(id)?;
	let term = app.session.term_or_mirror_mut(id);
	handle.with_term(&mut app.ui, term, f)
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

	use super::*;
	use crate::{session::Session, settings::Settings, view::screen};

	/// A window whose focused pane's program asked for the pointer.
	fn game() -> (Tern, u64) {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.session.window_focused = true;
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let pane = app.session.focus_id().unwrap();
		on_term(&mut app, pane, |term| {
			term
				.screen_mut()
				.feed(b"\x1b[?1003h\x1b[?1006h\x1b[?1016h\x1b[?7502h");
		});
		app.render();
		(app, pane)
	}

	fn on_term<R>(app: &mut Tern, pane: u64, f: impl FnOnce(&mut stencil_term::Terminal) -> R) -> R {
		app.stage.reclaim_terms(&mut app.session);
		f(app.session.pane_mut(pane).unwrap().term.as_mut().unwrap())
	}

	/// The user clicks in `pane`'s cells, as the window last drew them.
	fn click(app: &mut Tern, pane: u64) {
		let now = app.ui.now + 16.0;
		stencil_window::Doc::tick(app, now);
		stencil_window::update(app, now);
		app.stage.lend_terms(&mut app.session);
		let root = app.stage.grid_handle(pane).unwrap().root();
		let at = app.ui.rect_now(root).raw().center();
		let (x, y, button) = (at.x, at.y, PointerButton::Primary);
		let (pointer, mods) = (Pointer::MOUSE, Modifiers::default());
		app.ui
			.handle_input(InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods });
		app.ui
			.handle_input(InputEvent::PointerUp { x, y, button, pointer, mods });
	}

	/// What the window asked the system for in a sync, which `grants` it.
	fn sync(app: &mut Tern, grants: bool) -> Option<bool> {
		let mut asked = None;
		screen::sync_lock(app, |on| {
			asked = Some(on);
			on && grants
		});
		asked
	}

	#[test]
	fn the_release_chord_keeps_the_pointer_until_the_next_click() {
		let (mut app, pane) = game();
		assert_eq!(sync(&mut app, true), None, "the program only asks");
		click(&mut app, pane);
		assert_eq!(sync(&mut app, true), Some(true));
		assert!(held(&app));
		screen::release_control(&mut app);
		assert!(!held(&app));
		assert_eq!(sync(&mut app, true), Some(false));
		assert_eq!(sync(&mut app, true), None, "still the user's");
		click(&mut app, pane);
		assert_eq!(sync(&mut app, true), Some(true));
		// The system takes it: the window lost the focus.
		assert!(screen::locked_event(&mut app, &Event::PointerUnlocked));
		assert_eq!(sync(&mut app, true), None);
		assert!(!held(&app));
	}

	#[test]
	fn a_refused_lock_leaves_the_pointer_to_the_window() {
		let (mut app, pane) = game();
		click(&mut app, pane);
		assert_eq!(sync(&mut app, false), Some(true));
		assert!(!held(&app));
		let scroll = Event::Scroll {
			pos:      stencil_platform::Vec2::ZERO,
			dx:       0.0,
			dy:       40.0,
			precise:  false,
			notches:  1.0,
			phase:    stencil_platform::ScrollPhase::None,
			momentum: stencil_platform::ScrollPhase::None,
			mods:     Modifiers::default(),
		};
		assert!(!screen::locked_event(&mut app, &scroll), "the window's own");
		assert_eq!(sync(&mut app, true), None, "not asked again each frame");
		click(&mut app, pane);
		assert_eq!(sync(&mut app, true), Some(true));
	}

	#[test]
	fn the_user_is_told_once_how_to_get_the_pointer_back() {
		let (mut app, pane) = game();
		let toasts = |app: &mut Tern| {
			sync(app, true);
			app.ui.query_all(".toast").unwrap().len()
		};
		click(&mut app, pane);
		assert_eq!(toasts(&mut app), 1);
		// A menu in the game, and back.
		on_term(&mut app, pane, |term| term.screen_mut().feed(b"\x1b[?7502l"));
		toasts(&mut app);
		assert!(!held(&app));
		on_term(&mut app, pane, |term| term.screen_mut().feed(b"\x1b[?7502h"));
		assert_eq!(toasts(&mut app), 1);
		assert!(held(&app));
	}
}
