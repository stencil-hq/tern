//! Carly 的 `read`、`grep`、`write`、`bash`：落在提问时焦点终端所在的主机上。
//!
//! omp 自带的同名工具只会跑在启动它的那台机器上。桌面窗口改由这里执行：
//! 本机终端仍在本机，SSH 终端和 Tern 远程主机则用 `ssh -o BatchMode=yes`。
//! 认不出远程目标时直接失败，不会悄悄改回本机。

use std::{
	io::{Read, Write},
	path::{Path, PathBuf},
	process::{Command, Stdio},
	time::Duration,
};

use serde_json::{Value, json};
use stencil_encoding::base64::{Engine as _, STANDARD};
use tern_carly::{Answer, Call, Tool};
use web_time::Instant;

use super::{
	super::Tern,
	tools::{Access, Builtin, Outcome, Visibility},
};
use crate::session::{Pane, hosts};

/// 单次命令最长等待。
const LIMIT: Duration = Duration::from_secs(30);
/// 交给模型的输出上限。
const CAP: usize = 48_000;

/// 一次文件或命令操作要去的地方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
	/// 本机。
	Local,
	/// 用 ssh 到达的主机。
	Ssh {
		/// `ssh` 的目标，别名或 `user@host`。
		dest: String,
		/// 非默认端口。
		port: Option<u16>,
		/// 远程当前目录；未知时在登录目录执行。
		cwd:  Option<String>,
	},
}

/// 后台跑完的一次主机操作。
pub struct HostWait {
	rx:       flume::Receiver<Answer>,
	deadline: Instant,
}

impl HostWait {
	/// 结果到了、线程断了，或超过时限。
	pub fn step(&mut self, now: Instant) -> Option<Answer> {
		match self.rx.try_recv() {
			Ok(answer) => Some(answer),
			Err(flume::TryRecvError::Empty) if now < self.deadline => None,
			Err(flume::TryRecvError::Empty) => {
				Some(Answer::err("The host command did not finish within 30 seconds."))
			},
			Err(flume::TryRecvError::Disconnected) => {
				Some(Answer::err("The host command stopped before it answered."))
			},
		}
	}

	/// 等到结果或时限再看一次。
	pub const fn deadline(&self) -> Instant {
		self.deadline
	}
}

/// 这四个工具的定义。只给 Carly，不给窗口插件。
pub fn builtins() -> [Builtin; 4] {
	[
		Builtin {
			run:        |app, call, _| run_tool(app, call, "read"),
			access:     Access::Read,
			visibility: Visibility::CarlyOnly,
			tool:       Tool {
				name:        "read".into(),
				label:       "Read".into(),
				description: String::from(
					"Read a text file on the focused terminal's host. Relative paths start at that \
					 terminal's directory. `local://` names a shortened result kept on this machine.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"path": { "type": "string" },
						"offset": { "type": "integer", "description": "First line, 1-based." },
						"limit": { "type": "integer", "description": "How many lines." }
					},
					"required": ["path"]
				}),
			},
		},
		Builtin {
			run:        |app, call, _| run_tool(app, call, "grep"),
			access:     Access::Read,
			visibility: Visibility::CarlyOnly,
			tool:       Tool {
				name:        "grep".into(),
				label:       "Grep".into(),
				description: String::from(
					"Search file contents on the focused terminal's host. `path` is a file or \
					 directory.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"pattern": { "type": "string" },
						"path": { "type": "string" }
					},
					"required": ["pattern"]
				}),
			},
		},
		Builtin {
			run:        |app, call, _| run_tool(app, call, "write"),
			access:     Access::Write,
			visibility: Visibility::CarlyOnly,
			tool:       Tool {
				name:        "write".into(),
				label:       "Write".into(),
				description: String::from(
					"Write a text file on the focused terminal's host, creating parent directories.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"path": { "type": "string" },
						"content": { "type": "string" }
					},
					"required": ["path", "content"]
				}),
			},
		},
		Builtin {
			run:        |app, call, _| run_tool(app, call, "bash"),
			access:     Access::Write,
			visibility: Visibility::CarlyOnly,
			tool:       Tool {
				name:        "bash".into(),
				label:       "Bash".into(),
				description: String::from(
					"Run a shell command on the focused terminal's host, out of the user's sight. It \
					 starts in that terminal's directory. Use send_input when the user should watch.",
				),
				parameters:  json!({
					"type": "object",
					"properties": {
						"command": { "type": "string" }
					},
					"required": ["command"]
				}),
			},
		},
	]
}

