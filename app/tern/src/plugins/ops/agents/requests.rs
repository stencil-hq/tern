//! Prompts plugins and Carly follow by an id of their own (`request_id` in
//! `cx.agents`), and how each ended.
//!
//! The window keeps them: an id is never sent twice while it is open, and its
//! outcome outlives the pane. A `tern acp` chat runs one as a turn of its own
//! and reports that turn's outcome ([`tern_acpchat::request`]).

use std::collections::VecDeque;

use stencil_hash::HashMap;
use stencil_term::SurfaceId;
use tern_acpchat::request::{CAPABILITY, Outcome, REPORT, Report, fits};

use super::{Admission, admit};
use crate::{
	plugins::ops::Caller,
	session::{AgentTurn, Pane, Session},
	view::Tern,
};

/// How many outcomes a window keeps.
const KEPT: usize = 128;
/// The longest id, in bytes.
const MAX_ID: usize = 256;

/// A request's id, unique to who made it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
	/// The plugin; `None` for Carly.
	plugin: Option<String>,
	id:     String,
}

impl Key {
	/// Names `caller`'s request `id`.
	///
	/// # Errors
	///
	/// A blank or overlong id.
	pub(crate) fn new(caller: &Caller, id: String) -> Result<Self, String> {
		if id.trim().is_empty() || id.len() > MAX_ID {
			return Err(format!("request_id must be 1 to {MAX_ID} bytes and not blank"));
		}
		let plugin = match caller {
			Caller::Plugin(plugin) => Some(plugin.clone()),
			Caller::Carly { .. } => None,
		};
		Ok(Self { plugin, id })
	}
}

/// The chat program a request was sent to: a terminal instance's surface.
type Recipient = (u64, SurfaceId);

enum State {
	/// The pane holds it ([`super::QueuedPrompt`]).
	Queued,
	/// The chat has it.
	Sent(Recipient),
	Ended(Outcome),
	/// It ended, and [`KEPT`] others since.
	Forgotten,
}

struct Request {
	pane:      u64,
	/// The text's hash, to tell a resubmission from another prompt.
	text:      u64,
	/// What its submission was told, and a resubmission is again.
	admission: Admission,
	/// Names it between this window and the chat, which other windows prompt
	/// too.
	token:     String,
	state:     State,
}

/// The requests of one window.
#[derive(Default)]
pub(crate) struct Requests {
	all:   HashMap<Key, Request>,
	/// Those whose outcome is kept, oldest first.
	ended: VecDeque<Key>,
}

impl Requests {
	/// How request `key` to `pane` ended, `None` while it has not.
	///
	/// # Errors
	///
	/// An id this window does not know, one of another pane, or one that ended
	/// too long ago.
	pub(crate) fn outcome(&self, key: &Key, pane: u64) -> Result<Option<&Outcome>, String> {
		let request = self
			.all
			.get(key)
			.ok_or("no prompt was sent with this request_id in this window")?;
		if request.pane != pane {
			return Err("this request_id belongs to another pane".to_owned());
		}
		match &request.state {
			State::Queued | State::Sent(_) => Ok(None),
			State::Ended(outcome) => Ok(Some(outcome)),
			State::Forgotten => {
				Err(format!("this request's outcome was dropped: a window keeps the last {KEPT}"))
			},
		}
	}

	/// The pane handed the prompt of `token` to `to`.
	pub(super) fn sent(&mut self, token: &str, to: Recipient) {
		if let Some(request) = self.all.values_mut().find(|r| r.token == token) {
			request.state = State::Sent(to);
		}
	}

	/// A chat set [`REPORT`] to `value` in the pane whose turn is `turn`.
	pub(crate) fn report(&mut self, value: &str, turn: &mut AgentTurn) {
		let Ok(Report { token, outcome }) = serde_json::from_str(value) else {
			return;
		};
		let sent = |(_, r): &(&Key, &Request)| r.token == token && matches!(r.state, State::Sent(_));
		let Some(key) = self.all.iter().find(sent).map(|(key, _)| key.clone()) else {
			return;
		};
		// No turn starts to take a refused prompt up.
		if outcome == Outcome::Undelivered && turn.prompt.is_none() {
			turn.pending = false;
		}
		self.end(key, outcome);
	}

	fn end(&mut self, key: Key, outcome: Outcome) {
		if let Some(request) = self.all.get_mut(&key) {
			request.state = State::Ended(outcome);
			self.ended.push_back(key);
		}
		if self.ended.len() > KEPT
			&& let Some(oldest) = self.ended.pop_front()
			&& let Some(request) = self.all.get_mut(&oldest)
		{
			request.state = State::Forgotten;
		}
	}
}

