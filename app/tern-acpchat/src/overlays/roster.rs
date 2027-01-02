//! The subagent roster (← omp's Agent Hub picker): the open session's
//! subagents with their task, status, tool count and run time. Enter opens
//! the subagent's transcript; `x` stops a running subagent whose
//! agent can cancel it.

use serde_json::{Value, json};
use tern_sdk::{Key, Node, ui};

use crate::{
	model::ToolStatus,
	msg::Msg,
	overlay::{Action, Effect, Feed, Overlay, Step},
	search,
	transcript::{SubagentRow, now_ms},
};

/// The subagent roster.
pub struct Roster {
	/// The subagents, depth-first (each child right after its parent).
	rows:     Vec<SubagentRow>,
	/// The highlighted row's id.
	selected: Option<String>,
	/// The pane has no room for columns beside the rows.
	narrow:   bool,
}

impl Roster {
	/// The roster's overlay key.
	pub const KEY: &str = "roster";

	/// The roster over `rows`, the first one highlighted.
	pub fn new(rows: Vec<SubagentRow>) -> Self {
		let selected = rows.first().map(|r| r.id.clone());
		Self { rows, selected, narrow: false }
	}

	/// The roster for a `narrow` pane, or a wide one.
	#[must_use]
	pub const fn narrow(mut self, narrow: bool) -> Self {
		self.narrow = narrow;
		self
	}

	/// The row ids, in order.
	fn ids(&self) -> Vec<String> {
		self.rows.iter().map(|r| r.id.clone()).collect()
	}

	/// The picker items at `now` (ms): tree rows indented by `depth`.
	fn items(&self, now: u64) -> Vec<Value> {
		self
			.rows
			.iter()
			.map(|r| {
				let (text, tone) = badge(r.status);
				let took = r.took.unwrap_or_else(|| now.saturating_sub(r.started));
				let mut item = json!({
					"id": r.id,
					"label": r.name,
					"detail": r.task,
					"depth": r.depth,
					"badges": [{"text": text, "tone": tone}],
				});
				if !self.narrow {
					item["facts"] = json!({"tools": r.tools, "time": elapsed(took)});
				}
				if !r.model.is_empty() {
					if self.narrow {
						item["detail"] = json!(format!("{} · {}", r.model, r.task));
					} else {
						item["facts"]["model"] = json!(r.model);
					}
				}
				item
			})
			.collect()
	}

	/// The highlighted row.
	fn selected_row(&self) -> Option<&SubagentRow> {
		let id = self.selected.as_deref()?;
		self.rows.iter().find(|r| r.id == id)
	}

	/// Open the child highlighted by the picker.
	fn view_child(&self, id: Option<&str>) -> Step {
		match id.filter(|id| self.rows.iter().any(|r| r.id == *id)) {
			Some(id) => Step::Finish(Effect::ViewChild(id.to_owned())),
			None => Step::Stay,
		}
	}

	/// The highlighted row when it can be stopped.
	fn stoppable(&self) -> Option<&SubagentRow> {
		self.selected_row().filter(|r| can_stop(r))
	}

	/// Stops the highlighted subagent, when it can be stopped.
	fn stop(&self) -> Step {
		match self.stoppable() {
			Some(row) => Step::Run(Effect::StopSubagent(row.session.clone())),
			None => Step::Stay,
		}
	}

	/// The action bar: Open, Stop for a stoppable selection, Close.
	fn actions(&self) -> Value {
		let mut actions = vec![
			json!({"id": "open", "keys": ["enter"], "label": stencil_i18n::tr!("overlays_roster.open_transcript").into_owned(), "primary": true}),
		];
		if self.stoppable().is_some() {
			actions.push(json!({"id": "stop", "keys": ["x"], "label": stencil_i18n::tr!("overlays_roster.stop").into_owned()}));
		}
		actions.push(json!({"end": true, "id": "close", "keys": ["esc"], "label": stencil_i18n::tr!("overlays_roster.close").into_owned()}));
		Value::Array(actions)
	}
}

