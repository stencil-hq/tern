//! Child transcripts on the host's agent tray. A card opens
//! the full conversation directly; the ACP session stays on the parent.

use std::{borrow::Cow, cmp::Reverse, fmt::Write as _};

use serde_json::Value;
use stencil_acp::ext::legacy;
use stencil_markdown::{self as markdown, Block};
use tern_sdk::ui::{self, Actions, Node};

use super::{compact, dock::Action};
use crate::{
	agy,
	model::ToolStatus,
	msg::Msg,
	transcript::{Observed, Transcript},
};

/// Finished subagents have a card each up to this many, then one for all.
const FINISHED_CARDS: usize = 3;
/// What the host calls that one.
const DONE: &str = "done";

/// What the chat itself runs on, for what to say of its subagents.
#[derive(Clone, Copy)]
pub(super) struct Chat<'a> {
	/// The models its agent lists, one for each thinking level.
	pub models: &'a [legacy::Model],
	/// The id of the one in use.
	pub model:  &'a str,
	/// The size of that one's context.
	pub window: Option<u64>,
}

/// The host owns selection and folds the finished tray down to dots.
pub(super) fn node(transcript: &Transcript, chat: Chat<'_>, now: u64) -> Node<Msg> {
	let (mut finished, mut stopped, mut agents) = (Vec::new(), Vec::new(), Vec::new());
	for agent in transcript.observed() {
		let cards = match agent.tool.status {
			ToolStatus::Done => &mut finished,
			ToolStatus::Cancelled => &mut stopped,
			_ => &mut agents,
		};
		cards.push(agent);
	}
	let quiet = agents.is_empty();
	agents.sort_by_key(|a| a.tool.status != ToolStatus::Error);
	let done = if finished.len() > FINISHED_CARDS {
		Some(done_card(std::mem::take(&mut finished)))
	} else {
		agents.append(&mut finished);
		None
	};
	let card = |a| card(a, chat, now);
	ui::col()
		.key("tray")
		.role("omp.tray")
		.prop("quiet", quiet)
		.prop("hub", true)
		.prop("readonly", true)
		.on_action("agents.open", Msg::Dock(Action::Agents))
		.on_action_with("tray.open", |a| {
			Msg::Dock(match a.value.as_ref().and_then(Value::as_str).unwrap_or_default() {
				DONE => Action::Agents,
				name => Action::Focus(name.to_owned()),
			})
		})
		.on_action_with("tray.peek", |_| Msg::Dock(Action::Agents))
		.children(
			agents
				.into_iter()
				.map(card)
				.chain(done)
				.chain(stopped.into_iter().map(card)),
		)
		.into()
}

/// The one card of the `finished` subagents: how many, and who ended last. As
/// omp's; a click on it lists them all.
fn done_card(mut finished: Vec<Observed<'_>>) -> Node<Msg> {
	finished.sort_by_key(|a| Reverse(a.tool.started + a.tool.took.unwrap_or(0)));
	let named = &finished[..finished.len().min(3)];
	let mut names = named.iter().map(|a| a.name).collect::<Vec<_>>().join(", ");
	if finished.len() > named.len() {
		let _ = write!(names, " +{}", finished.len() - named.len());
	}
	let count = stencil_i18n::tr!("view_tray.done", count = finished.len());
	ui::col()
		.key(DONE)
		.role("omp.tray.card")
		.prop("item", "done")
		.prop("ref", DONE)
		.prop("status", "done")
		.prop("count", finished.len())
		.prop("look", false)
		.tone("success")
		.aria(format!("{count}: {names}"))
		.child(
			ui::row()
				.key("head")
				.role("omp.tray.head")
				.align("center")
				.gap("xs")
				.child(
					ui::text(count)
						.key("name")
						.role("omp.tray.name")
						.grow(1.0)
						.wrap("none")
						.truncate("end"),
				),
		)
		.child(
			ui::text(names)
				.key("doing")
				.role("omp.tray.doing")
				.wrap("none")
				.truncate("end"),
		)
		.into()
}

