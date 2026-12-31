//! `<app> help` and `<app> help dev`: the app's own commands ([`Help`])
//! first, the runtime's after them, as wrapped two-column tables.
//!
//! `help` is for people running the app: its command lines and environment,
//! plus `register` / `unregister`. `help dev` is the developer tooling every
//! app shares: the control endpoint, `shot`, `serve`, `ctl`, `bundle`, and
//! the forms of every command set the app's drivers run
//! ([`Commands::of`]): the runtime's control and scenario commands, its
//! extensions' and its world commands. `help dev COMMAND` ([`topic`]) is the
//! part about one command, which `<app> shot --help` and its siblings print
//! too.
//!
//! On a terminal ([`style::color`]) the pages are styled in the command
//! line's palette: titles and headers bold magenta, command literals bold,
//! flags yellow, placeholders (`DIR`, `<name>`) and `code` spans cyan,
//! grammar punctuation dim. Styles never change the layout: widths count the
//! plain text.

use std::borrow::Cow;

use stencil_window::grammar::{CommandSet, Form};

use crate::{
	Harness,
	commands::{Commands, Owner},
	control::Endpoint,
	style::{self, ACCENT, DIM, FLAG, LITERAL, PLACEHOLDER},
};

/// What an app tells `<app> help` about itself ([`Harness::HELP`],
/// `#[app(help = …)]`); [`page`] and [`dev`] add the runtime's commands and
/// lay the rows out.
#[derive(Clone, Copy, Debug)]
pub struct Help {
	/// What the app is, as a phrase (`a multiplexing terminal`).
	pub about:       &'static str,
	/// Its command lines (`app [DIR]`), each with what it does.
	pub commands:    &'static [(&'static str, &'static str)],
	/// Environment variables it reads (`APP_AUTH_URL=ORIGIN`), each with
	/// what it changes.
	pub environment: &'static [(&'static str, &'static str)],
}

impl Help {
	/// Nothing beyond the runtime's own help.
	pub const NONE: Self = Self { about: "", commands: &[], environment: &[] };
}

/// The width help wraps to.
const WIDTH: usize = 100;
/// The widest command a table keeps beside its description; a longer one
/// gets its description on the lines below.
const COLUMN: usize = 32;

/// Looks up `text` in the app's registered `stencil-<name>` catalog, falling
/// back to `text` verbatim when the catalog is unregistered or lacks the key.
fn app_text<'a>(app: &str, text: &'a str) -> Cow<'a, str> {
	let domain = format!("stencil-{app}");
	let locale = stencil_i18n::active_locale();
	stencil_i18n::lookup_domain(&domain, &locale, text, &[]).map_or(Cow::Borrowed(text), Cow::Owned)
}

