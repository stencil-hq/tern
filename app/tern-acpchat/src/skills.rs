//! Claude Code's skills in a prompt: which of its commands are skills, the
//! ones a draft names (drawn as chips), and the note that has them loaded.
//!
//! Over ACP Claude Code runs a command itself only when the prompt opens with
//! it. Any other `/name` is a hint the model may pass over, and it is refused
//! for a skill only the user may run unless the name stands alone after plain
//! text. So a prompt that names skills anywhere else ends in a [`note`] asking
//! for each by name.

use std::{borrow::Cow, ops::Range};

use serde_json::{Value, json};
use stencil_acp::acp;

/// What a chip draws in place of its `/`: a Nerd Fonts lightbulb, as omp's
/// skill chips have. It is one UTF-16 unit like the `/`, so offsets into the
/// drawing are offsets into the draft.
const ICON: char = '\u{f0eb}';

/// How [`note`] opens.
const NOTE: &str = "I picked these skills for this message. Before anything else, load each one \
                    with the Skill tool, passing any arguments the message gives it:";

/// How far a draft Tern hands back may be from the one here, in characters put
/// in and taken out, for its chips to be found again.
const MAX_EDITS: usize = 4096;

/// How Claude Code ends the description of a skill, by where it came from.
const SOURCES: &[&str] = &["(user)", "(project)", "(managed)", "(claude.ai sync)"];

/// The names of the skills among Claude Code's `commands`.
pub fn of(commands: &[acp::AvailableCommand]) -> Vec<String> {
	commands
		.iter()
		.filter(|command| is_skill(command))
		.map(|command| command.name.clone())
		.collect()
}

/// Whether Claude Code's `command` is a skill: one with a source after its
/// description, or a plugin's (`plugin:skill`). Its own commands (`/compact`)
/// and MCP prompts are not.
fn is_skill(command: &acp::AvailableCommand) -> bool {
	let description = command.description.trim_end();
	!command.name.starts_with("mcp:")
		&& (command.name.contains(':') || SOURCES.iter().any(|s| description.ends_with(s)))
}

/// The byte ranges of the `/name`s in `text` that are in `skills`, in order.
/// None when another command opens `text`: the rest is its arguments.
pub fn named(text: &str, skills: &[String]) -> Vec<Range<usize>> {
	let mut found = Vec::new();
	if skills.is_empty() {
		return found;
	}
	for (at, _) in text.match_indices('/') {
		let before = &text[..at];
		if before.ends_with(|c: char| !c.is_whitespace()) {
			continue;
		}
		let rest = &text[at + 1..];
		let word = &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())];
		// Prose may end the word; a slash makes it a path (`/release/`).
		let name = word.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '/');
		if skills.iter().any(|skill| skill == name) {
			found.push(at..at + 1 + name.len());
		} else if before.trim().is_empty() && !name.is_empty() && !name.contains('/') {
			return Vec::new();
		}
	}
	found
}

/// The skills a prompt of `text` has to ask for, each once: all it names,
/// unless that is only its first word, which Claude Code runs itself. A
/// leading `/name,` is no such word.
pub fn asked(text: &str, skills: &[String]) -> Vec<String> {
	let found = named(text, skills);
	if let [only] = found.as_slice()
		&& text[..only.start].trim().is_empty()
		&& !text[only.end..].starts_with(|c: char| !c.is_whitespace())
	{
		return Vec::new();
	}
	let mut names: Vec<String> = Vec::with_capacity(found.len());
	for range in found {
		let name = &text[range.start + 1..range.end];
		if !names.iter().any(|n| n == name) {
			names.push(name.to_owned());
		}
	}
	names
}

/// The block that asks for skills `names`, for the agent alone.
pub fn note(names: &[String]) -> acp::ContentBlock {
	let mut text = String::from(NOTE);
	for name in names {
		text.push_str(" /");
		text.push_str(name);
	}
	let agent = acp::Annotations::new().audience(vec![acp::Role::Assistant]);
	acp::ContentBlock::Text(acp::TextContent::new(text).annotations(agent))
}

/// Whether `text`, replayed as a block after the prompt `said`, is the
/// [`note`] the chat ended that prompt with: it asks for the skills `said`
/// names, no more and no fewer. A replay keeps no annotations, so the block's
/// place and its match with the prompt tell it from the user's own words.
pub fn is_note(text: &str, said: &str) -> bool {
	let Some(list) = text.strip_prefix(NOTE) else {
		return false;
	};
	let mut names = Vec::new();
	for word in list.split(' ').skip(1) {
		let Some(name) = word.strip_prefix('/') else {
			return false;
		};
		names.push(name.to_owned());
	}
	!names.is_empty() && asked(said, &names) == names
}

