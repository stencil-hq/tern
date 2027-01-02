//! Antigravity's replays, dated from its own records.

use super::*;
use crate::{
	agy::history::{Kind, Past, Record},
	model::{Tokens, Tool},
};

/// The step `index`, which took from `created` to `ended`; a reply read 10
/// tokens and wrote 1.
fn record(index: u64, kind: Kind, created: u64, ended: u64) -> Record {
	let usage = if kind == Kind::Reply {
		Tokens { total: 11, input: 10, output: 1, ..Tokens::default() }
	} else {
		Tokens::default()
	};
	Record { index, kind, call: String::new(), created, first: None, ended, usage }
}

fn asked(text: &str) -> Value {
	json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": text}})
}

fn replied(step: u64, text: &str) -> Value {
	json!({"sessionUpdate": "agent_message_chunk", "messageId": format!("step-{step}"),
		"content": {"type": "text", "text": text}})
}

fn replay(updates: impl IntoIterator<Item = Value>) -> Transcript {
	let mut t = Transcript::new();
	for update in updates {
		apply(&mut t, update, 90_000);
	}
	t
}

/// When each prompt was sent, and when each turn started, how long it took
/// and its tokens.
fn times(t: &Transcript) -> Vec<(u64, Option<u64>, Option<u64>)> {
	t.items()
		.iter()
		.filter_map(|item| match &item.entry {
			Entry::User(user) => Some((user.at, None, None)),
			Entry::Turn(turn) => Some((turn.started, turn.took, turn.usage.map(|u| u.total))),
			_ => None,
		})
		.collect()
}

#[test]
fn a_replayed_chat_shows_the_times_and_tokens_of_its_steps() {
	let mut t = replay([
		asked("first"),
		replied(1, "Looking."),
		replied(3, "Done."),
		// Stopped while it called a tool: nothing but the call came back.
		asked("second"),
		json!({"sessionUpdate": "tool_call", "toolCallId": "call", "title": "ls",
			"kind": "execute", "status": "failed"}),
		// The prompt before this one was stopped before an answer: agy replays
		// both as one.
		asked("third"),
		asked("fourth"),
		replied(9, "Here."),
		asked("fifth"),
	]);
	let footers = |t: &Transcript| {
		with_role_in(&render(t), "omp.turn.usage")
			.iter()
			.filter(|footer| !footer.child_nodes().is_empty())
			.count()
	};
	let sent = |t: &Transcript| with_role_in(&render(t), "omp.user.time").len();
	assert_eq!((footers(&t), sent(&t)), (0, 0));
	t.date_replay(&[
		record(0, Kind::Prompt, 1_000, 1_000),
		record(1, Kind::Reply, 1_100, 2_000),
		record(2, Kind::Other, 2_000, 2_000),
		record(3, Kind::Reply, 2_500, 4_000),
		record(4, Kind::Prompt, 10_000, 10_000),
		record(5, Kind::Reply, 10_100, 11_000),
		Record { call: "call".to_owned(), ..record(6, Kind::Other, 11_000, 11_500) },
		record(7, Kind::Prompt, 20_000, 20_000),
		record(8, Kind::Prompt, 30_000, 30_000),
		record(9, Kind::Reply, 30_100, 33_000),
		record(10, Kind::Prompt, 40_000, 40_000),
	]);
	assert_eq!(times(&t), [
		(1_000, None, None),
		(1_000, Some(3_000), Some(22)),
		(10_000, None, None),
		(10_000, Some(1_500), Some(11)),
		(30_000, None, None),
		(30_000, Some(3_000), Some(11)),
		(40_000, None, None),
	]);
	assert_eq!((footers(&t), sent(&t)), (3, 4));
}

/// agy's load can leave out the end of a chat, and its records can arrive
/// after the next prompt went out.
#[test]
fn records_never_date_a_message_they_are_not_of() {
	let records = [
		record(0, Kind::Prompt, 1_000, 1_000),
		record(1, Kind::Reply, 1_100, 2_000),
		record(2, Kind::Prompt, 10_000, 10_000),
		record(3, Kind::Reply, 10_100, 11_000),
		record(4, Kind::Prompt, 20_000, 20_000),
		record(5, Kind::Reply, 20_100, 21_000),
	];
	let first = [(1_000, None, None), (1_000, Some(1_000), Some(11))];
	let mut t = replay([asked("first"), replied(1, "One."), asked("second")]);
	t.date_replay(&records);
	assert_eq!(times(&t), [first[0], first[1], (10_000, None, None)]);

	let mut t = replay([asked("first"), replied(1, "One.")]);
	t.submit("new", 0, 95_000);
	apply(&mut t, replied(3, "Two."), 96_000);
	t.date_replay(&records);
	assert_eq!(times(&t), [first[0], first[1], (95_000, None, None), (95_000, None, None)]);

	// A reply without an id of agy's.
	let mut t = replay([asked("first"), said("One.")]);
	t.date_replay(&records);
	assert_eq!(times(&t)[1], (90_000, Some(0), None));
}