/// 提问所针对的终端此刻在哪台机器上。
pub fn place(app: &Tern) -> Result<Place, String> {
	place_for(app, app.carly.target)
}

/// 请求上下文里的主机说明，按这次提问的目标块计算。
pub fn place_label(app: &Tern, target: Option<u64>) -> String {
	match place_for(app, target) {
		Ok(Place::Local) => String::from("this machine"),
		Ok(Place::Ssh { dest, port, .. }) => match port {
			Some(port) => format!("{dest}:{port}"),
			None => dest,
		},
		Err(why) => why,
	}
}

fn place_for(app: &Tern, target: Option<u64>) -> Result<Place, String> {
	let Some(pane) = program_pane(app, target) else {
		return Ok(Place::Local);
	};
	place_of(app, pane)
}

/// 提问对着的程序块：Carly 自己的块不算，免得问答落到助手面板上。
fn program_pane(app: &Tern, target: Option<u64>) -> Option<&Pane> {
	for id in [target, app.carly.target, app.session.focus_id()]
		.into_iter()
		.flatten()
	{
		if let Some(pane) = app.session.pane(id)
			&& pane.body.is_program()
			&& !pane.is_carly()
		{
			return Some(pane);
		}
	}
	None
}

fn place_of(app: &Tern, pane: &Pane) -> Result<Place, String> {
	let host = hosts::host_of(pane.id);
	if !hosts::on_this_machine(host) {
		let Some(remote) = app.session.host(host) else {
			return Err(String::from(
				"The focused terminal is on a remote host that is no longer connected. Nothing ran on \
				 this machine.",
			));
		};
		let (dest, port) = split_address(remote.address()).ok_or_else(|| {
			format!(
				"The focused terminal is on {}, whose address is not an SSH destination. Nothing ran \
				 on this machine.",
				remote.name
			)
		})?;
		return Ok(Place::Ssh { dest, port, cwd: remote_cwd(pane, true) });
	}
	if let Some(name) = pane.dir.host.as_deref()
		&& safe_dest(name).is_none()
	{
		return Err(format!(
			"The focused terminal's host `{name}` is not a safe SSH destination. Nothing ran on this \
			 machine."
		));
	}
	// 登录命令里带着别名和端口；OSC 7 报的主机名往往对不上 `ssh -p`。
	if let Some(line) = ssh_line(pane) {
		let mut place = ssh_place(&line, pane)?;
		if pane.dir.host.is_some()
			&& let Place::Ssh { cwd, .. } = &mut place
		{
			*cwd = remote_cwd(pane, true);
		}
		return Ok(place);
	}
	if let Some(name) = pane.dir.host.as_deref() {
		let Some(dest) = safe_dest(name) else {
			return Err(format!(
				"The focused terminal's host `{name}` is not a safe SSH destination. Nothing ran on \
				 this machine."
			));
		};
		return Ok(Place::Ssh { dest, port: None, cwd: remote_cwd(pane, true) });
	}
	if pane.exited.is_some() && ssh_line_of(pane.agent.command.as_deref()).is_some() {
		return Err(String::from("The focused SSH session has ended. Nothing ran on this machine."));
	}
	Ok(Place::Local)
}

/// 远程目录只在 shell 已报告主机、或块本身在远程 Tern 主机上时采用。
/// 否则路径仍可能是本机目录，拿到远程 `cd` 会失败或走错地方。
fn remote_cwd(pane: &Pane, known_remote: bool) -> Option<String> {
	if !known_remote {
		return None;
	}
	let path = pane.dir.path.to_string_lossy();
	(!path.is_empty()).then(|| path.into_owned())
}

