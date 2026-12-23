//! The kernel's wire format: newline-delimited JSON (see the Python
//! package's `protocol.py` for the message list).

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
	Completion, Completions, Done, Event, Info, KernelOrigin, Request, RequestId, Variable,
};
use crate::nbformat::{MimeBundle, Output, Stream};

/// One event line as the kernel writes it.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Message {
	Ready {
		info: WireInfo,
	},
	Started {
		id:    RequestId,
		count: u32,
	},
	Stream {
		id:   RequestId,
		name: String,
		text: String,
	},
	Display {
		id:         RequestId,
		data:       Map<String, Value>,
		#[serde(default)]
		metadata:   Map<String, Value>,
		#[serde(default)]
		display_id: Option<String>,
	},
	Result {
		id:       RequestId,
		count:    Option<u32>,
		data:     Map<String, Value>,
		#[serde(default)]
		metadata: Map<String, Value>,
	},
	Error {
		id:        RequestId,
		ename:     String,
		evalue:    String,
		traceback: Vec<String>,
	},
	Clear {
		id:   RequestId,
		wait: bool,
	},
	Update {
		display_id: String,
		data:       Map<String, Value>,
		#[serde(default)]
		metadata:   Map<String, Value>,
	},
	Input {
		id:       RequestId,
		prompt:   String,
		password: bool,
	},
	SetInput {
		id:      RequestId,
		text:    String,
		#[serde(default)]
		replace: bool,
	},
	Done {
		id:     RequestId,
		status: String,
		count:  Option<u32>,
	},
	Completions {
		id:      RequestId,
		matches: Vec<WireCompletion>,
		start:   usize,
		end:     usize,
	},
	Inspection {
		id:    RequestId,
		found: bool,
		data:  Map<String, Value>,
	},
	Variables {
		id:        RequestId,
		variables: Vec<WireVariable>,
	},
}

#[derive(Deserialize)]
struct WireInfo {
	version:        String,
	implementation: String,
	executable:     PathBuf,
	env_name:       Option<String>,
	language_info:  Map<String, Value>,
	pid:            u32,
}

#[derive(Deserialize)]
struct WireCompletion {
	text:      String,
	kind:      String,
	signature: Option<String>,
}

#[derive(Deserialize)]
struct WireVariable {
	name:    String,
	kind:    String,
	size:    Option<String>,
	summary: String,
}

fn bundle(data: Map<String, Value>) -> MimeBundle {
	MimeBundle(data.into_iter().collect())
}

/// Parses one event line; `None` for lines that aren't a known event.
pub fn parse(line: &[u8]) -> Option<Event> {
	let message: Message = match serde_json::from_slice(line) {
		Ok(message) => message,
		Err(error) => {
			tracing::warn!(%error, line = %String::from_utf8_lossy(line), "unreadable kernel event");
			return None;
		},
	};
	Some(match message {
		Message::Ready { info } => Event::Ready(Info {
			version:        info.version,
			implementation: info.implementation,
			origin:         KernelOrigin::Process {
				executable: info.executable,
				pid:        info.pid,
			},
			env_name:       info.env_name,
			language_info:  info.language_info,
		}),
		Message::Started { id, count } => Event::Started { request: id, count },
		Message::Stream { id, name, text } => Event::Output {
			request: id,
			output:  Output::Stream {
				name: if name == "stderr" {
					Stream::Stderr
				} else {
					Stream::Stdout
				},
				text,
			},
		},
		Message::Display { id, data, metadata, display_id } => Event::Output {
			request: id,
			output:  Output::DisplayData { data: bundle(data), metadata, display_id },
		},
		Message::Result { id, count, data, metadata } => Event::Output {
			request: id,
			output:  Output::ExecuteResult { count, data: bundle(data), metadata },
		},
		Message::Error { id, ename, evalue, traceback } => {
			Event::Output { request: id, output: Output::Error { ename, evalue, traceback } }
		},
		Message::Clear { id, wait } => Event::Clear { request: id, wait },
		Message::Update { display_id, data, metadata } => {
			Event::Update { display_id, data: bundle(data), metadata }
		},
		Message::Input { id, prompt, password } => Event::Input { request: id, prompt, password },
		Message::SetInput { id, text, replace } => Event::SetInput { request: id, text, replace },
		Message::Done { id, status, count } => Event::Done {
			request: id,
			status: match status.as_str() {
				"ok" => Done::Ok,
				"aborted" => Done::Aborted,
				_ => Done::Error,
			},
			count,
		},
		Message::Completions { id, matches, start, end } => Event::Completions {
			request:     id,
			completions: Completions {
				matches: matches
					.into_iter()
					.map(|m| Completion { text: m.text, kind: m.kind, signature: m.signature })
					.collect(),
				start,
				end,
			},
		},
		Message::Inspection { id, found, data } => {
			Event::Inspection { request: id, found, data: bundle(data) }
		},
		Message::Variables { id, variables } => Event::Variables {
			request:   id,
			variables: variables
				.into_iter()
				.map(|v| Variable {
					name:    v.name,
					kind:    v.kind,
					size:    v.size,
					summary: v.summary,
				})
				.collect(),
		},
	})
}

fn line(value: &Value) -> Vec<u8> {
	let mut bytes = serde_json::to_vec(value).unwrap_or_default();
	bytes.push(b'\n');
	bytes
}

/// One request as a JSON line.
pub fn encode(request: &Request) -> Vec<u8> {
	line(&match request {
		Request::Execute { id, code, options } => json!({
			"type": "execute",
			"id": id,
			"code": code,
			"silent": options.silent,
			"store_history": options.store_history,
			"allow_stdin": options.allow_stdin,
			"stop_on_error": options.stop_on_error,
		}),
		Request::Complete { id, code, cursor } => {
			json!({ "type": "complete", "id": id, "code": code, "cursor": cursor })
		},
		Request::Inspect { id, code, cursor, detail } => json!({
			"type": "inspect",
			"id": id,
			"code": code,
			"cursor": cursor,
			"detail": detail,
		}),
		Request::Variables { id } => json!({ "type": "variables", "id": id }),
		Request::InputReply { value } => json!({ "type": "input_reply", "value": value }),
	})
}

/// Interrupt the running cell (Windows; Unix signals the process group).
#[cfg_attr(unix, allow(dead_code, reason = "Unix interrupts with SIGINT"))]
pub fn interrupt() -> Vec<u8> {
	line(&json!({ "type": "interrupt" }))
}

/// Exit after the current request.
pub fn shutdown() -> Vec<u8> {
	line(&json!({ "type": "shutdown" }))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn unknown_and_broken_lines_are_skipped() {
		assert_eq!(parse(br#"{"type":"future_thing","id":1}"#), None);
		assert_eq!(parse(b"not json"), None);
		assert_eq!(
			parse(br#"{"type":"done","id":4,"status":"aborted","count":null}"#),
			Some(Event::Done { request: 4, status: Done::Aborted, count: None })
		);
	}
}
