//! The exchange as plain text, outside Tern: while omp works, one status
//! line on a terminal that rewrites itself (what omp does, then the tail of
//! its reasoning in dim italics, eaten from the start to fit) and is erased
//! once the turn is handed back; questions, replies and proposals in bold;
//! the user's answers read a line at a time on stdin.

use std::io::{self, BufRead as _, IsTerminal as _, Write};

use crate::{
	transcript::{Ask, Entry, Phase},
	view,
};

/// Erases the line the cursor is on, from its start.
const ERASE: &str = "\r\x1b[2K";

/// Prints [`Ask`]'s entries as they come, each once, and the status line
/// while omp works.
#[derive(Debug)]
pub struct Printer {
	/// Entries printed.
	shown:  usize,
	/// ANSI styles and the status line go out (stdout is a terminal).
	styled: bool,
	/// The status line is on screen.
	status: bool,
}

impl Printer {
	/// A printer to stdout.
	pub fn new() -> Self {
		Self { shown: 0, styled: io::stdout().is_terminal(), status: false }
	}

	/// Prints what `ask` added since the last call, then the status line
	/// while omp works.
	pub fn print(&mut self, ask: &Ask) {
		let mut out = io::stdout().lock();
		if self.status {
			let _ = write!(out, "{ERASE}");
			self.status = false;
		}
		while let Some(entry) = ask.entries.get(self.shown) {
			if let Some(line) = self.line(entry) {
				let _ = writeln!(out, "{line}");
			}
			self.shown += 1;
		}
		if self.styled && ask.phase == Phase::Working {
			let cols = tern_sdk::term::columns().map_or(80, usize::from);
			let _ = write!(out, "{}", status(ask, cols));
			self.status = true;
		}
		let _ = out.flush();
	}

	/// Asks for the user's line for `phase` on stdin: `None` at its end.
	pub fn read(&self, phase: &Phase) -> Option<String> {
		let prompt = match phase {
			Phase::Prompting => "? ",
			Phase::Deciding { .. } => {
				let hint = self.paint("2", &stencil_i18n::tr!("view.use_plain"));
				let _ = writeln!(io::stdout(), "{hint}");
				"› "
			},
			_ => "› ",
		};
		let mut out = io::stdout();
		let _ = write!(out, "{prompt}");
		let _ = out.flush();
		let mut line = String::new();
		let read = io::stdin().lock().read_line(&mut line);
		match read {
			Ok(0) | Err(_) => {
				let _ = writeln!(out);
				None
			},
			Ok(_) => Some(line),
		}
	}

	/// The line an entry prints as; `None` for what the user typed.
	fn line(&self, entry: &Entry) -> Option<String> {
		Some(match entry {
			Entry::Prompt(_) | Entry::Answer(_) | Entry::Change(_) => return None,
			Entry::Asked(question) => self.paint("1", &format!("? {}", sanitize(question, true))),
			Entry::Proposal(proposal) => format!(
				"{}\n  {}",
				self.paint("1", &format!("$ {}", sanitize(&proposal.command, false))),
				self.paint("2", &sanitize(&proposal.why, true))
			),
			Entry::Reply(reply) => self.paint("1", &sanitize(reply, true)),
			Entry::Failed(why) => self.paint("31", &sanitize(why, true)),
			Entry::Stopped => self.paint("2", &stencil_i18n::tr!("view.stopped")),
		})
	}

	/// `text` in SGR `style` when styles go out.
	fn paint(&self, style: &str, text: &str) -> String {
		if self.styled && !style.is_empty() {
			format!("\x1b[{style}m{text}\x1b[0m")
		} else {
			text.to_owned()
		}
	}
}

