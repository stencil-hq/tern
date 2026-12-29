//! Carly's preferences (Settings › Carly): what she is called, the model she
//! thinks with, her voice, whether opening her starts it, and the interval of
//! the scheduler's built-in heartbeat task (id 0).
//!
//! Labels and translated messages are written with "Carly" in them;
//! [`tern_carly::name`] swaps in the user's name as they are shown.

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
	/// Carly. Her `SOUL.md` keeps the name it was created with, and her
	/// prompt puts this one above it.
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
}