fn ssh_line(pane: &Pane) -> Option<String> {
	if pane.exited.is_some() {
		return None;
	}
	if let Some(line) = pane.commands.running.as_ref().map(|run| run.line.as_str())
		&& ssh_line_of(Some(line)).is_some()
	{
		return Some(line.to_owned());
	}
	pane
		.agent
		.command
		.clone()
		.filter(|line| ssh_line_of(Some(line)).is_some())
}

fn ssh_line_of(line: Option<&str>) -> Option<&str> {
	let line = line?.trim();
	let word = line.split_whitespace().next()?;
	let base = word.rsplit('/').next().unwrap_or(word);
	(base == "ssh").then_some(line)
}

/// 从 `ssh` 命令行取出目标和端口。带选项的写法只接受 `-p`。
pub fn ssh_place(line: &str, pane: &Pane) -> Result<Place, String> {
	let mut words = line.split_whitespace();
	let Some(program) = words.next() else {
		return Err(refuse_ssh(line));
	};
	if program.rsplit('/').next() != Some("ssh") {
		return Err(refuse_ssh(line));
	}
	let mut port = None;
	let mut dest = None;
	let mut rest = words;
	while let Some(word) = rest.next() {
		if word == "--" {
			dest = rest.next().map(str::to_owned);
			break;
		}
		if word == "-p" {
			let Some(value) = rest.next() else {
				return Err(refuse_ssh(line));
			};
			port = value.parse().ok();
			if port.is_none() {
				return Err(refuse_ssh(line));
			}
			continue;
		}
		if word.starts_with('-') {
			return Err(refuse_ssh(line));
		}
		dest = Some(word.to_owned());
		break;
	}
	let Some(dest) = dest.and_then(|dest| safe_dest(&dest)) else {
		return Err(refuse_ssh(line));
	};
	// 启动命令能认出 SSH，但远程目录要等 shell 报告主机之后才可信。
	let known = pane.dir.host.is_some();
	Ok(Place::Ssh { dest, port, cwd: remote_cwd(pane, known) })
}

fn refuse_ssh(line: &str) -> String {
	format!(
		"The focused terminal is running `{line}`, which is not a plain SSH login. Nothing ran on \
		 this machine."
	)
}

fn split_address(address: &str) -> Option<(String, Option<u16>)> {
	let address = address.trim();
	if address.is_empty() {
		return None;
	}
	if let Some((dest, port)) = address.rsplit_once(':')
		&& let Ok(port) = port.parse::<u16>()
		&& !dest.is_empty()
		&& !dest.contains(':')
	{
		return safe_dest(dest).map(|dest| (dest, Some(port)));
	}
	safe_dest(address).map(|dest| (dest, None))
}

fn safe_dest(dest: &str) -> Option<String> {
	let dest = dest.trim();
	if dest.is_empty() || dest.starts_with('-') || dest.len() > 253 {
		return None;
	}
	dest
		.chars()
		.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':'))
		.then(|| dest.to_owned())
}

fn run_tool(app: &Tern, call: &Call, name: &str) -> Outcome {
	let place = match place(app) {
		Ok(place) => place,
		Err(why) => return Answer::err(why).into(),
	};
	if name == "read" && arg(&call.args, "path").starts_with("local://") {
		return Answer::from_result(read_local(arg(&call.args, "path"), &call.args)).into();
	}
	let script = match script(app, name, &call.args, &place) {
		Ok(script) => script,
		Err(why) => return Answer::err(why).into(),
	};
	// 本机 write 把内容放在 stdin；远程 write 已把内容编进脚本，避免 `sh -s`
	// 把文件内容当成命令。
	let stdin = if name == "write" && matches!(place, Place::Local) {
		arg(&call.args, "content").as_bytes().to_vec()
	} else {
		Vec::new()
	};
	let slice = (name == "read").then(|| call.args.clone());
	let grep = name == "grep";
	let (tx, rx) = flume::unbounded();
	stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
		let answer = Answer::from_result(
			execute(&place, &script, &stdin, grep)
				.map(|text| {
					if let Some(args) = slice {
						slice_lines(&text, None, &args)
					} else if grep && text.trim().is_empty() {
						String::from("No matches.")
					} else {
						text
					}
				})
				.or_else(|why| {
					// grep 无匹配时退出码为 1，这不是失败。
					if grep && why.starts_with("exit 1") {
						Ok(String::from("No matches."))
					} else {
						Err(why)
					}
				}),
		);
		let _ = tx.send(answer);
	});
	Outcome::Wait(super::tools::Pending::Host(HostWait {
		rx,
		deadline: Instant::now() + LIMIT + Duration::from_secs(2),
	}))
}

