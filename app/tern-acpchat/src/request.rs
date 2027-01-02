//! Prompts a window follows one by one (`request_id` in `cx.agents`): the
//! event that hands one to the chat, and the report of how it ended.
//!
//! The window names each prompt with a token of its own. The chat runs it as
//! a turn apart from the composer's draft, and reports that token's outcome
//! through an OSC 1337 user variable, which a window attaching later still
//! reads off the screen.

use serde::{Deserialize, Serialize};
use tern_sdk::input::MAX_MESSAGE;

/// The user variable saying the chat takes [`EVENT`]s (`1`).
pub const CAPABILITY: &str = "tern_acp_requests";
/// The user variable holding the last [`Report`], as JSON.
pub const REPORT: &str = "tern_acp_request";
/// The TSP event that hands over a [`Prompt`].
pub const EVENT: &str = "tern.request";

/// The event's bytes around its text: framing, the surface's and the
/// composer's ids, and the token.
const ENVELOPE: usize = 1 << 10;
/// The most JSON bytes a report's text takes. In base64, with the rest of
/// the report, it stays below the 256 KiB a terminal reads in one sequence.
const REPORT_TEXT: usize = 128 << 10;

/// A prompt a window follows.
#[derive(Deserialize, Serialize)]
pub struct Prompt {
	/// The window's name for it.
	pub token: String,
	/// What to ask.
	pub text:  String,
}

/// How a [`Prompt`] ended.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
	/// The agent ended the turn.
	Completed {
		/// What it answered; none when it wrote no text.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		reply:     Option<String>,
		/// `reply` is only the start of an answer too long to report.
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		truncated: bool,
	},
	/// The turn failed, or the agent or the chat went away during it.
	Failed {
		/// Why.
		error: String,
	},
	/// The user stopped the turn or left the session.
	Cancelled,
	/// The agent never got the prompt.
	Undelivered,
}

/// The outcome of the prompt named `token`.
#[derive(Deserialize, Serialize)]
pub struct Report {
	/// The [`Prompt::token`].
	pub token:   String,
	/// How it ended.
	#[serde(flatten)]
	pub outcome: Outcome,
}

impl Report {
	/// The report as [`REPORT`]'s value, a long text cut to fit.
	pub(crate) fn encode(mut self) -> String {
		match &mut self.outcome {
			Outcome::Completed { reply: Some(text), truncated } => *truncated = cut(text),
			Outcome::Failed { error } => {
				cut(error);
			},
			_ => {},
		}
		serde_json::to_string(&self).expect("a report serializes")
	}
}

/// Whether the chat can read an [`EVENT`] carrying `text`: a longer one is
/// dropped on arrival.
pub fn fits(text: &str) -> bool {
	text.chars().map(json_len).sum::<usize>() <= MAX_MESSAGE - ENVELOPE
}

/// Cuts `text` to [`REPORT_TEXT`]; whether it was longer.
fn cut(text: &mut String) -> bool {
	let mut room = REPORT_TEXT;
	let end = text.char_indices().find_map(|(at, c)| {
		let left = room.checked_sub(json_len(c));
		room = left.unwrap_or_default();
		left.is_none().then_some(at)
	});
	if let Some(end) = end {
		text.truncate(end);
	}
	end.is_some()
}

/// The bytes `c` takes in a JSON string.
const fn json_len(c: char) -> usize {
	match c {
		'"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
		'\0'..='\u{1f}' => 6,
		_ => c.len_utf8(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_prompt_fits_by_its_length_in_json() {
		let room = MAX_MESSAGE - ENVELOPE;
		assert!(fits(&"a".repeat(room)));
		assert!(!fits(&"a".repeat(room + 1)));
		assert!(fits(&"\u{1}".repeat(room / 6)));
		assert!(!fits(&"\u{1}".repeat(room / 6 + 1)));
	}

	#[test]
	fn a_long_reply_is_reported_cut_and_says_so() {
		for unit in ["a", "é", "\n", "\u{1}"] {
			let whole = unit.repeat(REPORT_TEXT);
			let outcome = Outcome::Completed { reply: Some(whole.clone()), truncated: false };
			let value = Report { token: "t".into(), outcome }.encode();
			assert!(value.len() <= REPORT_TEXT + 256, "{unit:?} takes {}", value.len());
			let report: Report = serde_json::from_str(&value).expect("a report");
			let cut = match report.outcome {
				Outcome::Completed { reply: Some(reply), truncated } => {
					assert!(whole.starts_with(&reply) && !reply.is_empty());
					assert_eq!(truncated, reply.len() < whole.len());
					truncated
				},
				other => panic!("{other:?}"),
			};
			assert_eq!(cut, unit != "a");
		}
	}
}
