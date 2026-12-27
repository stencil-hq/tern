//! Skills named in a prompt to Claude Code.

use super::*;

impl Chat {
	/// A chat with Claude Code, which has the user's `/fizzy`, a plugin's
	/// `/brag:brag` and its own `/loop`.
	fn claude() -> Self {
		let mut chat = Self::opening();
		chat.app.launch.agent.id = CLAUDE.to_owned();
		chat.app.launch.agent.name = "Claude Code".to_owned();
		let init = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}});
		chat.app.agent.init = Some(serde_json::from_value(init).unwrap());
		chat.app.session.id = Some(acp::SessionId::new("s1"));
		chat.list_commands();
		chat
	}

	fn list_commands(&mut self) {
		self.update(json!({"sessionUpdate": "available_commands_update", "availableCommands": [
			{"name": "fizzy", "description": "Manage boards.\n\nAnd cards. (user)"},
			{"name": "brag:brag", "description": "Make a video"},
			{"name": "loop", "description": "Run a prompt on an interval"},
		]}));
	}

	/// The agent sends `update` for the open session.
	fn update(&mut self, update: Value) {
		self.update_in("s1", update);
	}

	/// A reopened session replays the user's message `id`, a block per text.
	fn replay(&mut self, id: &str, blocks: &[&str]) {
		for text in blocks {
			self.update(json!({
				"sessionUpdate": "user_message_chunk", "messageId": id,
				"content": {"type": "text", "text": text},
			}));
		}
	}

	/// What the user's cards say.
	fn said(&self) -> Vec<&str> {
		self
			.app
			.transcript
			.items()
			.iter()
			.filter_map(|item| match &item.entry {
				Entry::User(user) => Some(user.text.as_str()),
				_ => None,
			})
			.collect()
	}

	/// Tern reports `event` on the composer's editor.
	fn edit(&mut self, mut event: Value) {
		self.app.render(&mut self.ui);
		event["sf"] = json!(SURFACE);
		event["id"] = json!(INPUT_ID);
		self.hear(format!("\x1b_tsp;e;{event}\x1b\\"));
	}

	/// Tern pastes `text`.
	fn paste(&mut self, text: &str) {
		self.hear(format!("\x1b[200~{text}\x1b[201~"));
	}

	/// Claude Code hasn't listed its commands yet.
	fn unlist_commands(&mut self) {
		self.app.transcript.session.commands.clear();
		self.app.transcript.session.skills.clear();
	}

	fn hear(&mut self, bytes: String) {
		self.input.send(bytes.into_bytes()).expect("the terminal");
		let input = self
			.ui
			.tern
			.next(Some(Duration::ZERO))
			.expect("reading the terminal")
			.expect("the event");
		self.app.input(&mut self.ui, input);
	}

	/// Claude calls its `Skill` tool for `skill`, which ends `status`.
	fn load(&mut self, skill: &str, status: &str) {
		self.update(json!({
			"sessionUpdate": "tool_call", "toolCallId": skill, "title": "Load skill", "kind": "other",
			"status": status, "rawInput": {"skill": skill},
			"_meta": {"claudeCode": {"toolName": "Skill"}},
		}));
	}

	/// The texts of the last prompt sent, of `count`.
	fn blocks(&self, count: usize) -> Vec<String> {
		let prompts = |sent: &[Value]| -> Vec<Value> {
			sent
				.iter()
				.filter(|m| m["method"] == "session/prompt")
				.cloned()
				.collect()
		};
		let sent = self.wire_until(|sent| prompts(sent).len() >= count);
		prompts(&sent)[count - 1]["params"]["prompt"]
			.as_array()
			.expect("blocks")
			.iter()
			.map(|b| b["text"].as_str().expect("a text").to_owned())
			.collect()
	}

	fn warnings(&self) -> Vec<&str> {
		self
			.app
			.transcript
			.items()
			.iter()
			.filter_map(|item| match &item.entry {
				Entry::Notice { tone: Tone::Warning, text, .. } => Some(text.as_str()),
				_ => None,
			})
			.collect()
	}
}

/// A prompt's answer: the turn stopped for `reason`.
fn ended(reason: &str) -> Value {
	json!({"stopReason": reason})
}

#[test]
fn a_prompt_naming_skills_asks_for_each_and_says_which_did_not_load() {
	let mut chat = Chat::claude();
	let text = "/fizzy /brag:brag say hi";
	chat.submit(text, Delivery::Interrupt);
	let blocks = chat.blocks(1);
	assert_eq!(blocks[0], text);
	assert!(blocks[1].ends_with(": /fizzy /brag:brag"), "{blocks:?}");

	chat.load("fizzy", "completed");
	chat.load("brag", "failed");
	chat.answer(Some(text), Ok(ended("end_turn")));
	let warnings = chat.warnings();
	assert_eq!(warnings.len(), 1);
	assert!(warnings[0].ends_with("/brag:brag") && !warnings[0].contains("fizzy"), "{warnings:?}");

	// Loaded once, it stays loaded.
	let again = "now use /fizzy";
	chat.submit(again, Delivery::Interrupt);
	assert_eq!(chat.blocks(2).len(), 2);
	chat.answer(Some(again), Ok(ended("end_turn")));
	assert_eq!(chat.warnings().len(), 1);
}

