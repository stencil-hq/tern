//! fish: a `config.fish` that sets a prompt of its own doesn't keep fish from
//! drawing the preset's native prompt from its first prompt on. fish reports
//! only the shell's state and prints blank columns; Tern draws the bar and
//! the prompt character, and the bar follows the prompt.

use std::{
	path::{Path, PathBuf},
	thread,
	time::{Duration, Instant},
};

use serde_json::{Value, json};
use stencil_term::{
	Config, PromptConfig, PromptStyle, ShellIntegration, SpawnOptions, Tee, Terminal,
	prompt_bar::{BarLook, BarState, StyledRun},
};

use crate::support::{
	Home, PATIENCE, bars, columns, dump, fifo, live_bar, run, screen_text, which,
};

/// Where fish reads its configuration from below a [`Home`].
const CONFIG_PATH: &str = ".config/fish/config.fish";

/// A configuration with prompts of its own (as starship or a theme defines
/// them, after the integration loaded), which also leaves a mark that it ran
/// and activates a virtual environment the way `activate.fish` does.
const CONFIG: &str = "\
set -g fish_greeting
set -g config_ran yes
set -gx VIRTUAL_ENV '/opt/venvs/a \"b\"'
function fish_prompt; echo 'CONFIG> '; end
function fish_right_prompt; echo 'RIGHT-SIDE'; end
";

/// The variables the shell reports, as Tern names them at spawn.
const PROMPT_ENV: &str = "HOME:PATH:VIRTUAL_ENV:AWS_PROFILE";

/// `fish` on a pseudoterminal, with everything it wrote.
struct Session {
	term:    Terminal,
	/// The output so far.
	raw:     Vec<u8>,
	/// The blank columns the style's prompt takes.
	columns: u16,
	/// The pane's control file (`TERN_PROMPT_FILE`), which says the style.
	file:    PathBuf,
}

impl Session {
	/// `fish` in `cwd`, reading its configuration from `home`, with the
	/// native prompt in `style`; `None` (the test skips) when it isn't
	/// installed.
	fn start(home: &Home, cwd: &Path, style: PromptStyle) -> Option<Self> {
		Self::start_with(home, cwd, style, &[])
	}

	/// [`Self::start`], with `extra` variables in the pane's environment.
	fn start_with(
		home: &Home,
		cwd: &Path,
		style: PromptStyle,
		extra: &[(&str, &str)],
	) -> Option<Self> {
		let fish = which("fish")?;
		let file = home.dir.join("prompt-control");
		write_control(&file, style);
		// The pane's own variables, as the session passes them: never taken
		// from the environment the shell starts from.
		let mut pane = vec![
			("TERN_PROMPT_ENV".to_owned(), PROMPT_ENV.to_owned()),
			("TERN_PROMPT_FILE".to_owned(), file.to_string_lossy().into_owned()),
		];
		pane.extend(
			extra
				.iter()
				.map(|&(name, value)| (name.to_owned(), value.to_owned())),
		);
		let program = fish.to_string_lossy();
		let term = Terminal::spawn_with(
			SpawnOptions {
				program: &program,
				args: &["-i"],
				launcher: &[],
				cwd,
				cols: 100,
				rows: 24,
				config: Config::default(),
				shell_integration: ShellIntegration::NativePrompt(style),
				base_env: Some(&home.env()),
				env: &pane,
				resume: false,
			},
			stencil_thread::Wake::Noop,
		)
		.expect("spawn fish");
		Some(Self { term, raw: Vec::new(), columns: columns(style).unwrap_or(0), file })
	}

	/// Switches the pane to `style` as Tern does when a style is picked or
	/// previewed: the screen draws it now, the shell from its next prompt.
	fn switch(&mut self, style: PromptStyle) {
		write_control(&self.file, style);
		self.draw(style);
	}

	/// The screen draws `style` (as Tern sets it on every pane).
	fn draw(&mut self, style: PromptStyle) {
		let config = PromptConfig { style, ..self.term.screen().prompt_config().clone() };
		self.term.screen_mut().set_prompt_config(config);
		self.columns = columns(style).unwrap_or(0);
	}

