//! Terminal recordings, read and played back.
//!
//! A recording is what a terminal's program wrote and when, not a video: it
//! is played by a terminal parsing that output again, so its text stays
//! text. [`Recording::read`] takes a pane's `.ompcast` clip or a `.cast`
//! file of asciinema's (versions 2 and 3), gzipped or not, and [`Reading`] the
//! same a stretch at a time. A [`Player`] feeds one into a [`Terminal`] up to
//! any moment, forwards and back, for a host to draw as it draws any other.
//!
//! Recordings are passed on, so nothing in one is trusted. Reading and playing
//! one touch nothing outside the terminal: what its screen would answer goes
//! nowhere, what it would tell its host (titles, bells, notifications,
//! clipboard requests) is dropped, and an image named by path is refused. What
//! it says of sizes and counts makes room for no more than a terminal has.
//!
//! [`Terminal`]: stencil_term::Terminal

mod i18n;
mod play;
mod read;

use stencil_term::{Config, Theme};

pub use self::{
	play::{Player, Step},
	read::{ACTIVITY, Error, Event, Marker, Reading, Recording},
};

/// How the screens of a recording are made, in the colors of `theme`.
///
/// The files an image command may name are the recording machine's: here, they
/// are someone else's.
fn config(theme: &Theme) -> Config {
	Config { surfaces: true, local_media: false, theme: *theme, ..Config::default() }
}
