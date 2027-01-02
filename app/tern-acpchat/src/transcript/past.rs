//! Completes an Antigravity chat from what agy itself keeps of it.
//!
//! `session/load` replays every prompt and reply, but no times and no token
//! counts. Of a long chat it leaves out the oldest calls and thoughts, of the
//! prompts their pictures, of some calls the result. [`Transcript::restore`]
//! builds the replayed turns again from agy's log, which has all of it. Live,
//! [`Transcript::amend`] adds the results and the compactions that agy doesn't
//! send.

use std::{borrow::Cow, collections::VecDeque};

use serde_json::Value;
use stencil_acp::{acp, ext};
use stencil_hash::{HashMap, HashSet};

use super::{Item, Loc, Slot, Transcript, context};
use crate::{
	agy::{
		self, Checkpoint, Step,
		history::{Kind, Past, PromptPicture, Record},
	},
	model::{
		Block, Compaction, CompactionStatus, Entry, Notice, Thinking, Tokens, Tone, Tool, ToolStatus,
		Turn, TurnStatus, User,
	},
};

/// agy's records of a conversation, by step.
struct Records<'a>(&'a [Record]);

impl<'a> Records<'a> {
	fn get(&self, step: u64) -> Option<&'a Record> {
		let at = self.0.binary_search_by_key(&step, |r| r.index).ok()?;
		Some(&self.0[at])
	}

	/// The id of the call that ran as `step`.
	fn call(&self, step: u64) -> Option<&'a str> {
		let call = self.get(step)?.call.as_str();
		(!call.is_empty()).then_some(call)
	}

	/// When `step` was made, 0 when agy didn't say.
	fn created(&self, step: u64) -> u64 {
		self.get(step).map_or(0, |record| record.created)
	}

	/// The tokens that the first reply after `step` read, 0 before there is
	/// one.
	fn context_after(&self, step: u64) -> u64 {
		let after = self.0.partition_point(|record| record.index <= step);
		self.0[after..]
			.iter()
			.map(|record| record.usage.input + record.usage.cache_read)
			.find(|read| *read > 0)
			.unwrap_or(0)
	}

	/// The records from step `from` until `to`.
	fn between(&self, from: u64, to: u64) -> &'a [Record] {
		let at = |step| self.0.partition_point(|record| record.index < step);
		&self.0[at(from)..at(to).max(at(from))]
	}
}

impl Transcript {
	/// Gives the replayed prompts and turns of the open session the times and
	/// tokens in `records`, its steps in order. What was sent since stays as
	/// it is, and so does a turn that none of the records is of.
	///
	/// A prompt's replay doesn't say which step it was: it is the last one
	/// before the turn that answers it, whose replies and calls do.
	pub fn date_replay(&mut self, records: &[Record]) {
		// The records after the turns dated so far.
		let mut rest = records;
		let mut asked = None;
		for index in self.session_start..self.items.len() {
			let Item { entry, rev, .. } = &mut self.items[index];
			match entry {
				Entry::User(user) if user.at > 0 => break,
				Entry::User(_) => asked = Some(index),
				Entry::Turn(turn) if replayed(turn) => {
					let Some(at) = rest.iter().position(|record| made(turn, record)) else {
						asked = None;
						continue;
					};
					let end = rest[at..]
						.iter()
						.position(|record| record.kind == Kind::Prompt)
						.map_or(rest.len(), |next| at + next);
					let prompt = last_prompt(&rest[..at]);
					date(turn, &rest[prompt.unwrap_or(0)..end]);
					*rev += 1;
					if let (Some(user), Some(prompt)) = (asked.take(), prompt) {
						self.date_prompt(user, rest[prompt].created);
					}
					rest = &rest[end..];
				},
				_ => {},
			}
		}
		// A last prompt that no replayed turn answers.
		if let Some(user) = asked {
			let answer = rest
				.iter()
				.position(|record| record.kind == Kind::Reply)
				.unwrap_or(rest.len());
			if let Some(prompt) = last_prompt(&rest[..answer]) {
				self.date_prompt(user, rest[prompt].created);
			}
		}
	}