/// `<app> help`: what the app's users run, styled when `color`.
pub fn page<A: Harness>(color: bool) -> String {
	let (name, help) = (A::NAME, A::HELP);
	let mut w = Writer { out: String::new(), color };
	if !help.about.is_empty() {
		w.put(ACCENT, A::DISPLAY_NAME);
		w.put(DIM, " — ");
		w.out.push_str(&app_text(name, help.about));
		w.out.push_str("\n\n");
	}
	let usage = format!("{name} help [dev [COMMAND]]");
	let description = stencil_i18n::tr!("help.user_help");
	let associations = associations::<A>();
	let translated_cmds: Vec<(&str, Cow<'_, str>)> = help
		.commands
		.iter()
		.map(|&(cmd, desc)| (cmd, app_text(name, desc)))
		.collect();
	let mut rows: Vec<(&str, &str)> = translated_cmds
		.iter()
		.map(|(cmd, desc)| (*cmd, desc.as_ref()))
		.collect();
	rows.extend(associations.iter().map(Line::row));
	rows.push((&usage, &description));
	w.section(&stencil_i18n::tr!("help.usage"), &rows, Ink::Grammar);
	if !help.environment.is_empty() {
		w.out.push('\n');
		let translated_env: Vec<(&str, Cow<'_, str>)> = help
			.environment
			.iter()
			.map(|&(var, desc)| (var, app_text(name, desc)))
			.collect();
		let env_rows: Vec<(&str, &str)> = translated_env
			.iter()
			.map(|(var, desc)| (*var, desc.as_ref()))
			.collect();
		w.section(&stencil_i18n::tr!("help.environment"), &env_rows, Ink::Env);
	}
	w.out
}

/// A command line of the runtime's.
struct Line {
	/// The command it runs (`shot`); `None` for the window's flags.
	command: Option<&'static str>,
	/// How it is spelled (`app shot [SCENARIO...]`).
	usage:   String,
	/// What it does.
	what:    Cow<'static, str>,
}

impl Line {
	/// `<app> <command> <args>`, which does `what`.
	fn new(
		app: &str,
		command: &'static str,
		args: &str,
		what: impl Into<Cow<'static, str>>,
	) -> Self {
		let mut usage = format!("{app} {command}");
		if !args.is_empty() {
			usage.push(' ');
			usage.push_str(args);
		}
		Self { command: Some(command), usage, what: what.into() }
	}

	/// The window with `flags`, which does `what`.
	fn window(app: &str, flags: &str, what: Cow<'static, str>) -> Self {
		Self { command: None, usage: format!("{app} {flags}"), what }
	}

	/// Its row in a [`Writer::table`].
	fn row(&self) -> (&str, &str) {
		(&self.usage, &self.what)
	}
}

/// `register` and `unregister`, for an app with URL schemes or file types.
fn associations<A: Harness>() -> Vec<Line> {
	let associations = (A::BUNDLE.associations)();
	if associations.schemes.is_empty() && associations.file_types.is_empty() {
		return Vec::new();
	}
	let handler = stencil_i18n::tr!("help.register", app = A::DISPLAY_NAME);
	vec![
		Line::new(A::NAME, "register", "", handler),
		Line::new(A::NAME, "unregister", "", stencil_i18n::tr!("help.unregister")),
	]
}

/// The developer tooling's command lines, in help order.
fn tooling<A: Harness>() -> Vec<Line> {
	let name = A::NAME;
	let shots = if A::DEFAULT_SHOTS.is_empty() {
		stencil_i18n::tr!("help.all_goldens").into_owned()
	} else {
		A::DEFAULT_SHOTS.join(", ")
	};
	vec![
		Line::window(name, "--control EP [ARGS]", stencil_i18n::tr!("help.window")),
		Line::window(name, "--exit-after-first-frame [ARGS]", stencil_i18n::tr!("help.first_frame")),
		Line::new(
			name,
			"shot",
			"[SCENARIO...] [--out DIR] [--size WxH[@S]] [--scale S] [--theme light|dark|both] \
			 [--flat] [--css DIR] [--prelude FILE] [ARGS]",
			stencil_i18n::tr!("help.shot", shots = shots),
		),
		Line::new(
			name,
			"audit",
			"[SCENARIO...] [--out DIR] [--size WxH[@S]] [--scale S] [--theme light|dark|both] \
			 [--prelude FILE] [--jobs N] [ARGS]",
			stencil_i18n::tr!("help.audit"),
		),
		#[cfg(desktop)]
		Line::new(
			name,
			"film",
			"PROJECT.lua [--out FILE] [--draft] [--still BEAT | --sheet BEATS] [--from BEAT] [--to \
			 BEAT] [--mute] [--plan FILE] [--cache DIR] [--fresh | --recut] [--data FILE] [ARGS]",
			stencil_i18n::tr!("help.film"),
		),
		#[cfg(desktop)]
		Line::new(name, "film", "--run SCRIPT.lua [ARGS]", stencil_i18n::tr!("help.film_run")),
		Line::new(
			name,
			"serve",
			"[--control EP] [--out DIR] [--css DIR] [ARGS]",
			stencil_i18n::tr!("help.serve"),
		),
		Line::new(name, "ctl", "[--control EP] COMMAND...", stencil_i18n::tr!("help.ctl")),
		Line::new(name, "ctl", "[--control EP] --file SCENARIO", stencil_i18n::tr!("help.ctl_file")),
		Line::new(
			name,
			"bundle",
			"[--out DIR] [--version V] [--exe PATH] [--helper PATH] [--icns FILE]",
			stencil_i18n::tr!("help.bundle", app = A::DISPLAY_NAME),
		),
	]
}

/// A paragraph about how the tooling works.
#[derive(Clone, Copy)]
enum Note {
	/// What `EP` is and where it defaults to.
	Endpoints,
	/// Where shots go, and the arguments the app takes.
	Launch,
	/// What a scenario holds.
	Scenarios,
	/// `record`'s videos.
	Recording,
	/// How time passes.
	Timing,
}

impl Note {
	/// Every note, in help order.
	const ALL: &'static [Self] =
		&[Self::Endpoints, Self::Launch, Self::Scenarios, Self::Recording, Self::Timing];

	/// The notes `command`'s own page needs.
	fn of(command: &str) -> &'static [Self] {
		match command {
			"shot" => &[Self::Launch, Self::Scenarios, Self::Timing],
			"audit" => &[Self::Scenarios],
			"serve" => &[Self::Endpoints, Self::Launch],
			"ctl" => &[Self::Endpoints, Self::Scenarios],
			"record" => &[Self::Recording],
			"wait" | "freeze-anims" | "motion-at" | "advance" => &[Self::Timing],
			_ => &[],
		}
	}

	/// Its text, for the app called `name`.
	fn text(self, name: &str) -> Cow<'static, str> {
		match self {
			Self::Endpoints => stencil_i18n::tr!(
				"help.endpoints",
				socket = Endpoint::socket(name).to_string(),
				name = name,
			)
			.into(),
			Self::Launch => stencil_i18n::tr!("help.launch", name = name).into(),
			Self::Scenarios => stencil_i18n::tr!("help.scenarios"),
			Self::Recording => stencil_i18n::tr!("help.recording"),
			Self::Timing => stencil_i18n::tr!("help.timing"),
		}
	}
}

