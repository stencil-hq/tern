//! Opening sessions (new, loaded, resumed, forked), moving them to another
//! folder, listing them, and setting their models, modes and options.

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;
use stencil_acp::{
	RpcError, acp,
	ext::{self, legacy},
};

use super::{
	App, CLAUDE, Ui,
	requests::{Pending, Request, SettingOrigin},
};
use crate::{
	Start, agy,
	config::{choices, select_of},
	model::{Entry, Tone},
	osc,
	overlay::{self, Feed},
	overlays::picker::{self, Picker},
	transcript::ForkPoint,
	view::dock::{Delivery, Queued},
};

/// How a session [`App::adopt`] takes on came to be.
pub(super) enum Opened {
	/// Created now, with the model agy's own settings name, if it applies.
	New(Option<String>),
	/// Loaded, resumed, forked or rewound: it gets back what it was set to.
	Reopened,
}

/// The MCP servers whose transport the agent takes (stdio always; HTTP and
/// SSE when `mcpCapabilities` says so), and the names of those left out.
pub(super) fn mcp_for(
	servers: &[acp::McpServer],
	caps: &acp::McpCapabilities,
) -> (Vec<acp::McpServer>, Vec<String>) {
	let mut kept = Vec::with_capacity(servers.len());
	let mut skipped = Vec::new();
	for server in servers {
		let (takes, name) = match server {
			acp::McpServer::Stdio(s) => (true, &s.name),
			acp::McpServer::Http(s) => (caps.http, &s.name),
			acp::McpServer::Sse(s) => (caps.sse, &s.name),
			_ => {
				tracing::debug!("an MCP server of an unknown transport is left out");
				continue;
			},
		};
		if takes {
			kept.push(server.clone());
		} else {
			skipped.push(name.clone());
		}
	}
	(kept, skipped)
}

/// The `--add-dir` directories a session can take (absolute and existing),
/// and those left out.
pub(super) fn usable_dirs(dirs: &[PathBuf]) -> (Vec<PathBuf>, Vec<&PathBuf>) {
	let (kept, skipped): (Vec<&PathBuf>, Vec<&PathBuf>) =
		dirs.iter().partition(|d| d.is_absolute() && d.is_dir());
	(kept.into_iter().cloned().collect(), skipped)
}

/// The folder a session runs in and the directories it reaches besides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
	/// Its working directory.
	pub(super) cwd:      PathBuf,
	/// Its `additionalDirectories`.
	pub(super) add_dirs: Vec<PathBuf>,
}

/// Where a stored session the picker names (its `cwd` and
/// `additionalDirectories`) opens, for a chat in `here` launched with
/// `--add-dir` `launch_dirs`: in its own folder with its own directories when
/// that is elsewhere; else here, with the launch's directories and its own.
pub(super) fn place_of(
	here: &Path,
	launch_dirs: &[PathBuf],
	cwd: Option<&Path>,
	dirs: &[PathBuf],
) -> Place {
	if let Some(cwd) = cwd.filter(|cwd| *cwd != here) {
		Place { cwd: cwd.to_path_buf(), add_dirs: dirs.to_vec() }
	} else {
		let mut add_dirs = launch_dirs.to_vec();
		for dir in dirs {
			if !add_dirs.contains(dir) {
				add_dirs.push(dir.clone());
			}
		}
		Place { cwd: here.to_path_buf(), add_dirs }
	}
}

/// `session/list` from `cursor` of the sessions in `cwd`, or of every folder's
/// for [`overlay::Scope::All`].
pub(super) fn list_request(
	cwd: &Path,
	scope: overlay::Scope,
	cursor: Option<String>,
) -> acp::ListSessionsRequest {
	let cwd = (scope == overlay::Scope::Here).then(|| cwd.to_path_buf());
	acp::ListSessionsRequest::new().cwd(cwd).cursor(cursor)
}

/// `extra` merged into `base` ([`merge_into`]).
pub(super) fn merge_meta(base: Option<acp::Meta>, extra: acp::Meta) -> acp::Meta {
	let mut meta = base.unwrap_or_default();
	merge_into(&mut meta, extra);
	meta
}

/// `extra`'s keys added to `base`, objects under the same key merged key by
/// key.
fn merge_into(base: &mut acp::Meta, extra: acp::Meta) {
	for (key, value) in extra {
		match (base.get_mut(&key), value) {
			(Some(Value::Object(inner)), Value::Object(more)) => {
				merge_into(inner, more);
			},
			(_, value) => {
				base.insert(key, value);
			},
		}
	}
}

/// The value of `config`'s select option of `category` matching `wanted` by
/// id, else by name (case-insensitively): the option's id, the value, and
/// whether it is the current one.
pub(super) fn config_pick(
	config: &[acp::SessionConfigOption],
	category: &acp::SessionConfigOptionCategory,
	wanted: &str,
) -> Option<(acp::SessionConfigId, acp::SessionConfigValueId, bool)> {
	let (option, select) = select_of(config, category)?;
	let values = choices(select);
	let hit = values
		.iter()
		.find(|v| &*v.value.0 == wanted)
		.or_else(|| values.iter().find(|v| v.name.eq_ignore_ascii_case(wanted)))?;
	Some((option.id.clone(), hit.value.clone(), hit.value == select.current_value))
}

