//! The visible part of an Antigravity transcript: a child's, and what agy
//! leaves out of the main chat's. Project text and tools directly: these are
//! observations, not live ACP requests, resource links, terminal handles or
//! instructions to load local files. The readers only take a picture from the
//! conversation's own folder.

use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use serde::{
	Deserialize, Deserializer,
	de::{DeserializeOwned, Error},
};
use serde_json::{Map, Value, json};
use stencil_acp::acp;

use super::{Picture, history::PromptPicture};
use crate::{
	model::{Block, Entry, Tone, Tool, ToolStatus, Turn, TurnStatus},
	transcript::{LOOKED_AT_IMAGE, Transcript},
};

/// A log record; system and hidden metadata never reach the view.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Step {
	PlannerResponse {
		step_index: u64,
		#[serde(deserialize_with = "timestamp")]
		created_at: u64,
		#[serde(default)]
		status:     String,
		/// Only the main chat shows its thoughts.
		thinking:   Option<String>,
		content:    Option<String>,
		#[serde(default)]
		tool_calls: Vec<Call>,
	},
	/// A prompt of the main chat.
	UserInput {
		#[serde(default)]
		step_index: u64,
		content:    Option<String>,
		/// The pictures that went with it, as in [`Self::Generic`].
		#[serde(default, rename = "media", deserialize_with = "pictures")]
		pictures:   Vec<PathBuf>,
		#[serde(skip)]
		ready:      Vec<PromptPicture>,
	},
	Checkpoint(Checkpoint),
	Generic {
		step_index: u64,
		status:     String,
		/// The pictures it showed the model: where the log says agy copied them,
		/// until the observer leaves only those it found in the child's folder.
		#[serde(default, rename = "media", deserialize_with = "pictures")]
		pictures:   Vec<PathBuf>,
		#[serde(skip)]
		ready:      Vec<Picture>,
		content:    Option<String>,
		error:      Option<Value>,
		/// What a finished command exited with.
		exit_code:  Option<i64>,
	},
	ErrorMessage {
		content: Option<String>,
		error:   Option<Value>,
	},
	SystemMessage {
		step_index: Option<u64>,
		content:    Option<String>,
		/// The sending call, filled only by the observer from the delivery
		/// receipt.
		#[serde(skip)]
		call:       Option<String>,
	},
	#[serde(other)]
	Ignored,
}

impl Step {
	/// Its step index, unless it says none.
	pub(crate) const fn index(&self) -> Option<u64> {
		match self {
			Self::PlannerResponse { step_index, .. }
			| Self::UserInput { step_index, .. }
			| Self::Checkpoint(Checkpoint { step_index, .. })
			| Self::Generic { step_index, .. } => Some(*step_index),
			Self::SystemMessage { step_index, .. } => *step_index,
			Self::ErrorMessage { .. } | Self::Ignored => None,
		}
	}

	/// The files this reply reads: the step index of each result, which follow
	/// the reply in call order, and the path.
	pub(super) fn reads(&self) -> impl Iterator<Item = (u64, &str)> {
		let (first, calls) = match self {
			Self::PlannerResponse { step_index, tool_calls, .. } => {
				(step_index.saturating_add(1), tool_calls.as_slice())
			},
			_ => (0, [].as_slice()),
		};
		(first..)
			.zip(calls)
			.filter(|(_, call)| call.name == "read_file")
			.filter_map(|(result, call)| Some((result, call.args.get("Path")?.as_str()?)))
	}

	/// agy's copies of the picture this result showed the model; `None` if it
	/// isn't one of a picture read.
	pub(super) fn looked_at(&self) -> Option<&[PathBuf]> {
		let Self::Generic { pictures, content: Some(content), .. } = self else {
			return None;
		};
		let (.., text) = timed(content);
		text.starts_with(LOOKED_AT_IMAGE).then_some(pictures)
	}

