//! Child transcripts on the host's agent tray. A click on a card looks closer
//! at it (omp's `omp.tray.peek`: what it runs on and its latest calls), from
//! where its full conversation opens; the ACP session stays on the parent.

use std::{borrow::Cow, cmp::Reverse, fmt::Write as _};

use serde_json::Value;
use stencil_acp::ext::legacy;
use stencil_markdown::{self as markdown, Block};
use tern_sdk::ui::{self, Actions, ButtonSize, Node};

use super::{
	compact,
	dock::{Action, FINISHED_REF as DONE, Look},
	duration, tools,
};
use crate::{
	agy,
	model::{Tool, ToolStatus},
	msg::Msg,
	transcript::{Observed, Transcript},
};

/// Finished subagents have a card each up to this many, then one for all.
const FINISHED_CARDS: usize = 3;
/// The closer look's role.
const PEEK: &str = "omp.tray.peek";
/// How many calls a closer look lists, and how many finished subagents.
const LATEST: usize = 5;
/// A running call's clock shows from this age on (ms), as omp's.
const CLOCK_FROM: u64 = 5_000;

/// What the chat itself runs on, for what to say of its subagents.
#[derive(Clone, Copy)]
pub(super) struct Chat<'a> {
	/// The models its agent lists, one for each thinking level.
	pub models: &'a [legacy::Model],
	/// The id of the one in use.
	pub model:  &'a str,
	/// The size of that one's context.
	pub window: Option<u64>,
	/// The card the user looks closer at.
	pub look:   Option<&'a Look>,
}

/// A TSP key is part of a dotted path. The length keeps a call id ending
/// in `.head`, for example, from naming another call's child node.
fn call_key(id: &str) -> String {
	format!("tool:{}:{id}", id.len())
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
	if finished.len() <= FINISHED_CARDS {
		agents.append(&mut finished);
	}
	finished.sort_by_key(|a| Reverse(a.tool.started + a.tool.took.unwrap_or(0)));
	let done = (!finished.is_empty()).then(|| done_card(&finished));
	// A card that is gone, or went into the one of all finished, takes its
	// closer look along.
	let look = match chat.look {
		Some(Look::Finished) if done.is_some() => Some((DONE, done_look(&finished, chat))),
		Some(Look::Child(id)) => agents
			.iter()
			.chain(&stopped)
			.find(|a| a.tool.id == *id)
			.map(|a| (a.name, look(*a, chat, now))),
		_ => None,
	};
	let card = |a| card(a, chat, now);
	let mut tray = ui::col()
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
		.on_action_with("tray.peek", |a| {
			let name = a.value.as_ref().and_then(Value::as_str).unwrap_or_default();
			Msg::Dock(Action::Look(name.to_owned()))
		})
		.children(
			agents
				.into_iter()
				.map(card)
				.chain(done)
				.chain(stopped.into_iter().map(card)),
		);
	if let Some((name, look)) = look {
		tray = tray.prop("peek", name).child(look);
	}
	tray.into()
}

/// A subagent's state as the tray calls it, its tone and its sign.
const fn state(status: ToolStatus) -> (&'static str, &'static str, &'static str) {
	match status {
		ToolStatus::Running => ("running", "accent", "●"),
		ToolStatus::Pending => ("queued", "muted", "○"),
		ToolStatus::Done => ("done", "success", "✓"),
		ToolStatus::Error => ("failed", "error", "▲"),
		ToolStatus::Cancelled => ("stopped", "warning", "■"),
	}
}

fn dot(status: ToolStatus) -> Node<Msg> {
	let (_, tone, sign) = state(status);
	ui::text(ui::span(sign).style(tone))
		.key("dot")
		.role("omp.tray.dot")
		.wrap("none")
		.into()
}

/// How long it runs, or ran.
fn clock(tool: &Tool, now: u64) -> Node<Msg> {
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
	time.into()
}

fn name(agent: Observed<'_>) -> ui::TextNode<Msg> {
	ui::text(agent.name)
		.key("name")
		.role("omp.tray.name")
		.wrap("none")
		.truncate("end")
}