	/// Builds the replayed turns of the open session again from agy's log: with
	/// every call, result, thought and compaction, and when each happened. What
	/// was sent since stays. Returns the subagent launches that the replay left
	/// out.
	///
	/// A log that lacks a replayed prompt, reply or call doesn't have all of
	/// this chat: the replay stays, with its times.
	pub fn restore(&mut self, past: Past, session: &str) -> Vec<String> {
		// The welcome card and notices of the launch stand before it.
		let start = self.session_start
			+ self.items[self.session_start..]
				.iter()
				.take_while(|item| !matches!(item.entry, Entry::User(_) | Entry::Turn(_)))
				.count();
		let replay = self.items[start..]
			.iter()
			.take_while(|item| match &item.entry {
				Entry::User(user) => user.at == 0,
				Entry::Turn(turn) => replayed(turn),
				_ => false,
			})
			.count();
		let end = start + replay;
		let records = Records(&past.records);
		let logged = past.log.iter().filter_map(Step::index).max().unwrap_or(0);
		if replay == 0 || !covers(&past.log, &records, &self.items[start..end], logged) {
			self.date_replay(&past.records);
			return Vec::new();
		}
		// The next prompt can be on record already, though not in this log.
		let sent_since = past
			.records
			.iter()
			.find(|record| record.index > logged && record.kind == Kind::Prompt)
			.map_or(u64::MAX, |record| record.index);
		let asks = |step: &Step| matches!(step, Step::UserInput { .. });
		let prompts = past.log.iter().filter(|step| asks(step)).count();

		// Out with the replay. What came after it goes back once its turns are
		// built.
		let live = self.live.take();
		let segments = std::mem::take(&mut self.segments);
		let submission = self.submission.take();
		let mut later = self.items.split_off(end);
		let old = self.items.split_off(start);
		let mut moved = [&mut self.tools, &mut self.compactions, &mut self.plans].map(|map| {
			let moved: Vec<(String, Loc)> = map
				.iter()
				.filter(|(_, loc)| loc.entry >= end)
				.map(|(id, loc)| (id.clone(), *loc))
				.collect();
			map.retain(|_, loc| loc.entry < start);
			moved
		});
		let mut asked = VecDeque::new();
		let mut calls = HashMap::default();
		for item in old {
			match item.entry {
				Entry::User(user) => asked.push_back(user),
				Entry::Turn(turn) => {
					calls.extend(turn.blocks.into_iter().filter_map(|block| match block {
						Block::Tool(tool) => Some((tool.id.clone(), tool)),
						_ => None,
					}));
				},
				_ => {},
			}
		}
		let paired = asked.len() == prompts;
		let known: HashSet<String> = calls.keys().cloned().collect();
		// Their cards follow the subagents' own logs.
		let observed: HashSet<String> = self.agents.iter().map(|a| a.call.clone()).collect();

		let mut launches = Vec::new();
		let mut asked_at = 0;
		let mut kept = false;
		for step in past.log {
			match step {
				Step::UserInput { step_index, content, ready, .. } => {
					self.seal(records.between(asked_at, step_index), &observed);
					asked_at = step_index;
					let text = prompt(content.as_deref().unwrap_or(""));
					let mut user = if paired {
						asked
							.pop_front()
							.unwrap_or_else(|| User::new(text.to_owned(), 0, 0))
					} else {
						replayed_prompt(&mut asked, text)
					};
					user.at = records.created(step_index);
					let entry = self.next;
					kept |= !ready.is_empty();
					user.images += ready.len();
					for PromptPicture { file, preview } in ready {
						user.files.push(acp::ContentBlock::Image(file));
						self.asked.extend(preview.map(|image| (entry, image)));
					}
					self.push(Entry::User(user));
				},
				Step::PlannerResponse {
					step_index,
					created_at,
					status,
					thinking,
					content,
					tool_calls,
					..
				} => {
					let id = Some(format!("step-{step_index}"));
					let record = records.get(step_index);
					let started = record.map_or(created_at, |r| r.created);
					let said = |text: &String| !text.trim().is_empty();
					self.with_turn(started, |turn, _| {
						if let Some(text) = thinking.filter(said) {
							let took = record.map_or(0, |r| r.ended.saturating_sub(r.created));
							let thought = Thinking { text, started, took: Some(took) };
							turn.blocks.push(Block::Thinking(thought));
							turn.message.clone_from(&id);
						}
						if let Some(text) = content.filter(said) {
							turn.blocks.push(Block::Text(text, id.clone()));
							turn.message = id;
						}
						if status == "CANCELED" {
							turn.status = TurnStatus::Interrupted;
						}
					});
					for (step, call) in (step_index.saturating_add(1)..).zip(tool_calls) {
						let id = called(&records, step);
						if call.name == "update_steps" {
							let list = Value::Object(call.args);
							if let Some(entries) = ext::steps(Some(&call.name), Some(&list)) {
								self.plan(entries, started);
							}
							continue;
						}
						let tool = calls.remove(&id).map_or_else(
							|| {
								if call.name == "invoke_subagent" {
									launches.push(id.clone());
								}
								call.tool(id.clone(), started)
							},
							|tool| Tool { started, ..*tool },
						);
						self.place(tool, None, started);
					}
				},
				Step::Generic { step_index, status, ready, content, error, exit_code, .. } => {
					let id = called(&records, step_index);
					let content = content.unwrap_or_default();
					let replayed = known.contains(&id);
					if observed.contains(&id) {
						self.with_tool(&id, |tool| {
							agy::clock(tool, &content);
						});
					} else {
						self.with_tool(&id, |tool| {
							if replayed {
								let text = agy::clock(tool, &content);
								if tool.content.is_empty() && status != "RUNNING" {
									agy::set_result(tool, text, None, exit_code);
								}
							} else {
								agy::settle(tool, &status, &content, error, exit_code);
							}
							if launch(tool) {
								tool.content.clear();
							}
						});
					}
					if !replayed {
						self
							.pictures
							.extend(ready.into_iter().map(|image| (id.clone(), image)));
					}
				},
				Step::SystemMessage { content: Some(text), .. } => {
					if let Some(result) = agy::task_result(&text, session) {
						let id = called(&records, result.index);
						self.with_tool(&id, |tool| result.finish(tool));
					}
				},
				Step::Checkpoint(checkpoint) => {
					let compaction = compacted(&checkpoint, &records, session);
					let id = compaction.id.clone();
					self.with_compaction(&id, compaction.started, |c| *c = compaction);
				},
				Step::ErrorMessage { content, error } => {
					let text = content.filter(|text| !text.trim().is_empty());
					if let Some(title) = text.or_else(|| agy::error_text(error)) {
						let notice = Notice { tone: Tone::Error, title, description: None };
						self.with_turn(0, |turn, _| turn.blocks.push(Block::Notice(notice)));
					}
				},
				Step::SystemMessage { content: None, .. } | Step::Ignored => {},
			}
		}
		self.seal(records.between(asked_at, sent_since), &observed);
		// What ran in the background to the end of the log tells no more.
		for item in &mut self.items[start..] {
			let Entry::Turn(turn) = &mut item.entry else {
				continue;
			};
			for block in &mut turn.blocks {
				if let Block::Tool(tool) = block
					&& tool.status == ToolStatus::Running
					&& !observed.contains(&tool.id)
				{
					tool.status = ToolStatus::Done;
					tool.took.get_or_insert(0);
				}
			}
		}

		let grown = self.items.len();
		let shift = |entry: usize| {
			if entry < end {
				entry
			} else {
				entry - end + grown
			}
		};
		self.live = live.map(shift);
		self.segments = segments.into_iter().map(shift).collect();
		self.submission = submission.map(shift);
		for moved in &mut moved {
			for (_, loc) in moved {
				loc.entry = shift(loc.entry);
			}
		}
		let [tools, compactions, plans] = moved;
		self.tools.extend(tools);
		self.compactions.extend(compactions);
		self.plans.extend(plans);
		// As in [`Self::insert`]: a prompt's Copy and Edit carry its index.
		for item in &mut later {
			item.rev += 1;
		}
		self.items.extend(later);
		if kept {
			self.trim_files();
		}
		self.time_agents();
		launches
	}

