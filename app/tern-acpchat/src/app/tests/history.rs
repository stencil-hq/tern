//! The times and tokens of a reopened Antigravity chat.

use super::*;
use crate::agy::history::tests::{SESSION, store};

/// A chat that reopened [`SESSION`], replayed as agy 1.6.7 does.
fn reopened(home: &Path) -> Chat {
	let mut chat =
		Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
	chat.app.home = Some(home.to_owned());
	chat.app.reopen(acp::SessionId::new(SESSION));
	let text = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
	chat.update_in(SESSION, text("user_message_chunk", "look"));
	for (id, said) in [("step-3", "Running it."), ("step-5", "Done.")] {
		let mut reply = text("agent_message_chunk", said);
		reply["messageId"] = json!(id);
		chat.update_in(SESSION, reply);
	}
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	chat
}

impl Chat {
	/// Takes events until agy's store was read.
	fn read_past(&mut self) {
		let deadline = Instant::now() + Duration::from_secs(20);
		while self.app.session.past.is_some() {
			assert!(Instant::now() < deadline, "agy's store wasn't read");
			self.app.poll(&mut self.ui);
			std::thread::sleep(Duration::from_millis(1));
		}
	}

	/// When each prompt on screen was sent.
	fn sent_at(&self) -> Vec<u64> {
		let items = self.app.transcript.items().iter();
		items
			.filter_map(|item| match &item.entry {
				Entry::User(user) => Some(user.at),
				_ => None,
			})
			.collect()
	}
}

#[test]
fn a_reopened_antigravity_chat_keeps_its_times_and_tokens() {
	let home = tempfile::tempdir().expect("home");
	store(home.path());
	let mut chat = reopened(home.path());
	chat.read_past();
	assert_eq!(chat.sent_at(), [1_798_825_445_366]);
	let turn = chat
		.app
		.transcript
		.items()
		.iter()
		.find_map(|item| match &item.entry {
			Entry::Turn(turn) => Some(turn),
			_ => None,
		})
		.expect("the reply");
	assert_eq!((turn.started, turn.took), (1_798_825_445_366, Some(4_075)));
	// What the live chat's `PromptResponse.usage` said.
	let usage = turn.usage.expect("its tokens");
	assert_eq!((usage.total, usage.input, usage.output, usage.cache_read), (2386, 800, 186, 1400));
}