	/// The delivery time (truncated to seconds in the log) and exact payload of
	/// a later message from the parent. The first message is the assignment.
	pub(super) fn parent_message(&self, parent: &str) -> Option<(u64, &str)> {
		let Self::SystemMessage { step_index: Some(index), content: Some(content), .. } = self else {
			return None;
		};
		if *index == 0 {
			return None;
		}
		let (_, message) = content.split_once("<SYSTEM_MESSAGE>\n[Message] ")?;
		let (header, text) = message
			.strip_suffix("\n</SYSTEM_MESSAGE>")?
			.split_once(" content=")?;
		let mut fields = header.split_ascii_whitespace();
		let at = millis(fields.next()?.strip_prefix("timestamp=")?)? / 1000;
		let sender = fields.next()?.strip_prefix("sender=")?;
		(sender == parent && fields.next()?.starts_with("priority=") && fields.next().is_none())
			.then_some((at, text))
	}

	/// An observed delivery, not an arbitrary system message from the log.
	pub(crate) fn delivered(&self, parent: &str) -> Option<(u64, &str, &str)> {
		let Self::SystemMessage { step_index: Some(index), call: Some(call), .. } = self else {
			return None;
		};
		Some((*index, call, self.parent_message(parent)?.1))
	}
}

/// Whether a child's log shows its work finished, which its summary can't
/// say: the main agent closes (kills) most children once they report, and a
/// cancelled turn leaves its children idle, not killed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
	/// Nothing from the model since the last message to the child.
	#[default]
	Started,
	/// A reply cut off, or the results up to this step index still owed.
	Open(u64),
	/// A finished reply, or the completed results of every tool it asked for.
	Finished,
}

impl Progress {
	/// Takes in the next record of the child's log.
	pub fn see(&mut self, step: &Step) {
		match step {
			Step::PlannerResponse { step_index, status, tool_calls, .. } => {
				*self = match (status.as_str(), tool_calls.len() as u64) {
					("DONE", 0) => Self::Finished,
					("DONE", calls) => Self::Open(step_index.saturating_add(calls)),
					_ => Self::Open(u64::MAX),
				};
			},
			// A failed, refused (a refusal stops the child) or cancelled tool,
			// and a background command's result, which stays RUNNING, leave the
			// work to the next reply.
			Step::Generic { step_index, status, .. } => {
				if status != "DONE" {
					*self = Self::Open(u64::MAX);
				} else if matches!(*self, Self::Open(last) if *step_index >= last) {
					*self = Self::Finished;
				}
			},
			// A message to the child (its task, the main agent's follow-up, a
			// background command's result) starts another turn. agy never ends
			// a child's log with one.
			Step::SystemMessage { .. } => *self = Self::Started,
			Step::UserInput { .. }
			| Step::Checkpoint(_)
			| Step::ErrorMessage { .. }
			| Step::Ignored => {},
		}
	}
}

/// The model request a step came of.
#[derive(Debug, Deserialize)]
pub struct Request {
	#[serde(default, deserialize_with = "usable")]
	input_tokens:      u64,
	#[serde(default, deserialize_with = "usable")]
	cache_read_tokens: u64,
}

/// What a step says of its request is only for show: a value of another type
/// must not cost the step.
fn usable<'de, D: Deserializer<'de>, T: Default + DeserializeOwned>(d: D) -> Result<T, D::Error> {
	Ok(serde_json::from_value(Value::deserialize(d)?).unwrap_or_default())
}

impl Request {
	/// The tokens of the conversation the model read, 0 when agy didn't say.
	pub const fn context(&self) -> u64 {
		self.input_tokens.saturating_add(self.cache_read_tokens)
	}
}

/// agy compacted the conversation: one request read all of it and wrote what
/// the model goes on with.
#[derive(Debug, Deserialize)]
pub struct Checkpoint {
	#[serde(default)]
	pub step_index: u64,
	content:        Option<String>,
	#[serde(flatten)]
	pub request:    Request,
}

