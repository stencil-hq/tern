//! The user's status line of Antigravity's own interface, in the chat's bar.

use serde_json::{Value, json};
use stencil_acp::acp;

use super::App;
use crate::{agy::status::StatusLine, config::select_of, osc};

impl App {
	/// Starts over with the status line the user has set up by now.
	pub(super) fn load_status_line(&mut self) {
		self.status_line = match &self.home {
			Some(home) if self.agy() => Some(StatusLine::load(home, self.wake())),
			_ => None,
		};
	}

	/// Shows what the status line said and has it say more when the chat's
	/// state changed. `columns`: the pane's width.
	pub(super) fn refresh_status_line(&mut self, columns: u32) {
		// Until another chat is open, its parts come one by one.
		if self.session.opening.is_some() {
			return;
		}
		let Some(mut line) = self.status_line.take() else {
			return;
		};
		self.screen.dirty |= line.take();
		line.update(|| self.status(columns), &self.launch.cwd, self.wake());
		self.status_line = Some(line);
	}

	/// The id of the model in use as agy lists it, with its thinking level
	/// (`gemini-4-neon-high`), else as the session has it.
	fn model_id(&self) -> Option<String> {
		let Some(model) = self.picked(&acp::SessionConfigOptionCategory::Model) else {
			return Some(self.session.legacy.as_ref()?.current.clone());
		};
		let leveled = self
			.active_effort()
			.map(|level| format!("{model}-{}", level.value))
			.filter(|id| self.listed_models().iter().any(|model| model.id == *id));
		Some(leveled.unwrap_or_else(|| model.to_owned()))
	}

	/// The value in use of the session's option of `category`.
	fn picked(&self, category: &acp::SessionConfigOptionCategory) -> Option<&str> {
		let (_, options) = select_of(&self.transcript.session.config, category)?;
		Some(&*options.current_value.0)
	}

	/// The chat's state in the form agy gives a status line, as far as the chat
	/// knows it.
	fn status(&self, columns: u32) -> Value {
		let session = &self.transcript.session;
		let id = self.session.id.as_ref().map_or("", |id| &*id.0);
		let version = self
			.agent
			.init
			.as_ref()
			.and_then(|init| init.agent_info.as_ref())
			.map_or("", |info| info.version.as_str());
		let mut status = json!({
			"product": "antigravity",
			"version": version,
			"session_id": id,
			"conversation_id": id,
			"cwd": self.launch.cwd,
			"workspace": {"current_dir": self.launch.cwd, "project_dir": self.launch.cwd},
			"model": {
				"id": self.model_id(),
				"display_name": self.active_model(),
				"effort": self.active_effort().map(|level| &level.value),
			},
			"agent_state": if self.prompts.turn.is_some() { "working" } else { "idle" },
			"subagents": self.transcript.observed().map(|agent| json!({
				"name": agent.name,
				"status": if agent.tool.took.is_none() { "running" } else { "completed" },
			})).collect::<Vec<_>>(),
			"terminal_width": columns,
			// The window shows the folder's branch and changes itself.
			"tern": {"checkout": self.checkout},
		});
		if matches!(self.requests.blocker(), Some((osc::Kind::Permission, _))) {
			status["tool_confirmation_pending"] = json!(true);
		}
		if let Some(title) = &session.title {
			status["conversation_title"] = json!(title);
		}
		let mode = self
			.picked(&acp::SessionConfigOptionCategory::Mode)
			.or(session.mode.as_deref());
		if let Some(mode) = mode.filter(|mode| *mode != "default") {
			status["cycle_mode"] = json!(mode);
		}
		if let Some(usage) = session.usage.as_ref().filter(|usage| usage.size > 0) {
			let used = usage.used as f64 * 100.0 / usage.size as f64;
			status["context_window"] = json!({
				"context_window_size": usage.size,
				"used_percentage": used,
				"remaining_percentage": 100.0 - used,
			});
		}
		if !self.prompts.queue.is_empty() {
			status["pending_input_count"] = json!(self.prompts.queue.len());
		}
		status
	}
}