#[test]
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn a_completed_command_leaves_jobs_before_its_logged_result_arrives() {
	use crate::view::tools::testkit::{all, render, tool};

	let output = |chat: &Chat| {
		let nodes = render(&chat.app.transcript);
		all(tool(&nodes, CALL), "ansi")
			.first()?
			.props()
			.get("text")?
			.as_str()
			.map(str::to_owned)
	};
	for logged in [true, false] {
		let home = tempfile::tempdir().expect("home");
		store(home.path());
		let mut chat = Chat::agy();
		chat.app.home = Some(home.path().to_owned());
		chat.app.session.id = Some(acp::SessionId::new(SESSION));
		let (tx, woken) = flume::bounded(1);
		chat.app.tsp.waker.set(Wake::Channel(tx));
		chat.submit("sweep", Delivery::Interrupt);
		chat.update_in(
			SESSION,
			json!({"sessionUpdate": "tool_call", "toolCallId": CALL, "title": "./sweep.sh",
				"kind": "execute", "status": "in_progress",
				"rawInput": {"toolName": "run_command", "CommandLine": "./sweep.sh"}}),
		);
		let tasks = home
			.path()
			.join(format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/tasks"));
		std::fs::create_dir_all(&tasks).expect("agy's folder");
		std::fs::write(tasks.join("task-4.log"), "fold 1 of 5\r\n").expect("the log");
		chat.app.poll(&mut chat.ui);
		let deadline = Instant::now() + Duration::from_secs(5);
		while output(&chat).is_none() {
			woken.recv_deadline(deadline).expect("the command's output");
			chat.app.poll(&mut chat.ui);
		}
		assert_eq!(output(&chat).as_deref(), Some("fold 1 of 5"));
		assert_eq!(chat.app.transcript.jobs().next().map(|job| job.id.as_str()), Some(CALL));

		let result = "Duration: 12s\nCommand exited with code 0.\n\nCommand output:\nall done";
		let mut done =
			json!({"sessionUpdate": "tool_call_update", "toolCallId": CALL, "status": "completed"});
		if logged {
			log(home.path(), &[json!({"type": "GENERIC", "step_index": 4, "status": "DONE",
				"content": result, "exit_code": 0})]);
		} else {
			done["rawOutput"] = json!({"output": result, "exit_code": 0});
			done["content"] =
				json!([{"type": "content", "content": {"type": "text", "text": result}}]);
		}
		chat.update_in(SESSION, done);
		assert!(chat.app.transcript.jobs().next().is_none(), "completed commands leave the dock");
		if logged {
			assert_eq!(output(&chat).as_deref(), Some("fold 1 of 5"));
		}
		chat.app.poll(&mut chat.ui);
		let deadline = Instant::now() + Duration::from_secs(5);
		while chat.app.session.live.is_some() || chat.app.session.past.is_some() {
			woken
				.recv_deadline(deadline)
				.expect("the worker has finished");
			chat.app.poll(&mut chat.ui);
		}
		assert_eq!(output(&chat).as_deref(), Some("all done"));
	}
}

#[test]
fn times_still_on_their_way_stay_with_their_own_chat() {
	let home = tempfile::tempdir().expect("home");
	store(home.path());
	// Another chat is opening, and fails: the one it set aside gets its times.
	let mut chat = reopened(home.path());
	chat.app.reopen(acp::SessionId::new("s2"));
	let hello = json!({"sessionUpdate": "user_message_chunk",
		"content": {"type": "text", "text": "hello"}});
	chat.update_in("s2", hello.clone());
	let read = |chat: &Chat| {
		let reading = chat.app.session.past.as_ref().expect("on their way");
		!reading.past.is_empty()
	};
	let deadline = Instant::now() + Duration::from_secs(20);
	while !read(&chat) {
		assert!(Instant::now() < deadline, "agy's store wasn't read");
		std::thread::sleep(Duration::from_millis(1));
	}
	chat.app.poll(&mut chat.ui);
	assert_eq!(chat.sent_at(), [0]);
	let refused = RpcError::new(-32603, "no such session");
	chat.reply(|p| matches!(p, Pending::Load(_)), Err(refused));
	chat.read_past();
	assert_eq!(chat.sent_at(), [1_798_825_445_366]);

	// It opened first.
	let mut chat = reopened(home.path());
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.update_in("s2", hello);
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	chat.read_past();
	assert_eq!(chat.sent_at(), [0]);
}

/// Appends `records` to agy's log of [`SESSION`].
fn log(home: &Path, records: &[Value]) {
	use std::io::Write as _;
	let logs = home.join(format!(".gemini/antigravity-cli/brain/{SESSION}/.system_generated/logs"));
	std::fs::create_dir_all(&logs).expect("the log's folder");
	let mut file = std::fs::File::options()
		.create(true)
		.append(true)
		.open(logs.join("transcript_full.jsonl"))
		.expect("the log");
	for record in records {
		writeln!(file, "{record}").expect("a record");
	}
}

/// The call that [`store`] has as step 4.
const CALL: &str = "c71809f1-ae58-4aa7-826b-b88f827ffe80";

/// The text of call [`CALL`]'s result.
fn result(chat: &Chat) -> Option<String> {
	let content = &chat.app.transcript.tool(CALL)?.content;
	match content.as_slice() {
		[acp::ToolCallContent::Content(c)] => match &c.content {
			acp::ContentBlock::Text(text) => Some(text.text.clone()),
			_ => None,
		},
		_ => None,
	}
}

fn reply(step: u64, text: &str, calls: Value) -> Value {
	json!({"type": "PLANNER_RESPONSE", "step_index": step, "status": "DONE",
		"created_at": "2027-01-01T17:44:05Z", "content": text, "tool_calls": calls})
}

#[test]
fn a_reopened_antigravity_chat_gets_back_a_call_its_replay_left_out() {
	let home = tempfile::tempdir().expect("home");
	store(home.path());
	log(home.path(), &[
		json!({"type": "USER_INPUT", "step_index": 2, "content": "<USER_REQUEST>\nlook\n</USER_REQUEST>"}),
		reply(3, "Running it.", json!([{"name": "run_command", "args": {"CommandLine": "ls"}}])),
		json!({"type": "GENERIC", "step_index": 4, "status": "DONE", "exit_code": 0,
			"content": "Created At: 2027-01-01T17:44:07Z\nCompleted At: 2027-01-01T17:44:07Z\nsrc"}),
		reply(5, "Done.", json!([])),
	]);
	let mut chat = reopened(home.path());
	assert_eq!(result(&chat), None);
	// A prompt that waited for the chat goes out at once, and agy logs it.
	chat.submit("next", Delivery::Interrupt);
	log(home.path(), &[
		json!({"type": "USER_INPUT", "step_index": 6, "content": "<USER_REQUEST>\nnext\n</USER_REQUEST>"}),
		reply(7, "Next.", json!([])),
	]);
	chat.read_past();
	assert_eq!(result(&chat).as_deref(), Some("src"));
	let sent = chat.sent_at();
	assert_eq!((sent.len(), sent[0]), (2, 1_798_825_445_366), "the new prompt shows once");
}

#[test]
fn a_result_that_antigravity_only_logs_shows_once_it_is_there() {
	let home = tempfile::tempdir().expect("home");
	store(home.path());
	log(home.path(), &[reply(3, "Running it.", json!([])), reply(5, "Done.", json!([]))]);
	let mut chat = reopened(home.path());
	chat.app.launch.agent.id = "agy".to_owned();
	chat.read_past();
	let search = json!({"sessionUpdate": "tool_call", "toolCallId": CALL, "name": "search_web",
		"title": "agy", "kind": "search", "status": "completed", "rawInput": {"query": "agy"}});
	chat.update_in(SESSION, search);
	assert!(chat.app.session.past.is_some(), "nobody looks it up");
	assert_eq!(result(&chat), None);
	// agy writes it a moment later.
	log(home.path(), &[json!({"type": "GENERIC", "step_index": 4, "status": "DONE",
		"content": "Created At: 2027-01-01T17:44:07Z\nCompleted At: 2027-01-01T17:44:09Z\nA CLI."})]);
	chat.read_past();
	assert_eq!(result(&chat).as_deref(), Some("A CLI."));
}
