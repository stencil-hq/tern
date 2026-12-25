//! Browser automation end to end against a real `tern daemon` on a
//! temporary socket: scripts' ops reach one window (the focused one, else
//! the newest; the one a block was opened in once pinned), fail at once
//! with no window and when the window holding them leaves. A JSON script
//! (omp's `browser` tool) gets the same answers by id.
#![cfg(unix)]

use std::{
	path::{Path, PathBuf},
	process::{Child, Command, Output, Stdio},
	thread,
	time::{Duration, Instant},
};

use json_script::JsonScript;
use serde_json::{Value, json};
use tern::daemon::{
	client::{Client, Update, Welcome},
	script::{Launch, Script},
	wire::{self, ClientKind},
};

use crate::{checkout, json_script};

/// A daemon on its own socket, killed when dropped.
struct Daemon {
	/// The process.
	child:  Child,
	/// Its socket.
	socket: PathBuf,
}

impl Drop for Daemon {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		let _ = std::fs::remove_file(&self.socket);
		let _ = std::fs::remove_file(self.socket.with_added_extension("state"));
	}
}

/// Starts `tern daemon` on a fresh socket; blocks run `/bin/sh` there.
fn daemon(name: &str) -> Daemon {
	let socket =
		std::env::temp_dir().join(format!("tern-browser-{name}-{}.sock", std::process::id()));
	let _ = std::fs::remove_file(&socket);
	let child = Command::new(checkout::tern())
		.args(["daemon", "--socket"])
		.arg(&socket)
		.env("SHELL", "/bin/sh")
		.spawn()
		.expect("the daemon starts");
	Daemon { child, socket }
}

/// Connects as `kind`, waiting for the daemon to listen.
fn connect(socket: &Path, kind: ClientKind) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_as(socket, kind, "") {
			Ok(attached) => return attached,
			Err(error) if Instant::now() >= deadline => {
				panic!("no daemon on {}: {error}", socket.display())
			},
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

/// `tern browser OP` against the daemon on `socket`, started.
fn browser(socket: &Path, op: &Value) -> Child {
	browser_command(socket)
		.args([&op.to_string(), "--timeout", "15"])
		.spawn()
		.expect("tern browser runs")
}

/// Builds a browser command with no inherited pane context.
fn browser_command(socket: &Path) -> Command {
	let mut command = Command::new(checkout::tern());
	command
		.arg("browser")
		.env("TERN_DAEMON_SOCKET", socket)
		.env_remove("TERN_PANE")
		.env_remove("TERN_PANE_SOCKET")
		.env_remove("TERN_WINDOW_KEY")
		.env_remove("TERN_WINDOW_SOCKET")
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	command
}

/// What a finished `tern browser` printed, parsed, and whether it exited 0.
fn answer_of(output: &Output) -> (Value, bool) {
	let text = String::from_utf8_lossy(&output.stdout);
	let answer = serde_json::from_str(&text).unwrap_or_else(|e| {
		panic!(
			"tern browser printed no JSON ({e}): {text} / {}",
			String::from_utf8_lossy(&output.stderr)
		)
	});
	(answer, output.status.success())
}

/// The next op window `window` is asked to run: its call id and JSON.
fn next_call(window: &Client) -> (u64, Value) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let call = window.updates().into_iter().find_map(|u| match u {
			Update::BrowserCall { call, json, .. } => Some((call, json)),
			_ => None,
		});
		if let Some((call, json)) = call {
			return (call, serde_json::from_str(&json).expect("ops are JSON"));
		}
		assert!(Instant::now() < deadline, "the window got no op");
		thread::sleep(Duration::from_millis(10));
	}
}

/// Asks `op` on `script`'s connection in a thread; its answer, parsed.
fn ask(script: &Client, op: Value) -> thread::JoinHandle<Value> {
	let script = script.clone();
	stencil_thread::Builder::new("browser-ask", stencil_thread::Qos::User)
		.spawn(move || {
			let answer = script
				.browser(&op.to_string(), Some(Duration::from_secs(10)))
				.expect("an answer");
			serde_json::from_str(&answer).expect("answers are JSON")
		})
		.expect("spawn")
}

