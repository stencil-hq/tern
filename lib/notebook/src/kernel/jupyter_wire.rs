//! Jupyter Messaging Protocol v5.3 wire encoding, binary frame decoding, and
//! JSON payload translation.

use std::collections::HashMap;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

use super::{Completion, Completions, Execute, Info, JupyterTarget, KernelOrigin, Variable};
use crate::nbformat::{MimeBundle, Output};

/// Jupyter messaging protocol version spoken by this client.
pub(super) const PROTOCOL_VERSION: &str = "5.3";
/// `user_expressions` key used for side-effect-free variable inspection.
pub(super) const VARS_EXPR_KEY: &str = "__stencil_vars";

/// Single-expression Python variable collector evaluated via
/// `user_expressions` without mutating `globals()` or emitting stdout.
pub(super) const VARS_PY_EXPR: &str = r#"(lambda _ns: (lambda _d: (exec("import inspect, json, reprlib, types\n_skip = (types.ModuleType, types.FunctionType, types.BuiltinFunctionType, types.MethodType, type)\n_ignore = {'In', 'Out', 'get_ipython', 'exit', 'quit', 'open'}\n_repr = reprlib.Repr()\n_repr.maxstring = _repr.maxother = 200\n_repr.maxlist = _repr.maxtuple = _repr.maxdict = _repr.maxset = 20\ndef _size(_v):\n    try:\n        if inspect.getattr_static(type(_v), 'shape', None) is not None:\n            _s = _v.shape\n            if isinstance(_s, tuple):\n                return ' × '.join(str(_n) for _n in _s) if _s else '()'\n    except Exception:\n        pass\n    if hasattr(type(_v), '__len__') and not isinstance(_v, type):\n        try:\n            return str(len(_v))\n        except Exception:\n            return None\n    return None\ndef _summary(_v):\n    try:\n        if isinstance(_v, (str, bytes, list, tuple, dict, set, frozenset, int, float, complex)):\n            _t = _repr.repr(_v)\n        else:\n            _t = repr(_v)\n    except Exception as _e:\n        return '<repr failed: %s>' % _e\n    _t = ' '.join(_t.split())\n    return _t[:199] + '…' if len(_t) > 200 else _t\n_out = []\nfor _k, _v in list(_ns.items()):\n    if _k.startswith('_') or _k in _ignore:\n        continue\n    if isinstance(_v, _skip) or inspect.isclass(_v):\n        continue\n    _out.append({'name': _k, 'kind': type(_v).__name__, 'size': _size(_v), 'summary': _summary(_v)})\n_out.sort(key=lambda _x: (_x['name'].lower(), _x['name']))\n_res.append(type('_StencilVars', (), {'_repr_json_': lambda self, _o=_out: _o, '__repr__': lambda self, _s=json.dumps(_out): _s})())\n", _d), _d['_res'][0])[1])({'_ns': _ns, '_res': []}))(globals())"#;

/// Parsed incoming Jupyter v5.3 WebSocket message envelope.
pub(super) struct IncomingEnvelope {
	pub channel:       Option<String>,
	pub header:        Option<Value>,
	pub msg_type:      String,
	pub parent_msg_id: Option<String>,
	pub content:       Map<String, Value>,
}

/// Current UTC timestamp formatted as RFC 3339 for v5.3 message headers.
pub(super) fn now_rfc3339() -> String {
	Timestamp::now().to_string()
}

/// Encodes one outgoing Jupyter Messaging Protocol v5.3 JSON envelope.
pub(super) fn build_message(
	msg_id: &str,
	session_id: &str,
	msg_type: &str,
	channel: &str,
	parent_header: Value,
	content: Value,
) -> String {
	json!({
		"header": {
			"msg_id": msg_id,
			"username": "",
			"session": session_id,
			"date": now_rfc3339(),
			"msg_type": msg_type,
			"version": PROTOCOL_VERSION,
		},
		"parent_header": parent_header,
		"metadata": {},
		"content": content,
		"channel": channel,
	})
	.to_string()
}