impl Checkpoint {
	/// Its summary, without what else agy tells the model around it. The log
	/// cuts a long one short.
	pub fn summary(&self) -> &str {
		let text = self.content.as_deref().unwrap_or_default();
		let text = text.split_once("<summary>").map_or(text, |(_, rest)| rest);
		text
			.split_once("</summary>")
			.map_or(text, |(text, _)| text)
			.trim()
	}
}

/// A tool requested in a planner response, in result order.
#[derive(Debug, Deserialize)]
pub struct Call {
	pub name: String,
	#[serde(default, deserialize_with = "arguments")]
	pub args: Map<String, Value>,
}

impl Call {
	/// The call as `id`, asked for at `at`.
	pub(crate) fn tool(self, id: String, at: u64) -> Tool {
		let mut tool = Tool::new(id, at);
		tool.title.clone_from(&self.name);
		tool.given = Some(self.name);
		tool.raw_input = Some(Value::Object(self.args));
		tool.resolve();
		tool
	}
}

/// The pictures among a result's `media`. Videos and anything unknown are
/// skipped, as an error would end the whole log.
fn pictures<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<PathBuf>, D::Error> {
	let media = Value::deserialize(d)?;
	let picture = |item: &Value| {
		let text = |key: &str| item.get(key).and_then(Value::as_str);
		let uri = text("uri")?;
		text("mime_type")?.starts_with("image/").then(|| uri.into())
	};
	Ok(media
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(picture)
		.collect())
}

pub(super) fn timestamp<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
	let at = String::deserialize(d)?;
	millis(&at).ok_or_else(|| D::Error::custom("not a time since 1970"))
}

/// An RFC 3339 time in epoch milliseconds.
fn millis(at: &str) -> Option<u64> {
	u64::try_from(at.parse::<Timestamp>().ok()?.as_millisecond()).ok()
}

/// A result's start and end, which agy's log writes above it (`Created At:
/// …`, then `Completed At: …` once it settled, to the second), and the text
/// agy's ACP server sends, below them.
fn timed(content: &str) -> (Option<u64>, Option<u64>, &str) {
	let mut text = content;
	let mut at = |label: &str| {
		let (line, rest) = text.split_once('\n').unwrap_or((text, ""));
		let at = millis(line.strip_prefix(label)?)?;
		text = rest;
		Some(at)
	};
	let started = at("Created At: ");
	let ended = at("Completed At: ");
	(started, ended, text)
}

/// What a command had printed when agy moved it to the background. The rest
/// of that record tells the model about the task.
fn background_log(text: &str) -> &str {
	let log = text
		.split_once("\nLog output:\n")
		.map_or("", |(_, log)| log);
	log.split("\nYOU MUST TAKE ONE OF ").next().unwrap_or(log)
}

/// Gives `tool` its result in the shape agy's ACP server sends, so its card is
/// the one the main chat draws; `error` follows unless the text quotes it.
pub(crate) fn set_result(tool: &mut Tool, text: &str, error: Option<String>, exit: Option<i64>) {
	if let Some(code) = exit {
		tool.raw_output = Some(json!({ "output": text, "exit_code": code }));
	}
	let error = error.filter(|error| !text.contains(error.as_str()));
	tool.content = [Some(text.to_owned()), error]
		.into_iter()
		.flatten()
		.filter(|text| !text.is_empty())
		.map(|text| acp::ContentBlock::Text(acp::TextContent::new(text)).into())
		.collect();
	if tool.raw_output.is_some() || !tool.content.is_empty() {
		tool.live_output = None;
	}
}

/// The argument object is JSON, but each field is itself encoded as JSON.
fn arguments<'de, D: Deserializer<'de>>(d: D) -> Result<Map<String, Value>, D::Error> {
	let mut args = Map::deserialize(d)?;
	for value in args.values_mut() {
		if let Value::String(s) = value
			&& let Ok(decoded) = serde_json::from_str(s)
		{
			*value = decoded;
		}
	}
	Ok(args)
}

