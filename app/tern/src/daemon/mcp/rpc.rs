//! MCP's two stdio conventions. A client can negotiate with initialize or
//! declare its revision on each request. Pending replies remember which
//! form their client spoke, including when calls finish out of order.

use std::{
	collections::BTreeMap,
	time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::{Answer, MAX_PENDING, Op, Reply, Request, Response};

const MODERN: &str = "2026-07-28";
const BATCHED: &str = "2025-03-26";
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", BATCHED, "2024-11-05"];
/// A tiny invalid item can produce a much larger error to buffer while
/// another member of the batch waits for the plugin.
const MAX_BATCH: usize = 256;
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

#[derive(Debug)]
pub(super) enum Action {
	None,
	Print(Value),
	Send(u64, Op),
}

/// The original JSON-RPC id never becomes a daemon ticket or a Lua value.
struct Pending {
	id:       Value,
	modern:   bool,
	deadline: Instant,
	batch:    Option<u64>,
}

pub(super) struct Server<'a> {
	plugin:  &'a str,
	block:   u64,
	legacy:  Option<&'static str>,
	last:    u64,
	pending: BTreeMap<u64, Pending>,
	/// Responses waiting on the other calls from the same input line.
	batches: BTreeMap<u64, Vec<Value>>,
}

impl<'a> Server<'a> {
	pub(super) const fn new(plugin: &'a str, block: u64) -> Self {
		Self {
			plugin,
			block,
			legacy: None,
			last: 0,
			pending: BTreeMap::new(),
			batches: BTreeMap::new(),
		}
	}

	pub(super) fn deadline(&self) -> Option<Instant> {
		self
			.pending
			.first_key_value()
			.map(|(_, call)| call.deadline)
	}

