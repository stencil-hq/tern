//! Writes the player's fixture recording (`fixtures/tern.ompcast`, or the
//! path given; the live clip viewer's mock serves a copy of it): an
//! uncompressed `.ompcast` v2 clip of a 100×30 pane, about 20 s long. A
//! keyframe of a shell at its prompt, then timed output: `ls --color`, a
//! build whose progress bar redraws with `\r`, a program showing a TSP flow
//! surface (a card with a Markdown table, after its `hello`), a resize, a
//! byte that is not UTF-8 (an `x` event) and a last prompt.
//!
//! ```text
//! cargo run -p tern-player --example fixture [-- PATH]
//! ```

use std::{fmt::Write as _, path::PathBuf, process::ExitCode};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use stencil_term::{Config, Screen};

/// The recording's grid.
const COLS: u16 = 100;
/// The recording's grid.
const ROWS: u16 = 30;
/// Where the player's examples find it.
const OUT: &str = "fixtures/tern.ompcast";
/// The shell's prompt, marked as a shell integration marks it (OSC 133:
/// prompt start, input start).
const PROMPT: &str =
	"\x1b]133;A\x07\x1b[1;36m~/stencil\x1b[0m \x1b[35mmain\x1b[0m \x1b[1;32m❯\x1b[0m \x1b]133;B\x07";
/// A command's output starts (OSC 133 C).
const OUTPUT: &str = "\r\n\x1b]133;C\x07";
/// A command finished with status 0 (OSC 133 D).
const DONE: &str = "\x1b]133;D;0\x07";
/// Milliseconds between typed characters.
const TYPING: u64 = 70;

/// The clip being written: its event lines.
struct Clip {
	/// Event lines, in order.
	lines: Vec<String>,
}

impl Clip {
	/// An `o` event: `text` written at `ms`.
	fn out(&mut self, ms: u64, text: &str) {
		self.lines.push(json!([ms, "o", text]).to_string());
	}

	/// An `x` event: `bytes` (not UTF-8) written at `ms`.
	fn raw(&mut self, ms: u64, bytes: &[u8]) {
		self
			.lines
			.push(json!([ms, "x", STANDARD.encode(bytes)]).to_string());
	}

	/// An `r` event: the pane resized at `ms`.
	fn resize(&mut self, ms: u64, cols: u16, rows: u16) {
		self.lines.push(json!([ms, "r", cols, rows]).to_string());
	}

	/// `command` typed from `ms` on, a key every [`TYPING`] ms, then
	/// Return; the ms its output starts at.
	fn typed(&mut self, ms: u64, command: &str) -> u64 {
		let mut at = ms;
		for c in command.chars() {
			self.out(at, c.encode_utf8(&mut [0; 4]));
			at += TYPING;
		}
		at += 2 * TYPING;
		self.out(at, OUTPUT);
		at + 40
	}
}

/// A TSP message, framed as the program writes it.
fn tsp(verb: &str, body: &Value) -> String {
	format!("\x1b_tsp;{verb};{body}\x1b\\")
}