	/// Pumps until `check` holds; false once [`PATIENCE`] has passed.
	fn wait(&mut self, mut check: impl FnMut(&Terminal) -> bool) -> bool {
		self.wait_raw(|term, _| check(term))
	}

	/// [`Self::wait`], with the output so far.
	fn wait_raw(&mut self, mut check: impl FnMut(&Terminal, &[u8]) -> bool) -> bool {
		let deadline = Instant::now() + PATIENCE;
		loop {
			let mut tee = Tee { raw: Some(std::mem::take(&mut self.raw)), ..Tee::default() };
			self.term.pump_tee(&mut tee);
			self.raw = tee.raw.unwrap_or_default();
			if check(&self.term, &self.raw) {
				return true;
			}
			if Instant::now() >= deadline {
				return false;
			}
			thread::sleep(Duration::from_millis(20));
		}
	}

	/// Waits for the prompt of the `count`th state the shell sends, with the
	/// cursor after its blank columns, and returns the prompt's row.
	fn prompt(&mut self, count: usize) -> u16 {
		let columns = self.columns;
		let up = self.wait_raw(|term, raw| {
			states_sent(raw) >= count && prompt_drawn(raw) && prompt_row(term, columns).is_some()
		});
		assert!(up, "no prompt with state #{count}:\n{}", dump(&self.term));
		prompt_row(&self.term, columns).expect("a prompt")
	}

	/// Runs `line` at the prompt and returns the row of the next prompt.
	fn run(&mut self, line: &str) -> u16 {
		let count = states_sent(&self.raw) + 1;
		run(&mut self.term, line);
		self.prompt(count)
	}

	/// The shell state of the last prompt (`npp;s`).
	fn state(&self) -> Value {
		let needle = STATE;
		let at = self
			.raw
			.windows(needle.len())
			.rposition(|window| window == needle)
			.expect("a shell state");
		let body = &self.raw[at + needle.len()..];
		let end = body
			.array_windows()
			.position(|window| window == b"\x1b\\")
			.expect("the state's end");
		serde_json::from_slice(&body[..end]).expect("the state is JSON")
	}

	/// The prompt character Tern draws over the live prompt's columns.
	fn prompt_char(&self) -> StyledRun {
		let (_, bar) = live_bar(&self.term).expect("a live bar");
		bar.bar
			.prefix
			.0
			.iter()
			.find(|run| !run.text.trim().is_empty())
			.cloned()
			.unwrap_or_else(|| panic!("no prompt character in {:?}", bar.bar.prefix))
	}
}

/// Writes `style`'s control file line, replacing the file at once as Tern
/// does.
fn write_control(file: &Path, style: PromptStyle) {
	let columns = columns(style).unwrap_or(0);
	let temporary = file.with_extension("new");
	std::fs::write(&temporary, format!("{}\t{columns}\n", style.name()))
		.expect("write the control file");
	std::fs::rename(&temporary, file).expect("replace the control file");
}

/// What starts a shell state message.
const STATE: &[u8] = b"\x1b_npp;s;";

/// How many shell states `raw` sends.
fn states_sent(raw: &[u8]) -> usize {
	count(raw, STATE)
}

/// How often `needle` is in `raw`.
fn count(raw: &[u8], needle: &[u8]) -> usize {
	raw.windows(needle.len())
		.filter(|window| window == &needle)
		.count()
}

/// Whether the prompt of the last state sent is out: its end is marked.
fn prompt_drawn(raw: &[u8]) -> bool {
	raw.windows(STATE.len())
		.rposition(|window| window == STATE)
		.is_some_and(|at| count(&raw[at..], b"\x1b]133;B") > 0)
}

/// The row of the prompt the cursor is on, right after its `columns`, when
/// the live bar stands above it.
fn prompt_row(term: &Terminal, columns: u16) -> Option<u16> {
	let (row, _) = live_bar(term)?;
	(term.screen().cursor_cell()? == (row, columns)).then_some(row)
}

/// The text of `row`, without trailing blanks.
fn row_text(term: &Terminal, row: u16) -> String {
	term
		.screen()
		.runs(row)
		.into_iter()
		.map(|run| run.text)
		.collect()
}

/// Whether `row` is the screen's first or follows a row with text: no empty
/// line stands before it.
fn starts_the_screen_or_follows_text(term: &Terminal, row: u16) -> bool {
	row == 0 || !row_text(term, row - 1).trim().is_empty()
}

