//! Results of opted-in prompts, retained by the submitting window.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tern_acpchat::prompt_request::{self, Outcome};

use super::{super::Caller, Admission, RequestTarget, admit, exited};
use crate::{
	session::{
		Pane, Session,
		hosts::{self, HostRef},
	},
	view::Tern,
};

const RETAINED: usize = 128;

/// A request belongs to the plugin that submitted it, or Carly.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RequestKey {
	plugin: Option<String>,
	id:     String,
}

impl RequestKey {
	pub(crate) fn new(caller: &Caller, id: String) -> Result<Self, String> {
		if id.trim().is_empty() || id.len() > 256 {
			return Err(stencil_i18n::tr!("cli.plugins_ops_agents.request_id_invalid").into_owned());
		}
		let plugin = match caller {
			Caller::Plugin(id) => Some(id.clone()),
			Caller::Carly { .. } => None,
		};
		Ok(Self { plugin, id })
	}
}

struct Request {
	key:         RequestKey,
	pane:        u64,
	prompt_len:  usize,
	prompt_hash: [u8; 32],
	admission:   Admission,
}

struct Active {
	request:    Request,
	submission: RequestTarget,
	remote:     Option<RemoteOrigin>,
	delivered:  bool,
	report:     Option<Outcome>,
}

/// A remote daemon can reuse its pane instance numbers after restarting.
struct RemoteOrigin {
	host: HostRef,
	run:  Option<u64>,
}

enum Recipient<'a> {
	AwaitingRemote,
	Gone,
	Present(&'a Pane),
}

impl Active {
	fn recipient<'a>(&self, session: &'a Session, id: u64) -> Recipient<'a> {
		let Some(pane) = session.pane(id) else {
			return Recipient::Gone;
		};
		if let Some(remote) = &self.remote {
			let Some(host) = session.resolve_host(remote.host) else {
				return Recipient::Gone;
			};
			let Some(client) = host.link.client() else {
				return if self.delivered {
					Recipient::AwaitingRemote
				} else {
					Recipient::Gone
				};
			};
			if let (Some(original), Some(current)) = (remote.run, client.run())
				&& original != current
			{
				return Recipient::Gone;
			}
			if self.delivered && pane.terminal_instance() == 0 && client.screen_due(hosts::native(id))
			{
				return Recipient::AwaitingRemote;
			}
		}
		if pane.terminal_instance() == self.submission.instance {
			Recipient::Present(pane)
		} else {
			Recipient::Gone
		}
	}

	fn lost(&self) -> Outcome {
		if self.delivered {
			Outcome::Failed {
				error: stencil_i18n::tr!("cli.plugins_ops_agents.request_chat_ended").into_owned(),
			}
		} else {
			Outcome::Undelivered
		}
	}

	fn result(&self, session: &Session, id: u64) -> Option<Outcome> {
		let pane = match self.recipient(session, id) {
			Recipient::AwaitingRemote => return None,
			Recipient::Gone => return Some(self.lost()),
			Recipient::Present(pane) => pane,
		};
		// A restored screen may have the latest report but no events.
		if let Some(result) = variable(pane, prompt_request::RESULT)
			.and_then(|value| matching_report(value, &self.submission.token))
		{
			return Some(result);
		}
		let live = !exited(pane)
			&& !pane.hibernated
			&& pane.acp_session() == Some(self.submission.session.as_str())
			&& (self.delivered
				|| pane.agent.prompt.as_ref().is_some_and(|p| {
					p.request
						.as_ref()
						.is_some_and(|target| target.token == self.submission.token)
				}));
		(!live).then(|| self.lost())
	}
}

/// A pane owns at most one active request. Results outlive their panes.
#[derive(Default)]
pub(crate) struct Requests {
	active:   BTreeMap<u64, Active>,
	finished: VecDeque<(Request, Outcome)>,
	// A result can expire without making it safe to run the request again.
	expired:  BTreeSet<RequestKey>,
}

impl Requests {
	fn request(&self, key: &RequestKey) -> Option<(&Request, Option<&Outcome>)> {
		if let Some((request, outcome)) = self.finished.iter().find(|(r, _)| r.key == *key) {
			return Some((request, Some(outcome)));
		}
		self
			.active
			.values()
			.find(|turn| turn.request.key == *key)
			.map(|turn| (&turn.request, None))
	}

	pub(crate) fn result(&self, key: &RequestKey, pane: u64) -> Option<Option<Value>> {
		let (request, outcome) = self.request(key)?;
		(request.pane == pane).then(|| outcome.map(|outcome| json!(outcome)))
	}

	pub(crate) fn read_report(&mut self, pane: u64, instance: u64, value: &str) {
		if let Some(turn) = self.active.get_mut(&pane)
			&& turn.delivered
			&& turn.submission.instance == instance
			&& turn.report.is_none()
		{
			turn.report = matching_report(value, &turn.submission.token);
		}
	}