/// What help calls `owner`'s command set in the app called `name`.
fn title(owner: Owner, name: &str) -> Cow<'static, str> {
	match owner {
		Owner::Control => stencil_i18n::tr!("help.control_commands"),
		Owner::Scenario => stencil_i18n::tr!("help.scenario_commands"),
		Owner::Extension(set) => stencil_i18n::tr!("help.extension_commands", set = set).into(),
		Owner::World => stencil_i18n::tr!("help.world_commands", name = name).into(),
	}
}

/// `<app> help dev`: the runtime's developer tooling and every command set
/// of the app ([`Commands::of`]), styled when `color`.
pub fn dev<A: Harness>(color: bool) -> String {
	let name = A::NAME;
	let mut w = Writer { out: String::new(), color };
	w.put(ACCENT, A::DISPLAY_NAME);
	w.out.push_str(&stencil_i18n::tr!("help.tooling_title"));
	let lines = tooling::<A>();
	let rows: Vec<_> = lines.iter().map(Line::row).collect();
	w.section(&stencil_i18n::tr!("help.usage"), &rows, Ink::Grammar);
	w.notes(Note::ALL, name);
	for (owner, set) in Commands::of::<A>().sets() {
		w.forms(owner, set, name, |_| true);
	}
	w.out.push('\n');
	let environment = ENVIRONMENT.map(|(spec, key)| (spec, stencil_i18n::tr!(key)));
	let rows = environment
		.each_ref()
		.map(|(spec, description)| (*spec, description.as_ref()));
	w.section(&stencil_i18n::tr!("help.environment"), &rows, Ink::Env);
	w.out
}

/// `<app> help dev COMMAND` and `<app> COMMAND --help`: how to call the
/// runtime's `command`, the scenario and control commands of that name and
/// what to know about them; for `ctl`, also the names of the commands it
/// sends. `None` when nothing has the name.
pub fn topic<A: Harness>(command: &str, color: bool) -> Option<String> {
	let name = A::NAME;
	let mut lines = tooling::<A>();
	lines.extend(associations::<A>());
	lines.retain(|line| line.command == Some(command));
	let commands = Commands::of::<A>();
	let owner = commands.owner(command);
	if lines.is_empty() && owner.is_none() {
		return None;
	}
	let mut w = Writer { out: String::new(), color };
	if !lines.is_empty() {
		let rows: Vec<_> = lines.iter().map(Line::row).collect();
		w.section(&stencil_i18n::tr!("help.usage"), &rows, Ink::Grammar);
	}
	for (of, set) in commands.sets() {
		if owner == Some(of) {
			w.forms(of, set, name, |form| form.head() == Some(command));
		}
	}
	w.notes(Note::of(command), name);
	if command == "ctl" {
		for (owner, set) in commands.sets() {
			w.names(owner, set, name);
		}
	}
	w.gap();
	w.paragraph(&stencil_i18n::tr!("help.topics", name = name));
	Some(w.out)
}