#[test]
fn a_turn_cut_short_says_nothing_of_its_skills() {
	let mut chat = Chat::claude();
	chat.submit("use /fizzy", Delivery::Interrupt);
	chat.blocks(1);
	chat.answer(Some("use /fizzy"), Ok(ended("cancelled")));
	assert!(chat.warnings().is_empty());
}

#[test]
fn a_skill_steered_into_claudes_own_turn_is_answered_for_at_its_end() {
	let mut chat = Chat::claude();
	let init = json!({"protocolVersion": 1, "_meta": {"steering": {"supported": true}}});
	chat.app.agent.init = Some(serde_json::from_value(init).unwrap());
	chat.claude_init();
	chat.stream("the build finished");
	chat.submit("also use /fizzy", Delivery::Interrupt);
	chat.reply(|p| matches!(p, Pending::Steer), Ok(json!({"outcome": "injected"})));
	assert!(chat.warnings().is_empty());
	chat.claude_result(1, 0.10);
	assert_eq!(chat.running(), None);
	assert_eq!(chat.warnings().len(), 1);
}

#[test]
fn a_command_claude_code_runs_itself_goes_as_typed() {
	for text in ["/fizzy list my boards", "/loop 5m /fizzy", "list files in /fizzy/", "plain words"]
	{
		let mut chat = Chat::claude();
		chat.submit(text, Delivery::Interrupt);
		assert_eq!(chat.blocks(1), [text]);
	}
}

#[test]
fn other_agents_get_no_note() {
	let mut chat = Chat::agy();
	chat.update(json!({"sessionUpdate": "available_commands_update", "availableCommands": [
		{"name": "fizzy", "description": "Manage boards (user)"},
	]}));
	chat.submit("use /fizzy", Delivery::Interrupt);
	assert_eq!(chat.blocks(1), ["use /fizzy"]);
}

#[test]
fn a_leading_skill_with_punctuation_is_asked_for() {
	let mut chat = Chat::claude();
	let text = "/fizzy, list my boards";
	chat.submit(text, Delivery::Interrupt);
	assert!(chat.blocks(1)[1].ends_with(": /fizzy"));
	chat.answer(Some(text), Ok(ended("end_turn")));
	assert_eq!(chat.warnings().len(), 1);
}

#[test]
fn a_prompt_sent_before_the_skills_are_known_waits_for_them() {
	let mut chat = Chat::claude();
	chat.unlist_commands();
	chat.submit("use /fizzy", Delivery::Interrupt);
	assert_eq!(chat.app.prompts.queue.len(), 1);
	chat.list_commands();
	assert!(chat.app.prompts.queue.is_empty());
	assert!(chat.blocks(1)[1].ends_with(": /fizzy"));

	// Only one that may name a skill waits.
	let mut chat = Chat::claude();
	chat.unlist_commands();
	chat.submit("plain words", Delivery::Interrupt);
	assert_eq!(chat.blocks(1), ["plain words"]);
}

#[test]
fn a_reopened_chat_leaves_out_the_note_and_nothing_the_user_wrote() {
	let mut chat = Chat::claude();
	chat.submit("use /fizzy", Delivery::Interrupt);
	let sent = chat.blocks(1);
	let [text, note] = sent.as_slice() else {
		panic!("{sent:?}");
	};
	let (text, note) = (text.as_str(), note.as_str());
	// The same words typed by the user: a message of their own, or the end of
	// one.
	let quoted = format!("{text}\n{note}");
	let mut chat = Chat::claude();
	chat.replay("m1", &[text, note]);
	chat.replay("m2", &[note]);
	chat.replay("m3", &[&quoted]);
	chat.replay("m4", &["use /brag:brag", note]);
	assert_eq!(chat.said(), [text, note, &quoted, &format!("use /brag:brag{note}")]);

	// Another agent's replay is left alone.
	let mut chat = Chat::agy();
	chat.replay("m1", &[text, note]);
	assert_eq!(chat.said(), [format!("{text}{note}")]);
}

#[test]
fn a_skill_loaded_before_a_rewind_doesnt_count_for_the_new_session() {
	let mut chat = Chat::claude();
	chat.submit("use /fizzy", Delivery::Interrupt);
	chat.load("fizzy", "completed");
	chat.answer(Some("use /fizzy"), Ok(ended("end_turn")));
	assert!(chat.warnings().is_empty());
	let kept = chat.app.transcript.items().len();
	chat.app.transcript.start_session(kept);
	chat.submit("again with /fizzy", Delivery::Interrupt);
	chat.answer(Some("again with /fizzy"), Ok(ended("end_turn")));
	assert_eq!(chat.warnings().len(), 1);
}