/// Settles `tool` on its result, a GENERIC record's `status`, `content`,
/// `error` and `exit_code`.
pub(crate) fn settle(
	tool: &mut Tool,
	status: &str,
	content: &str,
	error: Option<Value>,
	exit_code: Option<i64>,
) {
	tool.status = match status {
		"DONE" => ToolStatus::Done,
		"RUNNING" => ToolStatus::Running,
		"ERROR" => ToolStatus::Error,
		"CANCELED" => ToolStatus::Cancelled,
		_ => return,
	};
	let text = clock(tool, content);
	let text = if tool.status == ToolStatus::Running {
		background_log(text)
	} else {
		text
	};
	set_result(tool, text, error_text(error), exit_code);
}

/// Gives `tool` the times its result's `content` says; the text below them.
pub(crate) fn clock<'a>(tool: &mut Tool, content: &'a str) -> &'a str {
	let (started, ended, text) = timed(content);
	if let Some(started) = started {
		tool.started = started;
		tool.took = ended.map(|ended| ended.saturating_sub(started));
	}
	text
}

/// The text of a result's `content`, below its times.
pub(crate) fn result(content: &str) -> &str {
	timed(content).2
}

pub(crate) fn error_text(error: Option<Value>) -> Option<String> {
	let text = match error? {
		Value::Object(mut obj) => obj.remove("message")?,
		value => value,
	};
	if let Value::String(text) = text {
		Some(text)
	} else {
		None
	}
}

/// How a background command ended.
pub(crate) struct TaskResult<'a> {
	/// The step index of the command.
	pub(crate) index: u64,
	status:           ToolStatus,
	exit:             Option<i64>,
	/// How long it ran; agy doesn't say for a cancelled one.
	took:             Option<u64>,
	/// When agy told the child.
	at:               Option<u64>,
	output:           &'a str,
}

impl TaskResult<'_> {
	/// Finishes `tool`, the command, if it still runs.
	pub(crate) fn finish(self, tool: &mut Tool) {
		if tool.name == "bash" && tool.status == ToolStatus::Running {
			tool.status = self.status;
			tool.took = self
				.took
				.or_else(|| Some(self.at?.saturating_sub(tool.started)));
			set_result(tool, self.output, None, self.exit);
		}
	}
}

/// A background command's GENERIC record never changes from RUNNING.
/// Only its own task sender can finish it; ordinary messages stay private.
pub(crate) fn task_result<'a>(content: &'a str, child: &str) -> Option<TaskResult<'a>> {
	let message = content
		.lines()
		.find(|line| line.starts_with("[Message] "))?;
	let sender = message
		.split_once(" sender=")?
		.1
		.split_ascii_whitespace()
		.next()?;
	let at = message
		.split_once(" timestamp=")
		.and_then(|(_, at)| millis(at.split_ascii_whitespace().next()?));
	let index = sender
		.strip_prefix(child)?
		.strip_prefix("/task-")?
		.parse()
		.ok()?;
	let (_, body) = content.split_once(" content=Task id \"")?;
	let result = body.strip_prefix(sender)?.strip_prefix("\" ")?;
	let (outcome, output) = result.split_once(" with result:")?;
	let output = output.split("</SYSTEM_MESSAGE>").next()?.trim();
	// The last line points the model to the task's log.
	let output = match output.rsplit_once('\n') {
		Some((output, last)) if last.starts_with("Log: file://") => output,
		_ => output,
	};
	let fact = |label: &str| output.lines().find_map(|s| s.strip_prefix(label));
	let (status, exit) = match outcome {
		"was canceled" => (ToolStatus::Cancelled, None),
		"finished" => {
			let code = fact("Command exited with code ")?.trim_end_matches('.');
			let status = if code == "0" {
				ToolStatus::Done
			} else {
				ToolStatus::Error
			};
			(status, code.parse().ok())
		},
		_ => return None,
	};
	let took = fact("Duration: ")
		.and_then(|s| s.parse::<SignedDuration>().ok())
		.and_then(|d| u64::try_from(d.as_millis()).ok());
	Some(TaskResult { index, status, exit, took, at, output })
}