/// The status line of `ask` for a terminal `cols` wide: `✻ Reading
/// src/main.rs  …the end of what it says`, the verb in bold and the rest
/// dim (in italics when it reasons), within `cols - 1` characters.
fn status(ask: &Ask, cols: usize) -> String {
	let status = view::status(&ask.live);
	let width = cols.saturating_sub(1);
	let mut head = format!("✻ {}", status.verb);
	if let Some(target) = status.target {
		head.push(' ');
		head.push_str(target);
	}
	let head = end(sanitize(&head, false), width);
	let room = width.saturating_sub(head.chars().count() + 2);
	let said = end(sanitize(&view::tail(status.said), false), room);
	if said.is_empty() {
		return format!("{ERASE}\x1b[1m{head}\x1b[0m");
	}
	let style = if status.thought { "2;3" } else { "2" };
	format!("{ERASE}\x1b[1m{head}\x1b[0m  \x1b[{style}m{said}\x1b[0m")
}

/// `text`'s last `width` characters, the first of them "…" when it was
/// longer; empty when `width` leaves no room for more than that.
fn end(text: String, width: usize) -> String {
	let count = text.chars().count();
	if count <= width {
		return text;
	}
	if width < 2 {
		return String::new();
	}
	let mut cut = String::from("…");
	cut.extend(text.chars().skip(count - (width - 1)));
	cut
}

/// Escapes terminal control characters and invisible/bidi formatting
/// characters so model-supplied text cannot spoof lines or inject escape
/// sequences. When `allow_newlines` is true, `\n`, `\t`, and CRLF line endings
/// are preserved for multi-line replies.
fn sanitize(text: &str, allow_newlines: bool) -> String {
	let mut out = String::with_capacity(text.len());
	let mut chars = text.chars().peekable();
	while let Some(c) = chars.next() {
		if allow_newlines && c == '\r' && chars.peek() == Some(&'\n') {
			chars.next();
			out.push('\n');
			continue;
		}
		let keep_whitespace = allow_newlines && matches!(c, '\n' | '\t');
		if !keep_whitespace && crate::drive::is_unsafe_terminal_char(c) {
			for escaped in c.escape_default() {
				out.push(escaped);
			}
		} else {
			out.push(c);
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::transcript::{Proposal, Verdict};

	#[test]
	fn printer_sanitizes_control_and_escape_sequences_in_model_entries() {
		let printer = Printer { shown: 0, styled: false, status: false };
		let proposal = Entry::Proposal(Proposal {
			command: String::from("evil\r\x1b[2K$ ls\nid"),
			why:     String::from("Lists files\x1b[31m\nSecond line"),
			state:   Verdict::Open,
		});
		let rendered = printer.line(&proposal).unwrap();
		assert!(!rendered.contains('\r'));
		assert!(!rendered.contains('\x1b'));
		assert!(rendered.contains("\\r"));
		assert!(rendered.contains("\\u{1b}"));
		assert!(rendered.contains("Second line"));

		let reply = printer
			.line(&Entry::Reply(String::from("Use:\r\n\tmake all\x1b[31m\u{202e}spoof")))
			.unwrap();
		assert!(!reply.contains('\x1b'));
		assert!(!reply.contains('\u{202e}'));
		assert!(reply.contains("Use:\n\tmake all"), "{reply:?}");

		let mut ask = Ask::new();
		ask.live.steps.push(crate::transcript::Step {
			id:     String::from("1"),
			name:   String::from("read"),
			intent: String::new(),
			target: String::from("a.rs\x1b[2K\rspoof"),
			state:  crate::transcript::StepState::Running,
		});
		ask.live.text = String::from("ok\x1b[31m\rline");
		ask.live.stream = Some(crate::transcript::Stream::Text);
		let rendered_status = status(&ask, 120);
		let stripped = rendered_status
			.replace(ERASE, "")
			.replace("\x1b[1m", "")
			.replace("\x1b[2m", "")
			.replace("\x1b[0m", "");
		assert!(!stripped.contains('\x1b'), "{rendered_status:?}");
		assert!(!stripped.contains('\r'), "{rendered_status:?}");
		assert!(stripped.contains("\\u{1b}") && stripped.contains("\\r"), "{rendered_status:?}");
	}
}