/// The panel over the cards for one of them: what it runs on, its assignment
/// and its latest calls.
fn look(agent: Observed<'_>, chat: Chat<'_>, now: u64) -> Node<Msg> {
	let (model, context) = runs_on(agent, chat);
	let kind = tools::input(agent.tool, "TypeName")
		.or_else(|| tools::input(agent.tool, "subagent_type"))
		.filter(|kind| *kind != agent.name)
		.unwrap_or_default();
	let count = match agent.tools() {
		0 => String::new(),
		count => stencil_i18n::tr!("counts.tools", count = count),
	};
	let meta = facts([kind, &model, &count, &context]);
	let open = stencil_i18n::tr!("overlays_roster.open_transcript");
	let close = stencil_i18n::tr!("overlays_roster.close");
	let head = ui::row()
		.key("head")
		.role("omp.tray.peek.head")
		.gap("xs")
		.align("center")
		.child(dot(agent.tool.status))
		.child(name(agent).shrink(1.0))
		.child(
			ui::text(meta)
				.key("meta")
				.role("omp.tray.peek.meta")
				.wrap("none")
				.truncate("end")
				.grow(1.0)
				.shrink(1.0),
		)
		.child(clock(agent.tool, now))
		.child(
			ui::button(open)
				.key("open")
				.size(ButtonSize::Sm)
				.keys(["enter"])
				.on_click(Msg::Dock(Action::Focus(agent.name.to_owned()))),
		)
		.child(closer(close.as_ref()));
	let mut panel = ui::col()
		.key("peek")
		.role(PEEK)
		.prop("ref", agent.name)
		.child(head);
	let task = plain(agent.assignment.trim().lines().next().unwrap_or_default());
	if !task.is_empty() {
		panel = panel.child(
			ui::text(short(task))
				.key("task")
				.role("omp.tray.peek.task")
				.wrap("none")
				.truncate("end"),
		);
	}
	let latest = agent.latest_calls(LATEST);
	if !latest.is_empty() {
		let calls = latest.into_iter().map(|call| step(call, now));
		panel = panel.child(ui::col().key("tail").role("omp.tray.tail").children(calls));
	}
	panel.into()
}

/// One call of a closer look.
fn step(call: &Tool, now: u64) -> Node<Msg> {
	let (state, started) = match call.status {
		ToolStatus::Done => ("ok", None),
		ToolStatus::Error | ToolStatus::Cancelled => ("err", None),
		ToolStatus::Running | ToolStatus::Pending => ("run", Some(call.started)),
	};
	let mut row = ui::row()
		.key(call_key(&call.id))
		.role("omp.tray.ev")
		.prop("state", state)
		.gap("xs")
		.align("center")
		.child(
			ui::text(tools::plain_name(call))
				.key("tool")
				.role("omp.tray.ev.tool")
				.wrap("none"),
		)
		.child(
			ui::text(short(tools::summary(call)))
				.key("text")
				.role("omp.tray.ev.text")
				.wrap("none")
				.truncate("end")
				.grow(1.0),
		);
	if started.is_some_and(|started| now.saturating_sub(started) > CLOCK_FROM) {
		row = row.child(clock(call, now));
	}
	row.into()
}