/// Builds a `kernel_info_request` on the `shell` channel.
pub(super) fn kernel_info_request(msg_id: &str, session_id: &str) -> String {
	build_message(msg_id, session_id, "kernel_info_request", "shell", json!({}), json!({}))
}

/// Builds an `execute_request` on the `shell` channel.
pub(super) fn execute_request(
	msg_id: &str,
	session_id: &str,
	code: &str,
	options: Execute,
) -> String {
	build_message(
		msg_id,
		session_id,
		"execute_request",
		"shell",
		json!({}),
		json!({
			"code": code,
			"silent": options.silent,
			"store_history": options.store_history,
			"user_expressions": {},
			"allow_stdin": options.allow_stdin,
			"stop_on_error": options.stop_on_error,
		}),
	)
}

/// Builds a `complete_request` on the `shell` channel.
pub(super) fn complete_request(
	msg_id: &str,
	session_id: &str,
	code: &str,
	cursor: usize,
) -> String {
	build_message(
		msg_id,
		session_id,
		"complete_request",
		"shell",
		json!({}),
		json!({ "code": code, "cursor_pos": cursor }),
	)
}

/// Builds an `inspect_request` on the `shell` channel.
pub(super) fn inspect_request(
	msg_id: &str,
	session_id: &str,
	code: &str,
	cursor: usize,
	detail: u8,
) -> String {
	build_message(
		msg_id,
		session_id,
		"inspect_request",
		"shell",
		json!({}),
		json!({ "code": code, "cursor_pos": cursor, "detail_level": detail }),
	)
}

/// Builds a silent `execute_request` evaluating `VARS_PY_EXPR` via
/// `user_expressions`.
pub(super) fn variables_request(msg_id: &str, session_id: &str) -> String {
	build_message(
		msg_id,
		session_id,
		"execute_request",
		"shell",
		json!({}),
		json!({
			"code": "",
			"silent": true,
			"store_history": false,
			"user_expressions": { VARS_EXPR_KEY: VARS_PY_EXPR },
			"allow_stdin": false,
			"stop_on_error": false,
		}),
	)
}

/// Builds an `input_reply` on the `stdin` channel referencing `parent_header`.
pub(super) fn input_reply(
	msg_id: &str,
	session_id: &str,
	parent_header: Value,
	value: &str,
) -> String {
	build_message(
		msg_id,
		session_id,
		"input_reply",
		"stdin",
		parent_header,
		json!({ "value": value }),
	)
}

/// Extracts the UTF-8 JSON header buffer from a Jupyter Server v1 binary
/// WebSocket frame (`nbufs || offset_0 || ... || buf_0 || ...`).
pub(super) fn decode_binary_ws_frame(bytes: &[u8]) -> Option<String> {
	if bytes.len() < 8 {
		return None;
	}
	let nbufs = u32::from_be_bytes(bytes[0..4].try_into().ok()?) as usize;
	if !(1..=1024).contains(&nbufs) {
		return None;
	}
	let header_bytes = 4usize.checked_mul(1usize.checked_add(nbufs)?)?;
	if bytes.len() < header_bytes {
		return None;
	}
	let mut offsets = Vec::with_capacity(nbufs);
	for i in 0..nbufs {
		let start = 4 + i * 4;
		let off = u32::from_be_bytes(bytes[start..start + 4].try_into().ok()?) as usize;
		if off > bytes.len() || offsets.last().is_some_and(|&prev| off < prev) {
			return None;
		}
		offsets.push(off);
	}
	if offsets[0] < header_bytes {
		return None;
	}
	let end = if nbufs > 1 { offsets[1] } else { bytes.len() };
	std::str::from_utf8(&bytes[offsets[0]..end])
		.ok()
		.map(str::to_owned)
}

