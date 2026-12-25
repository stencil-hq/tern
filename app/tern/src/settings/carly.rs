//! Carly's preferences (Settings › Carly): what she is called, the model she
//! thinks with, her voice, whether opening her starts it, and the interval of
//! the scheduler's built-in heartbeat task (id 0).
//!
//! The name is also process state ([`show_name`]): labels and translated
//! messages are written with "Carly" in them, and [`named`] swaps in the
//! user's name as they are shown.

use std::borrow::Cow;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use stencil_settings::settings;

/// The model Carly uses by default: omp's fast role.
pub const DEFAULT_MODEL: &str = "@smol";

/// The heartbeat's default interval (minutes).
pub const DEFAULT_HEARTBEAT_MINUTES: u32 = 30;

/// The longest heartbeat interval (minutes): a day.
pub const MAX_HEARTBEAT_MINUTES: u32 = 24 * 60;

/// Carly's preferences.
#[settings]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CarlySettings {
	/// What the assistant is called wherever Tern shows her name (her block's
	/// title, the palette, alerts, Settings) and in her own prompt; empty:
	/// Carly. Her `SOUL.md` keeps the name it was created with.
	pub name:          String,
	/// The omp model selector her agent runs on (`@smol`, `@default`, a
	/// model name); empty: the machine running Carly picks its own model.
	pub model:         String,
	/// Minutes between runs of built-in scheduled task 0 (0: off; otherwise at
	/// least 5, at most [`MAX_HEARTBEAT_MINUTES`]). The heartbeat runs only
	/// while `HEARTBEAT.md` holds a task; its interval remains a setting, not a
	/// custom task spec.
	pub heartbeat:     u32 = DEFAULT_HEARTBEAT_MINUTES,
	/// The realtime voice (`sol`, `maple`, …); empty: omp's `live.voice`.
	pub voice:         String,
	/// Opening Carly (⌘ twice, the palette) turns her microphone on, as a
	/// click on it does (default off).
	pub voice_on_open: bool,
}

impl CarlySettings {
	/// What she is called (the default for an empty name).
	pub fn name(&self) -> &str {
		tern_carly::prompt::name(&self.name)
	}

	/// The model selector to run (the default for an empty one).
	pub fn model(&self) -> &str {
		match self.model.trim() {
			"" => DEFAULT_MODEL,
			model => model,
		}
	}

	/// Keeps values in range.
	pub fn clamp(&mut self) {
		if self.heartbeat > 0 {
			self.heartbeat = self.heartbeat.clamp(5, MAX_HEARTBEAT_MINUTES);
		}
	}
}

/// The name this process shows for the assistant; `None`: the default.
static SHOWN: RwLock<Option<Box<str>>> = RwLock::new(None);

/// Calls the assistant `name` ([`CarlySettings::name`]) in everything shown
/// from now on; returns whether that changed anything.
pub fn show_name(name: &str) -> bool {
	let name = (name != tern_carly::NAME).then_some(name);
	if SHOWN.read().as_deref() == name {
		return false;
	}
	*SHOWN.write() = name.map(Box::from);
	true
}

/// `text` with the user's name for the assistant in place of "Carly", which
/// every language's messages keep in Latin letters.
pub fn named(text: Cow<'static, str>) -> Cow<'static, str> {
	match SHOWN.read().as_deref() {
		Some(name) => rename(text, name),
		None => text,
	}
}

/// `text` with `name` in place of the default one.
fn rename(text: Cow<'static, str>, name: &str) -> Cow<'static, str> {
	if name == tern_carly::NAME || !text.contains(tern_carly::NAME) {
		return text;
	}
	Cow::Owned(text.replace(tern_carly::NAME, name))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_empty_name_is_the_default_and_a_set_one_is_trimmed() {
		let mut settings = CarlySettings::default();
		assert_eq!(settings.name(), "Carly");
		settings.name = String::from("  ");
		assert_eq!(settings.name(), "Carly");
		settings.name = String::from(" Ada ");
		assert_eq!(settings.name(), "Ada");
	}

	#[test]
	fn rename_replaces_every_mention_and_borrows_when_nothing_changes() {
		assert_eq!(rename("Carly: ask Carly’s host".into(), "Ada"), "Ada: ask Ada’s host");
		assert!(matches!(rename("Ask Carly…".into(), "Carly"), Cow::Borrowed(_)));
		assert!(matches!(rename("New tab".into(), "Ada"), Cow::Borrowed(_)));
		// A name holding the default one is not replaced again.
		assert_eq!(rename("Ask Carly…".into(), "Carly Two"), "Ask Carly Two…");
	}
}
