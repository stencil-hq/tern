//! The MCP tools a plugin's service offers to local agents. Only JSON crosses
//! the worker boundary. A reload revokes pending replies even when an old
//! lens keeps its VM alive.

use std::{
	cell::RefCell,
	collections::BTreeMap,
	path::Path,
	rc::{Rc, Weak},
};

use flume::{Receiver, Sender};
use mlua::{Function, LuaSerdeExt, Table, UserData, UserDataFields, UserDataMethods, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use stencil_data::schema::Schema;

use super::{Msg, Runtime};
use crate::{
	api::json::{to_json, to_json_at},
	vm::Vm,
};

/// Bound both the number of handlers and the complete tools/list response.
const MAX_TOOLS: usize = 64;
const MAX_CATALOG: usize = 256 << 10;
const MAX_REPLY: usize = 1 << 20;
/// Leave room for both wire envelopes inside the JSON decoder's nesting limit.
const MAX_DEPTH: usize = 64;

/// A table can contain the same string or subtable many times. Bound the
/// expanded tree *before* allocating it. Check the exact size (including
/// escapes and punctuation) once encoded.
fn check_size(value: &Value, left: &mut usize, depth: usize) -> mlua::Result<()> {
	let cost = match value {
		Value::String(s) => s.as_bytes().len() + 2,
		Value::Table(_) => 2,
		_ => 1,
	};
	*left = left
		.checked_sub(cost)
		.ok_or_else(|| mlua::Error::runtime("MCP value too large"))?;
	if let Value::Table(t) = value {
		if depth >= MAX_DEPTH {
			return Err(mlua::Error::runtime("MCP value nested too deeply"));
		}
		t.for_each::<Value, Value>(|key, child| {
			if key.is_string() {
				check_size(&key, left, depth + 1)?;
			}
			check_size(&child, left, depth + 1)
		})?;
	}
	Ok(())
}

/// A request to one plugin. The caller comes separately from the daemon.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "method")]
pub enum Request {
	/// Discover the running service's current tools.
	#[serde(rename = "tools/list")]
	List,
	/// Invoke one of the service's registered functions.
	#[serde(rename = "tools/call")]
	Call {
		/// Name within this plugin.
		name:      String,
		/// A JSON object, checked against the advertised schema before dispatch.
		arguments: Json,
	},
}

/// The worker's answer. The stdio server handles protocol envelopes.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
	/// The current MCP tool definitions, in name order.
	Tools(Vec<Json>),
	/// The handler's JSON value.
	Value(Json),
	/// A tool execution error, safe to show the agent.
	Failed(String),
	/// No tool by that name in this service.
	UnknownTool,
}

#[derive(Debug)]
pub(crate) struct Job {
	request: Request,
	pane:    u64,
	window:  String,
	reply:   Sender<Reply>,
}

impl Runtime {
	/// Sends a request to the current worker of one enabled plugin. None
	/// means it isn't running. Dropping the receiver cancels a pending reply.
	pub fn mcp(
		&self,
		plugin: &str,
		pane: u64,
		window: String,
		request: Request,
	) -> Option<Receiver<Reply>> {
		let tx = self.shared.router.sender(plugin)?;
		let (reply, rx) = flume::bounded(1);
		tx.send(Msg::Mcp(Job { request, pane, window, reply }))
			.ok()?;
		Some(rx)
	}
}

struct Tool {
	definition: Json,
	schema:     Schema,
	handler:    Function,
}

#[derive(Default)]
pub(super) struct Tools {
	by_name: BTreeMap<String, Tool>,
	bytes:   usize,
	pending: Vec<Weak<Call>>,
}

impl Tools {
	/// Only the entry can register tools. A saved register function no longer
	/// owns a registry once the entry finishes, even if the load fails.
	pub(super) fn load(vm: &Vm, path: &Path) -> Result<Self, String> {
		let tools = Rc::new(RefCell::new(Self::default()));
		let loading = Rc::downgrade(&tools);
		let install = || -> mlua::Result<()> {
			let mcp = vm.lua().create_table()?;
			mcp.set(
				"register",
				vm.lua().create_function(
					move |_, (name, spec, handler): (String, Table, Function)| {
						let tools = loading.upgrade().ok_or_else(|| {
							mlua::Error::runtime("register MCP tools while the service loads")
						})?;
						tools.borrow_mut().register(name, &spec, handler)
					},
				)?,
			)?;
			vm.api().set("mcp", mcp)
		};
		install().map_err(|e| e.to_string())?;
		vm.run(path)?;
		Ok(Rc::into_inner(tools)
			.expect("register holds only a weak reference")
			.into_inner())
	}

