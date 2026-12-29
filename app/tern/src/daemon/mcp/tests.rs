use super::{
	rpc::{Action, Server},
	*,
};

fn printed(action: Action) -> Value {
	let Action::Print(value) = action else {
		panic!("expected a response, got {action:?}")
	};
	value
}

fn input(server: &mut Server<'_>, request: &Value) -> Action {
	one(server.input(&serde_json::to_vec(request).unwrap()))
}

fn one(actions: Vec<Action>) -> Action {
	let [action] = actions.try_into().expect("one action");
	action
}

fn initialize(server: &mut Server<'_>, version: &str) {
	let init = json!({
		"jsonrpc":"2.0", "id":0, "method":"initialize", "params":{"protocolVersion":version}
	});
	assert_eq!(printed(input(server, &init))["result"]["protocolVersion"], version);
}

#[test]
fn stdio_recovers_after_bad_json_and_discards_a_whole_oversized_line() {
	let mut server = Server::new("notes", 7);
	let mut data = vec![b'x'; MAX_LINE + 20];
	data.extend_from_slice(b"oops\n{bad}\n{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"ping\"}\r\n");
	let mut reader = io::BufReader::with_capacity(17, &data[..]);
	assert!(matches!(line(&mut reader).unwrap(), Event::Oversize));
	let mut next = || {
		let Event::Line(bytes) = line(&mut reader).unwrap() else {
			panic!("expected a line")
		};
		printed(one(server.input(&bytes)))
	};
	assert_eq!(next()["error"]["code"], -32700);
	assert_eq!(next(), json!({"jsonrpc":"2.0", "id":0, "result":{}}));
	assert!(matches!(line(&mut reader).unwrap(), Event::Eof));
}

#[test]
fn modern_requests_are_stateless_and_do_not_initialize_legacy_clients() {
	let mut server = Server::new("notes", 7);
	let meta = json!({
		"io.modelcontextprotocol/protocolVersion": "2026-07-28",
		"io.modelcontextprotocol/clientCapabilities": {}
	});
	let discover =
		json!({"jsonrpc":"2.0","id":3,"method":"server/discover","params":{"_meta":meta}});
	let answer = printed(input(&mut server, &discover));
	assert_eq!(answer["result"]["capabilities"]["tools"], json!({}));
	assert_eq!(answer["result"]["supportedVersions"], json!(["2026-07-28"]));
	assert_eq!(answer["result"]["resultType"], "complete");
	let list = json!({"jsonrpc":"2.0","id":0,"method":"tools/list"});
	assert_eq!(printed(input(&mut server, &list))["error"]["code"], -32002);
	let mut request = json!({
		"jsonrpc":"2.0", "id":"r", "method":"tools/call",
		"params":{"_meta":meta,"name":"read","plugin":"wrong","block":99}
	});
	let Action::Send(id, Op::Request { plugin, block, request: op }) = input(&mut server, &request)
	else {
		panic!("unrouted")
	};
	assert_eq!((plugin.as_str(), block), ("notes", 7));
	assert_eq!(op, Request::Call { name: "read".into(), arguments: json!({}) });
	let answer =
		printed(one(server.answer(Response { id, mcp: Answer::Ok(Reply::Value(json!([3, 4]))) })));
	assert_eq!(answer["id"], "r");
	assert_eq!(answer["result"]["structuredContent"], json!([3, 4]));
	request["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = Value::Null;
	assert_eq!(printed(input(&mut server, &request))["error"]["code"], -32602);
	request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("unknown");
	let answer = printed(input(&mut server, &request));
	assert_eq!(answer["error"]["code"], -32022);
	assert_eq!(answer["error"]["data"]["requested"], "unknown");
}

#[test]
fn older_clients_receive_json_as_text_before_structured_content_was_introduced() {
	let mut server = Server::new("notes", 7);
	initialize(&mut server, "2025-03-26");
	let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read"}});
	let Action::Send(id, _) = input(&mut server, &call) else {
		panic!("missing request")
	};
	let value = json!({"note":"first"});
	let answer =
		printed(one(server.answer(Response { id, mcp: Answer::Ok(Reply::Value(value.clone())) })));
	let result = &answer["result"];
	assert!(result.get("structuredContent").is_none());
	let text = result["content"][0]["text"].as_str().unwrap();
	assert_eq!(serde_json::from_str::<Value>(text).unwrap(), value);
}

#[test]
fn cancelling_a_call_does_not_deliver_its_answer_to_a_reused_id() {
	let mut server = Server::new("notes", 7);
	let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
	let ack = printed(input(&mut server, &init));
	assert_eq!(ack["result"]["protocolVersion"], "2025-06-18");
	let call = json!({"jsonrpc":"2.0","id":"1","method":"tools/call","params":{"name":"echo"}});
	let Action::Send(old, _) = input(&mut server, &call) else {
		panic!("not called")
	};
	let mut cancel =
		json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}});
	assert!(matches!(input(&mut server, &cancel), Action::None));
	assert_eq!(printed(input(&mut server, &call))["error"]["code"], -32600);
	cancel["params"]["requestId"] = json!("1");
	assert!(matches!(input(&mut server, &cancel), Action::Send(id, Op::Cancel) if id == old));
	let Action::Send(new, _) = input(&mut server, &call) else {
		panic!("not called")
	};
	let response = |id, text| Response { id, mcp: Answer::Ok(Reply::Value(json!(text))) };
	assert!(server.answer(response(old, "old")).is_empty());
	let answer = printed(one(server.answer(response(new, "new"))));
	assert_eq!(
		answer,
		json!({"jsonrpc":"2.0", "id":"1", "result":{"content":[{"type":"text","text":"new"}]}})
	);
}