/// The panel over the card of all `finished` subagents: the last that ended,
/// each with what it said at the end. A click opens its conversation.
fn done_look(finished: &[Observed<'_>], chat: Chat<'_>) -> Node<Msg> {
	let shown = &finished[..finished.len().min(LATEST)];
	let entry = |agent: &Observed<'_>| -> Node<Msg> {
		let (model, _) = runs_on(*agent, chat);
		let took = agent.tool.took.map(duration).unwrap_or_default();
		let count = match agent.tools() {
			0 => String::new(),
			count => stencil_i18n::tr!("counts.tools", count = count),
		};
		let meta = facts([&model, &took, &count]);
		let said = if agent.calling() {
			String::new()
		} else {
			short(plain(agent.activity().trim().lines().next().unwrap_or_default()))
		};
		ui::row()
			.key(call_key(&agent.tool.id))
			.role("omp.tray.done.item")
			.prop("ref", agent.name)
			.prop("status", "done")
			.gap("xs")
			.align("center")
			.aria(facts([agent.name, &meta, &said]))
			.on_click(Msg::Dock(Action::Focus(agent.name.to_owned())))
			.child(dot(ToolStatus::Done))
			.child(name(*agent).shrink(1.0))
			.child(
				ui::text(ui::span(meta).style("dim"))
					.key("meta")
					.role("omp.tray.meta")
					.wrap("none"),
			)
			.child(
				ui::text(said)
					.key("line")
					.role("omp.tray.line")
					.wrap("none")
					.truncate("end")
					.grow(1.0)
					.shrink(1.0),
			)
			.into()
	};
	let mut list = ui::col()
		.key("done")
		.role("omp.tray.done")
		.children(shown.iter().map(entry));
	if finished.len() > shown.len() {
		let more = stencil_i18n::tr!("view_tray.earlier", count = finished.len() - shown.len());
		list = list.child(
			ui::row()
				.key("more")
				.role("omp.tray.done.more")
				.on_click(Msg::Dock(Action::Agents))
				.child(ui::text(more).key("text").wrap("none")),
		);
	}
	let close = stencil_i18n::tr!("overlays_roster.close");
	ui::col()
		.key("peek")
		.role(PEEK)
		.prop("ref", DONE)
		.child(
			ui::row()
				.key("head")
				.role("omp.tray.peek.head")
				.gap("xs")
				.align("center")
				.child(dot(ToolStatus::Done))
				.child(
					ui::text(stencil_i18n::tr!("view_tray.done", count = finished.len()))
						.key("name")
						.role("omp.tray.name")
						.grow(1.0)
						.wrap("none"),
				)
				.child(closer(close.as_ref())),
		)
		.child(list)
		.into()
}

/// The button that closes a closer look.
fn closer(label: &str) -> ui::Button<Msg> {
	ui::button("")
		.key("close")
		.size(ButtonSize::Sm)
		.icon("x")
		.aria(label)
		.title(label)
		.on_click(Msg::Dock(Action::Look(String::new())))
}

/// The ones of `facts` that are known, as one line.
fn facts<const N: usize>(facts: [&str; N]) -> String {
	let mut line = String::new();
	for fact in facts.iter().filter(|fact| !fact.is_empty()) {
		if !line.is_empty() {
			line.push_str(" · ");
		}
		line.push_str(fact);
	}
	line
}

/// As much of `line` as a card can show.
fn short(mut line: String) -> String {
	line.truncate(line.floor_char_boundary(240));
	line
}