	/// Ends the turn just built, which `records` are of: its prompt and all that
	/// followed until the next one.
	fn seal(&mut self, records: &[Record], observed: &HashSet<String>) {
		let Some(Item { entry: Entry::Turn(turn), .. }) = self.items.last_mut() else {
			return;
		};
		for block in &mut turn.blocks {
			if let Block::Tool(tool) = block
				&& tool.status == ToolStatus::Pending
				&& !observed.contains(&tool.id)
			{
				// It never ran.
				tool.status = ToolStatus::Cancelled;
				tool.took.get_or_insert(0);
			}
		}
		date(turn, records);
	}

	/// Puts the subagents in the order of their launches, which a restored chat
	/// learns of out of turn.
	pub fn order_agents(&mut self) {
		let tools = &self.tools;
		self
			.agents
			.sort_by_key(|agent| match tools.get(&agent.call) {
				Some(Loc { entry, slot: Slot::Block(block) }) => (*entry, *block),
				Some(Loc { entry, .. }) => (*entry, usize::MAX),
				None => (usize::MAX, 0),
			});
	}

	/// Whether agy has said that call `id` is done without saying what it
	/// returned.
	pub fn unanswered(&self, id: &str) -> bool {
		self.tool(id).is_some_and(|tool| {
			tool.parent.is_none()
				&& tool.status == ToolStatus::Done
				&& tool.content.is_empty()
				&& !launch(tool)
		})
	}