/// The runtime's environment variables.
const ENVIRONMENT: [(&str, &str); 7] = [
	("STENCIL_GPU=high-performance|low-power|cpu", "help.env_gpu"),
	("STENCIL_GPU_API=d3d11|vulkan|gl[,...]", "help.env_gpu_api"),
	("STENCIL_PERF=1|N", "help.env_perf"),
	("STENCIL_PERF_NODES=1", "help.env_perf_nodes"),
	("STENCIL_LOG=DIRECTIVES", "help.env_log"),
	("STENCIL_TRACE=1|DIRECTIVES", "help.env_trace"),
	("STENCIL_LOG_DIR=DIR", "help.env_log_dir"),
];

/// How [`Writer::wrap`] paints a text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
	/// Command grammar (`app shot [--out DIR] <name>`).
	Grammar,
	/// `NAME=VALUE`: the name bold, the value as grammar.
	Env,
	/// Sentences, with `code` spans.
	Prose,
}

/// Where [`Writer::wrap`] is within a text.
#[derive(Default)]
struct State {
	/// Inside a `code` span ([`Ink::Prose`]).
	code:  bool,
	/// Past the `=` of `NAME=VALUE` ([`Ink::Env`]).
	value: bool,
}

/// A help page being written, styled when `color`.
struct Writer {
	/// The text so far.
	out:   String,
	/// Whether to write SGR styles.
	color: bool,
}

impl Writer {
	/// Appends `text` in style `sgr` (empty: plain).
	fn put(&mut self, sgr: &str, text: &str) {
		style::put(&mut self.out, self.color, sgr, text);
	}

	/// Leaves a blank line after what is written, if anything is.
	fn gap(&mut self) {
		if !self.out.is_empty() {
			self.out.push('\n');
		}
	}

	/// Appends `notes` for the app called `name`, each after a blank line.
	fn notes(&mut self, notes: &[Note], name: &str) {
		for note in notes {
			self.gap();
			self.paragraph(&note.text(name));
		}
	}

	/// Appends the forms of `owner`'s `set` that `keep` picks as a section
	/// after a blank line; nothing when there are none.
	fn forms(&mut self, owner: Owner, set: CommandSet, name: &str, keep: impl Fn(&Form) -> bool) {
		let forms: Vec<_> = Form::lines(set.forms)
			.filter(|form| keep(form))
			.map(|form| (form.to_string(), form.help()))
			.collect();
		if forms.is_empty() {
			return;
		}
		let rows: Vec<(&str, &str)> = forms
			.iter()
			.map(|(form, help)| (form.as_str(), help.as_ref()))
			.collect();
		self.gap();
		self.section(&title(owner, name), &rows, Ink::Grammar);
	}

	/// Appends the first words of `owner`'s `set` as one wrapped list after
	/// a blank line; nothing when it has none.
	fn names(&mut self, owner: Owner, set: CommandSet, name: &str) {
		let heads = set.heads();
		if heads.is_empty() {
			return;
		}
		self.gap();
		self.put(ACCENT, &format!("{}:", title(owner, name)));
		self.out.push_str("\n  ");
		self.wrap(&heads.join(", "), 2, 2, Ink::Grammar);
		self.out.push('\n');
	}

	/// Appends `title:` and its rows as a table, the commands in `ink`.
	fn section(&mut self, title: &str, rows: &[(&str, &str)], ink: Ink) {
		self.put(ACCENT, &format!("{title}:"));
		self.out.push('\n');
		self.table(rows, ink);
	}

	/// Appends `rows` indented by two: descriptions start in one column
	/// after the commands up to [`COLUMN`] wide; a wider command's goes
	/// below it.
	fn table(&mut self, rows: &[(&str, &str)], ink: Ink) {
		let column = rows
			.iter()
			.map(|(command, _)| width(command))
			.filter(|&w| w <= COLUMN)
			.max()
			.unwrap_or(0);
		let indent = 2 + column + 2;
		for &(command, what) in rows {
			self.out.push_str("  ");
			let end = self.wrap(command, 2, 6, ink);
			if width(command) <= column {
				self.pad(indent - end);
			} else {
				self.out.push('\n');
				self.pad(indent);
			}
			self.wrap(what, indent, indent, Ink::Prose);
			self.out.push('\n');
		}
	}

	/// Appends a paragraph wrapped to [`WIDTH`].
	fn paragraph(&mut self, text: &str) {
		self.wrap(text, 0, 0, Ink::Prose);
		self.out.push('\n');
	}