/// `text` as the composer draws it with `chips`.
pub fn drawn<'a>(text: &'a str, chips: &[Range<usize>]) -> Cow<'a, str> {
	if chips.is_empty() {
		return Cow::Borrowed(text);
	}
	let mut out = String::with_capacity(text.len() + chips.len() * ICON.len_utf8());
	let mut from = 0;
	for chip in chips {
		out.push_str(&text[from..chip.start]);
		out.push(ICON);
		from = chip.start + 1;
	}
	out.push_str(&text[from..]);
	Cow::Owned(out)
}

/// `text`, which Tern hands back as the chat last drew it (a draft kept while
/// the chat slept, given to the one started again), as the user typed it. An
/// icon where [`drawn`] puts one is that skill's `/`; any other is the user's
/// own.
pub fn restored<'a>(text: &'a str, skills: &[String]) -> Cow<'a, str> {
	let mut typed = Cow::Borrowed(text);
	if skills.is_empty() {
		return typed;
	}
	let mut from = 0;
	while let Some(at) = typed[from..].find(ICON).map(|i| from + i) {
		let after = at + ICON.len_utf8();
		let slashed = format!("{}/{}", &typed[..at], &typed[after..]);
		if named(&slashed, skills).iter().any(|chip| chip.start == at) {
			typed = Cow::Owned(slashed);
			from = at + 1;
		} else {
			from = after;
		}
	}
	typed
}

/// Whether `text` has a word that names a skill once the skills are known,
/// typed or as a chip is drawn.
pub fn may_name(text: &str) -> bool {
	text
		.split_whitespace()
		.any(|word| word.starts_with(['/', ICON]))
}

/// `text`, which Tern put in place of `was` in a draft with chips, as the user
/// has it. Replacing a whole draft (one kept while its link was lost), Tern
/// hands back what it drew. An icon where `was` has the `/` of the same name
/// is that `/`; any other is the user's own.
pub fn undrawn<'a>(text: &'a str, was: &str) -> Cow<'a, str> {
	if !text.contains(ICON) || !was.contains('/') {
		return Cow::Borrowed(text);
	}
	// Either counts as one with the first of its name, or a name taken out
	// could leave its icon to the next one.
	let units = |text: &str| -> Vec<(char, Option<char>)> {
		let next = text.chars().skip(1).map(Some).chain([None]);
		let unit = |(c, next)| match c {
			'/' | ICON => (ICON, next),
			c => (c, None),
		};
		text.chars().zip(next).map(unit).collect()
	};
	let Some(runs) = stencil_diff::myers_diff_bounded(&units(was), &units(text), MAX_EDITS) else {
		return Cow::Borrowed(text);
	};
	let was: Vec<char> = was.chars().collect();
	let mut typed: Vec<char> = text.chars().collect();
	let (mut from, mut to) = (0, 0);
	for run in runs {
		let count = run.count as usize;
		if !run.added && !run.removed {
			for (typed, &was) in typed[to..to + count].iter_mut().zip(&was[from..]) {
				if was == '/' {
					*typed = was;
				}
			}
		}
		from += if run.added { 0 } else { count };
		to += if run.removed { 0 } else { count };
	}
	Cow::Owned(typed.into_iter().collect())
}