/// Resolve an Antigravity selection against this session, not a hardcoded
/// model catalog. Newer agents split `Gemini … (High)` into two options;
/// an exact match (including `Orchestrator (Neon)`) always wins.
pub(super) fn saved_model(
	config: &[acp::SessionConfigOption],
	legacy: Option<&legacy::Models>,
	saved: &str,
) -> Option<(overlay::ModelChoice, Option<acp::SessionConfigValueId>)> {
	use acp::SessionConfigOptionCategory::{Model, ThoughtLevel};
	if let Some((id, value, current)) = config_pick(config, &Model, saved) {
		return (!current).then_some((overlay::ModelChoice::Config(id, value), None));
	}
	let old =
		legacy.and_then(|models| legacy_find(models, saved).or_else(|| spelled(models, saved)));
	let label = old.map_or(saved, |m| m.name.as_str());
	if let Some((name, level)) = label
		.strip_suffix(')')
		.and_then(|s| s.rsplit_once(" ("))
		.or_else(|| saved.rsplit_once('-'))
		&& let Some((id, value, current)) = config_pick(config, &Model, name)
		&& let Some((_, effort, same)) =
			config_pick(config, &ThoughtLevel, &level.to_ascii_lowercase())
	{
		return (!(current && same))
			.then_some((overlay::ModelChoice::Config(id, value), Some(effort)));
	}
	let old = old?;
	(old.id != legacy?.current).then(|| (overlay::ModelChoice::Legacy(old.id.clone()), None))
}

/// The legacy model matching `model` by id, else by name
/// (case-insensitively).
pub(super) fn legacy_find<'a>(
	models: &'a legacy::Models,
	model: &str,
) -> Option<&'a legacy::Model> {
	models.available.iter().find(|m| m.id == model).or_else(|| {
		models
			.available
			.iter()
			.find(|m| m.name.eq_ignore_ascii_case(model))
	})
}

/// Antigravity's legacy model whose id `name` spells: lowercase ASCII
/// letters and digits, other runs a single `-`. agy keeps accepting names it
/// has since shortened (`Gemini 4 Neon (XHigh)` spells `gemini-4-neon-xhigh`,
/// now `Gemini Neon (XHigh)`), which its settings and `--model` may still
/// hold. Other agents' ids aren't spelled from their names.
fn spelled<'a>(models: &'a legacy::Models, name: &str) -> Option<&'a legacy::Model> {
	let mut id = String::with_capacity(name.len());
	for c in name.chars() {
		if c.is_ascii_alphanumeric() {
			id.push(c.to_ascii_lowercase());
		} else if !id.is_empty() && !id.ends_with('-') {
			id.push('-');
		}
	}
	if id.ends_with('-') {
		id.pop();
	}
	models.available.iter().find(|m| m.id == id)
}

impl App {
	/// `picker` with Delete when the agent can delete sessions.
	pub(super) fn deletable(&self, picker: Picker) -> Picker {
		if !self.agent.can_delete() {
			return picker;
		}
		let note = if self.launch.agent.id == CLAUDE {
			stencil_i18n::tr!("app_session.this_deletes_its_transcript")
		} else {
			std::borrow::Cow::Borrowed("")
		};
		picker.deletable(note)
	}

	/// Opens the session `launch.start` asks for, once initialized.
	pub(super) fn open_start(&mut self) {
		match self.launch.start.clone() {
			Start::New => self.new_session(),
			Start::Resume(id) => self.reopen(acp::SessionId::new(id)),
			Start::Fork(id) => {
				if self.agent.can_fork() {
					self.fork_session(acp::SessionId::new(id), None);
				} else {
					self.transcript.notice(
						Tone::Warning,
						stencil_i18n::tr!(
							"app_session.can_t_fork_sessions_this_is_a_new_one",
							agent = self.name()
						),
					);
					self.new_session();
				}
			},
			Start::Continue if self.agent.can_list() => self.list(None, Pending::Newest),
			Start::Continue if self.session.index.is_some() => {
				let newest = self.session.index.as_ref().and_then(|i| {
					i.sessions(Some(self.launch.cwd.as_path()))
						.into_iter()
						.next()
				});
				match newest {
					Some(info) => self.reopen(info.session_id),
					None => self.new_session(),
				}
			},
			Start::Pick(search) if self.agent.can_list() || self.session.index.is_some() => {
				let picker = Picker::startup()
					.searching(search.unwrap_or_default())
					.scoped(overlay::Scope::Here)
					.in_folder(&self.launch.cwd);
				let picker = self.deletable(picker);
				self.overlays.open(picker);
				self.session.scope = overlay::Scope::Here;
				self.fetch_sessions(None);
			},
			Start::Continue | Start::Pick(_) => self.new_session(),
		}
	}