/// The plain text of the live bar's left side, when it is drawn styled.
fn styled_left(term: &Terminal) -> Option<String> {
	let (_, bar) = live_bar(term)?;
	match &bar.bar.look {
		BarLook::Styled(styled) => Some(styled.left.iter().map(|entry| entry.plain()).collect()),
		_ => None,
	}
}

/// Every bar on the screen: its row and state.
fn bar_states(term: &Terminal) -> Vec<(u16, BarState)> {
	bars(term)
		.into_iter()
		.map(|(row, bar)| (row, bar.state))
		.collect()
}

#[test]
fn fish_draws_the_first_prompt_natively_whatever_prompt_config_fish_sets() {
	let home = Home::new("fish-first");
	home.write(CONFIG_PATH, CONFIG);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Lean) else {
		return;
	};
	let row = session.prompt(1);
	let text = screen_text(&session.term);
	assert!(!text.contains("CONFIG>") && !text.contains("RIGHT-SIDE"), "{}", dump(&session.term));
	// The prompt in the grid is blank columns; Tern draws lean's `❯` over
	// them.
	assert_eq!(row_text(&session.term, row).trim(), "", "{}", dump(&session.term));
	assert_eq!(session.prompt_char().text, "❯");
	// fish reports only what the shell knows: nothing ran yet; the reported
	// variables that are set, as config.fish left them.
	let state = session.state();
	assert_eq!(state["status"], 0, "{state}");
	assert!(state.get("duration_ms").is_none(), "nothing ran yet: {state}");
	assert!(state.get("pipestatus").is_none(), "{state}");
	assert!(state["uid"].as_u64().is_some_and(|uid| uid > 0), "{state}");
	assert!(state["jobs"].is_u64(), "{state}");
	let env = &state["env"];
	assert_eq!(env["HOME"], home.dir.to_string_lossy().as_ref(), "{state}");
	assert_eq!(env["VIRTUAL_ENV"], "/opt/venvs/a \"b\"", "{state}");
	assert!(env["PATH"].as_str().is_some_and(|path| path.contains('/')), "{state}");
	assert!(env.get("AWS_PROFILE").is_none(), "not set: {state}");
	// config.fish did run, and what the shell starts doesn't see the
	// variables Tern passed it.
	session.run(
		r#"echo CONFIG-$config_ran (sh -c 'echo "child:[${TERN_PROMPT_COLUMNS-none}${TERN_PROMPT_ENV-none}]"')"#,
	);
	let text = screen_text(&session.term);
	assert!(text.contains("CONFIG-yes child:[nonenone]"), "{text}");
	assert!(!text.contains("CONFIG>") && !text.contains("RIGHT-SIDE"), "{text}");
	assert!(session.state()["duration_ms"].is_u64(), "{}", session.state());
	// A prompt defined at the prompt is taken over again by the next one.
	session.run("function fish_prompt; echo LATER(echo '>'); end");
	session.run("echo again");
	assert!(!screen_text(&session.term).contains("LATER>"), "{}", dump(&session.term));
}

#[test]
fn fish_draws_natively_over_autoloaded_prompts_and_a_mode_prompt() {
	// tide and oh-my-fish themes keep fish_prompt and fish_right_prompt in a
	// functions directory, which fish reads when it first draws a prompt; a
	// mode prompt prints before the prompt.
	let home = Home::new("fish-autoload");
	let functions = ".config/fish/functions";
	home.write(
		&format!("{functions}/fish_prompt.fish"),
		"function fish_prompt; echo 'AUTO> '; end\n",
	);
	home.write(
		&format!("{functions}/fish_right_prompt.fish"),
		"function fish_right_prompt; echo AUTO-RIGHT; end\n",
	);
	home.write(
		".config/fish/conf.d/theme.fish",
		"set -g fish_greeting\nfunction fish_mode_prompt; echo 'MODE '; end\n",
	);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Lean) else {
		return;
	};
	let row = session.prompt(1);
	assert_eq!(row_text(&session.term, row).trim(), "", "{}", dump(&session.term));
	session.run("echo done");
	let text = screen_text(&session.term);
	assert!(!text.contains("AUTO") && !text.contains("MODE"), "{}", dump(&session.term));
}

