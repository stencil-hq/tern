//! Integration tests for [`stencil_notebook::kernel::JupyterKernel`],
//! [`JupyterTarget`], and [`restart_remote`] against an in-process mock Jupyter
//! Server.

#![cfg(desktop)]

use std::{
	collections::VecDeque,
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use stencil_notebook::{
	MimeBundle, Output, Stream,
	kernel::{
		Completion, Completions, Done, Engine, Error, Event, Execute, JupyterKernel, JupyterSpec,
		JupyterTarget, KernelOrigin, Status, Variable, restart_remote,
	},
};
use stencil_thread::{Qos, Wake};
use tokio::{
	io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
	net::{TcpListener, TcpStream},
};
use tokio_websockets::{Message, ServerBuilder, WebSocketStream};

const TIMEOUT: Duration = Duration::from_secs(10);
const SECRET_TOKEN: &str = "super-secret-token+xyz/987=654";

#[derive(Clone, Copy)]
enum ReplyOrder {
	/// `iopub(outputs) -> execute_reply -> iopub(idle)`.
	OutputsThenReplyThenIdle,
	/// `execute_reply -> iopub(outputs) -> iopub(idle)`.
	ReplyThenOutputsThenIdle,
	/// `iopub(outputs) -> iopub(idle) -> execute_reply`.
	OutputsThenIdleThenReply,
}

#[derive(Default)]
struct ServerState {
	expected_token:              Option<String>,
	created_kernels:             Mutex<Vec<(String, Value)>>,
	get_kernels:                 Mutex<Vec<String>>,
	restarted:                   Mutex<Vec<String>>,
	interrupted:                 AtomicUsize,
	deleted:                     Mutex<Vec<String>>,
	delete_signal:               Mutex<Option<flume::Sender<String>>>,
	input_replies:               Mutex<Vec<(Value, Value)>>,
	ws_auth_headers:             Mutex<Vec<Option<String>>>,
	ws_paths:                    Mutex<Vec<String>>,
	ws_connections:              AtomicUsize,
	executed_codes:              Mutex<Vec<String>>,
	exec_requests:               Mutex<Vec<Value>>,
	drop_ws_on_exec:             AtomicBool,
	drop_ws_once_on_exec:        AtomicBool,
	close_ws_on_connect:         AtomicBool,
	reject_ws_upgrade:           AtomicBool,
	get_status_override:         AtomicU16,
	get_execution_state:         Mutex<Option<String>>,
	http_error_status:           AtomicU16,
	http_error_body:             Mutex<Option<String>>,
	kernel_info_error:           AtomicBool,
	hang_kernel_info:            AtomicBool,
	delay_next_info_ms:          AtomicU64,
	busy_before_info:            AtomicBool,
	skip_info_idle:              AtomicBool,
	send_bogus_info_first:       AtomicBool,
	unrelated_idle_before_info:  AtomicBool,
	unrelated_idle_sent:         Mutex<Option<flume::Sender<()>>>,
	release_info_reply:          Mutex<Option<flume::Receiver<()>>>,
	ignore_pings:                AtomicBool,
	ignore_complete_and_inspect: AtomicBool,
	language_name:               Mutex<Option<String>>,
	vars_use_text_repr:          AtomicBool,
	send_binary_frame:           AtomicBool,
	reply_orders:                Mutex<VecDeque<ReplyOrder>>,
}

struct MockServer {
	url:   String,
	state: Arc<ServerState>,
	stop:  flume::Sender<()>,
}

impl MockServer {
	fn start(expected_token: Option<&str>) -> Self {
		let state = Arc::new(ServerState {
			expected_token: expected_token.map(str::to_owned),
			..ServerState::default()
		});
		let (addr_tx, addr_rx) = flume::bounded(1);
		let (stop, stopped) = flume::bounded(1);
		let server_state = Arc::clone(&state);

		stencil_os::io(Qos::User).spawn(async move {
			let listener = TcpListener::bind("127.0.0.1:0")
				.await
				.expect("bind mock Jupyter server");
			let addr = listener.local_addr().expect("mock server addr");
			let _ = addr_tx.send(addr);
			loop {
				tokio::select! {
					_ = stopped.recv_async() => break,
					accepted = listener.accept() => {
						let Ok((stream, _)) = accepted else { break };
						let state = Arc::clone(&server_state);
						stencil_os::io(Qos::User).spawn(async move {
							serve_connection(stream, state).await;
						});
					},
				}
			}
		});

		let addr = addr_rx
			.recv_timeout(TIMEOUT)
			.expect("mock server failed to start");
		Self { url: format!("http://{addr}"), state, stop }
	}
}

impl Drop for MockServer {
	fn drop(&mut self) {
		let _ = self.stop.try_send(());
	}
}

fn check_auth(headers: &[(String, String)], state: &ServerState) -> bool {
	let Some(expected) = state.expected_token.as_deref() else {
		return true;
	};
	let want = format!("token {expected}");
	headers
		.iter()
		.any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == &want)
}

async fn peek_headers(stream: &TcpStream) -> Option<String> {
	let mut buf = vec![0u8; 8192];
	for _ in 0..100 {
		let n = stream.peek(&mut buf).await.ok()?;
		if n == 0 {
			return None;
		}
		if let Some(pos) = find_double_crlf(&buf[..n]) {
			return Some(String::from_utf8_lossy(&buf[..pos + 4]).into_owned());
		}
		tokio::time::sleep(Duration::from_millis(5)).await;
	}
	None
}