	/// Appends `text`'s words in `ink` from column `at`, continuing lines
	/// at `indent`, within [`WIDTH`]; the column it ends at. A word wider
	/// than a whole line (`a|b|c|…` alternatives) breaks after its `|`s.
	fn wrap(&mut self, text: &str, at: usize, indent: usize, ink: Ink) -> usize {
		let mut col = at;
		let mut state = State::default();
		for (i, word) in text.split_whitespace().enumerate() {
			let w = width(word);
			if i > 0 {
				// A word no line holds starts here and breaks as it goes.
				if col + 1 + w <= WIDTH || w > WIDTH.saturating_sub(indent) {
					self.out.push(' ');
					col += 1;
				} else {
					col = self.newline(indent);
				}
			}
			if col + w <= WIDTH {
				self.paint(word, ink, &mut state);
				col += w;
				continue;
			}
			for piece in word.split_inclusive('|') {
				let w = width(piece);
				if col + w > WIDTH && col > indent {
					col = self.newline(indent);
				}
				self.paint(piece, ink, &mut state);
				col += w;
			}
		}
		col
	}

	/// Appends `text` (a word or a piece of one) in `ink`.
	fn paint(&mut self, text: &str, ink: Ink, state: &mut State) {
		match ink {
			Ink::Grammar => self.grammar(text),
			Ink::Env if state.value => self.grammar(text),
			Ink::Env => match text.split_once('=') {
				Some((name, value)) => {
					self.put(LITERAL, name);
					self.put(DIM, "=");
					state.value = true;
					self.grammar(value);
				},
				None => self.put(LITERAL, text),
			},
			Ink::Prose => {
				for (i, part) in text.split('`').enumerate() {
					if i > 0 {
						self.put(DIM, "`");
						state.code = !state.code;
					}
					self.put(if state.code { PLACEHOLDER } else { "" }, part);
				}
			},
		}
	}

	/// Appends command grammar: `<name>`s and words with capitals
	/// (`DIR`) as placeholders, `-`-words as flags, other words as
	/// literals, the rest (`[`, `|`, `"`, `...`) dim.
	fn grammar(&mut self, mut text: &str) {
		let word = |c: char| c.is_alphanumeric() || "-_/+#".contains(c);
		while let Some(c) = text.chars().next() {
			let (len, sgr) = if c == '<' {
				(text.find('>').map_or(text.len(), |end| end + 1), PLACEHOLDER)
			} else if word(c) {
				let len = text.find(|c| !word(c)).unwrap_or(text.len());
				let run = &text[..len];
				let sgr = if run.len() > 1 && run.starts_with('-') {
					FLAG
				} else if run.chars().any(|c| c.is_uppercase()) {
					PLACEHOLDER
				} else {
					LITERAL
				};
				(len, sgr)
			} else {
				(text.find(|c| c == '<' || word(c)).unwrap_or(text.len()), DIM)
			};
			self.put(sgr, &text[..len]);
			text = &text[len..];
		}
	}

	/// Starts a line at column `indent`; that column.
	fn newline(&mut self, indent: usize) -> usize {
		self.out.push('\n');
		self.pad(indent);
		indent
	}

	/// Appends `n` spaces.
	fn pad(&mut self, n: usize) {
		self.out.extend(std::iter::repeat_n(' ', n));
	}
}