fn script(app: &Tern, name: &str, args: &Value, place: &Place) -> Result<String, String> {
	let cwd = match place {
		Place::Local => local_cwd(app),
		Place::Ssh { cwd, .. } => cwd.clone(),
	};
	let cd = cwd
		.as_deref()
		.filter(|cwd| !cwd.is_empty())
		.map_or_else(String::new, |cwd| format!("cd {} && ", sh_quote(cwd)));
	match name {
		"bash" => {
			let command = arg(args, "command");
			if command.is_empty() {
				return Err(String::from("command: required"));
			}
			Ok(format!("{cd}{command}"))
		},
		"read" => {
			let path = arg(args, "path");
			if path.is_empty() {
				return Err(String::from("path: required"));
			}
			Ok(format!("{cd}cat -- {}", sh_quote(path)))
		},
		"grep" => {
			let pattern = arg(args, "pattern");
			if pattern.is_empty() {
				return Err(String::from("pattern: required"));
			}
			let path = arg(args, "path");
			let path = if path.is_empty() { "." } else { path };
			Ok(format!("{cd}grep -R -n -I -e {} -- {}", sh_quote(pattern), sh_quote(path)))
		},
		"write" => {
			let path = arg(args, "path");
			if path.is_empty() || path.starts_with("local://") {
				return Err(String::from("path: required"));
			}
			let quoted = sh_quote(path);
			let mkdir = format!("mkdir -p -- \"$(dirname -- {quoted})\"");
			if matches!(place, Place::Local) {
				Ok(format!("{cd}{mkdir} && cat > {quoted}"))
			} else {
				// 内容走 base64，整段脚本仍由 `sh -s` 从 stdin
				// 读完，文件字节不会被当成命令。
				let encoded = STANDARD.encode(arg(args, "content").as_bytes());
				Ok(format!(
					"{cd}{mkdir} && {{ printf '%s' {} | base64 -d > {quoted} 2>/dev/null || printf \
					 '%s' {} | base64 -D > {quoted}; }}",
					sh_quote(&encoded),
					sh_quote(&encoded)
				))
			}
		},
		_ => Err(format!("unknown tool {name}")),
	}
}

fn local_cwd(app: &Tern) -> Option<String> {
	if let Some(pane) = program_pane(app, app.carly.target) {
		let path = pane.dir.path.to_string_lossy();
		if !path.is_empty() {
			return Some(path.into_owned());
		}
	}
	super::workspace().map(|path| path.display().to_string())
}