	/// `session/fork` of session `id` in the chat's folder; the copy opens
	/// once forked. For a rewind it is cut after the message `cut` names, with
	/// the transcript entries to keep should the agent refuse.
	pub(super) fn fork_session(&mut self, id: acp::SessionId, cut: Option<(&ForkPoint, usize)>) {
		let dirs = self.launch.add_dirs.clone();
		let (servers, dirs) = self.extras(&dirs);
		let mut meta = self.session_meta();
		if let Some((at, _)) = cut {
			let fork = ext::fork_meta(&at.message_id, at.fingerprint.as_deref(), at.occurrence);
			meta = Some(merge_meta(meta, fork));
		}
		let request = acp::ForkSessionRequest::new(id, self.launch.cwd.clone())
			.mcp_servers(servers)
			.additional_directories(dirs)
			.meta(meta);
		let keep = cut.map(|(_, keep)| keep);
		self.request(acp::AGENT_METHOD_NAMES.session_fork, &request, Pending::Fork(keep));
	}

	/// `session/new`: a chat of its own.
	pub(super) fn new_session(&mut self) {
		self.new_session_with_prefix(0, None);
	}

	/// `session/new`; for a rewind the agent can't cut, the chat goes on from
	/// session `from`, with its first `keep` entries and its settings.
	///
	/// Both ride on the request, so a failed switch leaves the old transcript
	/// intact and a retried request uses the same boundary.
	pub(super) fn new_session_with_prefix(&mut self, keep: usize, from: Option<acp::SessionId>) {
		let dirs = self.launch.add_dirs.clone();
		let (servers, dirs) = self.extras(&dirs);
		let request = acp::NewSessionRequest::new(self.launch.cwd.clone())
			.mcp_servers(servers)
			.additional_directories(dirs)
			.meta(self.session_meta());
		let what = Pending::New(keep, None, from);
		self.request(acp::AGENT_METHOD_NAMES.session_new, &request, what);
	}

	/// `session/new` in `place`, standing in for a session the agent can't
	/// reopen: once it opens, the chat moves there and says why the
	/// conversation didn't come along.
	fn renew_in(&mut self, place: Place) {
		let (servers, dirs) = self.extras(&place.add_dirs);
		let request = acp::NewSessionRequest::new(place.cwd.clone())
			.mcp_servers(servers)
			.additional_directories(dirs)
			.meta(self.session_meta());
		let what = Pending::New(0, Some(place), None);
		self.request(acp::AGENT_METHOD_NAMES.session_new, &request, what);
	}

	/// The session [`Self::renew_in`] asked for opened as `id`: it says why
	/// the conversation didn't come along, and the chat moves to `place` as
	/// it is adopted.
	pub(super) fn renewed(&mut self, id: &acp::SessionId, place: Place) {
		self.transcript.notice(
			Tone::Warning,
			stencil_i18n::tr!(
				"app_session.can_t_reopen_sessions_this_is_a_new_one",
				agent = self.name()
			),
		);
		self.session.moving = Some((id.clone(), place));
	}

	/// Whether a session is opening: until it answers, what the chat sends
	/// or where it moves would reach the session it replaces.
	pub(super) fn opening_session(&self) -> bool {
		self.requests.in_flight(|p| {
			matches!(p, Pending::New(..) | Pending::Fork(_) | Pending::Load(_) | Pending::Resume(_))
		})
	}

	/// Whether a model, thinking level, mode or option the chat set is still
	/// unanswered: a prompt sent now could run without it (the saved model's
	/// thinking level only goes out once the model is set).
	pub(super) fn settling(&self) -> bool {
		self.requests.in_flight(|p| {
			matches!(
				p,
				Pending::SetConfig { .. } | Pending::SetLegacyModel { .. } | Pending::SetMode { .. }
			)
		})
	}

	/// The launch's MCP servers and the directories `add_dirs` as this agent
	/// takes them, with one notice each (per chat) for what it can't.
	fn extras(&mut self, add_dirs: &[PathBuf]) -> (Vec<acp::McpServer>, Vec<PathBuf>) {
		let none = acp::McpCapabilities::default();
		let caps = self.agent.caps();
		let mcp = caps.map_or(&none, |c| &c.mcp_capabilities);
		let roots = caps.is_some_and(|c| c.session_capabilities.additional_directories.is_some());
		let (servers, left_out) = mcp_for(&self.launch.mcp_servers, mcp);
		let (dirs, unusable) = if roots {
			let (dirs, unusable) = usable_dirs(add_dirs);
			let unusable: Vec<String> = unusable.iter().map(|d| d.display().to_string()).collect();
			(dirs, unusable)
		} else {
			(Vec::new(), Vec::new())
		};
		if !left_out.is_empty() && !self.session.noticed.mcp {
			self.session.noticed.mcp = true;
			self.transcript.notice(
				Tone::Info,
				stencil_i18n::tr!(
					"app_session.mcp_excluded",
					agent = self.name(),
					servers = left_out.join(", ")
				),
			);
		}
		if !add_dirs.is_empty() && !self.session.noticed.dirs {
			if !roots {
				self.session.noticed.dirs = true;
				self.transcript.notice(
					Tone::Info,
					stencil_i18n::tr!("app_session.no_extra_dirs", agent = self.name()),
				);
			} else if !unusable.is_empty() {
				self.session.noticed.dirs = true;
				self.transcript.notice(
					Tone::Warning,
					stencil_i18n::tr!(
						"app_session.not_an_existing_absolute_directory_left_out",
						paths = unusable.join(", ")
					),
				);
			}
		}
		(servers, dirs)
	}