fn card(agent: Observed<'_>, chat: Chat<'_>, now: u64) -> Node<Msg> {
	let tool = agent.tool;
	let (status, tone) = match tool.status {
		ToolStatus::Running => ("running", "accent"),
		ToolStatus::Pending => ("queued", "muted"),
		ToolStatus::Done => ("done", "success"),
		ToolStatus::Error => ("failed", "error"),
		ToolStatus::Cancelled => ("stopped", "warning"),
	};
	let age = tool
		.took
		.unwrap_or_else(|| now.saturating_sub(tool.started));
	let mut time = ui::elapsed()
		.key("time")
		.role("omp.tray.time")
		.format("short")
		.age(i64::try_from(age).unwrap_or(i64::MAX));
	if let Some(took) = tool.took {
		time = time.stopped(took);
	}
	let mut head = ui::row()
		.key("head")
		.role("omp.tray.head")
		.align("center")
		.gap("xs")
		.child(
			ui::text(agent.name)
				.key("name")
				.role("omp.tray.name")
				.grow(1.0)
				.wrap("none")
				.truncate("end"),
		)
		.child(time);
	let tools = agent.tools();
	if tools > 0 {
		head = head.child(
			ui::row()
				.key("tools")
				.role("omp.tray.tools")
				.align("center")
				.child(ui::text(format!("/{tools}")).key("n").wrap("none"))
				.child(ui::icon("gear").key("icon").tone("muted")),
		);
	}
	let activity = agent.activity().trim().lines().next().unwrap_or_default();
	let doing = match tool.note {
		Some("disconnected") => stencil_i18n::tr!("transcript.disconnected"),
		Some("needs input") => stencil_i18n::tr!("transcript.needs_input"),
		_ => {
			let activity = &activity[..activity.floor_char_boundary(1000)];
			// What it calls is no Markdown.
			let mut line = if agent.calling() {
				activity.to_owned()
			} else {
				plain(activity)
			};
			line.truncate(line.floor_char_boundary(240));
			line.into()
		},
	};
	let mut card = ui::col()
		.key(tool.id.as_str())
		.role("omp.tray.card")
		.prop("item", "agent")
		.prop("ref", agent.name)
		.prop("status", status)
		.prop("look", false)
		.tone(tone)
		.aria(format!("{}, {status}, {doing}", agent.name))
		.child(head)
		.child(
			ui::text(doing.into_owned())
				.key("doing")
				.role("omp.tray.doing")
				.wrap("none")
				.truncate("end"),
		);
	// Its own log knows more than what it was launched with.
	let request = agent.request();
	let model = request.map_or_else(
		|| {
			let args = tool.raw_input.as_ref();
			args
				.and_then(|i| i.get("Model").or_else(|| i.get("model")))
				.and_then(Value::as_str)
				.filter(|model| *model != "inherit")
				.unwrap_or_default()
				.to_owned()
		},
		|request| agy::named(chat.models, &request.model),
	);
	if !model.is_empty() {
		let used = request.map_or(0, agy::Request::context);
		// How much fits is only known of the chat's own model.
		let own = agy::base(chat.models, chat.model);
		let window = chat.window.filter(|size| {
			*size > 0 && request.is_some_and(|request| agy::base(chat.models, &request.model) == own)
		});
		let mut meta = ui::row()
			.key("meta")
			.role("omp.tray.meta")
			.gap("sm")
			.align("center")
			.child(
				ui::text(model)
					.key("model")
					.role("omp.tray.model")
					.wrap("none")
					.truncate("end")
					.grow(1.0)
					.shrink(1.0),
			);
		if used > 0 {
			let stats = window.map_or_else(|| compact(used), |size| format!("{}%", used * 100 / size));
			meta = meta.child(
				ui::text(stats)
					.key("stats")
					.role("omp.tray.stats")
					.wrap("none"),
			);
		}
		card = card.child(meta);
	}
	card.into()
}

/// The read-only caption replaces the draft and send controls. The tray's
/// MAIN bar dispatches the same exit as the header and Escape.
pub(super) fn header(agent: Observed<'_>) -> Node<Msg> {
	ui::row()
		.key("focus")
		.role("omp.composer.focus")
		.gap("xs")
		.align("center")
		.child(ui::icon("eye").key("eye"))
		.child(
			ui::row()
				.key("task")
				.align("center")
				.gap("xs")
				.on_click(Msg::Dock(Action::Task(agent.tool.id.clone())))
				.child(
					ui::text(stencil_i18n::tr!("view_tools_agents.task").into_owned())
						.key("label")
						.wrap("none"),
				)
				.child(ui::icon("chevron-right").key("arrow").tone("muted")),
		)
		.child(
			ui::text(agent.name)
				.key("agent")
				.role("omp.composer.agent")
				.wrap("none")
				.truncate("end"),
		)
		.child(
			ui::text(stencil_i18n::tr!("view_dock.read_only").into_owned())
				.key("mode")
				.wrap("none"),
		)
		.child(
			ui::row()
				.key("exit")
				.role("omp.composer.exit")
				.gap("xs")
				.align("center")
				.actions(Actions::new().click("focus:Main"))
				.on_click(Msg::Dock(Action::Back))
				.child(ui::kbd(["escape"]).key("key"))
				.child(ui::text(stencil_i18n::tr!("overlays_auth.back").into_owned()).key("back")),
		)
		.into()
}