	pub(super) fn input(&mut self, bytes: &[u8]) -> Vec<Action> {
		let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
			return vec![error(&Value::Null, -32700, "Parse error")];
		};
		let mut actions = Vec::new();
		if let Value::Array(items) = message {
			if self.legacy != Some(BATCHED) || items.is_empty() {
				return vec![error(&Value::Null, -32600, "Invalid Request")];
			}
			if items.len() > MAX_BATCH {
				return vec![error(&Value::Null, -32600, "MCP batch exceeds 256 messages")];
			}
			// A batch only outlives this line if it allocated a ticket. Its
			// first ticket therefore makes a unique key among live batches.
			let batch = self.last + 1;
			let mut replies = Vec::new();
			for item in items {
				match self.message(item, Some(batch)) {
					Action::Print(reply) => replies.push(reply),
					write @ Action::Send(..) => actions.push(write),
					Action::None => {},
				}
			}
			self.batches.insert(batch, replies);
		} else {
			actions.push(self.message(message, None));
		}
		// A cancellation can also complete a batch from an earlier line.
		self.flush_batches(&mut actions);
		actions
	}

	fn flush_batches(&mut self, actions: &mut Vec<Action>) {
		self.batches.retain(|batch, replies| {
			if self.pending.values().any(|p| p.batch == Some(*batch)) {
				return true;
			}
			if !replies.is_empty() {
				actions.push(Action::Print(Value::Array(std::mem::take(replies))));
			}
			false
		});
	}

	fn message(&mut self, mut message: Value, batch: Option<u64>) -> Action {
		let Some(method) = message
			.get("method")
			.and_then(Value::as_str)
			.filter(|_| message["jsonrpc"] == "2.0")
		else {
			return error(&Value::Null, -32600, "Invalid Request");
		};
		let Some(id) = message.get("id") else {
			return self.notify(method, &message["params"]);
		};
		if !id.is_string() && !id.is_u64() && !id.is_i64() {
			return error(&Value::Null, -32600, "Invalid request id");
		}
		if self.pending.values().any(|call| call.id == *id) {
			return error(id, -32600, "Duplicate request id");
		}
		if message.get("params").is_some_and(|p| !p.is_object()) {
			return error(id, -32602, "Expected an object for params");
		}
		let params = &message["params"];
		if params.get("_meta").is_some_and(|m| !m.is_object()) {
			return error(id, -32602, "Expected an object for _meta");
		}
		let version = params["_meta"].get(VERSION);
		let modern = version.is_some();
		if let Some(v) = version {
			if !v.is_string() {
				return error(id, -32602, "Expected a protocol version string");
			}
			if v != MODERN {
				return Action::Print(json!({"jsonrpc":"2.0", "id": id, "error": {
					"code": -32022, "message": "Unsupported protocol version",
					"data": {"requested": v, "supported": [MODERN]}
				}}));
			}
			if !params["_meta"][CAPABILITIES].is_object() {
				return error(id, -32602, "Expected clientCapabilities");
			}
		}
		let request = match method {
			"ping" => return self.result(id, modern, json!({})),
			"server/discover" if modern => {
				let result = json!({
					"supportedVersions": [MODERN], "capabilities": {"tools": {}},
					"ttlMs": 0, "cacheScope": "private"
				});
				return self.result(id, true, result);
			},
			"initialize" if !modern => return self.initialize(id, params),
			"tools/list" | "tools/call" if !modern && self.legacy.is_none() => {
				return error(id, -32002, "Server not initialized");
			},
			"tools/list" if params.get("cursor").is_some() => {
				return error(id, -32602, "Invalid cursor");
			},
			"tools/list" => Request::List,
			"tools/call" => {
				let Some(name) = params["name"].as_str().filter(|name| !name.is_empty()) else {
					return error(id, -32602, "Expected a tool name");
				};
				if params
					.get("arguments")
					.is_some_and(|args| !args.is_object())
				{
					return error(id, -32602, "Expected a tool arguments object");
				}
				Request::Call {
					name:      name.to_owned(),
					arguments: params
						.get("arguments")
						.cloned()
						.unwrap_or_else(|| json!({})),
				}
			},
			_ => return error(id, -32601, "Method not found"),
		};
		if self.pending.len() >= MAX_PENDING {
			return error(id, -32000, "Too many pending plugin requests");
		}
		self.last += 1;
		// The daemon times out a plugin first. A stalled daemon must not
		// leave a client hanging or replay a possibly mutating call.
		self.pending.insert(self.last, Pending {
			id: message["id"].take(),
			modern,
			batch,
			deadline: Instant::now() + Duration::from_secs(35),
		});
		Action::Send(self.last, Op::Request {
			plugin: self.plugin.into(),
			block: self.block,
			request,
		})
	}

	fn initialize(&mut self, id: &Value, params: &Value) -> Action {
		let Some(asked) = params["protocolVersion"].as_str() else {
			return error(id, -32602, "Expected protocolVersion");
		};
		if self.legacy.is_some() {
			return error(id, -32600, "Already initialized");
		}
		let version = LEGACY
			.into_iter()
			.find(|&v| v == asked)
			.unwrap_or(LEGACY[0]);
		self.legacy = Some(version);
		let result = json!({
			"protocolVersion": version, "capabilities": {"tools": {}}, "serverInfo": self.info()
		});
		self.result(id, false, result)
	}

	fn notify(&mut self, method: &str, params: &Value) -> Action {
		if method == "notifications/cancelled"
			&& let Some((&ticket, _)) = self
				.pending
				.iter()
				.find(|(_, call)| call.id == params["requestId"])
		{
			self.pending.remove(&ticket);
			return Action::Send(ticket, Op::Cancel);
		}
		Action::None
	}

	/// Only fail outstanding calls. Keep the handshake and ticket counter
	/// across daemon upgrades, and never replay a possibly mutating call.
	pub(super) fn disconnected(&mut self) -> Vec<Action> {
		let mut actions = Vec::new();
		while let Some((&id, _)) = self.pending.first_key_value() {
			actions.extend(
				self.answer(Response { id, mcp: Answer::unavailable("Tern daemon disconnected") }),
			);
		}
		actions
	}

	pub(super) fn answer(&mut self, response: Response) -> Vec<Action> {
		let Some(Pending { id, modern, batch, .. }) = self.pending.remove(&response.id) else {
			// Cancellation raced the answer. A reused MCP id is a new ticket.
			return Vec::new();
		};
		let action = self.reply(&id, modern, response.mcp);
		if let Some(batch) = batch
			&& let Action::Print(value) = action
		{
			self
				.batches
				.get_mut(&batch)
				.expect("pending batch")
				.push(value);
			let mut actions = Vec::new();
			self.flush_batches(&mut actions);
			return actions;
		}
		vec![action]
	}

	fn reply(&self, id: &Value, modern: bool, answer: Answer) -> Action {
		let result = match answer {
			Answer::Ok(Reply::Tools(tools)) => {
				if modern {
					json!({"tools": tools, "ttlMs": 0, "cacheScope": "private"})
				} else {
					json!({"tools": tools})
				}
			},
			Answer::Ok(Reply::Value(value)) => {
				let text = value
					.as_str()
					.map_or_else(|| value.to_string(), str::to_owned);
				let mut result = json!({"content": [{"type": "text", "text": text}]});
				if modern || (value.is_object() && self.legacy >= Some("2025-06-18")) {
					result["structuredContent"] = value;
				}
				result
			},
			Answer::Ok(Reply::Failed(text)) => {
				json!({"isError": true, "content": [{"type": "text", "text": text}]})
			},
			Answer::Ok(Reply::UnknownTool) => return error(id, -32602, "Unknown tool"),
			Answer::Error { kind, message } => {
				return error(id, if kind == "invalid" { -32602 } else { -32000 }, &message);
			},
		};
		self.result(id, modern, result)
	}

	fn info(&self) -> Value {
		json!({"name": format!("tern-{}", self.plugin), "version": crate::VERSION})
	}

	fn result(&self, id: &Value, modern: bool, mut result: Value) -> Action {
		if modern {
			result["resultType"] = json!("complete");
			result["_meta"][SERVER_INFO] = self.info();
		}
		Action::Print(json!({"jsonrpc": "2.0", "id": id, "result": result}))
	}
}

pub(super) fn error(id: &Value, code: i32, message: &str) -> Action {
	Action::Print(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}
