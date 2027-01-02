//! The user's status line of Antigravity's own interface.

use super::*;

/// What agy's own interface would show below its prompt.
#[test]
fn an_antigravity_chat_shows_the_users_status_line() {
	let home = tempfile::tempdir().expect("home");
	let settings = home.path().join(".gemini/antigravity-cli/settings.json");
	std::fs::create_dir_all(settings.parent().expect("a folder")).expect("the folder");
	// The conversation's id, its state, how full its context is, and what was
	// picked for it.
	let command = r#"told=$(cat); for key in conversation_id agent_state used_percentage id cycle_mode; do
		echo "$(echo "$told" | sed -nE "s/.*\"$key\":\"?([a-z0-9-]*).*/\1/p")"; done"#;
	let set_up = json!({"statusLine": {"type": "command", "command": command}});
	std::fs::write(settings, set_up.to_string()).expect("the settings");
	let mut chat =
		Chat::with(json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}));
	chat.app.launch.agent.id = "agy".to_owned();
	chat.app.launch.cwd = home.path().to_owned();
	chat.app.home = Some(home.path().to_owned());
	chat.app.reopen(acp::SessionId::new("s1"));
	chat.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	chat.update_in("s1", json!({"sessionUpdate": "usage_update", "used": 250, "size": 1000}));
	chat.app.session.legacy = legacy::Models::from_response(&json!({"models": {
		"currentModelId": "gemini-4-neon-high", "availableModels": [
			{"modelId": "gemini-4-neon-xhigh", "name": "Gemini Neon (XHigh)"}]}}));
	let pick = |category: &str, value: &str, name: &str| {
		json!({"id": category, "name": category, "category": category, "type": "select",
			"currentValue": value, "options": [{"value": value, "name": name}]})
	};
	chat.update_in(
		"s1",
		json!({"sessionUpdate": "config_option_update", "configOptions": [
			pick("model", "gemini-4-neon", "Gemini Neon"), pick("thought_level", "xhigh", "Extra"),
			pick("mode", "plan", "Plan")]}),
	);
	let deadline = Instant::now() + Duration::from_secs(20);
	loop {
		chat.app.poll(&mut chat.ui);
		let facts = chat.limit_facts();
		if let [(shown, title)] = facts.as_slice() {
			assert_eq!(shown, "s1 idle 25 gemini-4-neon-xhigh plan");
			assert_eq!(title.as_ref(), Some(shown));
			break;
		}
		assert!(Instant::now() < deadline, "nothing but {facts:?}");
		std::thread::sleep(Duration::from_millis(5));
	}
}