/// Whether `row` runs and its agent can cancel it.
const fn can_stop(row: &SubagentRow) -> bool {
	row.cancellable && matches!(row.status, ToolStatus::Pending | ToolStatus::Running)
}

/// A status badge: its text and tone.
fn badge(status: ToolStatus) -> (std::borrow::Cow<'static, str>, &'static str) {
	match status {
		ToolStatus::Pending | ToolStatus::Running => {
			(stencil_i18n::tr!("overlays_roster.running"), "accent")
		},
		ToolStatus::Done => (stencil_i18n::tr!("overlays_roster.done"), "success"),
		ToolStatus::Error => (stencil_i18n::tr!("overlays_roster.failed"), "error"),
		ToolStatus::Cancelled => (stencil_i18n::tr!("overlays_roster.cancelled"), "warning"),
	}
}

/// The side preview of `row` as markdown: name, status, task and what the
/// subagent has said so far.
fn preview(row: &SubagentRow) -> String {
	let (status, _) = badge(row.status);
	let mut md = stencil_i18n::tr!(
		"overlays_roster.summary",
		name = row.name.as_str(),
		status = status,
		count = row.tools
	);
	if !row.task.is_empty() {
		md.push_str(&stencil_i18n::tr!("overlays_roster.task"));
		md.push_str(&row.task);
		md.push_str("\n\n");
	}
	if row.output.is_empty() {
		md.push_str(&stencil_i18n::tr!("overlays_roster.no_output_yet"));
	} else {
		md.push_str(&stencil_i18n::tr!("overlays_roster.output"));
		md.push_str(&row.output);
	}
	md
}

/// `42s`, `3m 05s`, `1h 02m`.
fn elapsed(ms: u64) -> String {
	let s = ms / 1000;
	match s {
		0..60 => format!("{s}s"),
		60..3600 => format!("{}m {:02}s", s / 60, s % 60),
		_ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
	}
}

impl Overlay for Roster {
	fn key(&self) -> &str {
		Self::KEY
	}

	fn node(&self, _id: &str) -> Node<Msg> {
		let items = self.items(now_ms());
		let on = |action: Action| Msg::Overlay(Self::KEY.to_owned(), action);
		let mut picker = ui::picker()
			.key(Self::KEY)
			.prop("title", stencil_i18n::tr!("overlays_roster.agents").into_owned())
			.prop("icon", "users")
			.prop("noun", "agents")
			.prop("layout", "tree")
			.prop("size", "lg")
			.prop("state", "ready")
			.prop("focus", "list")
			.prop("items", items)
			.prop("order", self.ids())
			.prop("empty", stencil_i18n::tr!("overlays_roster.no_subagents_yet").into_owned())
			.prop("total", self.rows.len())
			.prop("actions", self.actions())
			.on_select(move |item| on(Action::Select(item.to_owned())))
			.on_activate(move |item| on(Action::Activate(item.to_owned())));
		if !self.narrow {
			picker = picker.prop(
				"columns",
				json!([{"format": "dim", "id": "model"}, {"format": "num", "id": "tools"},
					{"format": "elapsed", "id": "time"}]),
			);
		}
		for act in ["open", "close", "stop"] {
			picker = picker.on_action_with(act, move |a| on(Action::Act(a.act.clone())));
		}
		if let Some(selected) = &self.selected {
			picker = picker.prop("selected", selected);
		}
		if let Some(row) = self.selected_row() {
			picker = picker.child(ui::md(preview(row)).key("preview"));
		}
		picker.into()
	}

	fn key_press(&mut self, key: &Key) -> Step {
		if key.is("escape") {
			return Step::Close;
		}
		if key.is("enter") {
			return self.view_child(self.selected.as_deref());
		}
		if key.is("x") {
			return self.stop();
		}
		let ids = self.ids();
		if let Some(to) = search::move_selection(key, &ids, self.selected.as_deref()) {
			self.selected = Some(to);
		}
		Step::Stay
	}

	fn action(&mut self, action: Action) -> Step {
		match action {
			Action::Select(item) => {
				self.selected = Some(item);
				Step::Stay
			},
			Action::Activate(item) => self.view_child(Some(&item)),
			Action::Act(act) if act == "open" => self.view_child(self.selected.as_deref()),
			Action::Act(act) if act == "close" => Step::Close,
			Action::Act(act) if act == "stop" => self.stop(),
			_ => Step::Stay,
		}
	}