impl Transcript {
	/// Append one observed step to this child's read-only transcript.
	///
	/// `last_delivery` is the entry and block where the current assignment
	/// began.
	pub(crate) fn apply_step(
		&mut self,
		step: Step,
		parent: &str,
		child: &str,
		last_delivery: Option<(usize, usize)>,
	) {
		match step {
			Step::PlannerResponse { step_index, created_at, content, tool_calls, .. } => {
				let text = content.filter(|s| !s.trim().is_empty());
				if text.is_none() && tool_calls.is_empty() {
					return;
				}
				// No submission, live turn or synthetic duration for a log
				// projection.
				let turn = if matches!(self.items().last().map(|i| &i.entry), Some(Entry::Turn(_))) {
					self.items().len() - 1
				} else {
					self.push(Entry::Turn(Box::new(Turn::new(TurnStatus::Done, created_at))))
				};
				let reply_start = last_delivery
					.filter(|&(entry, _)| entry == turn)
					.map_or(0, |(_, block)| block);
				if let Some(text) = text {
					self.agy_text(turn, reply_start, text, false);
				}
				// GENERIC results occupy the next K indices, in call order.
				for (offset, mut call) in tool_calls.into_iter().enumerate() {
					let Some(index) = step_index.checked_add(offset as u64 + 1) else {
						break;
					};
					let message = if call.name == "send_message"
						&& call.args.get("Recipient").and_then(Value::as_str) == Some(parent)
						&& call.args.get("Message").is_some_and(Value::is_string)
					{
						call.args.remove("Message")
					} else {
						None
					};
					let mut tool = call.tool(format!("agy:{index}"), created_at);
					tool.status = ToolStatus::Running;
					self.place(tool, None, created_at);
					if let Some(Value::String(text)) = message {
						self.agy_text(turn, reply_start, text, true);
					}
				}
			},
			Step::Generic { step_index, status, content, error, exit_code, .. } => {
				let id = format!("agy:{step_index}");
				self.with_tool(&id, |tool| {
					settle(tool, &status, content.as_deref().unwrap_or(""), error, exit_code);
				});
			},
			Step::ErrorMessage { content, error } => {
				if let Some(text) = content
					.filter(|s| !s.trim().is_empty())
					.or_else(|| error_text(error))
				{
					self.notice(Tone::Error, text);
				}
			},
			Step::SystemMessage { content: Some(text), .. } => {
				if let Some(result) = task_result(&text, child) {
					self.with_tool(&format!("agy:{}", result.index), |tool| result.finish(tool));
				}
			},
			Step::SystemMessage { content: None, .. }
			| Step::UserInput { .. }
			| Step::Checkpoint(_)
			| Step::Ignored => {},
		}
	}