fn find_double_crlf(bytes: &[u8]) -> Option<usize> {
	bytes.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn read_http_request(
	stream: &mut TcpStream,
) -> Option<(String, String, Vec<(String, String)>, String)> {
	let mut buf = Vec::new();
	let mut chunk = [0u8; 4096];
	let header_end = loop {
		let n = stream.read(&mut chunk).await.ok()?;
		if n == 0 {
			return None;
		}
		buf.extend_from_slice(&chunk[..n]);
		if let Some(pos) = find_double_crlf(&buf) {
			break pos;
		}
	};
	let header_text = String::from_utf8_lossy(&buf[..header_end]).into_owned();
	let mut lines = header_text.split("\r\n");
	let request_line = lines.next()?;
	let mut parts = request_line.split_whitespace();
	let method = parts.next()?.to_owned();
	let path = parts.next()?.to_owned();
	let mut headers = Vec::new();
	let mut content_length = 0usize;
	for line in lines {
		if let Some((name, value)) = line.split_once(':') {
			let name = name.trim().to_owned();
			let value = value.trim().to_owned();
			if name.eq_ignore_ascii_case("content-length") {
				content_length = value.parse().unwrap_or(0);
			}
			headers.push((name, value));
		}
	}
	let mut body = buf[header_end + 4..].to_vec();
	while body.len() < content_length {
		let n = stream.read(&mut chunk).await.ok()?;
		if n == 0 {
			break;
		}
		body.extend_from_slice(&chunk[..n]);
	}
	body.truncate(content_length);
	Some((method, path, headers, String::from_utf8_lossy(&body).into_owned()))
}

async fn write_http(stream: &mut TcpStream, status: &str, body: &str) {
	let response = format!(
		"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: \
		 close\r\n\r\n{body}",
		body.len()
	);
	let _ = stream.write_all(response.as_bytes()).await;
	let _ = stream.flush().await;
}

async fn serve_connection(mut stream: TcpStream, state: Arc<ServerState>) {
	let Some(head) = peek_headers(&stream).await else {
		return;
	};
	let is_ws = head.lines().any(|line| {
		line.to_ascii_lowercase().starts_with("upgrade:")
			&& line.to_ascii_lowercase().contains("websocket")
	});
	if is_ws {
		if state.reject_ws_upgrade.load(Ordering::Acquire) {
			write_http(&mut stream, "503 Service Unavailable", r#"{"message":"upgrade refused"}"#)
				.await;
			return;
		}
		let Ok((req, ws)) = ServerBuilder::new().accept(stream).await else {
			return;
		};
		let auth = req
			.headers()
			.get("authorization")
			.and_then(|v| v.to_str().ok())
			.map(str::to_owned);
		state.ws_auth_headers.lock().push(auth);
		state.ws_paths.lock().push(req.uri().path().to_owned());
		state.ws_connections.fetch_add(1, Ordering::AcqRel);
		serve_ws(ws, state).await;
		return;
	}

	let Some((method, raw_path, headers, body)) = read_http_request(&mut stream).await else {
		return;
	};
	let path = raw_path.split('?').next().unwrap_or(&raw_path);
	if !check_auth(&headers, &state) {
		let leaked = state.expected_token.as_deref().unwrap_or("missing-token");
		let msg = format!(r#"{{"message":"Forbidden for token {leaked}"}}"#);
		write_http(&mut stream, "401 Unauthorized", &msg).await;
		return;
	}

	let override_err = state.http_error_status.load(Ordering::Acquire);
	if override_err != 0 {
		let err_body = state
			.http_error_body
			.lock()
			.clone()
			.unwrap_or_else(|| r#"{"message":"injected error"}"#.to_owned());
		let line = format!("{override_err} Error");
		write_http(&mut stream, &line, &err_body).await;
		return;
	}

	if method == "POST" && path == "/api/kernels" {
		let parsed: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
		let id = "kern-001".to_owned();
		state.created_kernels.lock().push((id.clone(), parsed));
		write_http(&mut stream, "201 Created", &format!(r#"{{"id":"{id}","name":"python3"}}"#)).await;
	} else if let Some(rest) = path.strip_prefix("/api/kernels/") {
		if let Some(id) = rest.strip_suffix("/interrupt") {
			if method == "POST" && !id.is_empty() {
				state.interrupted.fetch_add(1, Ordering::AcqRel);
				write_http(&mut stream, "204 No Content", "").await;
				return;
			}
		} else if let Some(id) = rest.strip_suffix("/restart") {
			if method == "POST" && !id.is_empty() {
				state.restarted.lock().push(id.to_owned());
				write_http(&mut stream, "200 OK", &format!(r#"{{"id":"{id}","name":"python3"}}"#))
					.await;
				return;
			}
		} else if method == "GET" {
			state.get_kernels.lock().push(rest.to_owned());
			let status = state.get_status_override.load(Ordering::Acquire);
			if status == 404 {
				write_http(&mut stream, "404 Not Found", r#"{"message":"not found"}"#).await;
			} else if status == 503 {
				write_http(&mut stream, "503 Service Unavailable", r#"{"message":"down"}"#).await;
			} else {
				let exec_state = state.get_execution_state.lock().clone();
				let body = match exec_state {
					Some(exec_state) => {
						format!(r#"{{"id":"{rest}","name":"python3","execution_state":"{exec_state}"}}"#)
					},
					None => format!(r#"{{"id":"{rest}","name":"python3"}}"#),
				};
				write_http(&mut stream, "200 OK", &body).await;
			}
			return;
		} else if method == "DELETE" {
			state.deleted.lock().push(rest.to_owned());
			if let Some(tx) = state.delete_signal.lock().as_ref() {
				let _ = tx.send(rest.to_owned());
			}
			write_http(&mut stream, "204 No Content", "").await;
			return;
		}
		write_http(&mut stream, "404 Not Found", r#"{"message":"not found"}"#).await;
	} else {
		write_http(&mut stream, "404 Not Found", r#"{"message":"not found"}"#).await;
	}
}

async fn ws_send<S>(
	ws: &mut WebSocketStream<S>,
	value: &Value,
) -> Result<(), tokio_websockets::Error>
where
	S: AsyncRead + AsyncWrite + Unpin,
{
	stencil_net::ws::send(ws, Message::text(value.to_string())).await
}

fn encode_binary_frame(msg_type: &str, parent_header: &Value, content: Value) -> Vec<u8> {
	let msg = reply_msg(msg_type, "iopub", parent_header, content);
	let json_bytes = serde_json::to_vec(&msg).unwrap();
	let trailing_buf = b"\x01\x02\x03\x04";
	let nbufs = 2u32;
	let offset_json = 4 * (1 + nbufs);
	let offset_buf0 = offset_json + json_bytes.len() as u32;
	let mut out = Vec::with_capacity(offset_buf0 as usize + trailing_buf.len());
	out.extend_from_slice(&nbufs.to_be_bytes());
	out.extend_from_slice(&offset_json.to_be_bytes());
	out.extend_from_slice(&offset_buf0.to_be_bytes());
	out.extend_from_slice(&json_bytes);
	out.extend_from_slice(trailing_buf);
	out
}

fn reply_msg(msg_type: &str, channel: &str, parent_header: &Value, content: Value) -> Value {
	json!({
		"header": {
			"msg_id": format!("srv-{msg_type}"),
			"username": "kernel",
			"session": "srv-session",
			"date": "2026-12-20T00:00:00Z",
			"msg_type": msg_type,
			"version": "5.3"
		},
		"parent_header": parent_header,
		"metadata": {},
		"content": content,
		"channel": channel
	})
}

fn status_msg(state: &str, parent_header: &Value) -> Value {
	reply_msg("status", "iopub", parent_header, json!({ "execution_state": state }))
}

async fn serve_ws(mut ws: WebSocketStream<TcpStream>, state: Arc<ServerState>) {
	if state.close_ws_on_connect.load(Ordering::Acquire) {
		drop(ws);
		return;
	}
	let mut exec_count = 0u32;
	while let Some(Ok(message)) = stencil_net::ws::next(&mut ws).await {
		if message.is_close() {
			break;
		}
		if message.is_ping() {
			if !state.ignore_pings.load(Ordering::Acquire) {
				let _ = stencil_net::ws::send(&mut ws, Message::pong(message.into_payload())).await;
			}
			continue;
		}
		let Some(text) = message.as_text() else {
			continue;
		};
		let Ok(msg) = serde_json::from_str::<Value>(text) else {
			continue;
		};
		let header = msg.get("header").cloned().unwrap_or_else(|| json!({}));
		let msg_type = header
			.get("msg_type")
			.and_then(Value::as_str)
			.unwrap_or_default();
		let content = msg.get("content").cloned().unwrap_or_else(|| json!({}));

		match msg_type {
			"kernel_info_request" => {
				if state.unrelated_idle_before_info.load(Ordering::Acquire) {
					let _ =
						ws_send(&mut ws, &status_msg("idle", &json!({ "msg_id": "other-client" }))).await;
					let sent_tx = state.unrelated_idle_sent.lock().take();
					if let Some(tx) = sent_tx {
						let _ = tx.send(());
					}
					let rx = state.release_info_reply.lock().take();
					if let Some(rx) = rx {
						let _ = rx.recv_async().await;
					}
				}
				if state.hang_kernel_info.load(Ordering::Acquire) {
					// Leave WS open without sending kernel_info_reply to trigger
					// handshake timeout.
					continue;
				}
				let delay_ms = state.delay_next_info_ms.swap(0, Ordering::AcqRel);
				if delay_ms > 0 {
					tokio::time::sleep(Duration::from_millis(delay_ms)).await;
				}
				if state.send_bogus_info_first.swap(false, Ordering::AcqRel) {
					let wrong_id = reply_msg(
						"kernel_info_reply",
						"shell",
						&json!({ "msg_id": "wrong-parent-id" }),
						json!({ "status": "ok" }),
					);
					let _ = ws_send(&mut ws, &wrong_id).await;
					let wrong_chan =
						reply_msg("kernel_info_reply", "iopub", &header, json!({ "status": "ok" }));
					let _ = ws_send(&mut ws, &wrong_chan).await;
				}
				if state.busy_before_info.load(Ordering::Acquire) {
					let _ = ws_send(&mut ws, &status_msg("busy", &header)).await;
				}
				if state.kernel_info_error.load(Ordering::Acquire) {
					let err_reply = reply_msg(
						"kernel_info_reply",
						"shell",
						&header,
						json!({
							"status": "error",
							"ename": "SECRET_HANDSHAKE_TOKEN_ENAME",
							"evalue": "SECRET_HANDSHAKE_TOKEN_EVALUE"
						}),
					);
					let _ = ws_send(&mut ws, &err_reply).await;
					continue;
				}
				let lang = state
					.language_name
					.lock()
					.clone()
					.unwrap_or_else(|| "python".to_owned());
				let reply = reply_msg(
					"kernel_info_reply",
					"shell",
					&header,
					json!({
						"status": "ok",
						"protocol_version": "5.3",
						"implementation": "ipython",
						"implementation_version": "8.26.0",
						"language_info": {
							"name": lang,
							"version": "3.12.5"
						}
					}),
				);
				if ws_send(&mut ws, &reply).await.is_err() {
					break;
				}
				if !state.skip_info_idle.load(Ordering::Acquire)
					&& ws_send(&mut ws, &status_msg("idle", &header))
						.await
						.is_err()
				{
					break;
				}
				if state.ignore_pings.swap(false, Ordering::AcqRel) {
					// Simulate a half-open hung connection that stops
					// reading/answering pings.
					tokio::time::sleep(Duration::from_secs(30)).await;
					break;
				}
			},
			"execute_request" => {
				state.exec_requests.lock().push(content.clone());
				let code = content
					.get("code")
					.and_then(Value::as_str)
					.unwrap_or_default();
				state.executed_codes.lock().push(code.to_owned());

				if state.drop_ws_on_exec.load(Ordering::Acquire)
					|| state.drop_ws_once_on_exec.swap(false, Ordering::AcqRel)
				{
					drop(ws);
					return;
				}

				if content
					.get("user_expressions")
					.and_then(|u| u.get("__stencil_vars"))
					.is_some()
				{
					let _ = ws_send(&mut ws, &status_msg("busy", &header)).await;
					let vars = json!([
						{ "name": "alpha", "kind": "int", "size": null, "summary": "42" },
						{ "name": "data", "kind": "list", "size": "3", "summary": "[1, 2, 3]" }
					]);
					let expr_data = if state.vars_use_text_repr.load(Ordering::Acquire) {
						let repr_str = format!("'{vars}'");
						json!({ "text/plain": repr_str })
					} else {
						json!({ "application/json": vars, "text/plain": vars.to_string() })
					};
					let _ = ws_send(
						&mut ws,
						&reply_msg(
							"execute_reply",
							"shell",
							&header,
							json!({
								"status": "ok",
								"execution_count": exec_count,
								"user_expressions": {
									"__stencil_vars": {
										"status": "ok",
										"data": expr_data,
										"metadata": {}
									}
								}
							}),
						),
					)
					.await;
					let _ = ws_send(&mut ws, &status_msg("idle", &header)).await;
					continue;
				}

				if code == "aborted_cell" {
					let _ = ws_send(
						&mut ws,
						&reply_msg("execute_reply", "shell", &header, json!({ "status": "aborted" })),
					)
					.await;
					continue;
				}

				if code == "binary_stream" || state.send_binary_frame.load(Ordering::Acquire) {
					let _ = ws_send(&mut ws, &status_msg("busy", &header)).await;
					let frame = encode_binary_frame(
						"stream",
						&header,
						json!({ "name": "stdout", "text": "from-binary\n" }),
					);
					let _ = stencil_net::ws::send(&mut ws, Message::binary(frame)).await;
					let _ = ws_send(
						&mut ws,
						&reply_msg(
							"execute_reply",
							"shell",
							&header,
							json!({ "status": "ok", "execution_count": exec_count }),
						),
					)
					.await;
					let _ = ws_send(&mut ws, &status_msg("idle", &header)).await;
					continue;
				}

				exec_count += 1;
				let _ = ws_send(&mut ws, &status_msg("busy", &header)).await;
				let _ = ws_send(
					&mut ws,
					&reply_msg(
						"execute_input",
						"iopub",
						&header,
						json!({ "code": code, "execution_count": exec_count }),
					),
				)
				.await;

				let order = state
					.reply_orders
					.lock()
					.pop_front()
					.unwrap_or(ReplyOrder::OutputsThenReplyThenIdle);

				match code {
					"rich_demo" => {
						let outputs = vec![
							reply_msg(
								"stream",
								"iopub",
								&header,
								json!({ "name": "stdout", "text": "hello " }),
							),
							reply_msg(
								"stream",
								"iopub",
								&header,
								json!({ "name": "stderr", "text": "warn\n" }),
							),
							reply_msg(
								"display_data",
								"iopub",
								&header,
								json!({
									"data": { "text/plain": "initial" },
									"metadata": {},
									"transient": { "display_id": "disp-1" }
								}),
							),
							reply_msg(
								"update_display_data",
								"iopub",
								&header,
								json!({
									"data": { "text/plain": "updated" },
									"metadata": {},
									"transient": { "display_id": "disp-1" }
								}),
							),
							reply_msg("clear_output", "iopub", &header, json!({ "wait": true })),
							reply_msg(
								"execute_result",
								"iopub",
								&header,
								json!({
									"execution_count": exec_count,
									"data": { "text/plain": "99" },
									"metadata": {}
								}),
							),
						];
						let reply = reply_msg(
							"execute_reply",
							"shell",
							&header,
							json!({
								"status": "ok",
								"execution_count": exec_count,
								"payload": [{
									"source": "set_next_input",
									"text": "next_cell()",
									"replace": true
								}]
							}),
						);
						// Unrelated idle before our own completion must NOT complete
						// this cell.
						let unrelated_idle = status_msg("idle", &json!({ "msg_id": "unrelated-msg-id" }));
						let idle = status_msg("idle", &header);

						match order {
							ReplyOrder::OutputsThenReplyThenIdle => {
								for item in outputs {
									let _ = ws_send(&mut ws, &item).await;
								}
								let _ = ws_send(&mut ws, &unrelated_idle).await;
								let _ = ws_send(&mut ws, &reply).await;
								let _ = ws_send(&mut ws, &idle).await;
							},
							ReplyOrder::ReplyThenOutputsThenIdle => {
								let _ = ws_send(&mut ws, &reply).await;
								let _ = ws_send(&mut ws, &unrelated_idle).await;
								for item in outputs {
									let _ = ws_send(&mut ws, &item).await;
								}
								let _ = ws_send(&mut ws, &idle).await;
							},
							ReplyOrder::OutputsThenIdleThenReply => {
								for item in outputs {
									let _ = ws_send(&mut ws, &item).await;
								}
								let _ = ws_send(&mut ws, &idle).await;
								let _ = ws_send(&mut ws, &reply).await;
							},
						}
					},
					"boom" => {
						let _ = ws_send(
							&mut ws,
							&reply_msg(
								"error",
								"iopub",
								&header,
								json!({
									"ename": "ZeroDivisionError",
									"evalue": "division by zero",
									"traceback": ["line 1", "ZeroDivisionError: division by zero"]
								}),
							),
						)
						.await;
						let _ = ws_send(
							&mut ws,
							&reply_msg(
								"execute_reply",
								"shell",
								&header,
								json!({ "status": "error", "execution_count": exec_count }),
							),
						)
						.await;
						let _ = ws_send(&mut ws, &status_msg("idle", &header)).await;
					},
					"boom_reply_only" => {
						let _ = ws_send(
							&mut ws,
							&reply_msg(
								"execute_reply",
								"shell",
								&header,
								json!({
									"status": "error",
									"execution_count": exec_count,
									"ename": "RuntimeError",
									"evalue": "rate-limited iopub",
									"traceback": ["frame 1", "RuntimeError: rate-limited iopub"]
								}),
							),
						)
						.await;
						let _ = ws_send(&mut ws, &status_msg("idle", &header)).await;
					},
					"restart_while_running" => {
						let _ = ws_send(&mut ws, &status_msg("restarting", &header)).await;
					},
					"die_on_iopub" => {
						let _ = ws_send(&mut ws, &status_msg("dead", &header)).await;
					},
					"ask_input" => {
						let req_msg = reply_msg(
							"input_request",
							"stdin",
							&header,
							json!({ "prompt": "Password: ", "password": true }),
						);
						let req_header = req_msg.get("header").cloned().unwrap();
						let _ = ws_send(&mut ws, &req_msg).await;
						if let Some(Ok(reply)) = stencil_net::ws::next(&mut ws).await
							&& let Some(raw) = reply.as_text()
							&& let Ok(parsed) = serde_json::from_str::<Value>(raw)
						{
							let parent = parsed
								.get("parent_header")
								.cloned()
								.unwrap_or_else(|| json!({}));
							let content = parsed.get("content").cloned().unwrap_or_else(|| json!({}));
							assert_eq!(parent.get("msg_id"), req_header.get("msg_id"));
							state.input_replies.lock().push((parent, content.clone()));
							let val = content
								.get("value")
								.and_then(Value::as_str)
								.unwrap_or_default();
							let _ = ws_send(
								&mut ws,
								&reply_msg(
									"stream",
									"iopub",
									&header,
									json!({ "name": "stdout", "text": format!("got:{val}") }),
								),
							)
							.await;
						}
						let _ = ws_send(
							&mut ws,
							&reply_msg(
								"execute_reply",
								"shell",
								&header,
								json!({ "status": "ok", "execution_count": exec_count }),
							),
						)
						.await;
						let _ = ws_send(&mut ws, &status_msg("idle", &header)).await;
					},
					_ => {
						let _ = ws_send(
							&mut ws,
							&reply_msg(
								"stream",
								"iopub",
								&header,
								json!({ "name": "stdout", "text": format!("ran:{code}") }),
							),
						)
						.await;
						let _ = ws_send(
							&mut ws,
							&reply_msg(
								"execute_reply",
								"shell",
								&header,
								json!({ "status": "ok", "execution_count": exec_count }),
							),
						)
						.await;
						let _ = ws_send(&mut ws, &status_msg("idle", &header)).await;
					},
				}
			},
			"complete_request" => {
				if state.ignore_complete_and_inspect.load(Ordering::Acquire) {
					continue;
				}
				let _ = ws_send(
					&mut ws,
					&reply_msg(
						"complete_reply",
						"shell",
						&header,
						json!({
							"status": "ok",
							"matches": ["print", "pow"],
							"cursor_start": 0,
							"cursor_end": 1,
							"metadata": {
								"_jupyter_types_experimental": [
									{ "text": "print", "type": "function", "signature": "print(*args)" },
									{ "text": "pow", "type": "function", "signature": "" }
								]
							}
						}),
					),
				)
				.await;
			},
			"inspect_request" => {
				if state.ignore_complete_and_inspect.load(Ordering::Acquire) {
					continue;
				}
				let _ = ws_send(
					&mut ws,
					&reply_msg(
						"inspect_reply",
						"shell",
						&header,
						json!({
							"status": "ok",
							"found": true,
							"data": { "text/plain": "print(value, ...)" },
							"metadata": {}
						}),
					),
				)
				.await;
			},
			_ => {},
		}
	}
}

struct Session {
	kernel: JupyterKernel,
	woken:  flume::Receiver<()>,
	events: Vec<Event>,
}

impl Session {
	fn connect(server: &MockServer, token: Option<&str>, kernel_id: Option<&str>) -> Self {
		let (wake_tx, woken) = flume::unbounded();
		let wake = Wake::new(move || {
			let _ = wake_tx.send(());
		});
		let (parsed, _) = JupyterTarget::parse(&server.url).expect("parse mock url");
		let target = parsed
			.with_kernel(None, kernel_id.map(str::to_owned))
			.expect("with_kernel");
		let kernel =
			JupyterKernel::connect(JupyterSpec { target, token: token.map(str::to_owned) }, wake)
				.expect("connect to mock Jupyter server");
		Self { kernel, woken, events: Vec::new() }
	}

	fn connect_with_timeouts(
		server: &MockServer,
		connect_timeout: Duration,
		write_timeout: Duration,
		ping_interval: Duration,
		optional_request_timeout: Duration,
	) -> Self {
		let (wake_tx, woken) = flume::unbounded();
		let wake = Wake::new(move || {
			let _ = wake_tx.send(());
		});
		let (target, _) = JupyterTarget::parse(&server.url).expect("parse mock url");
		let kernel = JupyterKernel::connect_with_timeouts(
			JupyterSpec { target, token: None },
			wake,
			connect_timeout,
			write_timeout,
			ping_interval,
			optional_request_timeout,
		)
		.expect("connect with timeouts");
		Self { kernel, woken, events: Vec::new() }
	}

	fn wait_for(&mut self, mut predicate: impl FnMut(&[Event]) -> bool) -> &[Event] {
		let deadline = Instant::now() + TIMEOUT;
		loop {
			self.events.extend(self.kernel.events());
			if predicate(&self.events) {
				return &self.events;
			}
			let remaining = deadline
				.checked_duration_since(Instant::now())
				.expect("timed out waiting for Jupyter kernel event");
			let _ = self.woken.recv_timeout(remaining);
		}
	}
}

#[test]
fn target_parse_validation_deserialization_and_paths() {
	let (target, token) =
		JupyterTarget::parse("  http://127.0.0.1:8888/lab?token=abc123&foo=bar#frag  ").unwrap();
	assert_eq!(target.url(), "http://127.0.0.1:8888");
	assert_eq!(token.as_deref(), Some("abc123"));
	assert_eq!(target.display_label(), "127.0.0.1:8888");
	assert!(!target.is_attached());

	// Leading or nested /user/<username> must be preserved even when username
	// matches a UI/API marker.
	let (user_lab, _) = JupyterTarget::parse("https://hub.example.com/user/lab/lab/tree/x").unwrap();
	assert_eq!(user_lab.url(), "https://hub.example.com/user/lab");

	let (proxy_user_lab, _) =
		JupyterTarget::parse("https://hub.example.com/proxy/user/lab/lab/tree/x").unwrap();
	assert_eq!(proxy_user_lab.url(), "https://hub.example.com/proxy/user/lab");

	let (jupyter_prefix, _) =
		JupyterTarget::parse("https://hub.example.com/jupyter/lab/tree/x").unwrap();
	assert_eq!(jupyter_prefix.url(), "https://hub.example.com/jupyter");

	let (user_api, _) = JupyterTarget::parse("https://hub.example.com/user/api/tree/dir").unwrap();
	assert_eq!(user_api.url(), "https://hub.example.com/user/api");

	let (alice, token) =
		JupyterTarget::parse("https://hub.example.com/user/alice/lab/workspaces/default?token=xyz")
			.unwrap();
	assert_eq!(alice.url(), "https://hub.example.com/user/alice");
	assert_eq!(token.as_deref(), Some("xyz"));

	let (bob, _) = JupyterTarget::parse("https://hub.example.com/user/bob/lab").unwrap();
	assert_ne!(alice.secret_key(), bob.secret_key());
	assert_eq!(alice.secret_key(), alice.secret_key());

	// IPv6 literal with custom prefix.
	let (v6, token) = JupyterTarget::parse("http://[::1]:8888/jupyter/lab?token=abc").unwrap();
	assert_eq!(v6.url(), "http://[::1]:8888/jupyter");
	assert_eq!(token.as_deref(), Some("abc"));

	// Explicit /api/jupyter prefix must be preserved, while trailing Jupyter
	// REST endpoints and UI suffixes under it are still normalized.
	let (root_target, _) = JupyterTarget::parse("https://example.com").unwrap();
	let (api_jupyter, tok) =
		JupyterTarget::parse("https://example.com/api/jupyter/?token=sec").unwrap();
	assert_eq!(api_jupyter.url(), "https://example.com/api/jupyter");
	assert_eq!(tok.as_deref(), Some("sec"));
	assert_ne!(api_jupyter.secret_key(), root_target.secret_key());

	let (api_jupyter_rest, _) =
		JupyterTarget::parse("https://example.com/api/jupyter/api/kernels/abc").unwrap();
	assert_eq!(api_jupyter_rest.url(), "https://example.com/api/jupyter");

	let (api_jupyter_lab, _) =
		JupyterTarget::parse("https://example.com/api/jupyter/lab/tree/nb.ipynb").unwrap();
	assert_eq!(api_jupyter_lab.url(), "https://example.com/api/jupyter");

	let (explicit_base, explicit_tok) =
		JupyterTarget::from_base_url("https://example.com/custom/lab/?token=sec#frag").unwrap();
	assert_eq!(explicit_base.url(), "https://example.com/custom/lab");
	assert_eq!(explicit_tok.as_deref(), Some("sec"));

	// with_kernel validation.
	let with_name = v6
		.clone()
		.with_kernel(Some("python3".to_owned()), None)
		.unwrap();
	assert_eq!(with_name.kernel_name(), Some("python3"));
	assert!(!with_name.is_attached());
	assert_eq!(with_name.display_label(), "[::1]:8888 · python3");

	let attached = v6
		.clone()
		.with_kernel(None, Some("kern-42".to_owned()))
		.unwrap();
	assert!(attached.is_attached());
	assert_eq!(attached.kernel_id(), Some("kern-42"));

	assert!(
		v6.clone()
			.with_kernel(Some("python3".to_owned()), Some("kern-42".to_owned()))
			.is_err()
	);
	for bad_id in [
		"", " ", "a/b", "a\\b", "a?b", "a#b", "a\nb", "a%2fb", "a%2Fb", "a b", "kern@1", "kern:1",
		".", "..", "a..b",
	] {
		assert!(
			v6.clone()
				.with_kernel(None, Some(bad_id.to_owned()))
				.is_err(),
			"expected bad kernel_id to be rejected: {bad_id:?}"
		);
	}
	for bad_name in ["", " ", "py\n", "py 3"] {
		assert!(
			v6.clone()
				.with_kernel(Some(bad_name.to_owned()), None)
				.is_err(),
			"expected bad kernel_name to be rejected: {bad_name:?}"
		);
	}

	// Rejects userinfo without echoing credentials.
	for cred_url in [
		"http://alice:hunter2@localhost:8888/lab",
		"http://alice@localhost:8888/lab",
		"http://:hunter2@localhost:8888/lab",
	] {
		let err = JupyterTarget::parse(cred_url).unwrap_err();
		assert!(!err.contains("alice"), "error leaked username: {err}");
		assert!(!err.contains("hunter2"), "error leaked password: {err}");
	}

	// Rejects invalid schemes and empty/missing hosts without echoing secrets.
	assert!(JupyterTarget::parse("").is_err());
	assert!(JupyterTarget::parse("ftp://example.com?token=secret").is_err());
	assert!(JupyterTarget::parse("ws://localhost:8888/lab?token=secret").is_err());
	let err = JupyterTarget::parse("not a url ?token=mysecret").unwrap_err();
	assert!(!err.contains("mysecret"), "error leaked token: {err}");

	// Custom Deserialize sanitizes URLs and rejects invalid targets/kernels.
	let loaded: JupyterTarget = serde_json::from_str(
		r#"{"url":"https://example.com/user/alice/lab?token=leak","kernel_name":"python3"}"#,
	)
	.unwrap();
	assert_eq!(loaded.url(), "https://example.com/user/alice");
	assert_eq!(loaded.kernel_name(), Some("python3"));

	for bad_json in [
		r#"{"url":"http://user:pass@localhost:8888"}"#,
		r#"{"url":"ftp://localhost:8888"}"#,
		r#"{"url":"http://localhost:8888","kernel_id":"../escape"}"#,
		r#"{"url":"http://localhost:8888","kernel_name":""}"#,
		r#"{"url":"http://localhost:8888","kernel_name":"python3","kernel_id":"k1"}"#,
	] {
		assert!(
			serde_json::from_str::<JupyterTarget>(bad_json).is_err(),
			"expected invalid target JSON to fail Deserialize: {bad_json}"
		);
	}
}

#[test]
fn connect_execute_rich_outputs_and_all_reply_orders() {
	let server = MockServer::start(Some(SECRET_TOKEN));
	{
		let mut orders = server.state.reply_orders.lock();
		orders.push_back(ReplyOrder::OutputsThenReplyThenIdle);
		orders.push_back(ReplyOrder::ReplyThenOutputsThenIdle);
		orders.push_back(ReplyOrder::OutputsThenIdleThenReply);
	}
	let mut session = Session::connect(&server, Some(SECRET_TOKEN), None);
	assert_eq!(session.kernel.pid(), None);

	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	let info = session.kernel.info().expect("info available after Ready");
	assert_eq!(info.implementation, "ipython");
	assert_eq!(info.version, "3.12.5");
	assert_eq!(info.pid(), None);
	assert_eq!(info.executable(), None);
	assert_eq!(info.server_url(), Some(server.url.as_str()));
	assert_eq!(info.origin, KernelOrigin::Server { url: server.url.clone() });
	assert_eq!(server.state.ws_auth_headers.lock().as_slice(), &[Some(format!(
		"token {SECRET_TOKEN}"
	))]);

	// Verify all three IOPub/shell ordering combinations yield all outputs and
	// Done.
	for expected_count in 1u32..=3 {
		let req = session.kernel.execute("rich_demo", Execute::default());
		let start_len = session.events.len();
		session.wait_for(|events| {
			events[start_len..]
				.iter()
				.any(|e| matches!(e, Event::Done { request, .. } if *request == req))
		});
		let batch = &session.events[start_len..];
		assert!(batch.contains(&Event::Started { request: req, count: expected_count }));
		assert!(batch.contains(&Event::Output {
			request: req,
			output:  Output::Stream { name: Stream::Stdout, text: "hello ".to_owned() },
		}));
		assert!(batch.contains(&Event::Output {
			request: req,
			output:  Output::Stream { name: Stream::Stderr, text: "warn\n".to_owned() },
		}));
		assert!(batch.contains(&Event::Output {
			request: req,
			output:  Output::DisplayData {
				data:       MimeBundle([("text/plain".to_owned(), json!("initial"))].into()),
				metadata:   Map::new(),
				display_id: Some("disp-1".to_owned()),
			},
		}));
		assert!(batch.contains(&Event::Update {
			display_id: "disp-1".to_owned(),
			data:       MimeBundle([("text/plain".to_owned(), json!("updated"))].into()),
			metadata:   Map::new(),
		}));
		assert!(batch.contains(&Event::Clear { request: req, wait: true }));
		assert!(batch.contains(&Event::Output {
			request: req,
			output:  Output::ExecuteResult {
				count:    Some(expected_count),
				data:     MimeBundle([("text/plain".to_owned(), json!("99"))].into()),
				metadata: Map::new(),
			},
		}));
		assert!(batch.contains(&Event::SetInput {
			request: req,
			text:    "next_cell()".to_owned(),
			replace: true,
		}));
		assert!(batch.contains(&Event::Done {
			request: req,
			status:  Done::Ok,
			count:   Some(expected_count),
		}));
	}

	// Aborted execute without busy/idle completes cleanly.
	let aborted_req = session.kernel.execute("aborted_cell", Execute::default());
	let aborted_start = session.events.len();
	session.wait_for(|events| {
		events[aborted_start..]
			.iter()
			.any(|e| matches!(e, Event::Done { request, .. } if *request == aborted_req))
	});
	assert!(session.events[aborted_start..].contains(&Event::Done {
		request: aborted_req,
		status:  Done::Aborted,
		count:   None,
	}));

	// Error execute.
	let boom_req = session.kernel.execute("boom", Execute::default());
	let boom_start = session.events.len();
	session.wait_for(|events| {
		events[boom_start..]
			.iter()
			.any(|e| matches!(e, Event::Done { request, .. } if *request == boom_req))
	});
	let boom_batch = &session.events[boom_start..];
	assert!(boom_batch.contains(&Event::Output {
		request: boom_req,
		output:  Output::Error {
			ename:     "ZeroDivisionError".to_owned(),
			evalue:    "division by zero".to_owned(),
			traceback: vec!["line 1".to_owned(), "ZeroDivisionError: division by zero".to_owned()],
		},
	}));
	assert!(boom_batch.contains(&Event::Done {
		request: boom_req,
		status:  Done::Error,
		count:   Some(4),
	}));

	session.kernel.shutdown();
}

#[test]
fn binary_ws_frame_decodes_outputs() {
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let req = session.kernel.execute("binary_stream", Execute::default());
	session.wait_for(|events| {
		events
			.iter()
			.any(|e| matches!(e, Event::Done { request, .. } if *request == req))
	});
	assert!(session.events.contains(&Event::Output {
		request: req,
		output:  Output::Stream { name: Stream::Stdout, text: "from-binary\n".to_owned() },
	}));
	session.kernel.shutdown();
}

#[test]
fn input_request_round_trip() {
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let req = session.kernel.execute("ask_input", Execute::default());
	session.wait_for(|events| {
		events.iter().any(|e| {
			matches!(e, Event::Input { request, prompt, password } if *request == req && prompt == "Password: " && *password)
		})
	});
	session.kernel.reply_input("hunter2");
	session.wait_for(|events| {
		events
			.iter()
			.any(|e| matches!(e, Event::Done { request, status: Done::Ok, .. } if *request == req))
	});
	assert!(session.events.contains(&Event::Output {
		request: req,
		output:  Output::Stream { name: Stream::Stdout, text: "got:hunter2".to_owned() },
	}));
	let replies = server.state.input_replies.lock();
	assert_eq!(replies.len(), 1);
	assert_eq!(replies[0].1, json!({ "value": "hunter2" }));
	drop(replies);

	session.kernel.shutdown();
}

#[test]
fn complete_inspect_and_variables_user_expressions_and_non_python() {
	let server = MockServer::start(None);
	server
		.state
		.vars_use_text_repr
		.store(true, Ordering::Release);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let comp_req = session.kernel.complete("p", 1);
	session.wait_for(|events| {
		events
			.iter()
			.any(|e| matches!(e, Event::Completions { request, .. } if *request == comp_req))
	});
	assert!(session.events.contains(&Event::Completions {
		request:     comp_req,
		completions: Completions {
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
			start:   0,
			end:     1,
		},
	}));

	let insp_req = session.kernel.inspect("print", 5, 0);
	session.wait_for(|events| {
		events
			.iter()
			.any(|e| matches!(e, Event::Inspection { request, .. } if *request == insp_req))
	});
	assert!(session.events.contains(&Event::Inspection {
		request: insp_req,
		found:   true,
		data:    MimeBundle([("text/plain".to_owned(), json!("print(value, ...)"))].into()),
	}));

	let vars_start = session.events.len();
	let vars_req = session.kernel.variables();
	session.wait_for(|events| {
		events[vars_start..]
			.iter()
			.any(|e| matches!(e, Event::Variables { request, .. } if *request == vars_req))
	});
	let vars_batch = &session.events[vars_start..];
	assert!(vars_batch.contains(&Event::Variables {
		request:   vars_req,
		variables: vec![
			Variable {
				name:    "alpha".to_owned(),
				kind:    "int".to_owned(),
				size:    None,
				summary: "42".to_owned(),
			},
			Variable {
				name:    "data".to_owned(),
				kind:    "list".to_owned(),
				size:    Some("3".to_owned()),
				summary: "[1, 2, 3]".to_owned(),
			},
		],
	}));
	assert!(
		!vars_batch
			.iter()
			.any(|e| matches!(e, Event::Output { .. } | Event::Done { .. } | Event::Started { .. })),
		"variables introspection leaked execution events: {vars_batch:?}"
	);
	let last_exec = server.state.exec_requests.lock().last().cloned().unwrap();
	assert_eq!(last_exec.get("code").and_then(Value::as_str), Some(""));
	assert_eq!(last_exec.get("silent").and_then(Value::as_bool), Some(true));
	assert!(
		last_exec
			.get("user_expressions")
			.and_then(|u| u.get("__stencil_vars"))
			.is_some()
	);
	session.kernel.shutdown();

	// Non-Python kernel must return empty variables immediately without sending
	// Python code.
	let r_server = MockServer::start(None);
	*r_server.state.language_name.lock() = Some("R".to_owned());
	let mut r_session = Session::connect(&r_server, None, None);
	r_session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	let r_vars = r_session.kernel.variables();
	r_session.wait_for(|events| {
		events
			.iter()
			.any(|e| matches!(e, Event::Variables { request, .. } if *request == r_vars))
	});
	assert!(
		r_session
			.events
			.contains(&Event::Variables { request: r_vars, variables: Vec::new() })
	);
	assert!(r_server.state.exec_requests.lock().is_empty());
	r_session.kernel.shutdown();
}

#[test]
fn owned_cleanup_on_drop_vs_shutdown_vs_attached_and_restart() {
	let server = MockServer::start(Some(SECRET_TOKEN));

	// 1. Owned kernel: dropping WITHOUT calling shutdown() MUST send DELETE
	//    once.
	let (del_tx, del_rx) = flume::bounded(4);
	*server.state.delete_signal.lock() = Some(del_tx);
	{
		let mut owned_dropped = Session::connect(&server, Some(SECRET_TOKEN), None);
		owned_dropped.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	}
	let deleted_id = del_rx
		.recv_timeout(TIMEOUT)
		.expect("Drop of owned kernel did not send DELETE");
	assert_eq!(deleted_id, "kern-001");
	assert_eq!(server.state.deleted.lock().as_slice(), &["kern-001".to_owned()]);

	// 2. Owned kernel: shutdown() sends DELETE exactly once, and interrupt hits
	//    server.
	let mut owned = Session::connect(&server, Some(SECRET_TOKEN), None);
	owned.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	owned.kernel.interrupt();
	let deadline = Instant::now() + TIMEOUT;
	while server.state.interrupted.load(Ordering::Acquire) == 0 {
		assert!(Instant::now() < deadline, "interrupt request never reached server");
		std::thread::sleep(Duration::from_millis(10));
	}
	Box::new(owned.kernel).shutdown();
	assert_eq!(server.state.deleted.lock().len(), 2);

	// 3. Attached kernel: shutdown() and Drop MUST NEVER send DELETE;
	//    restart_remote hits /restart.
	let (parsed, _) = JupyterTarget::parse(&server.url).unwrap();
	let attached_target = parsed
		.with_kernel(None, Some("existing-42".to_owned()))
		.unwrap();
	let spec = JupyterSpec { target: attached_target, token: Some(SECRET_TOKEN.to_owned()) };
	restart_remote(&spec).expect("restart_remote succeeded");
	assert_eq!(server.state.restarted.lock().as_slice(), &["existing-42".to_owned()]);

	let mut attached = Session::connect(&server, Some(SECRET_TOKEN), Some("existing-42"));
	attached.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	assert_eq!(server.state.get_kernels.lock().as_slice(), &["existing-42".to_owned()]);
	let engine: Box<dyn Engine> = Box::new(attached.kernel);
	engine.shutdown();

	let attached_dropped = Session::connect(&server, Some(SECRET_TOKEN), Some("existing-42"));
	drop(attached_dropped);
	assert_eq!(server.state.deleted.lock().len(), 2);
}

#[test]
fn debug_and_http_errors_never_leak_tokens() {
	let server = MockServer::start(Some(SECRET_TOKEN));
	let (target, _) = JupyterTarget::parse(&server.url).unwrap();
	let spec = JupyterSpec { target: target.clone(), token: Some(SECRET_TOKEN.to_owned()) };
	let debug_str = format!("{spec:?}");
	assert!(debug_str.contains("<redacted>"));
	assert!(!debug_str.contains(SECRET_TOKEN), "Debug leaked token: {debug_str}");

	// 401 never leaks token.
	let (wake_tx, _) = flume::unbounded();
	let wake = Wake::new(move || {
		let _ = wake_tx.send(());
	});
	let err = match JupyterKernel::connect(
		JupyterSpec { target, token: Some("wrong-token+abc/1".to_owned()) },
		wake.clone(),
	) {
		Ok(kernel) => {
			kernel.shutdown();
			panic!("expected 401 authentication error");
		},
		Err(err) => err,
	};
	let text = err.to_string();
	assert!(matches!(err, Error::Remote { .. }), "unexpected error variant: {text}");
	assert!(text.contains("401"), "missing status code: {text}");
	assert!(!text.contains(SECRET_TOKEN), "error leaked server token: {text}");
	assert!(!text.contains("wrong-token+abc/1"), "error leaked client token: {text}");

	// Non-401 (500) echoing percent-encoded and raw token in JSON message never
	// leaks token.
	server.state.http_error_status.store(500, Ordering::Release);
	let pct = "super-secret-token%2Bxyz%2F987%3D654";
	*server.state.http_error_body.lock() =
		Some(format!(r#"{{"message":"upstream failed raw={SECRET_TOKEN} pct={pct}"}}"#));
	let err500 = match JupyterKernel::connect(spec, wake) {
		Ok(kernel) => {
			kernel.shutdown();
			panic!("expected 500 error");
		},
		Err(err) => err,
	};
	let text500 = err500.to_string();
	assert!(text500.contains("500"), "missing 500 status: {text500}");
	assert!(!text500.contains(SECRET_TOKEN), "500 error leaked raw token: {text500}");
	assert!(!text500.contains(pct), "500 error leaked percent-encoded token: {text500}");
}

#[test]
fn transient_ws_drop_reconnects_same_kernel_without_replay() {
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	// Drop WS once during execution -> must abort cell, NOT replay it, reconnect
	// to SAME kernel.
	server
		.state
		.drop_ws_once_on_exec
		.store(true, Ordering::Release);
	let dropped_req = session.kernel.execute("hang_once", Execute::default());
	let after_exec = session.events.len();
	session.wait_for(|events| {
		let slice = &events[after_exec..];
		let Some(starting_idx) = slice
			.iter()
			.position(|e| matches!(e, Event::Status(Status::Starting)))
		else {
			return false;
		};
		slice.iter().any(
			|e| matches!(e, Event::Done { request, status: Done::Aborted, .. } if *request == dropped_req),
		) && slice[starting_idx..]
			.iter()
			.any(|e| matches!(e, Event::Status(Status::Idle)))
	});

	assert!(server.state.deleted.lock().is_empty());
	assert_eq!(server.state.created_kernels.lock().len(), 1);
	assert_eq!(server.state.ws_connections.load(Ordering::Acquire), 2);
	assert_eq!(
		server.state.executed_codes.lock().as_slice(),
		&["hang_once".to_owned()],
		"aborted request must never be replayed on reconnect"
	);

	// Subsequent cell executes cleanly on the reconnected same kernel.
	let next_req = session
		.kernel
		.execute("after_reconnect", Execute::default());
	let next_start = session.events.len();
	session.wait_for(|events| {
		events[next_start..].iter().any(
			|e| matches!(e, Event::Done { request, status: Done::Ok, .. } if *request == next_req),
		)
	});
	assert!(session.events[next_start..].contains(&Event::Output {
		request: next_req,
		output:  Output::Stream { name: Stream::Stdout, text: "ran:after_reconnect".to_owned() },
	}));

	session.kernel.shutdown();
}

#[test]
fn server_confirmed_404_disarms_cleanup_while_upgrade_failure_keeps_cleanup_armed() {
	// 1. Server confirms 404 after WS drop -> Died and 0 DELETEs even on
	//    shutdown.
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	server
		.state
		.get_status_override
		.store(404, Ordering::Release);
	server.state.drop_ws_on_exec.store(true, Ordering::Release);
	let req = session.kernel.execute("boom_drop", Execute::default());
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert!(session.events.contains(&Event::Done {
		request: req,
		status:  Done::Aborted,
		count:   None,
	}));
	assert_eq!(session.kernel.status(), Status::Dead);
	Box::new(session.kernel).shutdown();
	assert!(server.state.deleted.lock().is_empty());

	// 2. GET 200 succeeds (kernel alive) but WS upgrade fails across retries ->
	//    emits Died, keeps cleanup armed, and subsequent shutdown sends DELETE
	//    once.
	let server2 = MockServer::start(None);
	let mut session2 = Session::connect(&server2, None, None);
	session2.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	server2
		.state
		.reject_ws_upgrade
		.store(true, Ordering::Release);
	server2.state.drop_ws_on_exec.store(true, Ordering::Release);
	let _ = session2
		.kernel
		.execute("upgrade_fail_drop", Execute::default());
	session2.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert_eq!(session2.kernel.status(), Status::Dead);
	assert!(server2.state.deleted.lock().is_empty());
	Box::new(session2.kernel).shutdown();
	assert_eq!(server2.state.deleted.lock().as_slice(), &["kern-001".to_owned()]);
}

#[test]
fn handshake_validation_timeout_and_error_redaction() {
	// 1. Bogus parent_msg_id / channel and unrelated IOPub idle arriving before
	//    kernel_info_reply keep kernel.status() == Status::Starting until real
	//    ok reply + matching idle arrive.
	let server = MockServer::start(None);
	let (sent_tx, sent_rx) = flume::bounded(1);
	let (release_tx, release_rx) = flume::bounded(1);
	*server.state.unrelated_idle_sent.lock() = Some(sent_tx);
	*server.state.release_info_reply.lock() = Some(release_rx);
	server
		.state
		.unrelated_idle_before_info
		.store(true, Ordering::Release);
	server
		.state
		.send_bogus_info_first
		.store(true, Ordering::Release);
	server.state.busy_before_info.store(true, Ordering::Release);

	let mut session = Session::connect(&server, None, None);
	sent_rx
		.recv_timeout(TIMEOUT)
		.expect("server sent unrelated idle");
	// Allow a brief moment for client WS task to process unrelated idle.
	std::thread::sleep(Duration::from_millis(50));
	session.events.extend(session.kernel.events());
	assert_eq!(session.kernel.status(), Status::Starting);
	assert!(!session.events.iter().any(|e| matches!(e, Event::Ready(_))));

	release_tx.send(()).unwrap();
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	assert_eq!(session.kernel.status(), Status::Idle);
	session.kernel.shutdown();

	// 2. Unrelated idle followed by error kernel_info_reply containing secret
	//    tokens in ename/evalue emits Died, cleans up owned kernel, and NEVER
	//    leaks ename/evalue.
	let err_server = MockServer::start(None);
	let (del_tx, del_rx) = flume::bounded(1);
	*err_server.state.delete_signal.lock() = Some(del_tx);
	err_server
		.state
		.unrelated_idle_before_info
		.store(true, Ordering::Release);
	err_server
		.state
		.kernel_info_error
		.store(true, Ordering::Release);
	let mut err_session = Session::connect(&err_server, None, None);
	err_session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert_eq!(err_session.kernel.status(), Status::Dead);
	let died_msg = err_session
		.events
		.iter()
		.find_map(|e| match e {
			Event::Died { message, .. } => Some(message.as_str()),
			_ => None,
		})
		.expect("expected Died event");
	assert!(!died_msg.contains("SECRET_HANDSHAKE_TOKEN_ENAME"), "leaked ename: {died_msg}");
	assert!(!died_msg.contains("SECRET_HANDSHAKE_TOKEN_EVALUE"), "leaked evalue: {died_msg}");
	assert_eq!(del_rx.recv_timeout(TIMEOUT).unwrap(), "kern-001");

	// 3. kernel_info_reply(ok) + busy that never sends matching idle times out
	//    via handshake deadline and emits Died.
	let no_idle_server = MockServer::start(None);
	let (del_tx2, del_rx2) = flume::bounded(1);
	*no_idle_server.state.delete_signal.lock() = Some(del_tx2);
	no_idle_server
		.state
		.busy_before_info
		.store(true, Ordering::Release);
	no_idle_server
		.state
		.skip_info_idle
		.store(true, Ordering::Release);
	let mut no_idle_session = Session::connect_with_timeouts(
		&no_idle_server,
		Duration::from_millis(80),
		Duration::from_secs(2),
		Duration::from_secs(30),
		Duration::from_secs(5),
	);
	no_idle_session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert_eq!(no_idle_session.kernel.status(), Status::Dead);
	assert_eq!(del_rx2.recv_timeout(TIMEOUT).unwrap(), "kern-001");

	// 4. Missing kernel_info_reply entirely also times out and emits Died.
	let hang_server = MockServer::start(None);
	let (del_tx3, del_rx3) = flume::bounded(1);
	*hang_server.state.delete_signal.lock() = Some(del_tx3);
	hang_server
		.state
		.hang_kernel_info
		.store(true, Ordering::Release);
	let mut hang_session = Session::connect_with_timeouts(
		&hang_server,
		Duration::from_millis(80),
		Duration::from_secs(2),
		Duration::from_secs(30),
		Duration::from_secs(5),
	);
	hang_session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert_eq!(hang_session.kernel.status(), Status::Dead);
	assert_eq!(del_rx3.recv_timeout(TIMEOUT).unwrap(), "kern-001");
}

#[test]
fn submitting_over_256_cells_completes_all_without_dropping() {
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let total = 300usize;
	let mut ids = Vec::with_capacity(total);
	for i in 0..total {
		ids.push(
			session
				.kernel
				.execute(&format!("cell_{i}"), Execute::default()),
		);
	}

	session.wait_for(|events| {
		events
			.iter()
			.filter(|e| matches!(e, Event::Done { status: Done::Ok, .. }))
			.count()
			>= total
	});

	let done_ids: Vec<_> = session
		.events
		.iter()
		.filter_map(|e| match e {
			Event::Done { request, status: Done::Ok, .. } => Some(*request),
			_ => None,
		})
		.collect();
	assert_eq!(done_ids.len(), total);
	assert_eq!(done_ids, ids);
	assert_eq!(server.state.executed_codes.lock().len(), total);
	session.kernel.shutdown();
}

#[test]
fn immediate_ws_close_before_handshake_exhausts_shared_reconnect_budget() {
	let server = MockServer::start(None);
	server
		.state
		.close_ws_on_connect
		.store(true, Ordering::Release);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert_eq!(session.kernel.status(), Status::Dead);
	// 1 initial WS + 3 reconnect attempts (RECONNECT_BACKOFFS.len() == 3).
	assert_eq!(server.state.ws_connections.load(Ordering::Acquire), 4);
}

#[test]
fn keepalive_unanswered_pings_trigger_reconnect() {
	let server = MockServer::start(None);
	server.state.ignore_pings.store(true, Ordering::Release);
	let mut session = Session::connect_with_timeouts(
		&server,
		Duration::from_secs(2),
		Duration::from_secs(2),
		Duration::from_millis(40),
		Duration::from_secs(5),
	);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	let before = session.events.len();
	session.wait_for(|events| {
		let slice = &events[before..];
		let Some(starting_idx) = slice
			.iter()
			.position(|e| matches!(e, Event::Status(Status::Starting)))
		else {
			return false;
		};
		slice[starting_idx..]
			.iter()
			.any(|e| matches!(e, Event::Status(Status::Idle)))
	});
	assert!(server.state.ws_connections.load(Ordering::Acquire) >= 2);
	session.kernel.shutdown();
}

#[test]
fn iopub_restarting_recovers_open_ws_and_dead_settles_without_delete() {
	// 1. status: restarting with WS kept open aborts pending execute, recovers
	//    on fresh kernel_info_reply + idle, and executes subsequent cells.
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let restart_req = session
		.kernel
		.execute("restart_while_running", Execute::default());
	let after_exec = session.events.len();
	session.wait_for(|events| {
		let slice = &events[after_exec..];
		let Some(starting_idx) = slice
			.iter()
			.position(|e| matches!(e, Event::Status(Status::Starting)))
		else {
			return false;
		};
		slice.iter().any(
			|e| matches!(e, Event::Done { request, status: Done::Aborted, .. } if *request == restart_req),
		) && slice[starting_idx..]
			.iter()
			.any(|e| matches!(e, Event::Status(Status::Idle)))
	});
	assert_eq!(server.state.ws_connections.load(Ordering::Acquire), 1);
	assert_eq!(session.kernel.status(), Status::Idle);

	let next_req = session.kernel.execute("after_restart", Execute::default());
	let next_start = session.events.len();
	session.wait_for(|events| {
		events[next_start..].iter().any(
			|e| matches!(e, Event::Done { request, status: Done::Ok, .. } if *request == next_req),
		)
	});
	assert!(session.events[next_start..].contains(&Event::Output {
		request: next_req,
		output:  Output::Stream { name: Stream::Stdout, text: "ran:after_restart".to_owned() },
	}));
	session.kernel.shutdown();

	// 2. status: dead with WS kept open settles to Died and disarms DELETE.
	let dead_server = MockServer::start(None);
	let mut dead_session = Session::connect(&dead_server, None, None);
	dead_session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));
	let dead_req = dead_session
		.kernel
		.execute("die_on_iopub", Execute::default());
	dead_session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Died { .. })));
	assert!(dead_session.events.contains(&Event::Done {
		request: dead_req,
		status:  Done::Aborted,
		count:   None,
	}));
	assert_eq!(dead_session.kernel.status(), Status::Dead);
	Box::new(dead_session.kernel).shutdown();
	assert!(dead_server.state.deleted.lock().is_empty());
}

#[test]
fn reconnect_while_rest_reports_busy_waits_past_connect_timeout() {
	let server = MockServer::start(None);
	let mut session = Session::connect_with_timeouts(
		&server,
		Duration::from_millis(150),
		Duration::from_secs(2),
		Duration::from_secs(30),
		Duration::from_secs(5),
	);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	*server.state.get_execution_state.lock() = Some("busy".to_owned());
	server
		.state
		.delay_next_info_ms
		.store(320, Ordering::Release);
	server
		.state
		.drop_ws_once_on_exec
		.store(true, Ordering::Release);

	let dropped_req = session.kernel.execute("long_cell", Execute::default());
	let after_drop = session.events.len();

	// Wait until reconnect enters Busy, then ensure it stays alive past
	// connect_timeout (150ms) and eventually transitions to Idle when the
	// delayed kernel_info_reply + idle arrive.
	session.wait_for(|events| {
		events[after_drop..]
			.iter()
			.any(|e| matches!(e, Event::Status(Status::Busy)))
	});
	assert_eq!(session.kernel.status(), Status::Busy);

	session.wait_for(|events| {
		let slice = &events[after_drop..];
		let Some(busy_idx) = slice
			.iter()
			.position(|e| matches!(e, Event::Status(Status::Busy)))
		else {
			return false;
		};
		slice.iter().any(
			|e| matches!(e, Event::Done { request, status: Done::Aborted, .. } if *request == dropped_req),
		) && slice[busy_idx..]
			.iter()
			.any(|e| matches!(e, Event::Status(Status::Idle)))
	});
	assert!(
		!session
			.events
			.iter()
			.any(|e| matches!(e, Event::Died { .. }))
	);
	assert_eq!(session.kernel.status(), Status::Idle);

	let next_req = session.kernel.execute("after_busy", Execute::default());
	let next_start = session.events.len();
	session.wait_for(|events| {
		events[next_start..].iter().any(
			|e| matches!(e, Event::Done { request, status: Done::Ok, .. } if *request == next_req),
		)
	});
	session.kernel.shutdown();
}

#[test]
fn ignored_complete_and_inspect_expire_to_empty_and_idle() {
	let server = MockServer::start(None);
	server
		.state
		.ignore_complete_and_inspect
		.store(true, Ordering::Release);
	let mut session = Session::connect_with_timeouts(
		&server,
		Duration::from_secs(2),
		Duration::from_secs(2),
		Duration::from_secs(30),
		Duration::from_millis(60),
	);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let comp_req = session.kernel.complete("pri", 3);
	let insp_req = session.kernel.inspect("print", 5, 0);
	assert_eq!(session.kernel.status(), Status::Busy);

	session.wait_for(|events| {
		events.iter().any(|e| {
			matches!(
				e,
				Event::Completions { request, completions }
					if *request == comp_req && *completions == Completions::default()
			)
		}) && events.iter().any(|e| {
			matches!(
				e,
				Event::Inspection { request, found: false, data }
					if *request == insp_req && *data == MimeBundle::default()
			)
		})
	});
	assert_eq!(session.kernel.status(), Status::Idle);
	session.kernel.shutdown();
}

#[test]
fn execute_reply_error_fallback_emits_output_when_iopub_error_omitted() {
	let server = MockServer::start(None);
	let mut session = Session::connect(&server, None, None);
	session.wait_for(|events| events.iter().any(|e| matches!(e, Event::Ready(_))));

	let req = session
		.kernel
		.execute("boom_reply_only", Execute::default());
	session.wait_for(|events| {
		events
			.iter()
			.any(|e| matches!(e, Event::Done { request, .. } if *request == req))
	});

	let err_idx = session
		.events
		.iter()
		.position(|e| {
			matches!(
				e,
				Event::Output {
					request,
					output: Output::Error { ename, evalue, traceback },
				} if *request == req
					&& ename == "RuntimeError"
					&& evalue == "rate-limited iopub"
					&& traceback == &vec!["frame 1".to_owned(), "RuntimeError: rate-limited iopub".to_owned()]
			)
		})
		.expect("expected fallback Output::Error from execute_reply");
	let done_idx = session
		.events
		.iter()
		.position(
			|e| matches!(e, Event::Done { request, status: Done::Error, .. } if *request == req),
		)
		.expect("expected Done::Error");
	assert!(err_idx < done_idx);
	session.kernel.shutdown();
}