	/// Adds what was new in agy's log to the turns it is of, when agy didn't
	/// send it: the results of calls, and compactions.
	pub fn amend(&mut self, past: Past, session: &str) {
		let records = Records(&past.records);
		for step in past.log {
			match step {
				Step::Generic { step_index, status, content: Some(content), exit_code, .. }
					if status != "RUNNING" =>
				{
					if let Some(id) = records.call(step_index)
						&& self
							.tool(id)
							.is_some_and(|tool| tool.content.is_empty() && !launch(tool))
					{
						self.with_tool(id, |tool| {
							agy::set_result(tool, agy::result(&content), None, exit_code);
						});
					}
				},
				Step::Checkpoint(checkpoint) => self.compact(&checkpoint, &records, session),
				_ => {},
			}
		}
		self.measure_compaction(&records, session);
	}

	/// Gives the last compaction the size of the context after it, known once
	/// the model replied again.
	fn measure_compaction(&mut self, records: &Records<'_>, session: &str) {
		if self.compactions.is_empty() {
			return;
		}
		for item in self.items.iter_mut().rev() {
			let Entry::Turn(turn) = &mut item.entry else {
				continue;
			};
			let last = turn.blocks.iter_mut().rev().find_map(|block| match block {
				Block::Compaction(compaction) => Some(compaction),
				_ => None,
			});
			if let Some(last) = last {
				if last.tokens.1 == 0
					&& let Some((of, step)) = last.id.rsplit_once(':')
					&& of == session
					&& let Ok(step) = step.parse()
				{
					last.tokens.1 = records.context_after(step);
					item.rev += 1;
				}
				return;
			}
		}
	}

	/// Marks that agy compacted the conversation, before what its turn did after
	/// it. The next prompt may have gone out since.
	fn compact(&mut self, checkpoint: &Checkpoint, records: &Records<'_>, session: &str) {
		let step = checkpoint.step_index;
		let compaction = compacted(checkpoint, records, session);
		if self.compactions.contains_key(&compaction.id) {
			return;
		}
		let at = match compaction.started {
			0 => u64::MAX,
			at => at,
		};
		let after = |block: &Block| match block {
			Block::Text(_, Some(id)) => said_at(id).is_some_and(|at| at > step),
			Block::Tool(tool) => records
				.0
				.iter()
				.any(|record| record.index > step && record.call == tool.id),
			_ => false,
		};
		// The parts of a steered turn share a start, but a later steer
		// bounds the earlier part even if it has no output after the cut.
		let (mut began, mut placement, mut steered_after) = (None, None, false);
		for (entry, item) in self.items.iter().enumerate().rev() {
			match &item.entry {
				Entry::User(user) => steered_after |= user.at > at,
				Entry::Turn(turn) if turn.started <= at => {
					if *began.get_or_insert(turn.started) != turn.started {
						break;
					}
					let block = turn.blocks.iter().position(after);
					if placement.is_none() || block.is_some() || steered_after {
						placement = Some((entry, block.unwrap_or(turn.blocks.len())));
					}
					steered_after = false;
				},
				_ => {},
			}
		}
		let Some((entry, mut at)) = placement else {
			return;
		};
		let Item { entry: Entry::Turn(turn), rev, .. } = &mut self.items[entry] else {
			return;
		};
		// The thought that led to it came after the compaction too.
		while at > 0 && at < turn.blocks.len() && matches!(turn.blocks[at - 1], Block::Thinking(_)) {
			at -= 1;
		}
		let id = compaction.id.clone();
		turn.blocks.insert(at, Block::Compaction(compaction));
		*rev += 1;
		for map in [&mut self.tools, &mut self.compactions, &mut self.plans] {
			for loc in map.values_mut() {
				if loc.entry == entry
					&& let Slot::Block(block) = &mut loc.slot
					&& *block >= at
				{
					*block += 1;
				}
			}
		}
		self
			.compactions
			.insert(id, Loc { entry, slot: Slot::Block(at) });
	}