#[test]
fn fish_bar_shows_the_directory_tern_computes() {
	// fish reports no directory: Tern draws it from the directory fish
	// reports (OSC 7) and the HOME it reports.
	let home = Home::new("fish-dir");
	home.write(CONFIG_PATH, CONFIG);
	let dir = home.dir.join("work").join("proj");
	std::fs::create_dir_all(&dir).expect("create the directory");
	let Some(mut session) = Session::start(&home, &dir, PromptStyle::Lean) else {
		return;
	};
	session.prompt(1);
	let drawn = session.wait(|term| styled_left(term).is_some_and(|left| left.contains("proj")));
	assert!(drawn, "{:?}", live_bar(&session.term));
	session.run("cd ..");
	let moved = session.wait(|term| {
		styled_left(term).is_some_and(|left| left.contains("work") && !left.contains("proj"))
	});
	assert!(moved, "{:?}", live_bar(&session.term));
}

#[test]
fn fish_reports_how_the_last_command_line_ended() {
	let home = Home::new("fish-status");
	home.write(CONFIG_PATH, CONFIG);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Lean) else {
		return;
	};
	session.prompt(1);
	let ok = session.prompt_char();
	// A program's exit status, in the color of the prompt character Tern
	// draws.
	session.run("sh -c 'exit 3'");
	assert_eq!(session.state()["status"], 3, "{}", session.state());
	assert!(session.state()["duration_ms"].is_u64(), "{}", session.state());
	assert!(session.state().get("pipestatus").is_none(), "{}", session.state());
	assert_ne!(session.prompt_char(), ok, "{}", dump(&session.term));
	// An empty line runs nothing: the status stays, without a duration.
	session.run("");
	assert_eq!(session.state()["status"], 3, "{}", session.state());
	assert!(session.state().get("duration_ms").is_none(), "{}", session.state());
	// A pipeline tells every command's status.
	session.run("false | true");
	assert_eq!(session.state()["status"], 0, "{}", session.state());
	assert_eq!(session.state()["pipestatus"], json!([1, 0]), "{}", session.state());
	// How long a command line took, in milliseconds.
	let row = session.run("sleep 0.2");
	assert!(
		session.state()["duration_ms"]
			.as_u64()
			.is_some_and(|ms| ms >= 200),
		"{}",
		session.state()
	);
	assert_eq!(session.prompt_char(), ok, "{}", dump(&session.term));
	// Ctrl+C abandons the line: a new prompt, without the last command's
	// duration.
	session.term.write(b"abc");
	assert!(session.wait(|term| row_text(term, row).ends_with("abc")), "{}", dump(&session.term));
	let count = states_sent(&session.raw) + 1;
	session.term.write(b"\x03");
	session.prompt(count);
	assert!(session.state().get("duration_ms").is_none(), "{}", session.state());
	assert_eq!(session.state()["status"], 0, "{}", session.state());
}

