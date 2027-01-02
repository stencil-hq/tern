//! A prompt picker whose selection rewinds the current transcript.

use jiff::{Timestamp, tz::TimeZone};

use super::{Pick, Picker, Row};
use crate::{model::Entry, transcript::Transcript};

impl Picker {
	/// The overlay key of the picker of a prompt to rewind to.
	pub const REWIND: &str = "rewind";

	/// Lists every prompt, newest first.
	pub fn rewind(transcript: &Transcript) -> Option<Self> {
		let zone = TimeZone::system();
		let mut picker = Self::new(
			Self::REWIND,
			stencil_i18n::tr!("overlays_picker.title_rewind").into_owned(),
			"history",
			"overlays_picker.noun_prompts",
		);
		picker.verb = "overlays_picker.verb_edit";
		picker.rows = transcript
			.items()
			.iter()
			.enumerate()
			.rev()
			.filter_map(|(entry, item)| {
				let Entry::User(user) = &item.entry else {
					return None;
				};
				let detail = i64::try_from(user.at)
					.ok()
					.filter(|&at| at > 0)
					.and_then(|at| Timestamp::from_millisecond(at).ok())
					.map(|at| at.to_zoned(zone.clone()).strftime("%I:%M %p").to_string());
				Some(Row {
					id: entry.to_string(),
					label: user.text.lines().next().unwrap_or_default().to_owned(),
					detail,
					group: None,
					facts: Default::default(),
					title: None,
					pick: Pick::Rewind(entry),
				})
			})
			.collect();
		picker.selected = Some(picker.rows.first()?.id.clone());
		Some(picker)
	}
}

#[cfg(test)]
mod tests {
	use tern_sdk::Key;

	use super::*;
	use crate::{
		model::{Tone, User},
		overlay::{Effect, Overlay, Step},
	};

	#[test]
	fn rewind_reaches_repeated_prompts_by_position_without_message_ids() {
		let mut chat = Transcript::new();
		chat.notice(Tone::Info, "connected");
		let first = chat.push(Entry::User(User::new("same".into(), 0, 1000)));
		chat.notice(Tone::Info, "done");
		let last = chat.push(Entry::User(User::new("same".into(), 0, 2000)));
		let mut picker = Picker::rewind(&chat).unwrap();
		assert!(
			matches!(picker.key_press(&Key::named("enter")), Step::Finish(Effect::Rewind(i)) if i == last)
		);
		picker.key_press(&Key::named("down"));
		assert!(
			matches!(picker.key_press(&Key::named("enter")), Step::Finish(Effect::Rewind(i)) if i == first)
		);
	}
}