fn main() -> ExitCode {
	let out = std::env::args()
		.nth(1)
		.map_or_else(|| stencil_checkout::crate_dir!().join(OUT), PathBuf::from);
	let mut clip = Clip { lines: Vec::new() };

	// The pane as recording started: a shell at its prompt.
	let mut screen = Screen::with_config(COLS, ROWS, Config { surfaces: true, ..Config::default() });
	screen.feed(b"Last login: Mon Nov 23 10:00:00 on ttys004\r\n");
	screen.feed(PROMPT.as_bytes());
	clip
		.lines
		.push(json!([0, "k", STANDARD.encode(screen.save_public())]).to_string());

	// ls --color
	let at = clip.typed(600, "ls --color");
	clip.out(
		at,
		"\x1b[1;34mapps\x1b[0m  \x1b[1;34mcrates\x1b[0m  \x1b[1;34mdocs\x1b[0m  Cargo.lock  \
		 Cargo.toml  \x1b[1;32mjustfile\x1b[0m  README.md  \x1b[1;36mtarget\x1b[0m -> \
		 /tmp/target\r\n",
	);
	clip.out(at + 60, &format!("{DONE}{PROMPT}"));

	// A build whose progress bar redraws in place.
	let at = clip.typed(2_200, "cargo build --release");
	let crates = ["stencil-math", "stencil-term", "stencil-ui", "stencil-termview"];
	for (i, name) in crates.iter().enumerate() {
		clip.out(at + 80 * i as u64, &format!("\x1b[1;32m   Compiling\x1b[0m {name} v0.1.0\r\n"));
	}
	let start = at + 400;
	let steps = 30;
	for step in 0..=steps {
		let width = 40;
		let done = width * step / steps;
		let mut bar = String::from("\r\x1b[1;36m    Building\x1b[0m [");
		bar.push_str(&"=".repeat(done));
		if done < width {
			bar.push('>');
			bar.push_str(&" ".repeat(width - done - 1));
		}
		let _ = write!(bar, "] {}/120: stencil-surface\x1b[K", 4 * step);
		clip.out(start + 120 * step as u64, &bar);
	}
	let finished = start + 120 * steps as u64 + 150;
	clip.out(
		finished,
		"\r\x1b[K\x1b[1;32m    Finished\x1b[0m `release` profile [optimized] target(s) in 3.61s\r\n",
	);
	clip.out(finished + 60, &format!("{DONE}{PROMPT}"));

	// A program showing a flow surface below its output.
	let at = clip.typed(8_200, "omp report");
	clip.out(
		at,
		&tsp("q", &json!({"q": "hello", "v": [1], "app": "omp", "ver": "14.2.0", "features": []})),
	);
	clip.out(at + 100, "Build finished. Report:\r\n");
	clip.out(at + 200, &tsp("o", &json!({"id": "s1", "mode": "flow"})));
	let table = "| crate | time | status |\n|---|---:|---|\n| stencil-term | 4.2 s | ok |\n| \
	             stencil-ui | 6.8 s | ok |\n| stencil-termview | 2.1 s | ok |\n| stencil-surface | \
	             5.4 s | 1 warning |";
	clip.out(
		at + 300,
		&tsp(
			"f",
			&json!({"sf": "s1", "s": 1, "ops": [["add", "main", "s1", null, {
				"id": "main", "k": "col", "c": [
					{"id": "m1", "k": "md", "p": {"text": "Checking the **release** build"}},
					{"id": "card", "k": "card", "p": {"head": "cargo build --release"}, "c": [
						{"id": "t", "k": "md", "p": {"text": table}}
					]}
				]
			}]]}),
		),
	);
	clip.out(
		at + 1_300,
		&tsp(
			"f",
			&json!({"sf": "s1", "s": 2, "ops": [["add", "m2", "main", null,
				{"id": "m2", "k": "md", "p": {"text": "All **42** tests pass."}}]]}),
		),
	);
	clip.out(at + 1_800, &tsp("x", &json!({"id": "s1", "keep": true})));
	clip.out(at + 2_000, &format!("\r\n{DONE}{PROMPT}"));

	// A byte that is not UTF-8 (Latin-1 é): an `x` event.
	let at = clip.typed(11_600, r"printf 'caf\xe9\n'");
	clip.raw(at + 60, b"caf\xe9\r\n");
	clip.out(at + 120, &format!("{DONE}{PROMPT}"));

	// The pane grows; the shell redraws its prompt.
	clip.resize(14_500, 110, 32);
	clip.out(14_520, &format!("\r\x1b[K{PROMPT}"));

	let at = clip.typed(15_500, "echo done");
	clip.out(at, "done\r\n");
	clip.out(at + 60, &format!("{DONE}{PROMPT}"));
	// The last prompt, redrawn at the end.
	clip.out(20_000, &format!("\r\x1b[K{PROMPT}"));

	let header = json!({
		"ompcast": 2,
		"cols": COLS,
		"rows": ROWS,
		"title": "~/stencil",
		"createdAt": "2026-11-23T10:00:00Z",
		"term": "tern 0.1.0",
	});
	let mut text = header.to_string();
	text.push('\n');
	for line in &clip.lines {
		text.push_str(line);
		text.push('\n');
	}
	if let Some(dir) = out.parent()
		&& let Err(e) = std::fs::create_dir_all(dir)
	{
		eprintln!("fixture: {}: {e}", dir.display());
		return ExitCode::FAILURE;
	}
	if let Err(e) = std::fs::write(&out, &text) {
		eprintln!("fixture: {}: {e}", out.display());
		return ExitCode::FAILURE;
	}
	println!("{}: {} events, {} bytes", out.display(), clip.lines.len(), text.len());
	ExitCode::SUCCESS
}