const CHAT: &str = "11111111-2222-3333-4444-555555555555";

fn called(index: u64, call: &str) -> Record {
	Record { call: call.to_owned(), ..record(index, Kind::Other, index * 1_000, index * 1_000) }
}

fn at(index: u64, kind: Kind) -> Record {
	record(index, kind, index * 1_000, index * 1_000 + 500)
}

fn past(records: Vec<Record>, log: Value) -> Past {
	Past { records, log: serde_json::from_value(log).expect("a log"), ..Past::default() }
}

fn wrote(index: u64, text: &str) -> Value {
	json!({"type": "USER_INPUT", "step_index": index, "status": "DONE", "content":
		format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nhidden\n</ADDITIONAL_METADATA>")})
}

fn planned(index: u64, thought: &str, text: &str, calls: Value) -> Value {
	json!({"type": "PLANNER_RESPONSE", "step_index": index, "status": "DONE", "thinking": thought,
		"created_at": "2026-01-01T00:00:00Z", "content": text, "tool_calls": calls})
}

fn returned(index: u64, status: &str, text: &str) -> Value {
	json!({"type": "GENERIC", "step_index": index, "status": status, "content":
		format!("Created At: 2026-01-01T00:00:01Z\nCompleted At: 2026-01-01T00:00:04Z\n{text}")})
}

/// What the chat shows, a line each.
fn lines(t: &Transcript) -> Vec<String> {
	let said = |tool: &Tool| {
		let text = tool.content.iter().find_map(|c| match c {
			acp::ToolCallContent::Content(c) => match &c.content {
				acp::ContentBlock::Text(text) => Some(text.text.as_str()),
				_ => None,
			},
			_ => None,
		});
		format!("{} {:?}: {}", tool.id, tool.status, text.unwrap_or("-"))
	};
	t.items()
		.iter()
		.flat_map(|item| match &item.entry {
			Entry::User(user) => vec![format!("> {}", user.text)],
			Entry::Turn(turn) => turn
				.blocks
				.iter()
				.map(|block| match block {
					Block::Text(text, _) => text.clone(),
					Block::Thinking(thought) => format!("({})", thought.text),
					Block::Tool(tool) => said(tool),
					Block::Compaction(_) => "compacted".to_owned(),
					Block::Plan(steps) => format!("{} steps", steps.len()),
					other => format!("{other:?}"),
				})
				.collect(),
			other => vec![format!("{other:?}")],
		})
		.collect()
}

/// A long chat as agy 1.6.7 replays it: without its oldest calls and thoughts,
/// without the results of some tools, and with a prompt that got no answer
/// (`/compact`) run into the next one.
#[test]
fn a_prompt_with_characters_that_agys_log_drops_is_still_the_same() {
	// Two prompts without an answer in between come as one card.
	let mut t = replay([
		asked("\u{e0b2} ~/work \u{e0b0} make\u{200b} it"),
		asked("and test it"),
		replied(2, "Done."),
	]);
	t.restore(
		past(
			vec![at(0, Kind::Prompt), at(1, Kind::Prompt), at(2, Kind::Reply)],
			json!([
				wrote(0, " ~/work  make it"),
				wrote(1, "and test it"),
				planned(2, "I run it.", "Done.", json!([])),
			]),
		),
		CHAT,
	);
	assert_eq!(lines(&t), [
		"> \u{e0b2} ~/work \u{e0b0} make\u{200b} it",
		"> and test it",
		"(I run it.)",
		"Done."
	]);
}

#[test]
fn a_reopened_chat_gets_back_what_agys_replay_leaves_out() {
	let replayed = || {
		replay([
			asked("first"),
			replied(6, "Done."),
			asked("/compact"),
			asked("second"),
			json!({"sessionUpdate": "tool_call", "toolCallId": "ls", "name": "run_command", "title": "ls",
			"kind": "execute", "status": "completed",
			"content": [{"type": "content", "content": {"type": "text", "text": "as agy sent it"}}]}),
			replied(12, "Two."),
		])
	};
	let steps = json!([{"name": "update_steps",
		"args": {"steps": [{"title": "a", "status": "done"}, {"title": "b", "status": "pending"}]}}]);
	let log = || {
		past(
			vec![
				at(0, Kind::Prompt),
				at(1, Kind::Reply),
				called(2, "find"),
				called(3, "child"),
				at(4, Kind::Other),
				at(5, Kind::Reply),
				at(6, Kind::Reply),
				at(7, Kind::Prompt),
				at(8, Kind::Other),
				at(9, Kind::Prompt),
				at(10, Kind::Reply),
				called(11, "ls"),
				at(12, Kind::Reply),
			],
			json!([
				wrote(0, "first"),
				planned(1, "Where is it?", "", json!([
					{"name": "search_web", "args": {"query": "agy"}},
					{"name": "invoke_subagent", "args": {"Prompt": "look", "Role": "Scout"}}])),
				returned(2, "DONE", "Found it."),
				returned(3, "DONE", "Created the following subagent: {}"),
				{"type": "CHECKPOINT", "step_index": 4, "content": "for the model"},
				planned(5, "", "", steps.clone()),
				planned(6, "", "Done.", json!([])),
				wrote(7, "/compact"),
				{"type": "CHECKPOINT", "step_index": 8, "content": "for the model"},
				wrote(9, "second"),
				planned(10, "", "", json!([{"name": "run_command", "args": {"CommandLine": "ls"}}])),
				returned(11, "DONE", "as agy logged it"),
				planned(12, "", "Two.", json!([])),
			]),
		)
	};
	let mut t = replayed();
	let before = lines(&t);
	assert_eq!(before[2], "> /compactsecond");
	let mut gap = log();
	gap.log.retain(|step| step.index() != Some(7));
	t.restore(gap, CHAT);
	assert_eq!(lines(&t), before, "the checkpoint has lost its prompt");

	let mut joined = log();
	joined.log.retain(|step| step.index() != Some(7));
	let both = joined.log.iter_mut().find(|step| step.index() == Some(9));
	*both.unwrap() = serde_json::from_value(wrote(9, "/compactsecond")).unwrap();
	let mut t = replayed();
	t.restore(joined, CHAT);
	assert_eq!(lines(&t), before, "a text that fits doesn't stand in for a step");

	let mut t = replayed();
	let launches = t.restore(log(), CHAT);
	assert_eq!(lines(&t), [
		"> first",
		"(Where is it?)",
		"find Done: Found it.",
		"child Done: -",
		"compacted",
		"2 steps",
		"Done.",
		"> /compact",
		"compacted",
		"> second",
		"ls Done: as agy sent it",
		"Two.",
	]);
	assert_eq!(launches, ["child"]);
	// Each step has its own time, so that the work adds up.
	assert_eq!(t.tool("find").expect("the call").took, Some(3_000));
	assert_eq!(t.tool("ls").expect("the call").took, Some(3_000));
	assert_eq!(times(&t)[0], (0, None, None));
	assert_eq!(times(&t)[1], (0, Some(6_500), Some(33)));
	// A rewind still finds where each reply ended.
	let turn = t.items().len() - 1;
	assert_eq!(t.fork_point(turn).expect("a cut").message_id, "step-12");
}

/// That a subagent is over can be known before the log says when it was
/// launched.
#[test]
fn a_reopened_chats_subagent_took_from_its_launch_to_its_end() {
	let mut t = replay([
		asked("go"),
		json!({"sessionUpdate": "tool_call", "toolCallId": "child", "name": "invoke_subagent",
			"title": "Run invoke_subagent", "status": "completed",
			"rawInput": {"Prompt": "look", "Role": "Scout"}}),
		replied(3, "Done."),
	]);
	assert!(t.agy_launch("child").is_some());
	let launched = 1_767_225_601_000;
	let over = crate::agy::Update {
		call:    "child".into(),
		session: "scout".into(),
		status:  ToolStatus::Done,
		steps:   Vec::new(),
	};
	t.observe(CHAT, over, launched + 60_000);
	let launch = json!([{"name": "invoke_subagent", "args": {"Prompt": "look", "Role": "Scout"}}]);
	t.restore(
		past(
			vec![at(0, Kind::Prompt), at(1, Kind::Reply), called(2, "child"), at(3, Kind::Reply)],
			json!([
				wrote(0, "go"),
				planned(1, "", "", launch),
				returned(2, "DONE", "Created the following subagent: {}"),
				planned(3, "", "Done.", json!([])),
			]),
		),
		CHAT,
	);
	let card = t.tool("child").expect("the card");
	assert_eq!((card.started, card.took), (launched, Some(60_000)));
}

/// The log can arrive after the next prompt went out.
#[test]
fn what_was_sent_since_the_replay_stays_where_it_is() {
	let mut t = replay([asked("first"), replied(3, "One.")]);
	t.submit("new", 0, 95_000);
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call", "toolCallId": "live", "name": "run_command",
			"title": "ls", "kind": "execute", "status": "in_progress"}),
		95_100,
	);
	let log = |last: Value| {
		past(
			vec![at(0, Kind::Prompt), at(1, Kind::Reply), called(2, "old"), at(3, Kind::Reply)],
			json!([
				wrote(0, "first"),
				planned(1, "", "", json!([{"name": "run_command", "args": {"CommandLine": "pwd"}}])),
				returned(2, "DONE", "/work"),
				last,
			]),
		)
	};
	// A log without a replayed reply isn't this chat's: only times come of it.
	let before = lines(&t);
	t.restore(log(planned(9, "", "Other.", json!([]))), CHAT);
	assert_eq!(lines(&t), before);
	// Nor is one that ends before a replayed prompt or call.
	for later in [
		asked("second"),
		json!({"sessionUpdate": "tool_call", "toolCallId": "lost", "name": "run_command",
			"title": "ls", "kind": "execute", "status": "completed"}),
	] {
		let mut t = replay([asked("first"), replied(3, "One."), later]);
		let before = lines(&t);
		let mut cut = log(planned(3, "", "One.", json!([])));
		cut.records.push(called(4, "lost"));
		t.restore(cut, CHAT);
		assert_eq!(lines(&t), before);
	}

	// Nor is one without the step that made a replayed call.
	let old = json!({"sessionUpdate": "tool_call", "toolCallId": "old", "name": "run_command",
		"title": "pwd", "kind": "execute", "status": "completed"});
	let mut t = replay([asked("first"), old, replied(3, "One.")]);
	let before = lines(&t);
	let mut gap = log(planned(3, "", "One.", json!([])));
	gap.log.remove(1);
	t.restore(gap, CHAT);
	assert_eq!(lines(&t), before);

	let mut t = replay([asked("first"), replied(3, "One.")]);
	t.submit("new", 0, 95_000);
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call", "toolCallId": "live", "name": "run_command",
			"title": "ls", "kind": "execute", "status": "in_progress"}),
		95_100,
	);
	let sent = t.items().len() - 2;
	let drawn = (t.items()[sent].id, t.items()[sent].rev);
	let mut done = log(planned(3, "", "One.", json!([])));
	// agy has the new prompt on record by then.
	done
		.records
		.extend([at(4, Kind::Prompt), at(5, Kind::Reply)]);
	t.restore(done, CHAT);
	assert_eq!(times(&t)[1], (0, Some(3_500), Some(22)));
	// Its card carries its place, which is another one now.
	let sent = t.items().len() - 2;
	assert_eq!((t.items()[sent].id, t.items()[sent].rev), (drawn.0, drawn.1 + 1));
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "live", "status": "completed"}),
		96_000,
	);
	apply(&mut t, replied(9, "New."), 96_100);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 97_000);
	assert_eq!(lines(&t), ["> first", "old Done: /work", "One.", "> new", "live Done: -", "New.",]);
}