/// Markdown `line` as the plain text that a card's one line has room for: a
/// link's URL would hide the rest.
fn plain(line: &str) -> String {
	fn text<'a>(blocks: &[Block<'a>]) -> Option<Cow<'a, str>> {
		blocks.iter().find_map(|block| match block {
			Block::Heading { content, .. } | Block::Paragraph(content) => {
				Some(markdown::plain(content))
			},
			Block::List { items, .. } => items.iter().find_map(|item| text(&item.blocks)),
			Block::Quote(blocks) => text(blocks),
			_ => None,
		})
	}
	let parsed = markdown::parse(line, &markdown::Options::default());
	text(&parsed.blocks).map_or_else(|| line.to_owned(), Cow::into_owned)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	/// The texts of the one subagent's card by key, its child having logged
	/// `steps`.
	fn card_of(launch: &Value, steps: &[Value]) -> Vec<(String, String)> {
		let mut t = Transcript::new();
		t.submit("go", 0, 1_000);
		for status in ["in_progress", "completed"] {
			let update = json!({"sessionUpdate": "tool_call", "toolCallId": "one", "status": status,
				"title": "Run invoke_subagent", "name": "invoke_subagent", "rawInput": launch});
			t.apply(serde_json::from_value(update).expect("an update"), 1_100, &mut |_, _| None);
		}
		let steps = steps
			.iter()
			.map(|step| serde_json::from_value(step.clone()).expect("a step"));
		let update = agy::Update {
			call:    "one".into(),
			session: "child".into(),
			status:  ToolStatus::Running,
			steps:   steps.collect(),
		};
		assert!(t.agy_launch("one").is_some());
		t.observe("parent", update, 1_500);
		let models = [
			("gemini-4-neon-high", "Gemini Neon (High)"),
			("gemini-4-neon-xhigh", "Gemini Neon (XHigh)"),
			("gemini-4-hydrogen-high", "Gemini Hydrogen (High)"),
		]
		.map(|(id, name)| legacy::Model {
			id:          id.to_owned(),
			name:        name.to_owned(),
			description: None,
		});
		let texts = |model: &str| {
			let chat = Chat { models: &models, model, window: Some(1_048_576) };
			let tray = node(&t, chat, 2_000);
			let mut texts = Vec::new();
			let mut rest = vec![&tray];
			while let Some(node) = rest.pop() {
				let prop = |name: &str| node.props().get(name).and_then(Value::as_str);
				if let (Some(key), Some(text)) = (prop("key"), prop("text")) {
					texts.push((key.to_owned(), text.to_owned()));
				}
				rest.extend(node.child_nodes());
			}
			texts.retain(|(key, _)| matches!(key.as_str(), "doing" | "model" | "stats"));
			texts.sort();
			texts
		};
		// A session's model goes by an id with its level or without.
		let shown = texts("gemini-4-neon");
		assert_eq!(shown, texts("gemini-4-neon-high"));
		shown
	}

	#[test]
	fn a_cards_line_loses_marks_and_nothing_else() {
		for (line, plain) in [
			("## Result", "Result"),
			("#42 is fixed", "#42 is fixed"),
			("-1 is left", "-1 is left"),
			("Fixed [readme](file:///p/(old)/README.md).", "Fixed readme."),
			("`2**10` is **1,024**", "2**10 is 1,024"),
			("2 ** 10", "2 ** 10"),
			("a[0] and [b]", "a[0] and [b]"),
			("1. Fixed _parser_", "Fixed parser"),
			("> See [a [nested] label](file:///docs/a.md)", "See a [nested] label"),
		] {
			assert_eq!(super::plain(line), plain);
		}
	}

	/// The cards of a chat whose subagents, named by their calls, got to this
	/// state after so long.
	fn cards(agents: &[(&str, ToolStatus, u64)]) -> Vec<(String, String)> {
		let mut t = Transcript::new();
		t.submit("go", 0, 1_000);
		for (call, status, took) in agents {
			for launch in ["in_progress", "completed"] {
				let update = json!({"sessionUpdate": "tool_call", "toolCallId": call, "status": launch,
					"title": "Run invoke_subagent", "name": "invoke_subagent",
					"rawInput": {"Role": call, "Prompt": "Check it"}});
				t.apply(serde_json::from_value(update).expect("an update"), 1_000, &mut |_, _| None);
			}
			assert!(t.agy_launch(call).is_some());
			let update = agy::Update {
				call:    (*call).to_owned(),
				session: format!("child-{call}"),
				status:  *status,
				steps:   Vec::new(),
			};
			t.observe("parent", update, 1_000 + took);
		}
		node(&t, Chat { models: &[], model: "", window: None }, 90_000)
			.child_nodes()
			.iter()
			.map(|card| {
				let prop = |name: &str| card.props()[name].as_str().expect("a text").to_owned();
				(prop("ref"), prop("aria"))
			})
			.collect()
	}

	#[test]
	fn finished_subagents_share_a_card_once_there_are_more_than_three() {
		use ToolStatus::{Cancelled, Done, Error, Running};
		let names = |cards: &[(String, String)]| -> Vec<String> {
			cards.iter().map(|(name, _)| name.clone()).collect()
		};
		let few = cards(&[
			("a", Done, 5_000),
			("off", Cancelled, 1_000),
			("b", Done, 9_000),
			("c", Done, 7_000),
			("run", Running, 0),
		]);
		assert_eq!(names(&few), ["run", "a", "b", "c", "off"]);
		let many = cards(&[
			("a", Done, 5_000),
			("off", Cancelled, 9_500),
			("b", Done, 9_000),
			("run", Running, 0),
			("c", Done, 7_000),
			("bad", Error, 9_900),
			("d", Done, 1_000),
			("e", Done, 2_000),
		]);
		assert_eq!(names(&many), ["bad", "run", "done", "off"]);
		assert_eq!(many[2].1, "5 done: b, c, a +2");
	}

	#[test]
	fn a_card_says_what_its_subagent_runs_on_and_how_full_its_context_is() {
		let launch = json!({"Role": "Review", "Model": "inherit", "Prompt": "Check it"});
		let replied = |model: &str, text: &str| {
			json!({"type": "PLANNER_RESPONSE", "step_index": 1, "created_at": "2026-01-02T03:04:05Z",
				"content": text, "model": model, "input_tokens": 4_088, "cache_read_tokens": 300_000})
		};
		let text = |key: &str, text: &str| (key.to_owned(), text.to_owned());
		let linked =
			"- **Done**: Fixed [`pay.py`](file:///work/src/pay.py#L3) and **[x]** in [a](b.md).";
		assert_eq!(card_of(&launch, &[replied("gemini-4-neon-xhigh", linked)]), [
			text("doing", "Done: Fixed pay.py and [x] in a."),
			text("model", "Gemini Neon · xhigh"),
			text("stats", "29%"),
		]);
		// The id of a model's tier, and one that isn't listed: nobody says how
		// much fits into those.
		let on = |id: &str| card_of(&launch, &[replied(id, "Hi.")]).split_off(1);
		assert_eq!(on("gemini-4-hydrogen-tiered-high"), [
			text("model", "Gemini Hydrogen · high"),
			text("stats", "304K"),
		]);
		assert_eq!(on("gemini-5"), [text("model", "gemini-5"), text("stats", "304K")]);
		// A call's file stands as it is.
		let reads = json!({"type": "PLANNER_RESPONSE", "step_index": 2, "created_at": "2026-01-02T03:04:05Z",
			"tool_calls": [{"name": "read_file", "args": {"Path": "pay/__init__.py"}}]});
		let doing = card_of(&launch, &[replied("gemini-5", "**Reading.**"), reads]).remove(0);
		assert_eq!(doing, text("doing", "pay/__init__.py"));
		// Until it replied, what it was launched with, when that says anything.
		assert_eq!(card_of(&launch, &[]), [text("doing", "Check it")]);
		let launch = json!({"Role": "Review", "Model": "flash", "Prompt": "Check it"});
		assert_eq!(card_of(&launch, &[]), [text("doing", "Check it"), text("model", "flash")]);
	}
}
