//! The status line the user set up for Antigravity's own interface
//! (`statusLine` in its settings), which agy doesn't run for other clients:
//! a shell command that gets the chat's state as JSON and prints a line.

use std::{
	path::Path,
	process::Command,
	time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::Value;
use stencil_thread::{Builder, Qos, Wake};
use tokio::task::AbortHandle;

use crate::osc::RESUME_TOKEN_ENV;

/// How long a run may take, and how many may fail in a row before it is left
/// alone, both as agy has it.
const TIMEOUT: Duration = Duration::from_secs(5);
const FAILURES: u8 = 30;
/// The most of its text that is shown.
const SHOWN: usize = 200;

/// Tells the command that Tern shows its line beside what the chat's bar has
/// already: the model, the mode, the folder and the plan's limits.
pub const MARK: &str = "TERN_STATUS_LINE";

/// The user's status line in one chat.
#[derive(Debug)]
pub struct StatusLine {
	/// The command, once the settings were read, if they have one.
	command: Option<String>,
	/// What they have, while they are read.
	setup:   Option<flume::Receiver<String>>,
	/// The least time from one look at the chat's state to the next.
	every:   Duration,
	/// When the next may be.
	next:    Instant,
	/// The chat wakes for it.
	due:     bool,
	run:     Option<Run>,
	/// What the last run was told.
	told:    Value,
	failed:  u8,
	/// What it says.
	text:    String,
}

/// A run of the command, which ends, with all it started, when this does.
#[derive(Debug)]
struct Run {
	said: flume::Receiver<Option<String>>,
	task: AbortHandle,
}

impl Drop for Run {
	fn drop(&mut self) {
		self.task.abort();
	}
}

#[derive(Deserialize)]
struct Settings {
	#[serde(rename = "statusLine")]
	status_line: Setup,
}

#[derive(Deserialize)]
#[serde(default)]
struct Setup {
	#[serde(rename = "type")]
	kind:    String,
	command: String,
	enabled: bool,
}

impl Default for Setup {
	fn default() -> Self {
		Self { kind: "command".to_owned(), command: String::new(), enabled: true }
	}
}

impl StatusLine {
	/// The one set up in `home`, if any is: its settings are read on a thread of
	/// their own, which then wakes the chat.
	pub fn load(home: &Path, wake: Wake) -> Self {
		let path = super::settings(home);
		let (tx, setup) = flume::bounded(1);
		let reading = Builder::new("acp-agy-status", Qos::Utility).spawn(move || {
			if let Some(command) = command(&path) {
				let _ = tx.send(command);
				wake.wake();
			}
		});
		Self {
			command: None,
			setup:   reading.is_ok().then_some(setup),
			every:   Duration::from_secs(1),
			next:    Instant::now(),
			due:     false,
			run:     None,
			told:    Value::Null,
			failed:  0,
			text:    String::new(),
		}
	}

	/// What it last said, empty for nothing.
	pub fn text(&self) -> &str {
		&self.text
	}

	/// Runs it in `cwd` if `state` has something new to tell it. That is only
	/// looked at so often: `wake` comes again when it was too soon.
	pub fn update(&mut self, state: impl FnOnce() -> Value, cwd: &Path, wake: Wake) {
		let Some(command) = &self.command else {
			return;
		};
		if self.run.is_some() || self.failed >= FAILURES {
			return;
		}
		let now = Instant::now();
		if now < self.next {
			if !self.due {
				self.due = true;
				let next = self.next;
				stencil_os::io(Qos::Utility).spawn(async move {
					tokio::time::sleep_until(next.into()).await;
					wake.wake();
				});
			}
			return;
		}
		self.due = false;
		self.next = now + self.every;
		let state = state();
		if state == self.told {
			return;
		}
		let command = shell(command, cwd);
		// Shells read it by the line.
		let input = format!("{state}\n");
		self.told = state;
		let (tx, said) = flume::bounded(1);
		let task = stencil_os::io(Qos::Utility).spawn(async move {
			let _ = tx.send(run(command, input).await);
			wake.wake();
		});
		self.run = Some(Run { said, task: task.abort_handle() });
	}

	/// Takes what the last run said; whether that changed the line.
	pub fn take(&mut self) -> bool {
		if let Some(setup) = &self.setup {
			match setup.try_recv() {
				Ok(command) => self.command = Some(command),
				Err(flume::TryRecvError::Empty) => return false,
				Err(flume::TryRecvError::Disconnected) => {},
			}
			self.setup = None;
		}
		let Some(run) = &self.run else {
			return false;
		};
		let said = match run.said.try_recv() {
			Ok(said) => said,
			Err(flume::TryRecvError::Empty) => return false,
			Err(flume::TryRecvError::Disconnected) => None,
		};
		self.run = None;
		let Some(text) = said else {
			self.failed += 1;
			return false;
		};
		self.failed = 0;
		let changed = text != self.text;
		self.text = text;
		changed
	}
}

/// The command that the settings at `path` have for it, unless it is off.
fn command(path: &Path) -> Option<String> {
	let bytes = std::fs::read(path).ok()?;
	let Settings { status_line: Setup { kind, command, enabled } } =
		serde_json::from_slice(&bytes).ok()?;
	(enabled && kind == "command" && !command.trim().is_empty()).then_some(command)
}

fn shell(command: &str, cwd: &Path) -> Command {
	#[cfg(unix)]
	let mut shell = {
		let mut shell = Command::new("/bin/sh");
		shell.args(["-c", command]);
		shell
	};
	#[cfg(windows)]
	let mut shell = {
		use std::os::windows::process::CommandExt as _;
		let mut shell = Command::new("cmd");
		// The outer quotes are the ones `/s` takes off, whatever is inside.
		shell.raw_arg(format!("/s /c \"{command}\""));
		shell
	};
	// The token is the pane's, as in [`stencil_acp::launch::Spec::command`].
	shell
		.current_dir(cwd)
		.env(MARK, "1")
		.env_remove(RESUME_TOKEN_ENV);
	shell
}

async fn run(command: Command, input: String) -> Option<String> {
	let bytes = super::quota::answer(command, input.as_bytes(), TIMEOUT).await?;
	Some(plain(&String::from_utf8_lossy(&bytes)))
}

/// `text` as one line: without escape sequences, line breaks and the runs of
/// blanks that put a part at the terminal's other edge.
fn plain(text: &str) -> String {
	let bare = stencil_notebook::ansi::strip(text);
	let words = bare
		.split(|c: char| c.is_whitespace() || c.is_control())
		.filter(|word| !word.is_empty());
	let mut line = words.collect::<Vec<_>>().join(" ");
	line.truncate(line.floor_char_boundary(SHOWN));
	line
}

#[cfg(all(test, unix))]
mod tests {
	use serde_json::json;

	use super::*;

	/// The status line of a chat whose agy has `status_line` in its settings.
	fn set_up(status_line: &Value) -> StatusLine {
		let home = tempfile::tempdir().expect("home");
		let file = super::super::settings(home.path());
		std::fs::create_dir_all(file.parent().expect("a folder")).expect("the folder");
		let settings = json!({"model": "gemini-4-neon", "statusLine": status_line});
		std::fs::write(file, settings.to_string()).expect("the settings");
		let mut line = StatusLine::load(home.path(), Wake::Noop);
		line.every = Duration::ZERO;
		until("the settings", || {
			line.take();
			line.setup.is_none()
		});
		line
	}

	fn until(what: &str, mut done: impl FnMut() -> bool) {
		let deadline = Instant::now() + Duration::from_secs(20);
		while !done() {
			assert!(Instant::now() < deadline, "no {what}");
			std::thread::sleep(Duration::from_millis(1));
		}
	}

	/// Tells `line` of `state`; whether it ran, and if that changed what it
	/// says.
	fn told(line: &mut StatusLine, state: &Value) -> Option<bool> {
		let (tx, woken) = flume::unbounded();
		line.update(|| state.clone(), Path::new("/"), Wake::Channel(tx));
		line.run.as_ref()?;
		woken
			.recv_timeout(Duration::from_secs(20))
			.expect("the run ended");
		let changed = line.take();
		assert!(line.run.is_none(), "the next may start");
		Some(changed)
	}

	#[test]
	fn a_status_line_gets_the_chats_state_and_shows_as_one_plain_line() {
		// The text, its link and its second line; the folder it runs in.
		let command =
			"read -r state && printf '\\033[1;32m%s\\033[0m   \\033(B   \
			 \\033]8;;http://x\\033\\\\mem 10\\033]8;;\\007\\n%s %s' \"$state\" \"$PWD\" \
			 \"$TERN_STATUS_LINE\"";
		let mut line = set_up(&json!({"type": "command", "command": command}));
		assert_eq!(line.text(), "");
		let idle = json!({"agent_state": "idle"});
		assert_eq!(told(&mut line, &idle), Some(true));
		assert_eq!(line.text(), r#"{"agent_state":"idle"} mem 10 / 1"#);
		assert_eq!(told(&mut line, &idle), None, "nothing new");
		assert_eq!(told(&mut line, &json!({"agent_state": "working"})), Some(true));
		assert!(line.text().contains("working"), "{}", line.text());
	}

	#[test]
	fn a_status_line_that_fails_keeps_what_it_said_until_it_is_left_alone() {
		let command = "read -r state; [ \"$state\" = true ] && echo fine";
		let mut line = set_up(&json!({"command": command}));
		let fail = |line: &mut StatusLine, times: u8| {
			for state in 0..times {
				assert_eq!(told(line, &json!(state)), Some(false), "{state}");
			}
		};
		fail(&mut line, FAILURES - 1);
		assert_eq!(told(&mut line, &json!(true)), Some(true));
		fail(&mut line, FAILURES);
		assert_eq!(line.text(), "fine");
		line.update(|| unreachable!("it was given up"), Path::new("/"), Wake::Noop);
	}

	#[test]
	fn a_chats_state_is_looked_at_once_a_while() {
		let mut line = set_up(&json!({"command": "echo hi"}));
		line.every = Duration::from_millis(200);
		assert_eq!(told(&mut line, &json!(1)), Some(true));
		let (tx, woken) = flume::unbounded();
		for _ in 0..3 {
			line.update(|| unreachable!("too soon"), Path::new("/"), Wake::Channel(tx.clone()));
		}
		woken
			.recv_timeout(Duration::from_secs(20))
			.expect("the next look");
		assert_eq!(told(&mut line, &json!(2)), Some(false));
		assert!(woken.is_empty(), "one wake for all of them");
	}

	#[test]
	fn a_status_line_ends_with_its_chat_and_gets_no_credential() {
		let dir = tempfile::tempdir().expect("a folder");
		let mut line = set_up(&json!({"command": "sleep 60 & echo $! > pid; wait"}));
		line.update(|| json!(1), dir.path(), Wake::Noop);
		let mut pid = None;
		until("a child", || {
			let written = std::fs::read_to_string(dir.path().join("pid")).unwrap_or_default();
			pid = written.trim().parse().ok();
			pid.is_some()
		});
		drop(line);
		until("end of it", || !stencil_os::process::alive(pid.expect("its pid")));

		let shell = shell("env", dir.path());
		assert!(
			shell
				.get_envs()
				.any(|(name, value)| name == RESUME_TOKEN_ENV && value.is_none())
		);
	}

	#[test]
	fn only_a_status_line_that_is_on_runs() {
		for off in [
			json!({"command": "echo hi", "enabled": false}),
			json!({"command": "echo hi", "type": "other"}),
			json!({"command": " "}),
			json!({"padding": 1}),
			json!(true),
		] {
			assert!(set_up(&off).command.is_none(), "{off}");
		}
	}
}