	fn feed(&mut self, feed: Feed) {
		if let Feed::Narrow(narrow) = feed {
			self.narrow = narrow;
		} else if let Feed::Agents(rows) = feed {
			self.rows = rows;
			let kept = self
				.selected
				.as_ref()
				.is_some_and(|s| self.rows.iter().any(|r| r.id == *s));
			if !kept {
				self.selected = self.rows.first().map(|r| r.id.clone());
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A running subagent row `id`.
	fn row(id: &str) -> SubagentRow {
		SubagentRow {
			id:          id.into(),
			name:        id.into(),
			task:        "Explore".into(),
			status:      ToolStatus::Running,
			started:     0,
			took:        None,
			tools:       0,
			depth:       0,
			output:      String::new(),
			cancellable: false,
			model:       String::new(),
			session:     id.into(),
		}
	}

	#[test]
	fn rows_nest_by_depth_and_each_previews_its_own_task_and_output() {
		let mut child = row("child");
		child.depth = 1;
		child.task = "Check tests".into();
		child.output = "All green so far".into();
		let roster = Roster::new(vec![row("parent"), child.clone()]);
		let items = roster.items(0);
		let depths: Vec<_> = items.iter().map(|i| i["depth"].as_u64()).collect();
		assert_eq!(depths, [Some(0), Some(1)]);
		let shown = preview(&child);
		assert!(shown.contains("Check tests") && shown.contains("All green so far"));
		let parent = preview(roster.selected_row().expect("the first row is selected"));
		assert!(!parent.contains("All green so far"), "each row previews only itself");
	}

	#[test]
	fn a_phone_shows_the_model_before_the_task_and_no_columns() {
		let mut agent = row("a");
		agent.model = "Gemini Neon".into();
		let mut roster = Roster::new(vec![agent, row("b")]);
		assert_eq!(roster.items(0)[0]["facts"]["model"], "Gemini Neon");
		roster.feed(Feed::Narrow(true));
		let items = roster.items(0);
		assert_eq!(items[0]["detail"], "Gemini Neon · Explore");
		assert_eq!(items[1]["detail"], "Explore");
		assert!(items.iter().all(|item| item.get("facts").is_none()));
	}

	#[test]
	fn x_stops_a_cancellable_running_subagent_by_its_session() {
		let mut child = row("child#2");
		child.session = "child".into();
		child.cancellable = true;
		let mut roster = Roster::new(vec![row("plain"), child.clone()]);
		assert!(matches!(roster.key_press(&Key::named("x")), Step::Stay), "no cancel capability");
		assert!(!roster.actions().to_string().contains("\"stop\""));
		roster.action(Action::Select("child#2".into()));
		assert!(roster.actions().to_string().contains("\"stop\""));
		match roster.key_press(&Key::named("x")) {
			Step::Run(Effect::StopSubagent(session)) => assert_eq!(session, "child"),
			_ => panic!("x stops the selected subagent"),
		}
		child.status = ToolStatus::Done;
		roster.feed(Feed::Agents(vec![row("plain"), child]));
		assert!(
			matches!(roster.action(Action::Act("stop".into())), Step::Stay),
			"a settled one can't stop"
		);
	}

	#[test]
	fn feed_keeps_the_selection_by_id_and_falls_back_to_the_first() {
		let mut roster = Roster::new(vec![row("a"), row("b")]);
		roster.action(Action::Select("b".into()));
		roster.feed(Feed::Agents(vec![row("c"), row("a"), row("b")]));
		assert_eq!(roster.selected.as_deref(), Some("b"));
		roster.feed(Feed::Agents(vec![row("c"), row("a")]));
		assert_eq!(roster.selected.as_deref(), Some("c"));
		match roster.key_press(&Key::named("enter")) {
			Step::Finish(Effect::ViewChild(id)) => assert_eq!(id, "c"),
			_ => panic!("Enter opens the selected subagent"),
		}
	}
}
