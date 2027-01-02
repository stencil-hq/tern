//! The window-to-native-chat messages used for plugin-owned prompts.

use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A native ACP chat supports prompt requests on this terminal.
pub const CAPABILITY: &str = "tern_acp_prompt_requests";
/// The event that submits a prompt without taking the composer's draft.
pub const SEND: &str = "tern_acp_prompt_request";
/// Prompt results. Each report carries the submitting window's token.
pub const RESULT: &str = "tern_acp_prompt_result";

/// Whether the JSON prompt fits in a host-to-chat event before queueing it.
pub fn prompt_fits(text: &str) -> bool {
	// The fixed ACP surface ID, session reference, token and
	// TSP framing (including ConPTY's OSC prefix) together fit in 1 KiB.
	const TEXT_LIMIT: usize = tern_sdk::input::MAX_MESSAGE - 1024;

	// A byte takes at most six bytes in a JSON string, plus the quotes.
	if text.len() <= (TEXT_LIMIT - 2) / 6 {
		return true;
	}
	if text.len() > TEXT_LIMIT - 2 {
		return false;
	}

	struct Budget(usize);

	impl Write for Budget {
		fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
			self.0 = self
				.0
				.checked_sub(bytes.len())
				.ok_or(io::ErrorKind::InvalidData)?;
			Ok(bytes.len())
		}

		fn flush(&mut self) -> io::Result<()> {
			Ok(())
		}
	}

	serde_json::to_writer(Budget(TEXT_LIMIT), text).is_ok()
}

/// The prompt and the exact conversation that may receive it.
pub(crate) struct Submit<'a> {
	/// An opaque token allocated by the window before admission.
	pub(crate) token:   &'a str,
	/// The ACP `<agent>:<session>` reference.
	pub(crate) session: &'a str,
	/// Text submitted without taking the interactive composer's draft.
	pub(crate) text:    &'a str,
}

impl<'a> Submit<'a> {
	pub(crate) fn from_event(event: &'a Map<String, Value>) -> Option<Self> {
		Some(Self {
			token:   event.get("token")?.as_str()?,
			session: event.get("session")?.as_str()?,
			text:    event.get("text")?.as_str()?,
		})
	}
}

/// How the exact prompt ended, without falling back to pane state.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
	/// The prompt completed, possibly without emitting assistant text.
	Completed {
		/// Text belonging to this prompt only.
		#[serde(skip_serializing_if = "Option::is_none")]
		reply: Option<String>,
	},
	/// The prompt failed after delivery.
	Failed {
		/// Why it failed.
		error: String,
	},
	/// The prompt was cancelled while running.
	Cancelled,
	/// The prompt was not delivered to the requested chat.
	Undelivered,
}

/// A report carries the id even when the prompt never reached the agent.
#[derive(Deserialize, Serialize)]
pub struct Finished<'a> {
	/// The opaque token from the window.
	pub token:   &'a str,
	/// How the turn ended.
	#[serde(flatten)]
	pub outcome: Outcome,
}