	/// Reopens stored session `id` in the chat's folder.
	pub(super) fn reopen(&mut self, id: acp::SessionId) {
		let place =
			Place { cwd: self.launch.cwd.clone(), add_dirs: self.launch.add_dirs.clone() };
		self.reopen_in(id, place);
	}

	/// Reopens stored session `id` in `place`: `session/load` (the transcript
	/// replays from empty, the old one set aside until the load answers),
	/// else `session/resume`, else a new session in the chat's folder. The
	/// chat moves to `place` once the session opens.
	pub(super) fn reopen_in(&mut self, id: acp::SessionId, place: Place) {
		let caps = self.agent.caps();
		let load = caps.is_some_and(|c| c.load_session);
		let resume = caps.is_some_and(|c| c.session_capabilities.resume.is_some());
		if !load && !resume {
			let here =
				Place { cwd: self.launch.cwd.clone(), add_dirs: self.launch.add_dirs.clone() };
			return self.renew_in(here);
		}
		// Picking another session replaces the replay. A late answer to the
		// previous pick must neither adopt it nor roll back the new replay.
		if self.session.opening.is_some() {
			let reopening = |p: &Pending| matches!(p, Pending::Load(_) | Pending::Resume(_));
			self.forget(reopening);
			self.sign_in.retry.take_if(|r| reopening(&r.what));
		}
		let here = place.cwd == self.launch.cwd && place.add_dirs == self.launch.add_dirs;
		self.session.moving = (!here).then(|| (id.clone(), place.clone()));
		self.session.opening = Some(id.clone());
		self.news.forget();
		if load {
			self.session.observer = None;
			self.screen.child = None;
			// A load replacing another keeps the chat set aside first.
			if self.session.kept.is_none() {
				self.session.kept = Some(self.transcript.set_aside());
			} else {
				self.transcript.clear();
			}
			self.transcript.push(Entry::Welcome);
			let (servers, dirs) = self.extras(&place.add_dirs);
			let request = acp::LoadSessionRequest::new(id.clone(), place.cwd)
				.mcp_servers(servers)
				.additional_directories(dirs)
				.meta(self.session_meta());
			self.request(acp::AGENT_METHOD_NAMES.session_load, &request, Pending::Load(id));
		} else if resume {
			let (servers, dirs) = self.extras(&place.add_dirs);
			let request = acp::ResumeSessionRequest::new(id.clone(), place.cwd)
				.mcp_servers(servers)
				.additional_directories(dirs)
				.meta(self.session_meta());
			self.request(acp::AGENT_METHOD_NAMES.session_resume, &request, Pending::Resume(id));
		}
	}

	/// Follows the saved directory reported by `OpenCode` on startup, not
	/// when moving an open chat.
	pub(super) fn retry_reopen_in_session_folder(
		&mut self,
		id: &acp::SessionId,
		err: &RpcError,
	) -> bool {
		// A pending move already has a destination, from the picker or this
		// retry.
		if self.session.id.is_some()
			|| self.session.moving.is_some()
			|| err.code != RpcError::INVALID_PARAMS
			|| !self
				.agent
				.init
				.as_ref()
				.and_then(|init| init.agent_info.as_ref())
				.is_some_and(|info| info.name.eq_ignore_ascii_case("opencode"))
		{
			return false;
		}
		let Some(data) = &err.data else {
			return false;
		};
		let Some(directory) = data.get("directory").and_then(Value::as_str).map(Path::new) else {
			return false;
		};
		if !directory.is_absolute()
			|| directory == self.launch.cwd
			|| data.get("sessionId").and_then(Value::as_str) != Some(&id.0)
			|| data.get("cwd").and_then(Value::as_str).map(Path::new) != Some(&self.launch.cwd)
		{
			return false;
		}
		let place = Place { cwd: directory.to_owned(), add_dirs: self.launch.add_dirs.clone() };
		self.reopen_in(id.clone(), place);
		true
	}

	/// Restore the original conversation before reporting a failed load or
	/// resume. On startup there is no previous session to return to.
	pub(super) fn reopen_failed(&mut self, id: &acp::SessionId, report: impl FnOnce(&mut Self)) {
		self.session.opening.take_if(|opening| opening == id);
		self.session.moving.take_if(|(session, _)| session == id);
		if let Some(kept) = self.session.kept.take() {
			self.transcript.put_back(kept);
		}
		report(self);
		if self.session.id.is_none() {
			self.new_session();
		}
	}