#[test]
fn fish_keeps_one_current_bar_that_follows_the_prompt() {
	let home = Home::new("fish-bars");
	home.write(CONFIG_PATH, CONFIG);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Lean) else {
		return;
	};
	// What the system's own fish configuration prints may come first
	// (Homebrew's direnv hook), but no empty line: the empty line before a
	// prompt is Tern's to draw, not the shell's.
	let mut rows = vec![session.prompt(1)];
	assert!(starts_the_screen_or_follows_text(&session.term, rows[0]), "{}", dump(&session.term));
	for line in ["echo one", "echo two", "echo three"] {
		rows.push(session.run(line));
	}
	// Each prompt: the command's output, then the next prompt's row.
	for &[a, b] in rows.array_windows() {
		assert_eq!(b, a + 2, "{}", dump(&session.term));
	}
	assert_eq!(states_sent(&session.raw), rows.len(), "one state per prompt");
	let expected = [BarState::Collapsed, BarState::Collapsed, BarState::Collapsed, BarState::Live];
	let expected: Vec<_> = rows.iter().copied().zip(expected).collect();
	assert_eq!(bar_states(&session.term), expected, "{}", dump(&session.term));

	// While a command runs, its prompt's bar stays current; the next prompt
	// takes over from it.
	let row = rows[3];
	// The `read` runs until the test opens the gate.
	let gate = home.dir.join("gate");
	fifo(&gate);
	run(&mut session.term, "read v <gate");
	let running = session.wait(|term| {
		!term.screen().prompt_bar_up() && term.screen().cursor_cell() == Some((row + 1, 0))
	});
	assert!(running, "{}", dump(&session.term));
	assert_eq!(live_bar(&session.term).map(|(at, _)| at), Some(row), "{}", dump(&session.term));
	std::fs::write(&gate, "\n").expect("opens the gate");
	let next = session.prompt(5);
	assert_eq!(next, row + 1, "{}", dump(&session.term));
	let states = bar_states(&session.term);
	assert_eq!(
		states[states.len() - 2..],
		[(row, BarState::Collapsed), (next, BarState::Live)],
		"{}",
		dump(&session.term)
	);

	// A redraw sends no new state: the current bar follows the prompt to the
	// top of the cleared screen.
	session.term.write(b"\x0c");
	let columns = session.columns;
	let moved = session.wait(|term| prompt_row(term, columns) == Some(0));
	assert!(moved, "{}", dump(&session.term));
	assert_eq!(states_sent(&session.raw), 5, "{}", dump(&session.term));
	assert_eq!(bar_states(&session.term), [(0, BarState::Live)], "{}", dump(&session.term));
	// So does `clear`, which starts a new prompt.
	session.run("echo above");
	assert_eq!(session.run("clear"), 0, "{}", dump(&session.term));
	assert_eq!(bar_states(&session.term), [(0, BarState::Live)], "{}", dump(&session.term));
	// Nothing of the prompt bar is part of the prompt fish measures.
	assert_eq!(count(&session.raw, b"\x1bk"), 0);
	assert_eq!(count(&session.raw, b"\x1b_npp;b;"), 0);
	assert_eq!(count(&session.raw, b"\x1b_npp;p;"), 0);
}

#[test]
fn fish_edits_right_after_the_blank_columns() {
	let home = Home::new("fish-cursor");
	home.write(CONFIG_PATH, CONFIG);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Lean) else {
		return;
	};
	let row = session.prompt(1);
	let columns = usize::from(session.columns);
	assert!(columns > 0, "lean has a prompt character");
	assert_eq!(row_text(&session.term, row).trim(), "", "{}", dump(&session.term));
	session.term.write(b"echo typed");
	let expected = format!("{}echo typed", " ".repeat(columns));
	let typed = session.wait(|term| {
		row_text(term, row) == expected
			&& term.screen().cursor_cell() == Some((row, expected.chars().count() as u16))
	});
	assert!(typed, "{}", dump(&session.term));
}

#[test]
fn fish_draws_every_preset_from_the_first_prompt() {
	let home = Home::new("fish-presets");
	home.write(CONFIG_PATH, CONFIG);
	for style in PromptStyle::ALL
		.into_iter()
		.filter(|style| *style != PromptStyle::Imported)
	{
		let Some(mut session) = Session::start(&home, &home.dir, style) else {
			return;
		};
		// `prompt` waits for the live bar and the cursor right after the
		// style's columns.
		let row = session.prompt(1);
		assert_eq!(
			row_text(&session.term, row).trim(),
			"",
			"{}: {}",
			style.name(),
			dump(&session.term)
		);
		assert!(!screen_text(&session.term).contains("CONFIG>"), "{}", dump(&session.term));
	}
}

#[test]
fn fish_tab_moves_through_its_own_open_menu() {
	let home = Home::new("fish-menu-tab");
	home.write(
		CONFIG_PATH,
		"set -g fish_greeting\nfunction pick; echo GOT-$argv; end\ncomplete -c pick -f -a 'alpha \
		 apricot avocado'\n",
	);
	let Some(mut session) =
		Session::start_with(&home, &home.dir, PromptStyle::Lean, &[("TERN_COMPLETE", "1")])
	else {
		return;
	};
	session.prompt(1);
	const REQUEST: &[u8] = b"\x1b_cmp;q;";
	session.term.write(b"pick a\x1b[Z");
	let menu = session.wait(|term| {
		let text = screen_text(term);
		["alpha", "apricot", "avocado"]
			.iter()
			.all(|word| text.contains(word))
	});
	assert!(menu, "{}", dump(&session.term));
	// Tab picks in fish's menu; the first Enter takes it, the second runs it.
	session.term.write(b"\t\r\r");
	let ran = session.wait(|term| screen_text(term).contains("GOT-a"));
	assert!(ran, "{}", dump(&session.term));
	assert_eq!(count(&session.raw, REQUEST), 0, "{}", dump(&session.term));
	// With the menu gone, Tab asks for Tern's list again.
	session.prompt(2);
	session.term.write(b"pick a\t");
	let asked = session.wait_raw(|_, raw| count(raw, REQUEST) == 1);
	assert!(asked, "{}", dump(&session.term));
}