#[test]
fn ops_reach_the_focused_window_stay_with_the_window_a_block_opened_in_and_fail_without_one() {
	let d = daemon("relay");
	let (script, _) = connect(&d.socket, ClientKind::Cli);

	// No window: an error at once, and `tern browser` exits 1 with it.
	let output = browser(&d.socket, &json!({ "op": "blocks" }))
		.wait_with_output()
		.expect("tern browser ends");
	let (answer, ok) = answer_of(&output);
	assert!(!ok, "an error answer fails the command");
	assert_eq!(answer["error"]["kind"], "no_window", "{answer}");

	// A window that runs no browser ops (a `tern web serve` tab) never
	// gets one, focused or newest.
	let (web_tab, _) = connect(&d.socket, ClientKind::Window);
	take_focus(&web_tab);
	let asked = ask(&script, json!({ "op": "blocks" }));
	assert_eq!(asked.join().expect("answered")["error"]["kind"], "no_window");

	// Among the windows that do, the one that said hello last gets
	// block-less ops, until another takes focus.
	let (first, _) = connect(&d.socket, ClientKind::Window);
	offer(&first);
	let (second, _) = connect(&d.socket, ClientKind::Window);
	offer(&second);
	let (_newest, _) = connect(&d.socket, ClientKind::Window);
	let asked = ask(&script, json!({ "op": "blocks" }));
	let (call, op) = next_call(&second);
	assert_eq!(op, json!({ "op": "blocks" }), "relayed as sent");
	first.answer_browser(call, String::from(r#"{"ok":{"from":"first"}}"#));
	second.answer_browser(call, String::from(r#"{"ok":{"blocks":[]}}"#));
	assert_eq!(
		asked.join().expect("answered"),
		json!({ "ok": { "blocks": [] } }),
		"only the callee answers"
	);
	take_focus(&first);

	// An open the first window answers pins its block there.
	let asked = ask(&script, json!({ "op": "open", "owner": 3 }));
	let (call, _) = next_call(&first);
	first.answer_browser(call, String::from(r#"{"ok":{"block":42,"url":"about:blank"}}"#));
	assert_eq!(asked.join().expect("answered")["ok"]["block"], 42);
	take_focus(&second);
	let pinned = ask(&script, json!({ "op": "state", "block": 42 }));
	let (call, op) = next_call(&first);
	assert_eq!(op["block"], 42, "the block's own window");
	first.answer_browser(call, String::from(r#"{"ok":{}}"#));
	pinned.join().expect("answered");
	let other = ask(&script, json!({ "op": "state", "block": 7 }));
	let (call, _) = next_call(&second);
	second.answer_browser(call, String::from(r#"{"ok":{}}"#));
	other.join().expect("answered");

	// The window leaving fails what it held, and its pins go with it.
	let held = ask(&script, json!({ "op": "state", "block": 42 }));
	next_call(&first);
	first.detach();
	assert_eq!(held.join().expect("answered")["error"]["kind"], "window_closed");
	let after = ask(&script, json!({ "op": "state", "block": 42 }));
	let (call, _) = next_call(&second);
	second.answer_browser(call, browser_error_json());
	assert_eq!(after.join().expect("answered")["error"]["kind"], "not_found");
}

#[test]
fn a_json_script_greets_and_gets_each_answer_under_its_own_id() {
	let d = daemon("json");
	let (mut script, _) = JsonScript::connect(&d.socket);

	// No window: an error at once, under the op's id.
	script.send(&json!({ "id": 5, "browser": { "op": "blocks" } }));
	let none = script.next();
	assert_eq!((&none["id"], &none["browser"]["error"]["kind"]), (&json!(5), &json!("no_window")));

	// A message kind this daemon does not know is skipped; answers come back
	// by id in the order the window gives them.
	let (window, _) = connect(&d.socket, ClientKind::Window);
	offer(&window);
	script.send(&json!({ "id": 6, "capture": {} }));
	script.send(&json!({ "id": 7, "browser": { "op": "open", "owner": 3, "url": "about:blank" } }));
	let (open, op) = next_call(&window);
	assert_eq!(op, json!({ "op": "open", "owner": 3, "url": "about:blank" }), "relayed as sent");
	script.send(&json!({ "id": 8, "browser": { "op": "blocks" } }));
	let (blocks, _) = next_call(&window);
	window.answer_browser(blocks, String::from(r#"{"ok":{"blocks":[]}}"#));
	window.answer_browser(open, String::from(r#"{"ok":{"block":42}}"#));
	assert_eq!(script.next(), json!({ "id": 8, "browser": { "ok": { "blocks": [] } } }));
	assert_eq!(script.next(), json!({ "id": 7, "browser": { "ok": { "block": 42 } } }));

	// A window answer that is not JSON still reaches the script as JSON.
	script.send(&json!({ "id": 9, "browser": { "op": "state", "block": 42 } }));
	let (state, _) = next_call(&window);
	window.answer_browser(state, String::from(r#"{"ok":"#));
	let broken = script.next();
	assert_eq!((&broken["id"], &broken["browser"]["error"]["kind"]), (&json!(9), &json!("failed")));
}

#[test]
fn cli_open_resolves_the_calling_pane_or_focused_pane_in_its_window() {
	let d = daemon("owner");
	let (first, _) = connect(&d.socket, ClientKind::Window);
	offer(&first);
	let (second, _) = Client::connect_as(&d.socket, ClientKind::Window, "2").expect("second window");
	offer(&second);
	take_focus(&first);
	let mut script = Script::connect_in(&d.socket, "2").expect("script in the second window");
	let launch = Launch::default();
	let pane = script.new_session("WSL", &launch).expect("a calling pane");
	let next = script.new_tab(pane.session, &launch).expect("another pane");
	script.focus(next.block).expect("focus the other pane");

	for (op, owner) in [
		(json!({ "op": "open", "how": "beside" }), pane.block),
		(json!({ "op": "open", "owner": "@focused", "how": "beside" }), next.block),
		(json!({ "op": "open", "owner": pane.block, "how": "beside" }), pane.block),
	] {
		let child = browser_command(&d.socket)
			.args([&op.to_string(), "--timeout", "15"])
			.env("TERN_PANE", pane.block.to_string())
			.env("TERN_PANE_SOCKET", &d.socket)
			// A pane moved to window 2 still has the key it started with.
			.env("TERN_WINDOW_KEY", "")
			.spawn()
			.expect("tern browser runs");
		let (call, op) = next_call(&second);
		assert_eq!(op, json!({ "op": "open", "owner": owner, "how": "beside" }));
		second.answer_browser(call, String::from(r#"{"ok":{"block":42}}"#));
		let output = child.wait_with_output().expect("tern browser ends");
		assert_eq!(answer_of(&output), (json!({ "ok": { "block": 42 } }), true));
	}
}

#[test]
fn stdio_json_session_uses_the_panes_window_and_releases_on_eof() {
	let d = daemon("stdio");
	let (first, _) = connect(&d.socket, ClientKind::Window);
	offer(&first);
	let (second, _) = Client::connect_as(&d.socket, ClientKind::Window, "2").expect("second window");
	offer(&second);
	take_focus(&first);
	let pane = Script::connect_in(&d.socket, "2")
		.expect("script in the second window")
		.new_session("WSL", &Launch::default())
		.expect("a calling pane")
		.block;

	let mut child = browser_command(&d.socket)
		.arg("--stdio")
		.env("TERN_PANE", pane.to_string())
		.env("TERN_PANE_SOCKET", &d.socket)
		.stdin(Stdio::piped())
		.spawn()
		.expect("stdio bridge starts");
	let mut stdin = child.stdin.take().expect("piped stdin");
	let mut stdout = child.stdout.take().expect("piped stdout");
	let mut send = |frame: Value| {
		let bytes = wire::frame(frame.to_string().as_bytes()).expect("frame");
		wire::write_frame(&mut stdin, &bytes).expect("send frame");
	};
	let mut receive = || -> Value {
		let payload = wire::read_frame(&mut stdout).expect("receive frame");
		serde_json::from_slice(&payload).expect("JSON payload")
	};
	send(json!({ "hello": {} }));
	send(json!({ "id": 11, "browser": { "op": "blocks" } }));
	let (call, blocks) = next_call(&second);
	assert_eq!(blocks, json!({ "op": "blocks" }));
	second.answer_browser(call, String::from(r#"{"ok":{"blocks":[]}}"#));

	let open = json!({ "op": "open", "owner": pane, "url": "about:blank" });
	send(json!({ "id": 12, "browser": open }));
	let (call, op) = next_call(&second);
	assert_eq!(op, open);
	second.answer_browser(call, String::from(r#"{"ok":{"block":42}}"#));
	assert!(receive()["welcome"].is_object());
	assert_eq!(receive(), json!({ "id": 11, "browser": { "ok": { "blocks": [] } } }));
	assert_eq!(receive(), json!({ "id": 12, "browser": { "ok": { "block": 42 } } }));

	drop(stdin);
	let (call, release) = next_call(&second);
	assert_eq!(release, json!({ "op": "release", "block": 42 }));
	second.answer_browser(call, String::from(r#"{"ok":{}}"#));
	let output = child.wait_with_output().expect("stdio bridge ends");
	assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// Window `window` runs browser ops, and the daemon has heard it.
fn offer(window: &Client) {
	window.offer_browsers();
	window.inspect().expect("the daemon answers in order");
}

/// Window `window` takes focus, and the daemon has heard it.
fn take_focus(window: &Client) {
	window.focus(false);
	window.focus(true);
	window.inspect().expect("the daemon answers in order");
}

/// A `not_found` error answer.
fn browser_error_json() -> String {
	tern::daemon::browser_error("not_found", "no browser block 42 in this window")
}