	fn date_prompt(&mut self, index: usize, at: u64) {
		let item = &mut self.items[index];
		if let Entry::User(user) = &mut item.entry {
			user.at = at;
			item.rev += 1;
		}
	}
}

/// The id of the call that ran as `step`, or one that stands for it.
fn called(records: &Records<'_>, step: u64) -> String {
	records
		.call(step)
		.map_or_else(|| format!("agy:{step}"), str::to_owned)
}

/// The mark of a compaction that agy made of `session`. A chat can go on in
/// another one, which counts its steps anew.
fn compacted(checkpoint: &Checkpoint, records: &Records<'_>, session: &str) -> Compaction {
	let step = checkpoint.step_index;
	Compaction {
		id:      format!("{session}:{step}"),
		status:  CompactionStatus::Done,
		summary: checkpoint.summary().to_owned(),
		error:   None,
		started: records.created(step),
		took:    Some(0),
		tokens:  (checkpoint.request.context(), records.context_after(step)),
	}
}

/// Whether `tool` launched a subagent, whose card shows what that did: agy's
/// log only has its ids as the result.
fn launch(tool: &Tool) -> bool {
	tool.given.as_deref() == Some("invoke_subagent")
}

/// Whether `log` has every prompt, reply and call among the replayed `items`.
fn covers(log: &[Step], records: &Records<'_>, items: &[Item], logged: u64) -> bool {
	if log.is_empty() || !covers_prompts(log, records, items, logged) {
		return false;
	}
	let (mut replies, mut calls) = (HashSet::default(), HashSet::default());
	for step in log {
		if let Step::PlannerResponse { step_index, tool_calls, .. } = step {
			replies.insert(*step_index);
			calls.extend((step_index.saturating_add(1)..).take(tool_calls.len()));
		}
	}
	let ran: HashMap<&str, u64> = records
		.0
		.iter()
		.map(|record| (record.call.as_str(), record.index))
		.collect();
	let said = |id: &Option<String>| id.as_deref().and_then(said_at);
	items.iter().all(|item| match &item.entry {
		// The step of a thought is only on its turn, while it is the last
		// block.
		Entry::Turn(turn) => {
			said(&turn.message).is_none_or(|step| replies.contains(&step))
				&& turn.blocks.iter().all(|block| match block {
					Block::Text(_, id) => said(id).is_some_and(|step| replies.contains(&step)),
					Block::Tool(tool) => ran
						.get(tool.id.as_str())
						.is_some_and(|step| calls.contains(step)),
					_ => true,
				})
		},
		_ => true,
	})
}

/// Whether `log` has every prompt that agy stored up to its last step, and
/// not fewer than the replay has cards: one may join several. Their texts are
/// no proof, for agy's log drops what doesn't print.
fn covers_prompts(log: &[Step], records: &Records<'_>, items: &[Item], logged: u64) -> bool {
	let prompts: Vec<u64> = log
		.iter()
		.filter_map(|step| match step {
			Step::UserInput { step_index, .. } => Some(*step_index),
			_ => None,
		})
		.collect();
	let cards = items
		.iter()
		.filter(|item| matches!(item.entry, Entry::User(_)));
	let stored = records
		.0
		.iter()
		.take_while(|record| record.index <= logged)
		.filter(|record| record.kind == Kind::Prompt);
	prompts.is_sorted()
		&& cards.count() <= prompts.len()
		&& stored
			.into_iter()
			.all(|record| prompts.binary_search(&record.index).is_ok())
}

/// What the user wrote, out of what agy logs of a prompt.
fn prompt(content: &str) -> &str {
	let sent = content
		.split_once("<USER_REQUEST>\n")
		.map_or(content, |(_, text)| text)
		.split("\n</USER_REQUEST>")
		.next()
		.unwrap_or(content);
	context::split(sent).map_or(sent, |(_, text)| text)
}