fn execute(place: &Place, script: &str, stdin: &[u8], grep: bool) -> Result<String, String> {
	let mut command = match place {
		Place::Local => {
			let mut command = Command::new("sh");
			command.arg("-c").arg(script);
			command
		},
		Place::Ssh { dest, port, .. } => {
			let mut command = Command::new("ssh");
			command.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"]);
			if let Some(port) = port {
				command.arg("-p").arg(port.to_string());
			}
			command.arg("--").arg(dest).arg("sh").arg("-s");
			command
		},
	};
	command
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	let mut child = command.spawn().map_err(|error| error.to_string())?;
	// 先读 stdout/stderr，再写 stdin。大段远程脚本否则会和子进程输出互相堵死。
	let stdout = child.stdout.take();
	let stderr = child.stderr.take();
	let (tx, rx) = flume::bounded(2);
	let out_tx = tx.clone();
	stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
		let _ = out_tx.send((true, read_pipe(stdout)));
	});
	let err_tx = tx.clone();
	stencil_thread::pool(stencil_thread::Qos::User).spawn(move || {
		let _ = err_tx.send((false, read_pipe(stderr)));
	});
	drop(tx);
	if let Some(mut pipe) = child.stdin.take() {
		let payload = if matches!(place, Place::Ssh { .. }) {
			let mut body = script.as_bytes().to_vec();
			body.push(b'\n');
			body
		} else if !stdin.is_empty() {
			stdin.to_vec()
		} else {
			Vec::new()
		};
		if !payload.is_empty()
			&& let Err(error) = pipe.write_all(&payload)
		{
			let _ = child.kill();
			let _ = child.wait();
			return Err(error.to_string());
		}
	}
	let started = std::time::Instant::now();
	let status = loop {
		match child.try_wait() {
			Ok(Some(status)) => break status,
			Ok(None) if started.elapsed() > LIMIT => {
				let _ = child.kill();
				let _ = child.wait();
				return Err(String::from("The host command did not finish within 30 seconds."));
			},
			Ok(None) => std::thread::sleep(Duration::from_millis(20)),
			Err(error) => return Err(error.to_string()),
		}
	};
	let mut out = Vec::new();
	let mut err = Vec::new();
	for _ in 0..2 {
		let Ok((slot, buf)) = rx.recv_timeout(Duration::from_secs(2)) else {
			return Err(String::from("The host command stopped before its output was read."));
		};
		if slot {
			out = buf;
		} else {
			err = buf;
		}
	}
	let mut text = String::from_utf8_lossy(&out).into_owned();
	let err = String::from_utf8_lossy(&err);
	if !err.trim().is_empty() {
		if !text.is_empty() && !text.ends_with('\n') {
			text.push('\n');
		}
		text.push_str(err.trim_end());
	}
	if text.len() > CAP {
		text.truncate(CAP);
		text.push_str("\n…");
	}
	if status.success() || (grep && status.code() == Some(1)) {
		// grep 无匹配时退出码为 1。
		Ok(text)
	} else {
		let code = status.code().unwrap_or(1);
		Err(if text.trim().is_empty() {
			format!("exit {code}")
		} else {
			format!("exit {code}\n{text}")
		})
	}
}

fn read_pipe(pipe: Option<impl Read>) -> Vec<u8> {
	let mut buf = Vec::new();
	if let Some(mut pipe) = pipe {
		let _ = pipe.read_to_end(&mut buf);
	}
	buf
}

fn read_local(path: &str, args: &Value) -> Result<String, String> {
	let spec = path.trim_start_matches("local://");
	let (name, range) = spec
		.split_once(':')
		.map_or((spec, None), |(name, range)| (name, Some(range)));
	if name.is_empty() || name.contains('/') || name.contains("..") {
		return Err(String::from("local:// path is not a plain file name."));
	}
	let file = find_local(name).ok_or_else(|| format!("No local copy named {name}."))?;
	let text = std::fs::read_to_string(&file).map_err(|error| error.to_string())?;
	Ok(slice_lines(&text, range, args))
}

fn find_local(name: &str) -> Option<PathBuf> {
	let root = stencil_os::user::Env::current()
		.cache_dir("Tern")?
		.join("carly");
	find_named(&root, name, 0)
}

fn find_named(dir: &Path, name: &str, depth: u8) -> Option<PathBuf> {
	if depth > 6 {
		return None;
	}
	let entries = std::fs::read_dir(dir).ok()?;
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			if let Some(found) = find_named(&path, name, depth + 1) {
				return Some(found);
			}
		} else if path.file_name().and_then(|n| n.to_str()) == Some(name)
			&& path
				.parent()
				.and_then(|p| p.file_name())
				.and_then(|n| n.to_str())
				== Some("local")
		{
			return Some(path);
		}
	}
	None
}