#[test]
fn only_the_march_revision_accepts_batches_and_notifications_have_no_reply() {
	let mut server = Server::new("notes", 2);
	let ping = json!([{"jsonrpc":"2.0", "id":1, "method":"ping"}]);
	assert_eq!(printed(input(&mut server, &ping))["error"]["code"], -32600);
	initialize(&mut server, "2025-06-18");
	assert_eq!(printed(input(&mut server, &ping))["error"]["code"], -32600);
	let mut server = Server::new("notes", 2);
	initialize(&mut server, "2025-03-26");
	assert_eq!(printed(input(&mut server, &json!([])))["error"]["code"], -32600);
	let too_many = Value::Array(vec![ping[0].clone(); 257]);
	assert_eq!(printed(input(&mut server, &too_many))["error"]["code"], -32600);
	assert!(
		server
			.input(br#"[{"jsonrpc":"2.0","method":"notifications/initialized"}]"#)
			.is_empty()
	);
	assert_eq!(printed(input(&mut server, &ping)), json!([{"jsonrpc":"2.0", "id":1, "result":{}}]));
}

#[test]
fn batch_waits_for_its_own_calls_and_cancellation_flushes_the_remaining_replies() {
	let mut server = Server::new("notes", 2);
	initialize(&mut server, "2025-03-26");
	let sent = server.input(
		br#"[
		{"jsonrpc":"2.0", "id":1, "method":"tools/list"},
		{"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":"note"}},
		{"jsonrpc":"2.0", "id":3, "method":"ping"},
		{"jsonrpc":"2.0", "method":"notifications/initialized"},
		42
	]"#,
	);
	let [Action::Send(list, _), Action::Send(call, _)] = sent.as_slice() else {
		panic!("{sent:?}")
	};
	assert!(
		server
			.answer(Response { id: *call, mcp: Answer::Ok(Reply::Value(json!("done"))) })
			.is_empty()
	);
	let other = json!([{"jsonrpc":"2.0", "id":4, "method":"tools/list"}]);
	let Action::Send(ticket, _) = input(&mut server, &other) else {
		panic!("expected list")
	};
	let reply = |id| Response { id, mcp: Answer::Ok(Reply::Tools(Vec::new())) };
	assert_eq!(
		printed(one(server.answer(reply(ticket)))),
		json!([{"jsonrpc":"2.0","id":4,"result":{"tools":[]}}])
	);
	let finished = server
		.input(br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#);
	let [Action::Send(cancel, Op::Cancel), Action::Print(Value::Array(replies))] =
		finished.as_slice()
	else {
		panic!("{finished:?}")
	};
	assert_eq!(cancel, list);
	assert_eq!(replies.len(), 3);
	assert!(
		replies
			.iter()
			.any(|r| r["id"] == 2 && r["result"]["content"][0]["text"] == "done")
	);
	assert!(
		replies
			.iter()
			.any(|r| r["id"] == 3 && r["result"] == json!({}))
	);
	assert!(
		replies
			.iter()
			.any(|r| r["id"].is_null() && r["error"]["code"] == -32600)
	);
	assert!(server.answer(reply(*list)).is_empty());
}

#[test]
fn a_lost_daemon_fails_each_outstanding_call_once_and_keeps_the_handshake() {
	let mut server = Server::new("notes", 2);
	initialize(&mut server, "2025-03-26");
	let list = json!({"jsonrpc":"2.0", "id":"a", "method":"tools/list"});
	let Action::Send(old, _) = input(&mut server, &list) else {
		panic!("expected list")
	};
	let batch = json!([{"jsonrpc":"2.0", "id":"b", "method":"tools/list"}, {"jsonrpc":"2.0", "id":"c", "method":"ping"}]);
	assert!(matches!(input(&mut server, &batch), Action::Send(..)));
	let [single, batch] = server.disconnected().try_into().unwrap();
	let single = printed(single);
	assert_eq!(single["id"], "a");
	assert_eq!(single["error"]["code"], -32000);
	let batch = printed(batch);
	let replies = batch.as_array().unwrap();
	assert_eq!(replies.len(), 2);
	assert!(
		replies
			.iter()
			.any(|r| r["id"] == "b" && r["error"]["code"] == -32000)
	);
	assert!(
		replies
			.iter()
			.any(|r| r["id"] == "c" && r["result"] == json!({}))
	);
	assert!(server.disconnected().is_empty());
	let Action::Send(new, _) = input(&mut server, &list) else {
		panic!("lost the handshake")
	};
	let reply = |id| Response { id, mcp: Answer::Ok(Reply::Tools(Vec::new())) };
	assert!(server.answer(reply(old)).is_empty());
	assert_eq!(printed(one(server.answer(reply(new))))["result"]["tools"], json!([]));
}

#[test]
fn malformed_requests_do_not_dispatch_and_the_queue_is_bounded() {
	let mut server = Server::new("notes", 2);
	let init =
		json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"future"}});
	assert_eq!(printed(input(&mut server, &init))["result"]["protocolVersion"], "2025-11-25");
	for (method, params, code) in [
		("tools/list", json!({"cursor":"unknown"}), -32602),
		("resources/list", json!({}), -32601),
		("tools/call", json!({"name":"call", "arguments":[]}), -32602),
		("tools/call", json!({}), -32602),
	] {
		let request = json!({"jsonrpc":"2.0", "id":2, "method":method, "params":params});
		assert_eq!(printed(input(&mut server, &request))["error"]["code"], code);
	}
	let list = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/list"});
	for id in 0..MAX_PENDING {
		assert!(matches!(
			input(&mut server, &list(id)),
			Action::Send(_, Op::Request { request: Request::List, .. })
		));
	}
	assert_eq!(printed(input(&mut server, &list(MAX_PENDING)))["error"]["code"], -32000);
}