	/// Moves the chat to `cwd`, the folder Tern's folder chip picked
	/// (`session.move`): the open session reopens there, the chat following
	/// it once it opens ([`Self::reopen_in`]); a new one opens there when the
	/// agent can't reopen it, the chat following it the same way. Not while
	/// a turn runs or a session opens.
	pub(super) fn move_session(&mut self, ui: &mut Ui, cwd: PathBuf) {
		if cwd == self.launch.cwd {
			return;
		}
		if self.prompts.turn.is_some() {
			self.transcript.notice(
				Tone::Warning,
				stencil_i18n::tr!("app_session.stop_the_turn_esc_before_moving_to_another_folder")
					.into_owned(),
			);
			return;
		}
		if self.opening_session() {
			self.transcript.notice(
				Tone::Warning,
				stencil_i18n::tr!("app_session.wait_for_the_session_to_open_before_moving")
					.into_owned(),
			);
			return;
		}
		let reopens = self
			.agent
			.caps()
			.is_some_and(|c| c.load_session || c.session_capabilities.resume.is_some());
		let place = Place { cwd, add_dirs: self.launch.add_dirs.clone() };
		match self
			.session
			.id
			.clone()
			.filter(|_| self.agent.client.is_some())
		{
			Some(id) if reopens => self.reopen_in(id, place),
			Some(_) => self.renew_in(place),
			None => self.move_to(ui, place),
		}
	}

	/// `session/close` of `session`, replaced by another, when the agent
	/// supports it.
	fn close_session(&mut self, session: acp::SessionId) {
		if self.agent.can_close() {
			let request = acp::CloseSessionRequest::new(session);
			self.request(acp::AGENT_METHOD_NAMES.session_close, &request, Pending::Close);
		}
	}

	/// `session/list` from `cursor`: the chat's folder's sessions, or every
	/// folder's for the sessions picker scoped to all.
	fn list(&mut self, cursor: Option<String>, what: Pending) {
		let scope = match what {
			Pending::Sessions => self.session.scope,
			_ => overlay::Scope::Here,
		};
		let request = list_request(&self.launch.cwd, scope, cursor);
		self.request(acp::AGENT_METHOD_NAMES.session_list, &request, what);
	}

	/// The sessions picker's next page from `cursor` (the first without):
	/// `session/list`, else Tern's own index.
	pub(super) fn fetch_sessions(&mut self, cursor: Option<String>) {
		if self.agent.can_list() {
			return self.list(cursor, Pending::Sessions);
		}
		let Some(index) = &self.session.index else {
			return;
		};
		let folder =
			(self.session.scope == overlay::Scope::Here).then_some(self.launch.cwd.as_path());
		let list = index.sessions(folder);
		self
			.overlays
			.feed(picker::SESSIONS, Feed::Sessions { list, next: None });
	}

	/// The sessions picker switched to `scope`: the page loading for the
	/// other one is dropped and the first of this one fetched.
	pub(super) fn rescope(&mut self, scope: overlay::Scope) {
		self.session.scope = scope;
		self.forget(|p| matches!(p, Pending::Sessions));
		self.fetch_sessions(None);
	}

	/// Records the open session in Tern's index (when kept) as used now,
	/// with `title` when given.
	pub(super) fn index_session(&mut self, title: Option<&str>) {
		let (Some(index), Some(session)) = (&mut self.session.index, &self.session.id) else {
			return;
		};
		if let Err(err) = index.touch(&session.0, &self.launch.cwd, title, Timestamp::now()) {
			tracing::warn!(%err, "saving the session index failed");
		}
	}

	/// The chat moves to `place`: host terminals, `@` completion and paths
	/// resolve there and Tern hears the folder (OSC 7).
	fn move_to(&mut self, ui: &mut Ui, place: Place) {
		if place.cwd != self.launch.cwd {
			tracing::info!(cwd = %place.cwd.display(), "the chat follows the session's folder");
			ui.raw(&osc::place(&place.cwd));
			if let Some(client) = &mut self.agent.client {
				client.set_cwd(place.cwd.clone());
			}
		}
		self.launch.cwd = place.cwd;
		self.launch.add_dirs = place.add_dirs;
		if let Some(id) = &self.session.id
			&& let Some(token) = &self.resume_token
			&& let Some(seq) = osc::resume(
				self.launch.exe.as_deref(),
				&self.launch.agent.id,
				&id.0,
				&self.launch.cwd,
				token,
			) {
			ui.raw(&seq);
		}
	}