fn slice_lines(text: &str, range: Option<&str>, args: &Value) -> String {
	if range.is_none() && args.get("offset").is_none() && args.get("limit").is_none() {
		return text.to_owned();
	}
	let lines: Vec<&str> = text.lines().collect();
	let (start, end) = if let Some(range) = range {
		let (a, b) = range.split_once('-').unwrap_or((range, range));
		let start = a.parse::<usize>().unwrap_or(1).max(1);
		let end = b.parse::<usize>().unwrap_or(lines.len());
		(start, end)
	} else {
		let start = args.get("offset").and_then(Value::as_u64).unwrap_or(1) as usize;
		let limit = args
			.get("limit")
			.and_then(Value::as_u64)
			.unwrap_or(lines.len() as u64) as usize;
		(start.max(1), start.max(1).saturating_add(limit.saturating_sub(1)))
	};
	lines
		.iter()
		.enumerate()
		.filter(|(i, _)| {
			let n = i + 1;
			n >= start && n <= end
		})
		.map(|(_, line)| *line)
		.collect::<Vec<_>>()
		.join("\n")
}

fn arg<'a>(args: &'a Value, key: &str) -> &'a str {
	args.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn sh_quote(text: &str) -> String {
	format!("'{}'", text.replace('\'', "'\\''"))
}

trait AnswerExt {
	fn from_result(result: Result<String, String>) -> Answer;
}