/// The editor's `decor` for `chips` in `text`: each one piece, copied as
/// typed.
pub fn decor(text: &str, chips: &[Range<usize>]) -> Value {
	let units = |text: &str| text.encode_utf16().count();
	chips
		.iter()
		.map(|chip| {
			let typed = &text[chip.clone()];
			let from = units(&text[..chip.start]);
			json!({
				"from": from,
				"to": from + units(typed),
				"s": "customMessageLabel strong",
				"atom": true,
				"richAtom": {"type": "skill", "name": &typed[1..]},
				"plain": typed,
			})
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn skills() -> Vec<String> {
		["fizzy", "x-post", "x-post-writer", "brag:brag"]
			.map(str::to_owned)
			.to_vec()
	}

	/// The names [`named`] finds in `text`.
	fn names(text: &str) -> Vec<&str> {
		named(text, &skills())
			.into_iter()
			.map(|r| &text[r])
			.collect()
	}

	#[test]
	fn skills_are_told_from_claude_codes_own_commands_and_mcp_prompts() {
		let skill = |name: &str, about: &str| is_skill(&acp::AvailableCommand::new(name, about));
		assert!(skill("fizzy", "Manage boards. (user)"));
		assert!(skill("deploy", "Ship it.\n\nSteps follow. (project)\n"));
		assert!(skill("humanize", "Rewrite text (claude.ai sync)"));
		assert!(skill("brag:brag", "Make a video"));
		assert!(!skill("compact", "Clear the context by summarizing"));
		assert!(!skill("loop", "Run a prompt on an interval (e.g. /loop 5m /foo)"));
		assert!(!skill("mcp:github:review", "Review a pull request"));
	}

	#[test]
	fn a_prompt_names_skills_as_whole_words_wherever_they_stand() {
		assert_eq!(names("/fizzy /x-post hi"), ["/fizzy", "/x-post"]);
		assert_eq!(names("use /x-post-writer, then\n/brag:brag."), ["/x-post-writer", "/brag:brag"]);
		assert_eq!(names("/tmp/a.txt goes to /fizzy"), ["/fizzy"], "a path is no command");
		for text in [
			"and/fizzy",
			"/fizzy/log",
			"list files in /fizzy/",
			"in /fizzy/, too",
			"/fizz",
			"/x-posts",
			"see /",
			"/FIZZY",
		] {
			assert!(names(text).is_empty(), "{text:?}");
		}
		assert!(names("/loop 5m /fizzy").is_empty(), "another command's arguments");
	}

	#[test]
	fn only_skills_claude_code_would_not_run_itself_are_asked_for() {
		let asked = |text: &str| asked(text, &skills());
		assert!(asked("/fizzy list boards").is_empty());
		assert!(asked("/loop 5m /fizzy").is_empty());
		assert!(asked("no skill here").is_empty());
		assert_eq!(asked("list boards with /fizzy"), ["fizzy"]);
		assert_eq!(asked("/fizzy, list boards"), ["fizzy"], "no word of its own");
		assert_eq!(asked("/fizzy /x-post /fizzy hi"), ["fizzy", "x-post"]);
	}

	#[test]
	fn only_the_note_a_prompt_ended_with_is_told_from_the_users_words() {
		let acp::ContentBlock::Text(note) = note(&["fizzy".to_owned(), "x-post".to_owned()]) else {
			panic!("a text block");
		};
		assert!(is_note(&note.text, "/fizzy and /x-post, please"));
		for said in ["", "/fizzy please", "/x-post and /fizzy", "/fizzy /x-post /log"] {
			let own = said == "/fizzy /x-post /log";
			assert_eq!(is_note(&note.text, said), own, "{said:?}");
		}
		assert!(!is_note(NOTE, "/fizzy and /x-post"));
		assert!(!is_note(&format!("{} thanks", note.text), "/fizzy and /x-post"));
	}

	#[test]
	fn only_the_icons_of_chips_are_read_as_slashes_again() {
		let was = "é😀 /fizzy and /x-post";
		for (text, typed) in [
			("é😀 \u{f0eb}fizzy and \u{f0eb}x-post", was),
			("so \u{f0eb}x-post", "so /x-post"),
			("é😀 \u{f0eb}fizz and \u{f0eb}x-poster", "é😀 /fizz and /x-poster"),
			("\u{f0eb} é😀 \u{f0eb}fizzy \u{f0eb}", "\u{f0eb} é😀 /fizzy \u{f0eb}"),
			("\u{f0eb} is mine", "\u{f0eb} is mine"),
			("plain", "plain"),
		] {
			assert_eq!(undrawn(text, was), typed);
		}
		assert_eq!(undrawn("\u{f0eb}fizzy", ""), "\u{f0eb}fizzy", "typed or pasted");
	}

	#[test]
	fn a_drawing_alone_is_read_as_the_draft_that_draws_it() {
		let skills = skills();
		for (text, typed) in [
			("é😀 \u{f0eb}fizzy, \u{f0eb}x-post", "é😀 /fizzy, /x-post"),
			("\u{f0eb} is mine, \u{f0eb}fizzy", "\u{f0eb} is mine, /fizzy"),
			("\u{f0eb}fizz and a\u{f0eb}fizzy", "\u{f0eb}fizz and a\u{f0eb}fizzy"),
			("/loop 5m \u{f0eb}fizzy", "/loop 5m \u{f0eb}fizzy"),
			("plain", "plain"),
		] {
			assert_eq!(restored(text, &skills), typed);
			assert_eq!(drawn(typed, &named(typed, &skills)), text);
		}
		assert_eq!(restored("\u{f0eb}fizzy", &[]), "\u{f0eb}fizzy", "no skills, no chips");
	}

	#[test]
	fn chips_keep_the_drafts_offsets() {
		let text = "é😀 /fizzy and /x-post";
		let chips = named(text, &skills());
		let drawing = drawn(text, &chips);
		assert_eq!(drawing, "é😀 \u{f0eb}fizzy and \u{f0eb}x-post");
		assert_eq!(drawing.encode_utf16().count(), text.encode_utf16().count());
		let own = "\u{f0eb} is mine, /fizzy";
		let mine = drawn(own, &named(own, &skills()));
		assert_eq!(mine, "\u{f0eb} is mine, \u{f0eb}fizzy");
		let decor = decor(text, &chips);
		assert_eq!((&decor[0]["from"], &decor[0]["to"]), (&json!(4), &json!(10)));
		assert_eq!(decor[1]["plain"], "/x-post");
	}
}