/// Parses a JSON WebSocket message into an [`IncomingEnvelope`]; returns
/// `Ok(None)` when the JSON value is not a well-formed envelope with
/// `header.msg_type`.
pub(super) fn parse_incoming_text(
	text: &str,
) -> Result<Option<IncomingEnvelope>, serde_json::Error> {
	let mut value: Value = serde_json::from_str(text)?;
	let Some(obj) = value.as_object_mut() else {
		return Ok(None);
	};
	let channel = obj.remove("channel").and_then(|v| match v {
		Value::String(s) => Some(s),
		_ => None,
	});
	let header = obj.remove("header");
	let parent_header = obj.remove("parent_header");
	let content = match obj.remove("content") {
		Some(Value::Object(map)) => map,
		_ => Map::new(),
	};
	let Some(msg_type) = header
		.as_ref()
		.and_then(|h| h.get("msg_type"))
		.and_then(Value::as_str)
		.map(str::to_owned)
	else {
		return Ok(None);
	};
	let parent_msg_id = parent_header
		.as_ref()
		.and_then(|h| h.get("msg_id"))
		.and_then(Value::as_str)
		.map(str::to_owned);
	Ok(Some(IncomingEnvelope { channel, header, msg_type, parent_msg_id, content }))
}

/// Returns `true` when `channel` is absent or matches `expected`.
pub(super) fn channel_matches(channel: Option<&str>, expected: &str) -> bool {
	channel.is_none_or(|actual| actual == expected)
}

/// Translates a `kernel_info_reply` content map and target into [`Info`] with
/// [`KernelOrigin::Server`].
pub(super) fn build_info(content: &mut Map<String, Value>, target: &JupyterTarget) -> Info {
	let language_info = json_map(content, "language_info");
	let version = language_info
		.get("version")
		.and_then(Value::as_str)
		.or_else(|| {
			content
				.get("implementation_version")
				.and_then(Value::as_str)
		})
		.unwrap_or_default()
		.to_owned();
	let implementation = content
		.get("implementation")
		.and_then(Value::as_str)
		.or_else(|| language_info.get("name").and_then(Value::as_str))
		.unwrap_or("Jupyter")
		.to_owned();
	Info {
		version,
		implementation,
		origin: KernelOrigin::Server { url: target.url().to_owned() },
		env_name: Some(target.display_label()),
		language_info,
	}
}

/// Translates a `complete_reply` content map into [`Completions`].
pub(super) fn parse_completions(content: &Map<String, Value>) -> Completions {
	let start = content
		.get("cursor_start")
		.and_then(Value::as_u64)
		.and_then(|n| usize::try_from(n).ok())
		.unwrap_or(0);
	let end = content
		.get("cursor_end")
		.and_then(Value::as_u64)
		.and_then(|n| usize::try_from(n).ok())
		.unwrap_or(start);
	let mut meta_by_text: HashMap<&str, (&str, Option<&str>)> = HashMap::new();
	if let Some(entries) = content
		.get("metadata")
		.and_then(|m| m.get("_jupyter_types_experimental"))
		.and_then(Value::as_array)
	{
		for entry in entries {
			if let Some(text) = entry.get("text").and_then(Value::as_str) {
				let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
				let signature = entry
					.get("signature")
					.and_then(Value::as_str)
					.filter(|s| !s.is_empty());
				meta_by_text.insert(text, (kind, signature));
			}
		}
	}
	let matches = content
		.get("matches")
		.and_then(Value::as_array)
		.map_or_default(|items| {
			items
				.iter()
				.filter_map(Value::as_str)
				.map(|text| {
					let (kind, signature) = meta_by_text.get(text).copied().unwrap_or(("", None));
					Completion {
						text:      text.to_owned(),
						kind:      kind.to_owned(),
						signature: signature.map(str::to_owned),
					}
				})
				.collect()
		});
	Completions { matches, start, end }
}