/// The one card of the `finished` subagents, the last that ended first: how
/// many, and who ended last. As omp's.
fn done_card(finished: &[Observed<'_>]) -> Node<Msg> {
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
	let (status, tone, _) = state(tool.status);
	let mut head = ui::row()
		.key("head")
		.role("omp.tray.head")
		.align("center")
		.gap("xs")
		.child(name(agent).grow(1.0))
		.child(clock(tool, now));
	let count = agent.tools();
	if count > 0 {
		head = head.child(
			ui::row()
				.key("tools")
				.role("omp.tray.tools")
				.align("center")
				.child(ui::text(format!("/{count}")).key("n").wrap("none"))
				.child(ui::icon("gear").key("icon").tone("muted")),
		);
	}
	let (doing, line) = doing(agent);
	let mut card = ui::col()
		.key(call_key(&tool.id))
		.role("omp.tray.card")
		.prop("item", "agent")
		.prop("ref", agent.name)
		.prop("status", status)
		.tone(tone)
		.aria(format!("{}, {status}, {line}", agent.name))
		.child(head)
		.child(doing);
	if count == 0 && agent.assignment.trim().is_empty() {
		card = card.prop("look", false);
	}
	let (model, stats) = runs_on(agent, chat);
	if !model.is_empty() {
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
		if !stats.is_empty() {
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

/// The card's second line, and the same in words: its latest call (which Tern
/// draws as the tool's icon before what it acts on) with the lines that
/// changed, or what it said last.
fn doing(agent: Observed<'_>) -> (Node<Msg>, String) {
	let text = |line: String| {
		let node = ui::text(line.as_str())
			.key("doing")
			.role("omp.tray.doing")
			.wrap("none")
			.truncate("end");
		(node.into(), line)
	};
	match agent.tool.note {
		Some("disconnected") => {
			return text(stencil_i18n::tr!("transcript.disconnected").into_owned());
		},
		Some("needs input") => return text(stencil_i18n::tr!("transcript.needs_input").into_owned()),
		_ => {},
	}
	let call = agent
		.calling()
		.then(|| agent.latest_calls(1).pop())
		.flatten();
	let Some(call) = call else {
		let said = agent.activity().trim().lines().next().unwrap_or_default();
		return text(short(plain(&said[..said.floor_char_boundary(1000)])));
	};
	let tools::Brief { verb, subject, changed: (added, removed) } = tools::brief(call);
	let subject = short(subject);
	let mut line = format!("{verb} {subject}");
	let mut row = ui::row()
		.key("doing")
		.role("omp.tray.doing")
		.gap("sm")
		.align("center")
		.child(
			ui::text([ui::span(verb).style("strong"), ui::span(format!(" {subject}"))])
				.key("call")
				.role("omp.tray.call")
				.wrap("none")
				.truncate("end")
				.grow(1.0)
				.shrink(1.0),
		);
	let mut outcome = Vec::new();
	if call.status == ToolStatus::Error {
		outcome.push(ui::span(stencil_i18n::tr!("overlays_roster.failed")).style("error"));
	} else if added + removed > 0 {
		outcome.push(ui::span(format!("+{added}")).style("success mono"));
		outcome.push(ui::span(" "));
		outcome.push(ui::span(format!("−{removed}")).style("error mono"));
		let _ = write!(line, " +{added} −{removed}");
	}
	if !outcome.is_empty() {
		row = row.child(
			ui::text(outcome)
				.key("outcome")
				.role("omp.tray.outcome")
				.wrap("none")
				.shrink(0.0),
		);
	}
	(row.into(), line)
}

/// The model it runs on and how full its context is, as far as either is
/// known.
fn runs_on(agent: Observed<'_>, chat: Chat<'_>) -> (String, String) {
	// Its own log knows more than what it was launched with.
	let request = agent.request();
	let model = request.map_or_else(
		|| {
			let model =
				tools::input(agent.tool, "Model").or_else(|| tools::input(agent.tool, "model"));
			model
				.filter(|model| *model != "inherit")
				.unwrap_or_default()
				.to_owned()
		},
		|request| agy::named(chat.models, &request.model),
	);
	let used = request.map_or(0, agy::Request::context);
	if used == 0 {
		return (model, String::new());
	}
	// How much fits is only known of the chat's own model.
	let own = agy::base(chat.models, chat.model);
	let window = chat.window.filter(|size| {
		*size > 0 && request.is_some_and(|request| agy::base(chat.models, &request.model) == own)
	});
	let context = window.map_or_else(|| compact(used), |size| format!("{}%", used * 100 / size));
	(model, context)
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

	/// What a text node says.
	fn said(node: &Node<Msg>) -> Option<String> {
		let props = node.props();
		if let Some(text) = props.get("text").and_then(Value::as_str) {
			return Some(text.to_owned());
		}
		let spans = props.get("spans")?.as_array()?;
		Some(spans.iter().filter_map(|span| span["t"].as_str()).collect())
	}

	/// A chat with one running subagent, whose child logged `steps`.
	fn with_child(launch: &Value, steps: &[Value]) -> Transcript {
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
		t
	}

	fn models() -> [legacy::Model; 3] {
		[
			("gemini-4-neon-high", "Gemini Neon (High)"),
			("gemini-4-neon-xhigh", "Gemini Neon (XHigh)"),
			("gemini-4-hydrogen-high", "Gemini Hydrogen (High)"),
		]
		.map(|(id, name)| legacy::Model {
			id:          id.to_owned(),
			name:        name.to_owned(),
			description: None,
		})
	}

	/// The texts of the one subagent's card by key, its child having logged
	/// `steps`.
	fn card_of(launch: &Value, steps: &[Value]) -> Vec<(String, String)> {
		let (t, models) = (with_child(launch, steps), models());
		let texts = |model: &str| {
			let chat = Chat { models: &models, model, window: Some(1_048_576), look: None };
			let tray = node(&t, chat, 2_000);
			let mut texts = Vec::new();
			let mut rest = vec![&tray];
			while let Some(node) = rest.pop() {
				let key = node.props().get("key").and_then(Value::as_str);
				if let (Some(key), Some(text)) = (key, said(node)) {
					texts.push((key.to_owned(), text));
				}
				rest.extend(node.child_nodes());
			}
			texts.retain(|(key, _)| {
				matches!(key.as_str(), "doing" | "call" | "outcome" | "model" | "stats")
			});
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

	/// A chat whose subagents, named by their calls, got to this state after so
	/// long.
	fn with_children(agents: &[(&str, ToolStatus, u64)]) -> Transcript {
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
		t
	}

	fn cards(agents: &[(&str, ToolStatus, u64)]) -> Vec<(String, String)> {
		let t = with_children(agents);
		node(&t, Chat { models: &[], model: "", window: None, look: None }, 90_000)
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
		assert_eq!(doing, text("call", "Read __init__.py"));
		// Until it replied, what it was launched with, when that says anything.
		assert_eq!(card_of(&launch, &[]), [text("doing", "Check it")]);
		let launch = json!({"Role": "Review", "Model": "flash", "Prompt": "Check it"});
		assert_eq!(card_of(&launch, &[]), [text("doing", "Check it"), text("model", "flash")]);
	}

	/// The texts of the closer look at card `name` of `t`, a line for each row.
	fn look_at(t: &Transcript, name: &str) -> Option<Vec<String>> {
		fn line(node: &Node<Msg>) -> String {
			let parts = said(node).into_iter();
			let children = node.child_nodes().iter().map(line);
			let parts: Vec<_> = parts
				.chain(children)
				.filter(|part| !part.is_empty())
				.collect();
			parts.join(" | ")
		}
		let models = models();
		let look = if name == DONE {
			Look::Finished
		} else {
			Look::Child(t.observed().find(|a| a.name == name)?.tool.id.clone())
		};
		let chat = Chat {
			models: &models,
			model:  "gemini-4-neon-high",
			window: Some(1_048_576),
			look:   Some(&look),
		};
		let tray = node(t, chat, 20_000);
		assert_eq!(
			tray.props().contains_key("peek"),
			tray.child_nodes().last()?.props()["role"] == PEEK
		);
		let panel = tray
			.child_nodes()
			.iter()
			.find(|child| child.props()["role"] == PEEK)?;
		let rows = panel
			.child_nodes()
			.iter()
			.flat_map(|part| match part.props()["role"].as_str() {
				Some("omp.tray.tail" | "omp.tray.done") => {
					part.child_nodes().iter().map(line).collect()
				},
				_ => vec![line(part)],
			});
		Some(rows.collect())
	}

	#[test]
	fn a_closer_look_shows_what_a_subagent_runs_on_and_did_last() {
		let launch =
			json!({"Role": "Review", "TypeName": "critic", "Prompt": "Check `pay.py`\nand more"});
		let calls = json!({"type": "PLANNER_RESPONSE", "step_index": 1, "created_at": "1970-01-01T00:00:02Z",
			"model": "gemini-4-neon-xhigh", "input_tokens": 4_088, "cache_read_tokens": 300_000,
			"tool_calls": [
				{"name": "read_file", "args": {"Path": "/work/pay.py"}},
				{"name": "run_command", "args": {"CommandLine": "pytest -q", "toolSummary": "Run the tests"}},
				{"name": "read_board", "args": {}}]});
		let read = json!({"type": "GENERIC", "step_index": 2, "status": "DONE",
			"created_at": "1970-01-01T00:00:03Z", "content": "1: import os"});
		let t = with_child(&launch, &[calls, read]);
		let look = look_at(&t, "Review").expect("a panel");
		assert!(
			look[0].starts_with("● | Review | critic · Gemini Neon · xhigh · 3 tools · 29%"),
			"{look:?}"
		);
		assert_eq!(look[1..], [
			"Check pay.py",
			"read | pay.py",
			"bash | Run the tests",
			"read_board | read_board"
		]);
		assert_eq!(look_at(&t, "Gone"), None);
		assert_eq!(look_at(&t, DONE), None);
	}

	#[test]
	fn a_closer_look_at_the_finished_lists_the_last_ones() {
		use ToolStatus::{Done, Running};
		let mut agents = ["a", "b", "c", "d", "e", "f"].map(|name| (name, Done, 1_000));
		for (i, agent) in agents.iter_mut().enumerate() {
			agent.2 += 1_000 * i as u64;
		}
		let mut all = agents.to_vec();
		all.push(("run", Running, 0));
		let t = with_children(&all);
		let look = look_at(&t, DONE).expect("a panel");
		let names: Vec<_> = look
			.iter()
			.map(|row| row.split(" | ").nth(1).unwrap_or(row))
			.collect();
		assert_eq!(names, ["6 done", "f", "e", "d", "c", "b", "+1 earlier"]);
		// It has a panel of its own only while it has a card of its own.
		assert_eq!(look_at(&t, "a"), None);
		assert!(look_at(&t, "run").is_some());
	}

	#[test]
	fn fixed_tray_keys_do_not_collide_with_child_session_ids() {
		use tern_sdk::{View, reconcile::Doc};

		let mut t = Transcript::new();
		let update = json!({"sessionUpdate": "subagent_update", "sessionId": "peek",
			"description": "Check it", "state": {"state": "running"}});
		t.apply(serde_json::from_value(update).unwrap(), 1_000, &mut |_, _| None);
		let look = Look::Child("peek".into());
		let chat = Chat { models: &[], model: "", window: None, look: Some(&look) };
		let tray = node(&t, chat, 2_000);
		assert_eq!(tray.props()["peek"], "peek");
		Doc::from_view(View::new().dock([tray]))
			.expect("the ACP child and its closer look fit in the same frame");

		use ToolStatus::{Done, Running};
		let t = with_children(&[
			("done", Running, 0),
			("more", Done, 6_000),
			("a", Done, 5_000),
			("b", Done, 4_000),
			("c", Done, 3_000),
			("d", Done, 2_000),
			("e", Done, 1_000),
		]);
		let chat = Chat { look: Some(&Look::Finished), ..chat };
		let tray = node(&t, chat, 9_000);
		assert_eq!(tray.props()["peek"], DONE);
		Doc::from_view(View::new().dock([tray]))
			.expect("the finished card and list can share the frame with reserved child IDs");
	}

	#[test]
	fn dotted_tray_ids_do_not_reuse_a_descendants_address() {
		use stencil_hash::HashSet;
		use tern_sdk::{
			View,
			reconcile::{Doc, Tree},
		};

		fn visit<'a>(tree: &'a Tree, ids: &mut HashSet<&'a str>) {
			assert!(ids.insert(tree.id()), "duplicate TSP id {}", tree.id());
			for child in tree.children() {
				visit(child, ids);
			}
		}

		use ToolStatus::{Done, Running};
		let mut t = with_children(&[
			("audit", Running, 0),
			("audit.head", Running, 0),
			("read", Done, 4_000),
			("read.name", Done, 3_000),
			("check", Done, 2_000),
			("test", Done, 1_000),
		]);
		let spawn = json!({"sessionUpdate":"subagent_update", "sessionId":"child",
			"title":"Review", "description":"Check the parser"});
		t.apply(serde_json::from_value(spawn).unwrap(), 6_000, &mut |_, _| None);
		for id in ["parse", "parse.tool"] {
			let step = json!({"sessionUpdate":"tool_call", "toolCallId":id,
				"kind":"read", "title":"parser.rs", "status":"completed"});
			t.apply_thread("child", serde_json::from_value(step).unwrap(), 6_100, &mut |_, _| None);
		}
		for look in [Look::Finished, Look::Child("child".into())] {
			let chat = Chat { models: &[], model: "", window: None, look: Some(&look) };
			let doc = Doc::from_view(View::new().dock([node(&t, chat, 7_000)])).unwrap();
			visit(doc.regions()[1].as_ref().unwrap(), &mut HashSet::default());
		}
	}

	#[test]
	fn a_relayed_assignment_enables_the_look_and_appears_once_in_the_transcript() {
		use std::path::Path;

		let mut t = Transcript::new();
		for update in [
			json!({"sessionUpdate": "subagent_update", "sessionId": "child",
				"title": "Review", "description": "Check it"}),
			json!({"sessionUpdate": "session_message", "messageId": "task",
				"senderSessionId": "parent", "recipientSessionId": "child",
				"content": [{"type":"text", "text":"Check the parser"}]}),
		] {
			t.apply(serde_json::from_value(update).unwrap(), 1_000, &mut |_, _| None);
		}
		let agent = t.observed().next().unwrap();
		let chat = Chat { models: &[], model: "", window: None, look: None };
		assert_ne!(card(agent, chat, 2_000).props().get("look"), Some(&Value::Bool(false)));
		assert_eq!(look_at(&t, "Review").unwrap()[1], "Check the parser");

		let read = json!({"sessionUpdate": "tool_call", "toolCallId": "read",
			"kind": "read", "title": "parser.rs", "status": "completed"});
		t.apply_thread("child", serde_json::from_value(read).unwrap(), 1_100, &mut |_, _| None);
		assert_eq!(look_at(&t, "Review").unwrap()[1], "Check the parser");

		let agent = t.observed().next().unwrap();
		let cx = super::super::Context {
			cwd:      Path::new("/work"),
			now:      2_000,
			terminal: &|_| None,
			name:     "Agent",
			version:  "",
			logo:     None,
		};
		let thread = super::super::Main::child(agent).child_nodes(agent, &cx);
		let prompts: Vec<_> = thread
			.child_nodes()
			.iter()
			.filter(|node| node.props()["role"] == "omp.user")
			.map(|node| node.child_nodes()[0].props()["text"].as_str().unwrap())
			.collect();
		assert_eq!(prompts, ["Check the parser"]);
	}

	#[test]
	fn the_tray_reuses_edit_counts_until_the_call_changes() {
		let update = |t: &mut Transcript, update: Value| {
			t.apply(serde_json::from_value(update).unwrap(), 1_000, &mut |_, _| None);
		};
		let child = |t: &mut Transcript, update: Value| {
			t.apply_thread("child", serde_json::from_value(update).unwrap(), 1_100, &mut |_, _| None);
		};
		let content = |new: &str| {
			json!([{"type":"diff", "path":"/work/parser.rs",
			"oldText":"first\nsecond\n", "newText":new}])
		};
		let mut t = Transcript::new();
		update(
			&mut t,
			json!({"sessionUpdate":"subagent_update", "sessionId":"child",
			"title":"Review", "description":"Check it"}),
		);
		child(
			&mut t,
			json!({"sessionUpdate":"tool_call", "toolCallId":"edit",
			"kind":"edit", "title":"parser.rs", "status":"completed",
			"content":content("first\nchanged\n")}),
		);
		let rendered = |t: &Transcript, now| {
			let chat = Chat { models: &[], model: "", window: None, look: None };
			let tray = node(t, chat, now);
			let outcome = tools::testkit::all(&tray, "text")
				.into_iter()
				.find(|n| n.props().get("role").and_then(Value::as_str) == Some("omp.tray.outcome"))
				.unwrap();
			said(outcome).unwrap()
		};
		let before = tools::DIFFS_BUILT.get();
		assert_eq!(rendered(&t, 2_000), "+1 −1");
		update(
			&mut t,
			json!({"sessionUpdate":"agent_message_chunk",
			"content":{"type":"text", "text":"Unrelated reply"}}),
		);
		assert_eq!(rendered(&t, 2_100), "+1 −1");
		assert_eq!(tools::DIFFS_BUILT.get() - before, 1, "the reply did not replace the edit");

		child(
			&mut t,
			json!({"sessionUpdate":"tool_call_update", "toolCallId":"edit",
			"content":content("first\nchanged\nextra\n")}),
		);
		assert_eq!(rendered(&t, 2_200), "+2 −1");
		assert_eq!(tools::DIFFS_BUILT.get() - before, 2, "the patched edit was diffed once");
	}
}