	pub(super) fn delivered(&mut self, pane: u64) {
		if let Some(active) = self.active.get_mut(&pane) {
			active.delivered = true;
		}
	}
}

fn matching_report(value: &str, token: &str) -> Option<Outcome> {
	let report = serde_json::from_str::<prompt_request::Finished<'_>>(value).ok()?;
	(report.token == token).then_some(report.outcome)
}

fn variable<'a>(pane: &'a Pane, name: &str) -> Option<&'a str> {
	pane
		.term
		.as_ref()
		.or(pane.ended.as_ref())?
		.screen()
		.user_vars()
		.iter()
		.find_map(|(key, value)| (key == name).then_some(value.as_str()))
}

pub(super) fn session(pane: &Pane) -> Option<&str> {
	pane
		.acp_session()
		.filter(|_| !pane.hibernated && variable(pane, prompt_request::CAPABILITY) == Some("1"))
}

pub(crate) fn submit_request(
	app: &mut Tern,
	id: u64,
	prompt: &str,
	carly: bool,
	key: RequestKey,
) -> Result<Admission, String> {
	if app.session.requests.expired.contains(&key) {
		return Err(stencil_i18n::tr!("cli.plugins_ops_agents.request_id_expired").into_owned());
	}
	if let Some((request, _)) = app.session.requests.request(&key) {
		if request.pane != id
			|| request.prompt_len != prompt.len()
			|| request.prompt_hash != <[u8; 32]>::from(Sha256::digest(prompt.as_bytes()))
		{
			return Err(stencil_i18n::tr!("cli.plugins_ops_agents.request_id_conflict").into_owned());
		}
		return Ok(request.admission);
	}
	if prompt.trim().is_empty() {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_prompt_must_not_be_blank").into_owned(),
		);
	}
	let Some(pane) = app.session.pane(id) else {
		return Ok(Admission::Gone);
	};
	if exited(pane) {
		return Ok(Admission::Exited);
	}
	if !pane.is_agent() {
		return Err(stencil_i18n::tr!("cli.plugins_cx_agents.pane_runs_no_agent").into_owned());
	}
	let Some(session) = session(pane) else {
		return Ok(Admission::Unsupported);
	};
	if prompt.trim_start().starts_with('/') {
		return Ok(Admission::Unsupported);
	}
	if !prompt_request::prompt_fits(prompt) {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.request_prompt_too_large").into_owned(),
		);
	}
	if app.session.requests.active.contains_key(&id) {
		return Ok(Admission::Busy);
	}
	let mut bytes = [0; 16];
	getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
	let submission = RequestTarget {
		token:    format!("{:032x}", u128::from_le_bytes(bytes)),
		session:  session.to_owned(),
		instance: pane.terminal_instance(),
	};
	let remote = app
		.session
		.host(hosts::host_of(id))
		.filter(|host| !host.is_local())
		.map(|host| RemoteOrigin {
			host: host.instance(),
			run:  host.link.client().and_then(|client| client.run()),
		});
	let admission = admit(app, Some(id), prompt, carly, Some(&submission))?;
	let delivered = matches!(admission, Admission::Accepted);
	if matches!(admission, Admission::Accepted | Admission::Queued) {
		let request = Request {
			key,
			pane: id,
			admission,
			prompt_len: prompt.len(),
			prompt_hash: Sha256::digest(prompt.as_bytes()).into(),
		};
		app.session.requests.active.insert(id, Active {
			request,
			submission,
			remote,
			delivered,
			report: None,
		});
	}
	Ok(admission)
}

pub(super) fn poll(session: &mut Session) -> bool {
	if session.requests.active.is_empty() {
		return false;
	}
	let mut requests = std::mem::take(&mut session.requests);
	let mut completed = Vec::new();
	for (&id, turn) in &mut requests.active {
		let result = turn.report.take().or_else(|| turn.result(session, id));
		if let Some(result) = result {
			if matches!(result, Outcome::Undelivered)
				&& turn.delivered
				&& let Some(pane) = session.pane_mut(id)
				&& !pane.working()
				&& pane.agent.prompt.is_none()
			{
				pane.agent.pending = false;
			}
			completed.push((id, result));
		}
	}
	let changed = !completed.is_empty();
	for (id, outcome) in completed {
		if requests.finished.len() == RETAINED
			&& let Some((old, _)) = requests.finished.pop_front()
		{
			requests.expired.insert(old.key);
		}
		let turn = requests
			.active
			.remove(&id)
			.expect("finished active request");
		requests.finished.push_back((turn.request, outcome));
	}
	session.requests = requests;
	changed
}