/// Display width of `text` (its characters: help is ASCII but for `…`
/// and `—`).
fn width(text: &str) -> usize {
	text.chars().count()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn tables_wrap_within_the_width_and_put_a_wide_commands_description_below_it() {
		let long = "word ".repeat(40);
		let wide = "app a command far wider than the column it would sit in";
		let alternatives = format!("pip {}", "choice|".repeat(30));
		let mut w = Writer { out: String::new(), color: false };
		w.table(&[("short", &long), (&alternatives, "alternatives"), (wide, "below")], Ink::Grammar);
		let out = w.out;
		let lines: Vec<&str> = out.lines().collect();
		assert!(lines.iter().all(|l| width(l) <= WIDTH), "{out}");
		assert!(out.contains("\n  pip choice|choice|"), "{out}");
		assert!(out.contains("|\n      choice|"), "{out}");
		assert!(lines[0].starts_with("  short  word"), "{out}");
		assert!(lines[1].starts_with("         word"), "{out}");
		let command = format!("  {wide}");
		assert_eq!(lines[lines.len() - 2..], [command.as_str(), "         below"]);
	}

	/// An app without commands of its own.
	struct Bare {
		/// The UI.
		ui: stencil_ui::Document,
	}

	impl stencil_window::Doc for Bare {
		fn ui(&mut self) -> &mut stencil_ui::Document {
			&mut self.ui
		}
	}

	impl stencil_window::App for Bare {
		const ID: &'static str = "com.example.bare";
		const NAME: &'static str = "bare";

		fn window() -> stencil_platform::WindowOptions {
			stencil_platform::WindowOptions::default()
		}

		fn boot(_: &[String], _: stencil_window::Mode) -> Result<Self, String> {
			Ok(Self { ui: stencil_ui::Document::new() })
		}
	}

	impl Harness for Bare {
		type World = crate::scenario::NoWorld<Self>;
	}

	#[test]
	fn help_dev_lists_every_command_sets_forms() {
		let page = dev::<Bare>(false);
		for part in [
			"control commands (ctl only):\n  dump [SEL]",
			"scenario commands:\n  size W H [SCALE]",
			"  resize W H",
			"  clipboard [text",
		] {
			assert!(page.contains(part), "{part:?} in {page}");
		}
		assert!(!page.contains("bare world commands:"), "an app without its own: {page}");
	}

	#[test]
	fn a_topic_is_only_what_its_command_needs() {
		let topic = |command| topic::<Bare>(command, false).expect("a command");
		let shot = topic("shot");
		assert!(shot.starts_with("usage:\n  bare shot [SCENARIO...]"), "{shot}");
		assert!(shot.contains("scenario commands:\n  shot NAME"), "the command it runs: {shot}");
		for other in ["bare serve", "bare audit", "wheel DX DY", "STENCIL_GPU"] {
			assert!(!shot.contains(other), "{other:?} in {shot}");
		}
		let wheel = topic("wheel");
		assert!(wheel.starts_with("scenario commands:\n  wheel DX DY"), "{wheel}");
		assert!(!wheel.contains("click"), "{wheel}");
		let ctl = topic("ctl");
		assert!(ctl.contains("--file SCENARIO"), "{ctl}");
		assert!(ctl.contains("control commands (ctl only):\n  dump, tree, "), "{ctl}");
		assert!(ctl.contains("scenario commands:\n  size, wait, "), "{ctl}");
	}

	#[test]
	fn a_topic_nothing_has_is_none() {
		for unknown in ["", "--control", "nope", "register"] {
			assert_eq!(topic::<Bare>(unknown, false), None, "{unknown:?}");
		}
	}

	/// `text` without SGR sequences.
	fn plain(text: &str) -> String {
		let mut out = String::new();
		let mut rest = text;
		while let Some(at) = rest.find("\x1b[") {
			out.push_str(&rest[..at]);
			rest = &rest[at..];
			rest = &rest[rest.find('m').map_or(rest.len(), |m| m + 1)..];
		}
		out + rest
	}

	#[test]
	fn styles_paint_the_grammar_without_moving_anything() {
		let rows: &[(&str, &str)] = &[
			("app shot [SCENARIO...] [--out DIR] \"<name>\" a|b", "see `perf mark` here"),
			(
				"app ls|inspect|new|split|run|move|pip|dock|rename|focus|close|kill|wait|keep-open|send|\
				 capture",
				"long",
			),
		];
		let table = |color, ink| {
			let mut w = Writer { out: String::new(), color };
			w.table(rows, ink);
			w.out
		};
		let styled = table(true, Ink::Grammar);
		assert_eq!(plain(&styled), table(false, Ink::Grammar));
		for part in [
			"\x1b[1mapp\x1b[0m \x1b[1mshot\x1b[0m \
			 \x1b[2m[\x1b[0m\x1b[36mSCENARIO\x1b[0m\x1b[2m...]\x1b[0m",
			"\x1b[33m--out\x1b[0m",
			"\x1b[2m\"\x1b[0m\x1b[36m<name>\x1b[0m\x1b[2m\"\x1b[0m",
			"\x1b[2m`\x1b[0m\x1b[36mperf\x1b[0m \x1b[36mmark\x1b[0m\x1b[2m`\x1b[0m here",
		] {
			assert!(styled.contains(part), "{part:?} in {styled:?}");
		}
		let mut w = Writer { out: String::new(), color: true };
		w.table(&[("APP_X=ORIGIN|none", "x")], Ink::Env);
		assert!(
			w.out
				.starts_with("  \x1b[1mAPP_X\x1b[0m\x1b[2m=\x1b[0m\x1b[36mORIGIN\x1b[0m"),
			"{:?}",
			w.out
		);
	}
}