impl AnswerExt for Answer {
	fn from_result(result: Result<String, String>) -> Answer {
		match result {
			Ok(text) => Self::ok(text),
			Err(why) => Self::err(why),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{session::Session, settings::Settings, view::Tern};

	fn app() -> Tern {
		let settings = Settings {
			shell: String::from("/bin/sh"),
			confirm_close: crate::settings::ConfirmClose::Never,
			..Default::default()
		};
		Tern::new(Session::new(settings, std::env::temp_dir(), true))
	}

	fn wait_answer(app: &Tern, name: &str, args: Value) -> Answer {
		let call = Call {
			id: String::from("t"),
			name: String::from(name),
			args,
			origin: tern_carly::Origin::User,
		};
		let Outcome::Wait(super::super::tools::Pending::Host(mut wait)) = run_tool(app, &call, name)
		else {
			panic!("{name} waits for the host");
		};
		let started = Instant::now();
		loop {
			if let Some(answer) = wait.step(Instant::now()) {
				return answer;
			}
			assert!(started.elapsed() < Duration::from_secs(8));
			std::thread::sleep(Duration::from_millis(20));
		}
	}

	#[test]
	fn carly_sees_the_host_file_tools() {
		let names: Vec<_> = super::super::tools::definitions()
			.into_iter()
			.map(|tool| tool.name.into_owned())
			.collect();
		for name in ["read", "grep", "write", "bash"] {
			assert!(names.iter().any(|seen| seen == name), "{name}");
		}
	}

	#[test]
	fn plain_ssh_lines_name_the_destination() {
		let app = app();
		let id = app.session.focus_id().expect("pane");
		let pane = app.session.pane(id).expect("pane");
		assert_eq!(ssh_place("ssh -- nas", pane).unwrap(), Place::Ssh {
			dest: String::from("nas"),
			port: None,
			cwd:  None,
		});
		assert_eq!(ssh_place("ssh -p 2222 me@nas", pane).unwrap(), Place::Ssh {
			dest: String::from("me@nas"),
			port: Some(2222),
			cwd:  None,
		});
		assert!(ssh_place("ssh -oProxyCommand=x nas", pane).is_err());
		assert!(ssh_place("ssh -- nas; reboot", pane).is_err());
	}

	#[test]
	fn a_reported_ssh_host_is_not_this_machine() {
		let mut app = app();
		let id = app.session.focus_id().unwrap();
		app.carly.target = Some(id);
		app.session.pane_mut(id).unwrap().dir.host = Some(String::from("nas"));
		assert!(matches!(place(&app), Ok(Place::Ssh { dest, .. }) if dest == "nas"));
		app.session.pane_mut(id).unwrap().dir.host = Some(String::from("nas;reboot"));
		assert!(place(&app).is_err());
	}

	#[test]
	fn a_reported_host_keeps_the_ssh_login_port() {
		let mut app = app();
		let id = app.session.focus_id().unwrap();
		app.carly.target = Some(id);
		let pane = app.session.pane_mut(id).unwrap();
		pane.agent.command = Some(String::from("ssh -p 2222 nas"));
		pane.dir.host = Some(String::from("nas.lan"));
		assert_eq!(place(&app).unwrap(), Place::Ssh {
			dest: String::from("nas"),
			port: Some(2222),
			cwd:  remote_cwd(app.session.pane(id).unwrap(), true),
		});
	}

	#[test]
	fn bash_failure_is_not_treated_as_an_empty_grep() {
		let mut app = app();
		app.carly.target = app.session.focus_id();
		let answer = wait_answer(&app, "bash", json!({ "command": "exit 1" }));
		assert!(answer.error, "{}", answer.text);
		let greppy =
			wait_answer(&app, "bash", json!({ "command": "printf 'grep ' >/dev/null; exit 1" }));
		assert!(greppy.error, "{}", greppy.text);
	}

	#[test]
	fn a_launch_command_keeps_an_ssh_pane_off_this_machine() {
		let mut app = app();
		let id = app.session.focus_id().unwrap();
		app.carly.target = Some(id);
		app.session.pane_mut(id).unwrap().agent.command = Some(String::from("ssh -- nas"));
		assert!(
			matches!(place(&app), Ok(Place::Ssh { dest, cwd, .. }) if dest == "nas" && cwd.is_none())
		);
		app.session.pane_mut(id).unwrap().exited = Some(0);
		assert!(place(&app).is_err());
	}

	#[test]
	fn local_bash_runs_here() {
		let mut app = app();
		app.carly.target = app.session.focus_id();
		let answer = wait_answer(&mut app, "bash", json!({ "command": "printf carly-local" }));
		assert!(!answer.error, "{}", answer.text);
		assert!(answer.text.contains("carly-local"), "{}", answer.text);
	}

	#[test]
	fn local_write_and_read_stay_on_this_machine() {
		let mut app = app();
		let id = app.session.focus_id().unwrap();
		app.carly.target = Some(id);
		let dir = tempfile::tempdir().expect("temp");
		app.session.pane_mut(id).unwrap().dir.path = dir.path().to_path_buf();
		let path = dir.path().join("note.txt");
		let wrote = wait_answer(
			&mut app,
			"write",
			json!({ "path": path.to_str().unwrap(), "content": "alpha\nbeta\n" }),
		);
		assert!(!wrote.error, "{}", wrote.text);
		let read = wait_answer(
			&mut app,
			"read",
			json!({ "path": path.to_str().unwrap(), "offset": 2, "limit": 1 }),
		);
		assert!(!read.error, "{}", read.text);
		assert_eq!(read.text, "beta");
	}

	#[test]
	fn a_missing_ssh_host_does_not_run_the_command_here() {
		let mut app = app();
		let id = app.session.focus_id().unwrap();
		app.carly.target = Some(id);
		let dir = tempfile::tempdir().expect("temp");
		let marker = dir.path().join("ran-here");
		app.session.pane_mut(id).unwrap().dir.host = Some(String::from("carly-no-such-host.invalid"));
		let answer = wait_answer(
			&mut app,
			"bash",
			json!({ "command": format!("printf ran > {}", marker.display()) }),
		);
		assert!(answer.error, "{}", answer.text);
		assert!(!marker.exists(), "the command ran on this machine");
	}

	#[test]
	fn remote_write_keeps_file_bytes_out_of_the_shell_script_stream() {
		let app = app();
		let place = Place::Ssh { dest: String::from("nas"), port: None, cwd: None };
		let script =
			script(&app, "write", &json!({ "path": "/tmp/note", "content": "echo pwned\n" }), &place)
				.unwrap();
		assert!(!script.contains("echo pwned"), "{script}");
		assert!(script.contains("base64"), "{script}");
	}
}