#[test]
fn a_reopened_chat_tells_stopped_and_background_work_apart() {
	let mut t = replay([
		asked("go"),
		replied(4, "Waiting."),
		asked("go on"),
		json!({"sessionUpdate": "tool_call", "toolCallId": "late", "name": "run_command",
			"title": "ls", "kind": "execute", "status": "pending"}),
	]);
	let done = format!(
		"The following is a <SYSTEM_MESSAGE>.\n\n<SYSTEM_MESSAGE>\n[Message] \
		 timestamp=2026-01-01T00:01:00Z sender={CHAT}/task-2 priority=MESSAGE_PRIORITY_HIGH \
		 content=Task id \"{CHAT}/task-2\" finished with result:\nDuration: 1m\nCommand exited with \
		 code 1.\n\nall built\n</SYSTEM_MESSAGE>"
	);
	t.restore(
		past(
			vec![
				at(0, Kind::Prompt),
				at(1, Kind::Reply),
				called(2, "build"),
				called(3, "timer"),
				at(4, Kind::Reply),
				at(5, Kind::Other),
				at(6, Kind::Reply),
				called(7, "late"),
			],
			json!([
				wrote(0, "go"),
				planned(1, "", "", json!([
					{"name": "run_command", "args": {"CommandLine": "make"}},
					{"name": "schedule", "args": {"DurationSeconds": 60, "Prompt": "check"}}])),
				returned(2, "RUNNING", "Tool is running as a background task"),
				returned(3, "RUNNING", "Tool is running as a background task"),
				planned(4, "", "Waiting.", json!([])),
				wrote(5, "go on"),
				{"type": "SYSTEM_MESSAGE", "step_index": 5, "content": done},
				{"type": "PLANNER_RESPONSE", "step_index": 6, "status": "CANCELED",
					"created_at": "2026-01-01T00:02:00Z",
					"tool_calls": [{"name": "run_command", "args": {"CommandLine": "ls"}}]},
			]),
		),
		CHAT,
	);
	let build = t.tool("build").expect("the command");
	assert_eq!((build.status, build.took), (ToolStatus::Error, Some(60_000)));
	assert!(lines(&t)[1].contains("all built"), "{:?}", lines(&t));
	// What it tells the model about the task isn't a result.
	assert_eq!(lines(&t)[2], "timer Done: -");
	// It was asked for, but never ran.
	assert_eq!(lines(&t)[5], "late Cancelled: -");
	assert!(
		matches!(&t.items()[3].entry, Entry::Turn(turn) if turn.status == TurnStatus::Interrupted)
	);
}