#[test]
fn a_failed_load_leaves_its_sessions_skills_behind() {
	let mut chat = Chat::claude();
	chat.app.reopen(acp::SessionId::new("s2"));
	chat.update_in(
		"s2",
		json!({"sessionUpdate": "available_commands_update", "availableCommands": [
			{"name": "deploy", "description": "Ship it (project)"},
		]}),
	);
	assert_eq!(chat.app.transcript.session.skills, ["deploy"]);
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!(true)));
	chat.submit("use /deploy and /fizzy", Delivery::Interrupt);
	assert!(chat.blocks(1)[1].ends_with(": /fizzy"));
}

#[test]
fn a_lightbulb_of_the_users_own_stays_one() {
	let own = "\u{f0eb} is mine";
	// Pasted beside a chip, and in a draft with none.
	for (draft, sent) in [("/fizzy ", format!("/fizzy {own}")), ("", own.to_owned())] {
		let mut chat = Chat::claude();
		chat.app.draft.composer.set(draft, None);
		let at = draft.len();
		chat.edit(json!({"ev": "edit", "from": at, "to": at, "text": own,
			"cursor": at + own.chars().count(), "len": at}));
		assert_eq!(chat.app.draft.composer.text, sent);
		let text = chat.app.draft.composer.take();
		chat.submit(&text, Delivery::Interrupt);
		assert_eq!(chat.blocks(1), [sent]);
	}
	// Pasted over a chip.
	let mut chat = Chat::claude();
	chat.app.draft.composer.set("use /fizzy", None);
	chat.edit(json!({"ev": "edit", "from": 4, "to": 10, "text": own, "cursor": 13, "len": 10}));
	assert_eq!(chat.app.draft.composer.text, format!("use {own}"));
	// What Tern sends itself is no drawing either.
	let mut chat = Chat::claude();
	chat.edit(json!({"ev": "send", "text": own}));
	assert_eq!(chat.blocks(1), [own]);
}

#[test]
fn a_draft_kept_while_the_chat_slept_comes_back_as_typed() {
	// Tern pastes the drawing into the chat it starts again, whose skills may
	// not be listed yet.
	for listed in [true, false] {
		let mut chat = Chat::claude();
		if !listed {
			chat.unlist_commands();
		}
		chat.paste("\u{f0eb}fizzy, \u{f0eb} mine and \u{f0eb}brag:brag");
		if !listed {
			chat.list_commands();
		}
		let text = chat.app.draft.composer.take();
		assert_eq!(text, "/fizzy, \u{f0eb} mine and /brag:brag");
	}
}

#[test]
fn a_draft_sent_while_the_chat_slept_goes_as_typed() {
	let drawn = "use \u{f0eb}fizzy";
	for listed in [true, false] {
		let mut chat = Chat::claude();
		if !listed {
			chat.unlist_commands();
		}
		chat.edit(json!({"ev": "edit", "from": 0, "to": 0, "text": drawn, "cursor": 10, "len": 0}));
		chat.edit(json!({"ev": "send", "text": drawn}));
		if !listed {
			chat.list_commands();
		}
		let blocks = chat.blocks(1);
		assert_eq!(blocks[0], "use /fizzy");
		assert!(blocks[1].ends_with(": /fizzy"), "{blocks:?}");
		assert_eq!(chat.app.draft.composer.text, "");
	}
}

#[test]
fn a_draft_kept_while_the_link_was_lost_comes_back_as_typed() {
	// Tern replaces the whole draft with the drawing it was edited in.
	let mut chat = Chat::claude();
	chat
		.app
		.draft
		.composer
		.set("/fizzy, \u{f0eb} mine, /brag:brag and /fizzy.", None);
	let back = "Now \u{f0eb}fizz, \u{f0eb} mine, \u{f0eb}brag:brag \u{f0eb} and \u{f0eb}fizzy!";
	// Once more when the chat shows something else, as it does for `/fizz`.
	for _ in 0..2 {
		let len = chat.app.draft.composer.text.encode_utf16().count();
		chat.edit(json!({"ev": "edit", "from": 0, "to": len, "text": back,
			"cursor": back.encode_utf16().count(), "len": len}));
		assert_eq!(
			chat.app.draft.composer.text,
			"Now /fizz, \u{f0eb} mine, /brag:brag \u{f0eb} and /fizzy!"
		);
	}
	// Another agent's chat draws no chips.
	let mut chat = Chat::agy();
	chat.app.draft.composer.set("/fizzy", None);
	chat.edit(
		json!({"ev": "edit", "from": 0, "to": 6, "text": "\u{f0eb}fizzy", "cursor": 6, "len": 6}),
	);
	assert_eq!(chat.app.draft.composer.text, "\u{f0eb}fizzy");
}