	fn register(&mut self, name: String, spec: &Table, handler: Function) -> mlua::Result<()> {
		if !(1..=128).contains(&name.len())
			|| !name
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
		{
			return Err(mlua::Error::runtime("MCP tool name must match [A-Za-z0-9_.-]{1,128}"));
		}
		if self.by_name.contains_key(&name) {
			return Err(mlua::Error::runtime(format!("duplicate MCP tool {name}")));
		}
		let Value::String(description) = spec.raw_get("description")? else {
			return Err(mlua::Error::runtime("MCP tool description must be a string"));
		};
		let description = description.to_str()?;
		if description.trim().is_empty() {
			return Err(mlua::Error::runtime("MCP tool description is empty"));
		}
		let raw = spec.raw_get("input_schema")?;
		let mut left = MAX_CATALOG.saturating_sub(self.bytes + description.len());
		check_size(&raw, &mut left, 0)?;
		let input = to_json_at(&raw, "input_schema")?;
		if input["type"] != "object" {
			return Err(mlua::Error::runtime("input_schema must have type 'object'"));
		}
		if input.get("properties").is_some_and(|p| !p.is_object()) {
			return Err(mlua::Error::runtime("input_schema.properties must be an object"));
		}
		if let Some(required) = input.get("required")
			&& !required
				.as_array()
				.is_some_and(|items| items.iter().all(Json::is_string))
		{
			return Err(mlua::Error::runtime("input_schema.required must be an array of strings"));
		}
		let definition = json!({ "name": name, "description": &*description, "inputSchema": input });
		let bytes = self.bytes + definition.to_string().len() + 1;
		if self.by_name.len() >= MAX_TOOLS || bytes > MAX_CATALOG {
			return Err(mlua::Error::runtime("MCP tools exceed 64 definitions or 256 KiB"));
		}
		let schema =
			Schema::new(input, "https://plugin.invalid/input.json").map_err(mlua::Error::external)?;
		if !schema.is_resolved() {
			return Err(mlua::Error::runtime("input_schema must be self-contained"));
		}
		if let Some(pattern) = schema.unsupported_patterns().next() {
			return Err(mlua::Error::runtime(format!("unsupported input_schema regex: {pattern:?}")));
		}
		self
			.by_name
			.insert(name, Tool { definition, schema, handler });
		self.bytes = bytes;
		Ok(())
	}

	pub(super) fn clear(&mut self) {
		self.by_name.clear();
		for call in self.pending.drain(..).filter_map(|weak| weak.upgrade()) {
			call.reply.take();
		}
	}

	pub(super) fn handle(&mut self, vm: &Vm, job: Job) {
		if job.reply.is_disconnected() {
			return;
		}
		let Request::Call { name, arguments } = job.request else {
			let tools = self
				.by_name
				.values()
				.map(|tool| tool.definition.clone())
				.collect();
			let _ = job.reply.send(Reply::Tools(tools));
			return;
		};
		let Some(tool) = self.by_name.get(&name) else {
			let _ = job.reply.send(Reply::UnknownTool);
			return;
		};
		if !arguments.is_object() || !tool.schema.is_valid(&arguments) {
			let _ = job
				.reply
				.send(Reply::Failed("Arguments do not match the tool's input schema".into()));
			return;
		}
		let call = Rc::new(Call {
			pane:   job.pane,
			window: job.window,
			reply:  RefCell::new(Some(job.reply)),
		});
		let hook = format!("mcp.{name}#{}", job.pane);
		let result = vm.call(&hook, vm.context().budget(), |lua| {
			// Preserve explicit nulls even in object fields. A required null
			// that passed schema validation must still be present in Lua.
			let args = lua.to_value(&arguments)?;
			tool.handler.call::<Value>((args, Handle(Rc::clone(&call))))
		});
		match result {
			Ok(Value::Nil) if !call.done() => {
				self
					.pending
					.retain(|weak| weak.upgrade().is_some_and(|call| !call.done()));
				self.pending.push(Rc::downgrade(&call));
			},
			Ok(value) => {
				call.answer(&value);
			},
			Err(error) if error.disabled => {
				tracing::debug!(plugin = vm.id(), hook, "paused MCP handler skipped");
				call.finish(Reply::Failed("Plugin handler temporarily paused for this pane".into()));
			},
			Err(error) if error.tripped => {
				// The VM already logged the budget violation and the pause.
				call.finish(Reply::Failed("Plugin handler timed out".into()));
			},
			Err(error) => {
				// Leave Lua errors and paths in the host log. Only an explicit
				// call:fail supplies a plugin-authored error to the model.
				tracing::warn!(plugin = vm.id(), hook, error = error.message, "MCP handler failed");
				call.finish(Reply::Failed("Plugin handler failed".into()));
			},
		}
	}
}

/// The returned value and any callbacks share one answer slot.
struct Call {
	pane:   u64,
	window: String,
	reply:  RefCell<Option<Sender<Reply>>>,
}

impl Call {
	fn done(&self) -> bool {
		self
			.reply
			.borrow()
			.as_ref()
			.is_none_or(Sender::is_disconnected)
	}

	fn finish(&self, result: Reply) -> bool {
		self.reply.take().is_some_and(|tx| tx.send(result).is_ok())
	}

	fn answer(&self, value: &Value) -> bool {
		if self.done() {
			return false;
		}
		let mut left = MAX_REPLY;
		if check_size(value, &mut left, 0).is_err() {
			return self.finish(Reply::Failed("Plugin reply exceeds 1 MiB or 64 levels".into()));
		}
		self.finish(match to_json(value) {
			Ok(value) if value.to_string().len() <= MAX_REPLY => Reply::Value(value),
			Ok(_) => Reply::Failed("Plugin reply exceeds 1 MiB".into()),
			Err(_) => Reply::Failed("Plugin reply is not JSON".into()),
		})
	}
}

struct Handle(Rc<Call>);

impl UserData for Handle {
	fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
		fields.add_field_method_get("pane", |_, call| Ok(call.0.pane));
		fields.add_field_method_get("window", |_, call| Ok(call.0.window.clone()));
		fields.add_field_method_get("cancelled", |_, call| Ok(call.0.done()));
	}

	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		methods.add_method("reply", |_, call, value: Value| Ok(call.0.answer(&value)));
		methods.add_method("fail", |_, call, message: String| {
			Ok(call
				.0
				.finish(Reply::Failed(message.chars().take(4096).collect())))
		});
	}
}