/// agy's store says which call each step was, its log doesn't.
#[test]
fn a_result_finds_its_call_without_agys_record_of_it() {
	let mut t = replay([asked("go"), replied(4, "Done.")]);
	let ended = format!(
		"<SYSTEM_MESSAGE>\n[Message] timestamp=2026-01-01T00:01:00Z sender={CHAT}/task-3 \
		 priority=MESSAGE_PRIORITY_HIGH content=Task id \"{CHAT}/task-3\" finished with \
		 result:\nDuration: 1m\nCommand exited with code 1.\n\nbroken\n</SYSTEM_MESSAGE>"
	);
	t.restore(
		past(
			vec![at(0, Kind::Prompt), at(1, Kind::Reply), at(4, Kind::Reply)],
			json!([
				wrote(0, "go"),
				planned(1, "", "", json!([
					{"name": "run_command", "args": {"CommandLine": "ls"}},
					{"name": "run_command", "args": {"CommandLine": "make"}}])),
				returned(2, "DONE", "src"),
				returned(3, "RUNNING", "Tool is running as a background task"),
				planned(4, "", "Done.", json!([])),
				{"type": "SYSTEM_MESSAGE", "step_index": 5, "content": ended},
			]),
		),
		CHAT,
	);
	let shown = lines(&t);
	assert_eq!((&*shown[1], &*shown[3]), ("agy:2 Done: src", "Done."));
	assert!(shown[2].starts_with("agy:3 Error: ") && shown[2].contains("broken"), "{shown:?}");
}