/// Extracts [`Variable`] entries from an `execute_reply`'s `user_expressions`
/// map.
pub(super) fn parse_user_expr_vars(content: &Map<String, Value>) -> Vec<Variable> {
	let Some(entry) = content
		.get("user_expressions")
		.and_then(|exprs| exprs.get(VARS_EXPR_KEY))
	else {
		return Vec::new();
	};
	if entry.get("status").and_then(Value::as_str) == Some("error") {
		return Vec::new();
	}
	let Some(data) = entry.get("data").and_then(Value::as_object) else {
		return Vec::new();
	};
	if let Some(json_val) = data.get("application/json")
		&& let Some(vars) = parse_vars_value(json_val)
	{
		return vars;
	}
	if let Some(raw_text) = data.get("text/plain").and_then(Value::as_str) {
		if let Some(vars) = parse_vars_json(raw_text) {
			return vars;
		}
		if let Some(unquoted) = parse_python_str_repr(raw_text)
			&& let Some(vars) = parse_vars_json(&unquoted)
		{
			return vars;
		}
	}
	Vec::new()
}

fn parse_vars_json(raw: &str) -> Option<Vec<Variable>> {
	let value: Value = serde_json::from_str(raw).ok()?;
	parse_vars_value(&value)
}

fn parse_vars_value(value: &Value) -> Option<Vec<Variable>> {
	let items = value.as_array()?;
	let mut vars = Vec::with_capacity(items.len());
	for item in items {
		let name = item.get("name")?.as_str()?.to_owned();
		let kind = item
			.get("kind")
			.and_then(Value::as_str)
			.unwrap_or_default()
			.to_owned();
		let size = item.get("size").and_then(Value::as_str).map(str::to_owned);
		let summary = item
			.get("summary")
			.and_then(Value::as_str)
			.unwrap_or_default()
			.to_owned();
		vars.push(Variable { name, kind, size, summary });
	}
	Some(vars)
}

/// Unquotes a single- or double-quoted Python string literal `repr` containing
/// standard escape sequences (`\\`, `\'`, `\"`, `\n`, `\r`, `\t`, `\x`, `\u`,
/// `\U`).
pub(super) fn parse_python_str_repr(raw: &str) -> Option<String> {
	let trimmed = raw.trim();
	let quote = trimmed.chars().next()?;
	if !matches!(quote, '\'' | '"') || !trimmed.ends_with(quote) || trimmed.len() < 2 {
		return None;
	}
	let inner = &trimmed[1..trimmed.len() - 1];
	let mut out = String::with_capacity(inner.len());
	let mut chars = inner.chars();
	while let Some(ch) = chars.next() {
		if ch != '\\' {
			out.push(ch);
			continue;
		}
		match chars.next()? {
			'\\' => out.push('\\'),
			'\'' => out.push('\''),
			'"' => out.push('"'),
			'n' => out.push('\n'),
			'r' => out.push('\r'),
			't' => out.push('\t'),
			'x' => out.push(take_hex_char(&mut chars, 2)?),
			'u' => out.push(take_hex_char(&mut chars, 4)?),
			'U' => out.push(take_hex_char(&mut chars, 8)?),
			other => out.push(other),
		}
	}
	Some(out)
}

fn take_hex_char(chars: &mut std::str::Chars<'_>, digits: usize) -> Option<char> {
	let mut hex = String::with_capacity(digits);
	for _ in 0..digits {
		hex.push(chars.next()?);
	}
	let code = u32::from_str_radix(&hex, 16).ok()?;
	char::from_u32(code)
}

/// Extracts an [`Output::Error`] from an `error` or `execute_reply` content
/// map.
pub(super) fn parse_error_output(content: &mut Map<String, Value>) -> Output {
	let ename = json_string(content, "ename").unwrap_or_else(|| "Error".to_owned());
	let evalue = json_string(content, "evalue").unwrap_or_default();
	let traceback = match content.remove("traceback") {
		Some(Value::Array(items)) => items
			.into_iter()
			.filter_map(|v| match v {
				Value::String(s) => Some(s),
				_ => None,
			})
			.collect(),
		_ => Vec::new(),
	};
	Output::Error { ename, evalue, traceback }
}