/// A configuration whose prompts show the status they see.
const STATUS_CONFIG: &str = "\
set -g fish_greeting
function fish_prompt; echo \"OWN[$status]> \"; end
function fish_right_prompt; echo \"OWN-RIGHT[$status]\"; end
";

#[test]
fn fish_keeps_its_own_prompt_with_imported() {
	// The user's own powerlevel10k configuration is zsh's: fish draws its
	// own prompt, marked, and still reports its state for previews.
	let home = Home::new("fish-imported");
	home.write(CONFIG_PATH, STATUS_CONFIG);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Imported) else {
		return;
	};
	let shown =
		session.wait_raw(|term, raw| screen_text(term).contains("OWN[0]> ") && states_sent(raw) == 1);
	assert!(shown, "{}", dump(&session.term));
	run(&mut session.term, "false");
	let failed = session.wait_raw(|term, raw| {
		let text = screen_text(term);
		text.contains("OWN[1]> ") && text.contains("OWN-RIGHT[1]") && states_sent(raw) == 2
	});
	assert!(failed, "{}", dump(&session.term));
	assert_eq!(session.state()["status"], 1, "{}", session.state());
	assert!(bars(&session.term).is_empty(), "{}", dump(&session.term));
	assert_eq!(count(&session.raw, b"\x1b_npp;p;"), 0);
}

#[test]
fn fish_switches_between_styles_at_the_next_prompt() {
	let home = Home::new("fish-switch");
	home.write(CONFIG_PATH, STATUS_CONFIG);
	let Some(mut session) = Session::start(&home, &home.dir, PromptStyle::Lean) else {
		return;
	};
	session.prompt(1);
	// To the user's own prompt (imported), from the next prompt on.
	session.switch(PromptStyle::Imported);
	run(&mut session.term, "false");
	let own = session.wait_raw(|term, raw| {
		let text = screen_text(term);
		text.contains("OWN[1]> ")
			&& text.contains("OWN-RIGHT[1]")
			&& states_sent(raw) == 2
			// Input goes right after it, on its row.
			&& term.screen().cursor_cell().is_some_and(|(row, col)| {
				col == 8 && row_text(term, row).starts_with("OWN[1]> ")
			})
	});
	assert!(own, "{}", dump(&session.term));
	// No bar for the user's own prompt.
	assert!(live_bar(&session.term).is_none(), "{}", dump(&session.term));
	assert_eq!(session.state()["status"], 1, "{}", session.state());
	// To another preset: classic's columns, the user's prompt gone again.
	session.switch(PromptStyle::Classic);
	let row = session.run("true");
	assert_eq!(row_text(&session.term, row).trim(), "", "{}", dump(&session.term));
	assert_eq!(session.term.screen().cursor_cell(), Some((row, session.columns)));
	assert_eq!(session.state()["status"], 0, "{}", session.state());
	// A prompt defined meanwhile is the user's own from then on.
	session.run("function fish_prompt; echo LATER(echo '>') ; end");
	session.switch(PromptStyle::Imported);
	run(&mut session.term, "echo back");
	let later = session.wait(|term| screen_text(term).contains("LATER>"));
	assert!(later, "{}", dump(&session.term));
	// Without the file, the spawn's style stays.
	std::fs::remove_file(&session.file).expect("remove the control file");
	session.draw(PromptStyle::Lean);
	let count = states_sent(&session.raw) + 1;
	run(&mut session.term, "echo spawned");
	let row = session.prompt(count);
	assert_eq!(row_text(&session.term, row).trim(), "", "{}", dump(&session.term));
}
