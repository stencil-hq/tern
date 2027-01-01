//! Keeps hovers from the app while macOS shows Mission Control or App Exposé
//! ([`Watch`] says when to look): the system's window list is read on a
//! blocking thread, and the state lives on the main one.

use std::{cell::RefCell, time::Instant};

use dispatch2::{DispatchQueue, DispatchTime};
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{
	CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect,
};
use objc2_core_graphics::{
	CGDisplayBounds, CGError, CGGetActiveDisplayList, CGRectMakeWithDictionaryRepresentation,
	CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowBounds,
	kCGWindowLayer, kCGWindowOwnerName,
};
use stencil_thread::{Qos, blocking};

use super::{Post as _, window};
use crate::overview::{INTERVAL, Next, Watch, is_shield};

thread_local! {
	/// The app's one watch (main thread).
	static WATCH: RefCell<Watch> = const { RefCell::new(Watch::new()) };
}

/// A window of the app moved: the overview may be opening or closing, unless
/// a mouse button is down (the user drags the window).
pub fn window_moved() {
	if NSEvent::pressedMouseButtons() == 0 && WATCH.with_borrow_mut(Watch::window_moved) {
		look();
	}
}

/// Whether the overview shows, so the hover being delivered is not the app's.
pub fn takes_hover() -> bool {
	let (shown, due) = WATCH.with_borrow_mut(|watch| {
		let shown = watch.shown();
		(shown, shown && watch.held_back(Instant::now()))
	});
	if due {
		look();
	}
	shown
}

/// Looks for the overview off the main thread, then acts on what it found.
fn look() {
	let started = blocking::run(Qos::User, || {
		let found = on_screen();
		DispatchQueue::main().post(move || looked(found));
	});
	if let Err(error) = started {
		tracing::debug!(%error, "could not look for Mission Control");
		WATCH.with_borrow_mut(Watch::failed);
	}
}

/// A look ended (main thread).
fn looked(found: bool) {
	match WATCH.with_borrow_mut(|watch| watch.looked(found, Instant::now())) {
		Next::Opened => {
			for view in window::open_views() {
				view.end_hover();
			}
		},
		Next::Again => {
			let queued = DispatchTime::try_from(INTERVAL)
				.is_ok_and(|when| DispatchQueue::main().post_after(when, look).is_ok());
			if !queued {
				WATCH.with_borrow_mut(Watch::failed);
			}
		},
		Next::Rest => {},
	}
}

/// Whether the system's overview is on screen now; `false` when the window
/// list can't be read.
fn on_screen() -> bool {
	let Some(windows) =
		CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, kCGNullWindowID)
	else {
		return false;
	};
	// SAFETY: the list is documented to hold dictionaries with string keys;
	// their values are only used through checked downcasts.
	let windows: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
		unsafe { CFRetained::cast_unchecked(windows) };
	let displays = displays();
	windows
		.iter()
		.any(|window| is_overview(&window, &displays).unwrap_or(false))
}

/// Whether the window `info` describes is the overview's; `None` when a fact
/// about it is missing.
fn is_overview(info: &CFDictionary<CFString, CFType>, displays: &[(f64, f64)]) -> Option<bool> {
	// SAFETY: immutable Core Graphics constants.
	let (owner, level, bounds) = unsafe { (kCGWindowOwnerName, kCGWindowLayer, kCGWindowBounds) };
	let owner = info.get(owner)?.downcast::<CFString>().ok()?;
	let level = info.get(level)?.downcast::<CFNumber>().ok()?.as_i32()?;
	let bounds = info.get(bounds)?.downcast::<CFDictionary>().ok()?;
	let mut rect = CGRect::ZERO;
	// SAFETY: `bounds` is a dictionary and `rect` is valid for writes; a
	// dictionary of no rectangle answers `false`.
	let read = unsafe { CGRectMakeWithDictionaryRepresentation(Some(&bounds), &raw mut rect) };
	read.then(|| is_shield(&owner.to_string(), level, (rect.size.width, rect.size.height), displays))
}

/// The active displays' sizes in points, as window bounds are.
fn displays() -> Vec<(f64, f64)> {
	/// Displays asked for, more than any Mac drives.
	const MOST: u32 = 32;
	let mut ids = [0; MOST as usize];
	let mut count = 0;
	// SAFETY: `ids` holds `MOST` ids and `count` is valid for writes.
	let status = unsafe { CGGetActiveDisplayList(MOST, ids.as_mut_ptr(), &raw mut count) };
	if status != CGError::Success {
		return Vec::new();
	}
	ids.iter()
		.take(count as usize)
		.map(|&id| {
			let size = CGDisplayBounds(id).size;
			(size.width, size.height)
		})
		.collect()
}