/// What follows the logged prompt `text` in a replay card, `None` when the
/// card doesn't start with it. Only what prints counts: agy's log drops the
/// rest, such as the symbols of a pasted shell prompt.
fn after_prompt<'a>(replay: &'a str, text: &str) -> Option<&'a str> {
	let counts = |c: &char| {
		!c.is_whitespace()
			&& !c.is_control()
			&& !matches!(
				c,
				'\u{ad}'
					| '\u{200b}'..='\u{200f}'
					| '\u{202a}'..='\u{202e}'
					| '\u{2060}'..='\u{206f}'
					| '\u{e000}'..='\u{f8ff}'
					| '\u{feff}' | '\u{e0000}'..='\u{10ffff}'
			)
	};
	let mut rest = replay;
	for wanted in text.chars().filter(counts) {
		let (at, found) = rest.char_indices().find(|(_, c)| counts(c))?;
		if found != wanted {
			return None;
		}
		rest = &rest[at + found.len_utf8()..];
	}
	Some(if rest.contains(|c| counts(&c)) {
		rest
	} else {
		""
	})
}

/// Files in a logged prompt are named in the text as `@[path]`.
fn without_files(text: &str) -> (Cow<'_, str>, usize) {
	let (mut bare, mut files) = (None, 0);
	let mut rest = text;
	while let Some((before, name)) = rest.split_once("@[")
		&& let Some((_, after)) = name.split_once(']')
	{
		bare.get_or_insert_with(String::new).push_str(before);
		files += 1;
		rest = after;
	}
	let bare = bare.map_or(Cow::Borrowed(text), |mut bare| {
		bare.push_str(rest);
		Cow::Owned(bare)
	});
	(bare, files)
}

/// Take the part of a replay card that belongs to the logged prompt.
fn replayed_prompt(asked: &mut VecDeque<User>, text: &str) -> User {
	let Some(user) = asked.front_mut() else {
		return User::new(text.to_owned(), 0, 0);
	};
	let (bare, files) = without_files(text);
	let Some(next) = after_prompt(&user.text, text).or_else(|| after_prompt(&user.text, &bare))
	else {
		return User::new(text.to_owned(), 0, 0);
	};
	if next.is_empty() {
		return asked.pop_front().expect("the matched prompt");
	}
	let next = user.text.split_off(user.text.len() - next.len());
	let mut first = User::new(std::mem::replace(&mut user.text, next), 0, 0);
	first.attachments = user
		.attachments
		.drain(..files.min(user.attachments.len()))
		.collect();
	first.files = user.files.drain(..files.min(user.files.len())).collect();
	first
}

/// The step that a reply with message id `id` was.
fn said_at(id: &str) -> Option<u64> {
	id.strip_prefix("step-")?.parse().ok()
}

fn last_prompt(records: &[Record]) -> Option<usize> {
	records
		.iter()
		.rposition(|record| record.kind == Kind::Prompt)
}

/// Whether `turn` came without its times, as a replay's do.
fn replayed(turn: &Turn) -> bool {
	turn.status == TurnStatus::Done && turn.took == Some(0) && turn.usage.is_none()
}

/// Whether `record` is of a reply or call in `turn`.
fn made(turn: &Turn, record: &Record) -> bool {
	let said = |id: &Option<String>| {
		id.as_deref()
			.and_then(|id| id.strip_prefix("step-")?.parse().ok())
			== Some(record.index)
	};
	// A thought keeps its id only on the turn, while it is the last block.
	said(&turn.message)
		|| turn.blocks.iter().any(|block| match block {
			Block::Text(_, id) => said(id),
			Block::Tool(tool) => tool.id == record.call,
			_ => false,
		})
}

/// Gives `turn` the time and tokens of `steps`: its prompt, then all that
/// followed until the next one.
fn date(turn: &mut Turn, steps: &[Record]) {
	let Some(started) = steps.first().map(|step| step.created) else {
		return;
	};
	let ended = steps.iter().map(|step| step.ended).max();
	turn.started = started;
	turn.took = ended.map(|ended| ended.saturating_sub(started));
	turn.first = steps.iter().find_map(|step| step.first);
	let usage: Tokens = steps.iter().map(|step| step.usage).sum();
	turn.usage = (usage.total > 0).then_some(usage);
}