	/// A session exists: the user variable, its modes and options, the
	/// launch's `--model`/`--mode`/`--prompt`, Antigravity's saved settings
	/// ([`Opened`]), then the queue.
	pub(super) fn adopt(
		&mut self,
		ui: &mut Ui,
		id: acp::SessionId,
		modes: Option<acp::SessionModeState>,
		config: Option<Vec<acp::SessionConfigOption>>,
		opened: Opened,
	) {
		ui.raw(&osc::session(&self.launch.agent.id, &id.0));
		// A load already reset the transcript before its replay. A new
		// session or a resume keeps the scrollback, not its agent routes.
		let replayed = self.session.opening.as_ref() == Some(&id)
			&& self.agent.caps().is_some_and(|c| c.load_session);
		self.session.opening = None;
		if replayed {
			self.session.kept = None;
		}
		if !replayed && self.session.id.as_ref().is_some_and(|old| *old != id) {
			self.session.observer = None;
			self.screen.child = None;
			self.transcript.forget_observed();
		}
		if let Some(old) = self.session.id.take_if(|old| *old != id) {
			self.close_session(old);
			self.status.clear(ui);
		}
		if let Some((_, place)) = self.session.moving.take_if(|(session, _)| *session == id) {
			self.move_to(ui, place);
		}
		self.session.moving = None;
		// ACP asks clients that support config options to ignore the legacy
		// modes when an agent sends both (pi-acp sends its thinking level as
		// each), else the dock shows the same setting twice.
		let modes = modes.filter(|_| config.as_ref().is_none_or(Vec::is_empty));
		if let Some(modes) = &modes {
			self.transcript.session.mode = Some(modes.current_mode_id.0.to_string());
		}
		self.session.modes = modes;
		if let Some(config) = config {
			self.transcript.session.config = config;
		}
		if let Some(token) = &self.resume_token {
			if let Some(seq) = osc::resume(
				self.launch.exe.as_deref(),
				&self.launch.agent.id,
				&id.0,
				&self.launch.cwd,
				token,
			) {
				ui.raw(&seq);
			} else if let Some(clear) = osc::resume_clear(token) {
				ui.raw(&clear);
			}
		}
		self.session.id = Some(id);
		self.sign_in.signed_out = false;
		self.index_session(None);
		self.ask_quota();
		if let Opened::New(Some(saved)) = &opened
			&& let Some((model, effort)) =
				saved_model(&self.transcript.session.config, self.session.legacy.as_ref(), saved)
		{
			// A launch override has precedence over the CLI's stored level.
			let effort = effort.filter(|_| self.session.started || self.launch.effort.is_none());
			self.switch_model(model, effort);
		}
		let reopened = self.agy() && matches!(opened, Opened::Reopened);
		let first = !self.session.started;
		if first {
			self.session.started = true;
			// A reopened Antigravity chat takes these with its saved settings.
			if !reopened {
				if let Some(model) = self.launch.model.clone() {
					self.apply_model(&model);
				}
				if let Some(effort) = self.launch.effort.clone() {
					self.apply_effort(&effort);
				}
			}
			if let Some(text) = self.launch.prompt.take() {
				self.prompts.queue.insert(0, Queued {
					text,
					attachments: Vec::new(),
					delivery: Delivery::Interrupt,
				});
			}
		}
		// `--mode` applies only to the session the chat launches with.
		let mut mode = self.launch.mode.take();
		if self.agy()
			&& let Some(id) = &self.session.id
		{
			match opened {
				Opened::New(_) => {
					mode = mode.or_else(|| agy::picked_mode(&self.launch.state_dir));
				},
				Opened::Reopened => {
					let saved = agy::chat_settings(&self.launch.state_dir, &id.0);
					// A launch flag takes the place of the saved value.
					let flag = |value: &Option<String>| value.clone().filter(|_| first);
					let model = flag(&self.launch.model).or(saved.model);
					let effort = flag(&self.launch.effort).or(saved.thought_level);
					self.restore_model(model, effort);
					mode = mode.or(saved.mode);
				},
			}
		}
		if let Some(mode) = mode {
			self.apply_mode(&mode, SettingOrigin::Automatic);
		}
		self.drain_queue(ui);
	}

	/// Sets a reopened chat's `model`, then thought level `effort`. After a
	/// change of model, the level is matched against the ones the agent offers
	/// once it agreed.
	fn restore_model(&mut self, model: Option<String>, effort: Option<String>) {
		if let Some(model) = model {
			let config = &self.transcript.session.config;
			if let Some((id, value, false)) =
				config_pick(config, &acp::SessionConfigOptionCategory::Model, &model)
			{
				let effort = effort.map(acp::SessionConfigValueId::new);
				return self.switch_model(overlay::ModelChoice::Config(id, value), effort);
			}
			self.apply_model(&model);
		}
		if let Some(effort) = effort {
			self.apply_effort(&effort);
		}
	}