/// Extracts `(text, replace)` `set_next_input` payloads from an `execute_reply`
/// content map.
pub(super) fn parse_execute_payloads(content: &Map<String, Value>) -> Vec<(String, bool)> {
	let Some(payloads) = content.get("payload").and_then(Value::as_array) else {
		return Vec::new();
	};
	let mut out = Vec::new();
	for item in payloads {
		if item.get("source").and_then(Value::as_str) == Some("set_next_input") {
			let text = item
				.get("text")
				.and_then(Value::as_str)
				.unwrap_or_default()
				.to_owned();
			let replace = item
				.get("replace")
				.and_then(Value::as_bool)
				.unwrap_or(false);
			out.push((text, replace));
		}
	}
	out
}

/// Removes and returns a string field from a JSON map.
pub(super) fn json_string(map: &mut Map<String, Value>, key: &str) -> Option<String> {
	match map.remove(key) {
		Some(Value::String(s)) => Some(s),
		_ => None,
	}
}

/// Removes and returns an object field from a JSON map (empty map if absent).
pub(super) fn json_map(map: &mut Map<String, Value>, key: &str) -> Map<String, Value> {
	match map.remove(key) {
		Some(Value::Object(inner)) => inner,
		_ => Map::new(),
	}
}

/// Removes and returns a [`MimeBundle`] field from a JSON map.
pub(super) fn json_bundle(map: &mut Map<String, Value>, key: &str) -> MimeBundle {
	MimeBundle(json_map(map, key).into_iter().collect())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn outgoing_messages_encode_v53_envelopes() {
		let info_raw = kernel_info_request("m1", "sess-1");
		let info_val: Value = serde_json::from_str(&info_raw).unwrap();
		assert_eq!(info_val["header"]["version"], PROTOCOL_VERSION);
		assert_eq!(info_val["header"]["msg_id"], "m1");
		assert_eq!(info_val["header"]["session"], "sess-1");
		assert_eq!(info_val["header"]["msg_type"], "kernel_info_request");
		assert!(!info_val["header"]["date"].as_str().unwrap().is_empty());
		assert_eq!(info_val["channel"], "shell");
		assert_eq!(info_val["parent_header"], json!({}));

		let exec_raw = execute_request("m2", "sess-1", "1 + 1", Execute::default());
		let exec_val: Value = serde_json::from_str(&exec_raw).unwrap();
		assert_eq!(exec_val["header"]["msg_type"], "execute_request");
		assert_eq!(exec_val["channel"], "shell");
		assert_eq!(exec_val["content"]["code"], "1 + 1");
		assert_eq!(exec_val["content"]["store_history"], true);

		let comp_raw = complete_request("m3", "sess-1", "pri", 3);
		let comp_val: Value = serde_json::from_str(&comp_raw).unwrap();
		assert_eq!(comp_val["header"]["msg_type"], "complete_request");
		assert_eq!(comp_val["content"], json!({ "code": "pri", "cursor_pos": 3 }));

		let insp_raw = inspect_request("m4", "sess-1", "len", 3, 1);
		let insp_val: Value = serde_json::from_str(&insp_raw).unwrap();
		assert_eq!(insp_val["header"]["msg_type"], "inspect_request");
		assert_eq!(insp_val["content"], json!({ "code": "len", "cursor_pos": 3, "detail_level": 1 }));

		let vars_raw = variables_request("m5", "sess-1");
		let vars_val: Value = serde_json::from_str(&vars_raw).unwrap();
		assert_eq!(vars_val["header"]["msg_type"], "execute_request");
		assert_eq!(vars_val["content"]["silent"], true);
		assert_eq!(vars_val["content"]["store_history"], false);
		assert_eq!(vars_val["content"]["user_expressions"][VARS_EXPR_KEY], VARS_PY_EXPR);

		let reply_raw = input_reply("m6", "sess-1", json!({ "msg_id": "req-1" }), "secret");
		let reply_val: Value = serde_json::from_str(&reply_raw).unwrap();
		assert_eq!(reply_val["header"]["msg_type"], "input_reply");
		assert_eq!(reply_val["channel"], "stdin");
		assert_eq!(reply_val["parent_header"]["msg_id"], "req-1");
		assert_eq!(reply_val["content"], json!({ "value": "secret" }));
	}

	#[test]
	fn binary_ws_frame_decoding_handles_valid_and_malformed_frames() {
		let body = br#"{"header":{"msg_type":"stream"}}"#;
		let trailing = b"\x01\x02";
		let nbufs = 2u32;
		let off0 = 4 * (1 + nbufs);
		let off1 = off0 + body.len() as u32;
		let mut frame = Vec::new();
		frame.extend_from_slice(&nbufs.to_be_bytes());
		frame.extend_from_slice(&off0.to_be_bytes());
		frame.extend_from_slice(&off1.to_be_bytes());
		frame.extend_from_slice(body);
		frame.extend_from_slice(trailing);
		assert_eq!(
			decode_binary_ws_frame(&frame).as_deref(),
			Some(std::str::from_utf8(body).unwrap())
		);

		// Single-buffer frame.
		let mut single = Vec::new();
		single.extend_from_slice(&1u32.to_be_bytes());
		single.extend_from_slice(&8u32.to_be_bytes());
		single.extend_from_slice(body);
		assert_eq!(
			decode_binary_ws_frame(&single).as_deref(),
			Some(std::str::from_utf8(body).unwrap())
		);

		// Truncated / zero nbufs / out-of-order offsets / overlapping header.
		assert_eq!(decode_binary_ws_frame(&[]), None);
		assert_eq!(decode_binary_ws_frame(&[0, 0, 0, 0, 0, 0, 0, 8]), None);
		assert_eq!(decode_binary_ws_frame(&[0, 0, 0, 1, 0, 0, 0, 4]), None);
		let mut unsorted = Vec::new();
		unsorted.extend_from_slice(&2u32.to_be_bytes());
		unsorted.extend_from_slice(&16u32.to_be_bytes());
		unsorted.extend_from_slice(&12u32.to_be_bytes());
		unsorted.extend_from_slice(b"abcd");
		assert_eq!(decode_binary_ws_frame(&unsorted), None);
	}

	#[test]
	fn build_info_uses_server_origin_without_pid() {
		let (parsed, _) =
			JupyterTarget::parse("https://gpu.example.com:8888/user/alice/lab").unwrap();
		let target = parsed
			.with_kernel(Some("python3".to_owned()), None)
			.unwrap();
		let Value::Object(mut content) = json!({
			"implementation": "ipython",
			"implementation_version": "8.26.0",
			"language_info": {
				"name": "python",
				"version": "3.12.5"
			}
		}) else {
			unreachable!();
		};
		let info = build_info(&mut content, &target);
		assert_eq!(info.version, "3.12.5");
		assert_eq!(info.implementation, "ipython");
		assert_eq!(info.env_name.as_deref(), Some("gpu.example.com:8888 · python3"));
		assert_eq!(info.pid(), None);
		assert_eq!(info.executable(), None);
		assert_eq!(info.server_url(), Some("https://gpu.example.com:8888/user/alice"));
		assert_eq!(info.location(), "https://gpu.example.com:8888/user/alice");
		assert_eq!(info.origin, KernelOrigin::Server {
			url: "https://gpu.example.com:8888/user/alice".to_owned(),
		});
	}

	#[test]
	fn parse_completions_extracts_matches_and_experimental_metadata() {
		let Value::Object(content) = json!({
			"cursor_start": 3,
			"cursor_end": 6,
			"matches": ["print", "pow"],
			"metadata": {
				"_jupyter_types_experimental": [
					{ "text": "print", "type": "function", "signature": "print(*args)" },
					{ "text": "pow", "type": "function", "signature": "" }
				]
			}
		}) else {
			unreachable!();
		};
		let completions = parse_completions(&content);
		assert_eq!(completions, Completions {
			start:   3,
			end:     6,
			matches: vec![
				Completion {
					text:      "print".to_owned(),
					kind:      "function".to_owned(),
					signature: Some("print(*args)".to_owned()),
				},
				Completion {
					text:      "pow".to_owned(),
					kind:      "function".to_owned(),
					signature: None,
				},
			],
		});
	}

	#[test]
	fn parse_user_expr_vars_supports_json_repr_and_errors() {
		let vars_json = json!([
			{ "name": "alpha", "kind": "int", "size": null, "summary": "42" },
			{ "name": "df", "kind": "DataFrame", "size": "4 × 2", "summary": "<df>" }
		]);

		let Value::Object(json_content) = json!({
			"user_expressions": {
				VARS_EXPR_KEY: {
					"status": "ok",
					"data": { "application/json": vars_json }
				}
			}
		}) else {
			unreachable!();
		};
		let parsed_json = parse_user_expr_vars(&json_content);
		assert_eq!(parsed_json, vec![
			Variable {
				name:    "alpha".to_owned(),
				kind:    "int".to_owned(),
				size:    None,
				summary: "42".to_owned(),
			},
			Variable {
				name:    "df".to_owned(),
				kind:    "DataFrame".to_owned(),
				size:    Some("4 × 2".to_owned()),
				summary: "<df>".to_owned(),
			},
		]);

		let Value::Object(repr_content) = json!({
			"user_expressions": {
				VARS_EXPR_KEY: {
					"status": "ok",
					"data": {
						"text/plain": "'[{\"name\": \"line\\\\n\", \"kind\": \"str\", \"size\": \"1\", \"summary\": \"\\\\\"hi\\\\\"\"}]'"
					}
				}
			}
		}) else {
			unreachable!();
		};
		let parsed_repr = parse_user_expr_vars(&repr_content);
		assert_eq!(parsed_repr, vec![Variable {
			name:    "line\n".to_owned(),
			kind:    "str".to_owned(),
			size:    Some("1".to_owned()),
			summary: "\"hi\"".to_owned(),
		}]);

		let Value::Object(err_content) = json!({
			"user_expressions": {
				VARS_EXPR_KEY: {
					"status": "error",
					"ename": "NameError",
					"evalue": "boom"
				}
			}
		}) else {
			unreachable!();
		};
		assert!(parse_user_expr_vars(&err_content).is_empty());
	}

	#[test]
	fn parse_incoming_text_and_payloads() {
		let raw = json!({
			"channel": "shell",
			"header": { "msg_type": "execute_reply", "msg_id": "srv-1" },
			"parent_header": { "msg_id": "cli-1" },
			"content": {
				"status": "error",
				"ename": "ValueError",
				"evalue": "bad",
				"traceback": ["line 1"],
				"payload": [{ "source": "set_next_input", "text": "x = 1", "replace": true }]
			}
		})
		.to_string();
		let mut env = parse_incoming_text(&raw).unwrap().unwrap();
		assert_eq!(env.channel.as_deref(), Some("shell"));
		assert_eq!(env.msg_type, "execute_reply");
		assert_eq!(env.parent_msg_id.as_deref(), Some("cli-1"));
		assert_eq!(parse_execute_payloads(&env.content), vec![("x = 1".to_owned(), true)]);
		assert_eq!(parse_error_output(&mut env.content), Output::Error {
			ename:     "ValueError".to_owned(),
			evalue:    "bad".to_owned(),
			traceback: vec!["line 1".to_owned()],
		});
		assert!(channel_matches(env.channel.as_deref(), "shell"));
		assert!(!channel_matches(env.channel.as_deref(), "iopub"));
		assert!(channel_matches(None, "iopub"));
	}
}