/// The chat program that reads `pane`'s prompts now.
pub(super) fn recipient(pane: &Pane) -> Option<Recipient> {
	let surface = pane.term.as_ref()?.screen().surfaces().live()?;
	Some((pane.terminal_instance(), surface.key()))
}

/// Whether the chat program `to` in `pane` is gone. One whose host is out of
/// reach (no instance, or no screen yet) may still answer once it is back.
fn left(pane: &Pane, (instance, surface): Recipient) -> bool {
	let now = pane.terminal_instance();
	if pane.exited.is_some() || now != instance {
		return pane.exited.is_some() || now != 0;
	}
	pane.term.as_ref().is_some_and(|term| {
		let surfaces = term.screen().surfaces();
		!surfaces.get(surface).is_some_and(|s| s.listens())
	})
}

fn user_var<'a>(pane: &'a Pane, name: &str) -> Option<&'a str> {
	let vars = pane.term.as_ref()?.screen().user_vars();
	vars
		.iter()
		.find_map(|(key, value)| (key == name).then_some(value.as_str()))
}

/// Whether `pane` shows an open chat that takes requests.
fn takes(pane: &Pane) -> bool {
	!pane.hibernated
		&& !pane.waking
		&& pane.acp_session().is_some()
		&& user_var(pane, CAPABILITY) == Some("1")
}

/// Prompts agent `id` once for request `key`: a resubmission sends nothing
/// and answers as the first submission did.
///
/// # Errors
///
/// As [`super::try_ask`]; also an id used for another pane or text, a prompt
/// too long for the chat to read, a slash command, and an agent that isn't an
/// open `tern acp` chat.
pub(crate) fn ask(
	app: &mut Tern,
	key: Key,
	id: u64,
	prompt: &str,
	carly: bool,
) -> Result<Admission, String> {
	let text = stencil_hash::hash(prompt);
	if let Some(request) = app.session.requests.all.get(&key) {
		if request.pane != id || request.text != text {
			return Err("this request_id was used for another pane or prompt".to_owned());
		}
		return Ok(request.admission);
	}
	let token = if let Some(pane) = app.session.pane(id).filter(|pane| !super::exited(pane)) {
		if !takes(pane) {
			return Err("request_id needs an open `tern acp` chat in this pane".to_owned());
		}
		if prompt.trim_start().starts_with('/') {
			return Err("a prompt with a request_id can't be a slash command".to_owned());
		}
		if !fits(prompt) {
			return Err("the prompt is too long to send".to_owned());
		}
		let mut token = [0; 16];
		getrandom::fill(&mut token).map_err(|err| err.to_string())?;
		Some(format!("{:032x}", u128::from_ne_bytes(token)))
	} else {
		None
	};
	let admission = admit(app, Some(id), prompt, carly, token.as_deref())?;
	let state = match admission {
		Admission::Accepted => app.session.pane(id).and_then(recipient).map(State::Sent),
		Admission::Queued => Some(State::Queued),
		Admission::Busy | Admission::Exited | Admission::Gone => None,
	};
	if let (Some(token), Some(state)) = (token, state) {
		let request = Request { pane: id, text, admission, token, state };
		app.session.requests.all.insert(key, request);
	}
	Ok(admission)
}

/// Ends the requests whose pane dropped the prompt or whose chat went away;
/// whether any did.
pub(super) fn poll(session: &mut Session) -> bool {
	let mut ended = Vec::new();
	for (key, request) in &session.requests.all {
		let pane = session.pane(request.pane);
		let outcome = match request.state {
			State::Ended(_) | State::Forgotten => continue,
			State::Queued => {
				let held = pane
					.and_then(|pane| pane.agent.prompt.as_ref())
					.and_then(|prompt| prompt.request.as_deref());
				if held == Some(request.token.as_str()) {
					continue;
				}
				Outcome::Undelivered
			},
			State::Sent(to) => {
				// A screen taken whole from the daemon has the report without
				// its event.
				let report = pane
					.and_then(|pane| user_var(pane, REPORT))
					.and_then(|value| serde_json::from_str::<Report>(value).ok())
					.filter(|report| report.token == request.token);
				match report {
					Some(report) => report.outcome,
					None if pane.is_some_and(|pane| !left(pane, to)) => continue,
					None => Outcome::Failed { error: "the chat closed before it answered".to_owned() },
				}
			},
		};
		ended.push((key.clone(), outcome));
	}
	let changed = !ended.is_empty();
	for (key, outcome) in ended {
		session.requests.end(key, outcome);
	}
	changed
}