/// A session that a rewind started has the conversation before it in its first
/// prompt.
#[test]
fn a_restored_prompt_is_only_what_the_user_wrote() {
	let carried =
		"Prior conversation (context only):\nUser: \"old\"\nEnd of prior conversation.\nnew";
	// Without an answer in between, a replay runs two prompts together.
	let mut t = replay([asked(carried), asked("next"), replied(2, "Done.")]);
	assert_eq!(lines(&t), ["> newnext", "Done."]);
	t.restore(
		past(
			vec![at(0, Kind::Prompt), at(1, Kind::Prompt), at(2, Kind::Reply)],
			json!([wrote(0, carried), wrote(1, "next"), planned(2, "", "Done.", json!([]))]),
		),
		CHAT,
	);
	assert_eq!(lines(&t), ["> new", "> next", "Done."]);
}

#[test]
fn a_reopened_chat_shows_the_pictures_that_went_with_a_prompt() {
	use crate::agy::history::{
		replayed,
		tests::{SESSION, store},
	};

	let home = tempfile::tempdir().expect("home");
	store(home.path());
	let brain = home
		.path()
		.join(".gemini/antigravity-cli/brain")
		.join(SESSION);
	let logs = brain.join(".system_generated/logs");
	std::fs::create_dir_all(&logs).expect("agy's logs");
	let paths = ["a.png", "b.png"].map(|name| brain.join(name));
	for path in &paths {
		std::fs::write(path, pixel()).expect("a picture");
	}
	let mut prompt = wrote(2, "look");
	prompt["media"] = json!(
		paths
			.each_ref()
			.map(|path| json!({"mime_type": "image/png", "uri": path}))
	);
	let reply = planned(3, "", "Nice.", json!([]));
	std::fs::write(logs.join("transcript_full.jsonl"), format!("{prompt}\n{reply}\n")).unwrap();
	let read = replayed(home.path(), SESSION, stencil_thread::Wake::Noop)
		.expect("the worker")
		.recv_timeout(std::time::Duration::from_secs(5))
		.expect("the history");
	for path in &paths {
		std::fs::remove_file(path).expect("the worker has the pictures");
	}
	let mut t = replay([asked("look"), replied(3, "Nice.")]);
	t.restore(read, SESSION);
	let mut sent = 0;
	while t.show_pictures(&mut |_, _| {
		sent += 1;
		Some(format!("blob{sent}"))
	}) {}
	let Entry::User(user) = &t.items()[0].entry else {
		panic!("no prompt");
	};
	assert_eq!(
		(user.images, user.blobs.as_slice()),
		(2, &["blob2".to_owned(), "blob1".to_owned()][..])
	);
}