	/// `--model`: the model option's value matching `model` by id, else by
	/// name (case-insensitively), else the legacy model list's (for
	/// Antigravity, also the one whose id the name spells).
	pub(super) fn apply_model(&mut self, model: &str) {
		let config = &self.transcript.session.config;
		let agy = self.agy();
		match config_pick(config, &acp::SessionConfigOptionCategory::Model, model) {
			Some((_, _, true)) => {},
			Some((id, value, false)) => {
				self.set_config(id, acp::SessionConfigOptionValue::value_id(value));
			},
			// A model only the legacy list has: Antigravity lists each model's
			// thinking levels there as models of their own.
			None => match self.session.legacy.as_ref().and_then(|m| {
				legacy_find(m, model)
					.or_else(|| if agy { spelled(m, model) } else { None })
					.map(|hit| (hit.id.clone(), hit.id == m.current))
			}) {
				Some((_, true)) => {},
				Some((id, false)) => self.set_legacy_model(id, None),
				None => {
					self.transcript.notice(
						Tone::Warning,
						stencil_i18n::tr!(
							"app_session.has_no_model_named",
							agent = self.name(),
							model = model
						),
					);
				},
			},
		}
	}

	/// `--effort`: the thought-level option's value matching `effort` by id,
	/// else by name (case-insensitively).
	pub(super) fn apply_effort(&mut self, effort: &str) {
		let config = &self.transcript.session.config;
		match config_pick(config, &acp::SessionConfigOptionCategory::ThoughtLevel, effort) {
			Some((_, _, true)) => {},
			Some((id, value, false)) => {
				self.set_config(id, acp::SessionConfigOptionValue::value_id(value));
			},
			None => {
				self.transcript.notice(
					Tone::Warning,
					stencil_i18n::tr!(
						"app_session.has_no_effort_named",
						agent = self.name(),
						effort = effort
					),
				);
			},
		}
	}

	/// The model switcher's pick: `model`, then thought level `effort` once
	/// the agent agreed to the model, matched against the levels it offers
	/// then ([`Self::apply_effort`]).
	pub(super) fn switch_model(
		&mut self,
		model: overlay::ModelChoice,
		effort: Option<acp::SessionConfigValueId>,
	) {
		match model {
			overlay::ModelChoice::Config(id, value) => {
				let value = acp::SessionConfigOptionValue::value_id(value);
				self.change_config(id, value, effort, SettingOrigin::Automatic);
			},
			overlay::ModelChoice::Legacy(model) => self.set_legacy_model(model, effort),
		}
	}

	/// The legacy `session/set_model`, then thought level `effort`; the chip
	/// follows once the agent agrees.
	fn set_legacy_model(&mut self, model: String, effort: Option<acp::SessionConfigValueId>) {
		let Some(session) = &self.session.id else {
			return;
		};
		let body = legacy::set_model_params(session, &model);
		self.send(Request {
			what:   Pending::SetLegacyModel { model, effort },
			method: legacy::SET_MODEL,
			params: body,
		});
	}

	/// Switches to `mode` (from `--mode`, `/mode` or what was saved): a session
	/// mode by id or name, else the mode option's value.
	pub(super) fn apply_mode(&mut self, mode: &str, origin: SettingOrigin) {
		let by_mode = self.session.modes.as_ref().and_then(|m| {
			m.available_modes
				.iter()
				.find(|x| &*x.id.0 == mode)
				.or_else(|| {
					m.available_modes
						.iter()
						.find(|x| x.name.eq_ignore_ascii_case(mode))
				})
				.map(|x| x.id.clone())
		});
		if let Some(id) = by_mode {
			return self.set_mode(id, origin);
		}
		let config = &self.transcript.session.config;
		match config_pick(config, &acp::SessionConfigOptionCategory::Mode, mode) {
			Some((id, value, _)) => {
				let value = acp::SessionConfigOptionValue::value_id(value);
				self.change_config(id, value, None, origin);
			},
			None => {
				self.transcript.notice(
					Tone::Warning,
					stencil_i18n::tr!("app_session.has_no_mode_named", agent = self.name(), mode = mode),
				);
			},
		}
	}

	/// The agent accepted `value` for the `category` setting of the session
	/// `params` names. Antigravity's is saved for when the chat is reopened,
	/// and a mode the user picked for new chats too.
	pub(super) fn setting_accepted(
		&self,
		params: &Value,
		category: acp::SessionConfigOptionCategory,
		value: &str,
		origin: SettingOrigin,
	) {
		let Some(session) = params["sessionId"].as_str().filter(|_| self.agy()) else {
			return;
		};
		let picked =
			origin == SettingOrigin::UserPick && category == acp::SessionConfigOptionCategory::Mode;
		self.save_settings(session, [(category, value)]);
		if picked && let Err(err) = agy::save_picked_mode(&self.launch.state_dir, value) {
			tracing::warn!(%err, "saving the Antigravity mode failed");
		}
	}

	/// Saves the current values in `options`, the full set of Antigravity
	/// session `session`, except those its requests in flight are still to set:
	/// until then `options` can hold a default that a restore is about to
	/// replace. `effort_next`: the thought level is about to be set.
	pub(super) fn save_current_settings(
		&self,
		session: &str,
		options: &[acp::SessionConfigOption],
		effort_next: bool,
	) {
		use acp::SessionConfigOptionCategory::{Mode, Model, ThoughtLevel};
		if !self.agy() {
			return;
		}
		let current = [Mode, Model, ThoughtLevel]
			.into_iter()
			.filter(|category| {
				(!effort_next || *category != ThoughtLevel)
					&& !self.requests.still_sets(session, category)
			})
			.filter_map(|category| {
				let (_, select) = select_of(options, &category)?;
				Some((category, &*select.current_value.0))
			});
		self.save_settings(session, current);
	}

