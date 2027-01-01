//! A prompt picker whose selection rewinds the current transcript.

use super::{Pick, Picker, Row};
use crate::{
	model::Entry,
	transcript::Transcript,
	view::{local, stamp},
};

impl Picker {
	/// Lists every prompt, newest first.
	pub fn rewind(transcript: &Transcript) -> Option<Self> {
		let mut picker = Self::new(
			"rewind",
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
				let detail = local(user.at).map(|at| stamp(&at));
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
	use jiff::{civil::date, tz::TimeZone};
	use tern_sdk::Key;

	use super::*;
	use crate::{
		model::{Tone, User},
		overlay::{Effect, Overlay, Step},
	};

	#[test]
	fn prompts_list_the_date_and_time_they_were_sent() {
		let mut chat = Transcript::new();
		for day in [1, 2] {
			let sent = date(2027, 1, day).at(21, 45, 0, 0);
			let sent = sent.to_zoned(TimeZone::system()).unwrap();
			let sent = u64::try_from(sent.timestamp().as_millisecond()).unwrap();
			chat.push(Entry::User(User::new("same".into(), 0, sent)));
		}
		// Nobody told when.
		chat.push(Entry::User(User::new("same".into(), 0, 0)));
		let picker = Picker::rewind(&chat).unwrap();
		let details: Vec<_> = picker
			.rows
			.iter()
			.map(|row| row.detail.as_deref())
			.collect();
		assert_eq!(details, [None, Some("2027-01-02 21:45"), Some("2027-01-01 21:45")]);
	}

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