/// agy sends neither the result of a search nor that it compacted the chat.
#[test]
fn a_live_chat_shows_what_agy_only_logs() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	let search = |status: &str| {
		json!({"sessionUpdate": "tool_call", "toolCallId": "find", "name": "search_web",
			"title": "agy", "kind": "search", "status": status, "rawInput": {"query": "agy"}})
	};
	apply(&mut t, search("in_progress"), 1_100);
	assert!(!t.unanswered("find"), "still looking");
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "find", "status": "completed"}),
		1_900,
	);
	assert!(t.unanswered("find"));
	apply(&mut t, replied(4, "Found."), 2_000);
	let records = || vec![called(2, "find"), at(3, Kind::Other), at(4, Kind::Reply)];
	let log = || {
		json!([returned(2, "DONE", "It is a CLI."),
			{"type": "CHECKPOINT", "step_index": 3, "content": "for the model"},
			planned(4, "", "Found.", json!([]))])
	};
	t.amend(past(records(), log()), CHAT);
	let shown = ["> go", "find Done: It is a CLI.", "compacted", "Found."];
	assert_eq!(lines(&t), shown);
	assert!(!t.unanswered("find"));
	// Its own times were the exact ones, and a second look adds nothing.
	assert_eq!(t.tool("find").expect("the search").took, Some(800));
	t.amend(past(records(), log()), CHAT);
	assert_eq!(lines(&t), shown);
	// The calls after the mark are still found.
	apply(
		&mut t,
		json!({"sessionUpdate": "tool_call", "toolCallId": "next", "name": "run_command",
			"title": "ls", "kind": "execute", "status": "failed"}),
		2_100,
	);
	assert_eq!(t.tool("next").expect("the next call").status, ToolStatus::Error);
}

/// A message sent while the agent works splits the turn on screen.
#[test]
fn a_compaction_stays_before_what_a_steered_turn_did_after_it() {
	let mut t = Transcript::new();
	t.submit("go", 0, 1_000);
	apply(&mut t, replied(2, "One."), 2_100);
	apply(&mut t, replied(4, "Two."), 4_100);
	t.steer_user(User::new("more".into(), 0, 5_000));
	apply(&mut t, replied(6, "Three."), 6_100);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 7_000);
	let log = json!([checkpoint(3, "for the model"), planned(4, "", "Two.", json!([]))]);
	t.amend(past(vec![at(3, Kind::Other), at(4, Kind::Reply)], log), CHAT);
	assert_eq!(lines(&t), ["> go", "One.", "compacted", "Two.", "> more", "Three."]);
}