	/// The agent sent `update` about `session`. Antigravity's settings for the
	/// open chat are saved.
	pub(super) fn save_reported_settings(
		&self,
		session: &acp::SessionId,
		update: &acp::SessionUpdate,
	) {
		use acp::SessionConfigOptionCategory::Mode;
		if !self.agy() || self.session.id.as_ref() != Some(session) {
			return;
		}
		match update {
			acp::SessionUpdate::CurrentModeUpdate(u)
				if !self.requests.still_sets(&session.0, &Mode) =>
			{
				self.save_settings(&session.0, [(Mode, &*u.current_mode_id.0)]);
			},
			acp::SessionUpdate::ConfigOptionUpdate(u) => {
				self.save_current_settings(&session.0, &u.config_options, false);
			},
			_ => {},
		}
	}

	/// Saves `settings` as Antigravity session `session`'s, keeping the ones
	/// they don't name.
	fn save_settings<'a>(
		&self,
		session: &str,
		settings: impl IntoIterator<Item = (acp::SessionConfigOptionCategory, &'a str)>,
	) {
		use acp::SessionConfigOptionCategory::{Mode, Model, ThoughtLevel};
		let state_dir = &self.launch.state_dir;
		let mut saved = agy::chat_settings(state_dir, session);
		let mut changed = false;
		for (category, value) in settings {
			let slot = match category {
				Mode => &mut saved.mode,
				Model => &mut saved.model,
				ThoughtLevel => &mut saved.thought_level,
				_ => continue,
			};
			if slot.as_deref() != Some(value) {
				*slot = Some(value.to_owned());
				changed = true;
			}
		}
		if changed && let Err(err) = agy::save_chat_settings(state_dir, session, &saved) {
			tracing::warn!(%err, "saving the Antigravity chat's settings failed");
		}
	}

	/// Session `to` goes on from session `from`, as a fork or a rewind: it
	/// starts with that chat's settings.
	pub(super) fn copy_settings(&self, from: &str, to: &acp::SessionId) {
		if !self.agy() {
			return;
		}
		let state_dir = &self.launch.state_dir;
		let saved = agy::chat_settings(state_dir, from);
		if let Err(err) = agy::save_chat_settings(state_dir, &to.0, &saved) {
			tracing::warn!(%err, "copying the Antigravity chat's settings failed");
		}
	}

	/// `session/set_mode`.
	pub(super) fn set_mode(&mut self, mode: acp::SessionModeId, origin: SettingOrigin) {
		let Some(session) = self.session.id.clone() else {
			return;
		};
		// Shown at once; the answer (or a `current_mode_update`) confirms.
		self.transcript.session.mode = Some(mode.0.to_string());
		let request = acp::SetSessionModeRequest::new(session, mode.clone());
		let what = Pending::SetMode { mode, origin };
		self.request(acp::AGENT_METHOD_NAMES.session_set_mode, &request, what);
	}

	/// `session/set_config_option`.
	pub(super) fn set_config(
		&mut self,
		id: acp::SessionConfigId,
		value: acp::SessionConfigOptionValue,
	) {
		self.change_config(id, value, None, SettingOrigin::Automatic);
	}

	/// [`Self::set_config`] for a value the user chose just now.
	pub(super) fn pick_config(
		&mut self,
		id: acp::SessionConfigId,
		value: acp::SessionConfigOptionValue,
	) {
		self.change_config(id, value, None, SettingOrigin::UserPick);
	}

	/// `session/set_config_option`, then thought level `effort` once it is
	/// answered.
	fn change_config(
		&mut self,
		id: acp::SessionConfigId,
		value: acp::SessionConfigOptionValue,
		effort: Option<acp::SessionConfigValueId>,
		origin: SettingOrigin,
	) {
		let Some(session) = self.session.id.clone() else {
			return;
		};
		// Shown at once; the answer carries the whole set.
		let mut setting = None;
		for option in &mut self.transcript.session.config {
			if option.id != id {
				continue;
			}
			if let acp::SessionConfigOptionValue::ValueId { value } = &value {
				setting = option
					.category
					.clone()
					.map(|category| (category, value.clone()));
			}
			match (&mut option.kind, &value) {
				(
					acp::SessionConfigKind::Select(s),
					acp::SessionConfigOptionValue::ValueId { value },
				) => {
					s.current_value = value.clone();
				},
				(
					acp::SessionConfigKind::Boolean(b),
					acp::SessionConfigOptionValue::Boolean { value },
				) => {
					b.current_value = *value;
				},
				_ => {},
			}
		}
		let request = acp::SetSessionConfigOptionRequest::new(session, id, value);
		self.request(
			acp::AGENT_METHOD_NAMES.session_set_config_option,
			&request,
			Pending::SetConfig { setting, effort, origin },
		);
	}
}