	/// A report can also be the planner's visible response on either side
	/// of the send. Deduplicate the prose only within the current assignment.
	fn agy_text(&mut self, index: usize, reply_start: usize, text: String, report: bool) {
		self.update(index, |entry| {
			let Entry::Turn(turn) = entry else { return };
			let mut blocks = turn.blocks[reply_start..].iter().rev();
			let previous = if report {
				blocks.find(|b| matches!(b, Block::Text(..)))
			} else {
				blocks.next()
			};
			if !text.trim().is_empty()
				&& !matches!(previous, Some(Block::Text(last, _)) if last.trim() == text.trim())
			{
				turn.blocks.push(Block::Text(text, None));
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	fn apply(t: &mut Transcript, step: Value) {
		t.apply_step(serde_json::from_value(step).expect("log record"), "parent", "child", None);
	}

	#[test]
	fn parallel_results_land_on_their_own_tools_without_synthetic_durations() {
		let mut t = Transcript::new();
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":4, "created_at":"2026-01-01T00:00:00Z",
				"content":"Checking both.", "tool_calls":[
					{"name":"read_file", "args":{"Path":"\"src/lib.rs\"", "StartLine":"12"}},
					{"name":"run_command", "args":{"CommandLine":"\"cargo check\""}}
				]
			}),
		);
		apply(&mut t, json!({"type":"GENERIC", "step_index":6, "status":"RUNNING"}));
		apply(
			&mut t,
			json!({"type":"GENERIC", "step_index":5, "status":"DONE", "content":"12: fn f() {}"}),
		);
		let read = t.tool("agy:5").expect("read");
		assert_eq!(read.name, "read");
		assert_eq!(read.raw_input, Some(json!({"Path":"src/lib.rs", "StartLine":12})));
		assert_eq!(
			(read.started, read.status, read.took),
			(1_767_225_600_000, ToolStatus::Done, None)
		);
		assert!(matches!(&read.content[..], [acp::ToolCallContent::Content(c)]
			if matches!(&c.content, acp::ContentBlock::Text(t) if t.text == "12: fn f() {}")));
		assert_eq!(t.tool("agy:6").expect("command").status, ToolStatus::Running);
		apply(
			&mut t,
			json!({"type":"GENERIC", "step_index":6, "status":"ERROR", "error":{"message":"failed"}}),
		);
		let command = t.tool("agy:6").expect("command");
		assert_eq!(command.status, ToolStatus::Error);
		assert!(matches!(&command.content[..], [acp::ToolCallContent::Content(c)]
			if matches!(&c.content, acp::ContentBlock::Text(t) if t.text == "failed")));
	}

	#[test]
	fn only_the_childs_own_background_command_can_report_its_exit() {
		let mut t = Transcript::new();
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":42, "created_at":"2026-01-01T00:00:00Z",
				"tool_calls":[{"name":"run_command","args":{"CommandLine":"\"cargo check\""}}]
			}),
		);
		apply(&mut t, json!({"type":"GENERIC","step_index":43,"status":"RUNNING"}));
		for (sender, expected) in [("other", ToolStatus::Running), ("child", ToolStatus::Error)] {
			let id = format!("{sender}/task-43");
			apply(
				&mut t,
				json!({
					"type": "SYSTEM_MESSAGE",
					"content": format!("<SYSTEM_MESSAGE>\n[Message] timestamp=now sender={id} priority=LOW content=Task id \"{id}\" finished with result:\nCommand exited with code 101.\nCommand output:\nfailed\n</SYSTEM_MESSAGE>")
				}),
			);
			assert_eq!(t.tool("agy:43").unwrap().status, expected);
		}
		assert!(t.last_assistant_text().is_none());
	}

	#[test]
	fn only_parent_reports_join_visible_prose_and_are_not_repeated() {
		let mut t = Transcript::new();
		for kind in ["USER_INPUT", "SYSTEM_MESSAGE", "CHECKPOINT"] {
			apply(&mut t, json!({"type":kind, "content":"injected"}));
		}
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":8, "created_at":"2026-01-01T00:00:00Z",
				"thinking":"hidden", "tool_calls":[
					{"name":"send_message", "args":{"Recipient":"\"peer\"", "Message":"\"question\""}},
					{"name":"send_message", "args":{"Recipient":"\"parent\"", "Message":"\"report\\nline 2\""}}
				]
			}),
		);
		assert_eq!(t.last_assistant_text().as_deref(), Some("report\nline 2"));
		apply(
			&mut t,
			json!({
				"type":"PLANNER_RESPONSE", "step_index":11, "created_at":"2026-01-01T00:00:01Z",
				"content":"report\nline 2"
			}),
		);
		assert_eq!(t.last_assistant_text().as_deref(), Some("report\nline 2"));
		assert_eq!(
			t.tool("agy:10").expect("delivery").raw_input,
			Some(json!({"Recipient":"parent"}))
		);
		let Some(Entry::Turn(turn)) = t.get(0) else {
			panic!("expected a turn")
		};
		assert!(matches!(&turn.blocks[..], [Block::Tool(_), Block::Tool(_), Block::Text(_, _)]));
	}
}