#[test]
fn a_compaction_stays_above_a_later_steer_without_output_in_between() {
	for (step, expected) in [
		(4, ["> go", "One.", "compacted", "> more", "Two."]),
		(6, ["> go", "One.", "> more", "compacted", "Two."]),
	] {
		let mut t = Transcript::new();
		t.submit("go", 0, 1_000);
		apply(&mut t, replied(2, "One."), 2_100);
		t.steer_user(User::new("more".into(), 0, 5_000));
		apply(&mut t, replied(7, "Two."), 7_100);
		t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 8_000);
		let log = json!([checkpoint(step, "for the model")]);
		t.amend(past(vec![at(step, Kind::Other)], log), CHAT);
		assert_eq!(lines(&t), expected);
	}
}

/// agy's log of a compaction at `index` that read 439k tokens.
fn checkpoint(index: u64, content: &str) -> Value {
	json!({"type": "CHECKPOINT", "step_index": index, "status": "DONE", "input_tokens": 3_450,
		"cache_read_tokens": 435_407, "output_tokens": 8_703, "content": content})
}

/// A reply that read `context` tokens, most of them cached.
fn read(index: u64, context: u64) -> Record {
	let usage = Tokens { input: 1_000, cache_read: context - 1_000, ..Tokens::default() };
	Record { usage, ..at(index, Kind::Reply) }
}

/// The label of each compaction's line.
fn marks(t: &Transcript) -> Vec<String> {
	with_role_in(&render(t), "omp.compaction")
		.iter()
		.map(|mark| {
			let head = at_key(mark, "head");
			at_key(head, "label").props()["spans"][0]["t"]
				.as_str()
				.expect("a label")
				.to_owned()
		})
		.collect()
}

fn at_key<'a>(node: &'a Node<Msg>, key: &str) -> &'a Node<Msg> {
	node
		.child_nodes()
		.iter()
		.find(|child| child.props()["key"] == key)
		.unwrap_or_else(|| panic!("no {key}"))
}

#[test]
fn a_compaction_shows_its_summary_and_what_it_made_of_the_context() {
	let told =
		"# Resuming\n\nfor the model <summary>\n## Goal\nShip it.\n</summary>\n# User Requests";
	let mut t = replay([asked("go"), replied(4, "Done.")]);
	t.restore(
		past(
			vec![at(0, Kind::Prompt), read(1, 438_000), at(2, Kind::Other), read(4, 82_400)],
			json!([
				wrote(0, "go"),
				planned(1, "", "", json!([])),
				checkpoint(2, told),
				planned(4, "", "Done.", json!([])),
			]),
		),
		CHAT,
	);
	assert_eq!(marks(&t), ["Compacted · 439K → 82K tokens"]);
	let nodes = render(&t);
	let mark = with_role_in(&nodes, "omp.compaction")[0];
	assert_eq!(at_key(mark, "summary").props()["text"], "## Goal\nShip it.");

	// `/compact` ends its turn, and the next prompt can go out before the log
	// was read. The size after it shows with the next reply.
	t.submit("/compact", 0, 5_500);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 6_900);
	t.submit("next", 0, 6_950);
	// The log cuts a long summary short.
	let cut = || checkpoint(6, "# Resuming\n<summary>\nShorter");
	t.amend(past(vec![at(6, Kind::Other)], json!([cut()])), CHAT);
	assert_eq!(marks(&t)[1], "Compacted");
	assert_eq!(lines(&t)[3..], ["> /compact", "compacted", "> next"]);
	apply(&mut t, replied(8, "Next."), 8_100);
	t.end_turn(End::Response(json!({"stopReason": "end_turn"})), 8_200);
	t.amend(
		past(vec![at(7, Kind::Prompt), read(8, 37_696)], json!([planned(8, "", "Next.", json!([]))])),
		CHAT,
	);
	let shown = ["Compacted · 439K → 82K tokens", "Compacted · 439K → 38K tokens"];
	assert_eq!(marks(&t), shown);

	// The same step of another session, in which the chat goes on; what it read
	// is no number there.
	t.submit("new", 0, 8_500);
	let mut bare = cut();
	bare["input_tokens"] = Value::Null;
	bare["cache_read_tokens"] = json!("many");
	t.amend(past(vec![at(6, Kind::Other)], json!([bare])), "another");
	t.amend(past(vec![at(9, Kind::Prompt), read(10, 1_000)], json!([])), CHAT);
	assert_eq!(marks(&t), [shown[0], shown[1], "Compacted"]);
}
