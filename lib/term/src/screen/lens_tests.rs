//! Command lens behavior on the screen: diverting, native views, abort and
//! unwrap replay, lifetime, snapshots and text.

use std::sync::{
	Arc,
	atomic::{AtomicBool, AtomicUsize, Ordering},
};

use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
	CaptureFormat, Config, Event, Inbox, Invocation, Kind, Lens, Lenses, OutputLine, Screen,
	Surface, SurfaceClock, SurfaceEnv, SurfaceId, SurfaceMode, Terminal, output_lines,
};

/// Reads `ls` (a text node per output line) and `cat` (never a view);
/// remembers what it was asked and what its lenses saw.
#[derive(Default)]
struct TestLenses {
	/// (line, typed) of every `open`.
	asked:  Mutex<Vec<(String, String)>>,
	/// Every line a lens got.
	seen:   Arc<Mutex<Vec<OutputLine>>>,
	/// `view` calls.
	views:  Arc<AtomicUsize>,
	/// Every block a lens was opened on.
	opened: Arc<Mutex<Vec<SurfaceId>>>,
}

impl Lenses for TestLenses {
	fn open(&self, run: &Invocation<'_>) -> Option<Box<dyn Lens>> {
		self
			.asked
			.lock()
			.push((run.line.to_owned(), run.typed.to_owned()));
		let (reads, keeps) = match run.line.split_whitespace().next()? {
			"ls" => (true, false),
			"cat" => (false, false),
			"keep" => (false, true),
			_ => return None,
		};
		Some(Box::new(Collect {
			reads,
			keeps,
			lines: Vec::new(),
			tail: Vec::new(),
			seen: Arc::clone(&self.seen),
			views: Arc::clone(&self.views),
			opened: Arc::clone(&self.opened),
		}))
	}
}

/// A lens listing its lines and then its tail as text nodes (an empty list
/// too, as an `ls` lens lists an empty directory), or never showing
/// anything.
struct Collect {
	/// Whether it has a view.
	reads:  bool,
	/// Whether its block stays without a view.
	keeps:  bool,
	/// Lines so far.
	lines:  Vec<String>,
	/// The output after them while running.
	tail:   Vec<String>,
	/// Shared with [`TestLenses::seen`].
	seen:   Arc<Mutex<Vec<OutputLine>>>,
	/// Shared with [`TestLenses::views`].
	views:  Arc<AtomicUsize>,
	/// Shared with [`TestLenses::opened`].
	opened: Arc<Mutex<Vec<SurfaceId>>>,
}

impl Lens for Collect {
	fn id(&self) -> &'static str {
		"test.list"
	}

	fn keeps(&self) -> bool {
		self.keeps
	}

	fn line_only(&self) -> bool {
		self.keeps
	}

	fn opened(&mut self, block: SurfaceId) {
		self.opened.lock().push(block);
	}

	fn line(&mut self, line: &OutputLine) {
		self.lines.push(line.text.clone());
		self.seen.lock().push(line.clone());
	}

	fn tail(&mut self, lines: Vec<OutputLine>) {
		self.tail = lines.into_iter().map(|l| l.text).collect();
	}

	fn finish(&mut self, _status: i32) {
		self.tail.clear();
	}

	fn view(&mut self) -> Option<Value> {
		self.views.fetch_add(1, Ordering::Relaxed);
		let texts: Vec<Value> = self
			.lines
			.iter()
			.chain(&self.tail)
			.map(|t| json!({"k": "text", "p": {"text": t}}))
			.collect();
		self.reads.then(|| json!({"k": "col", "c": texts}))
	}
}

/// A `cols`×`rows` screen with the test lenses on (and surfaces too).
fn lensed(cols: u16, rows: u16, scrollback: usize) -> (Screen, Arc<TestLenses>) {
	let lenses = Arc::new(TestLenses::default());
	let config = Config {
		scrollback_lines: scrollback,
		surfaces: true,
		lenses: Some(Arc::clone(&lenses) as Arc<dyn Lenses>),
		..Config::default()
	};
	let mut s = Screen::with_config(cols, rows, config);
	s.set_surface_env(SurfaceEnv { enabled: true, lenses: true, ..SurfaceEnv::default() });
	(s, lenses)
}

/// The same screen without lenses.
fn plain(cols: u16, rows: u16, scrollback: usize) -> Screen {
	let config = Config { scrollback_lines: scrollback, surfaces: true, ..Config::default() };
	Screen::with_config(cols, rows, config)
}

/// `OSC 133;C` for `line`, `%q`-quoted.
fn run(line: &str) -> String {
	format!("\x1b]133;C;cmdline={}\x07", line.replace(' ', "\\ "))
}

/// The screen's lens block, if any.
fn block(s: &Screen) -> Option<&Surface> {
	s.surfaces().iter().find(|x| x.mode() == SurfaceMode::Block)
}

/// A prop of the block's `b` node.
fn prop(s: &Screen, key: &str) -> Value {
	block(s)
		.and_then(|b| b.doc().get("b"))
		.and_then(|b| b.prop(key))
		.cloned()
		.unwrap_or(Value::Null)
}

/// The texts of the block's native view.
fn native(s: &Screen) -> Vec<String> {
	let mut out = Vec::new();
	if let Some(doc) = block(s).map(Surface::doc)
		&& let Some(native) = doc.get("native")
	{
		doc.walk(native, &mut |node| {
			if node.kind() == Kind::Text {
				out.push(node.text().to_owned());
			}
		});
	}
	out
}

/// Each text node of the block's native view: its id and the stamps it last
/// changed at.
fn stamps(s: &Screen) -> Vec<(String, u64, u64)> {
	let mut out = Vec::new();
	if let Some(doc) = block(s).map(Surface::doc)
		&& let Some(native) = doc.get("native")
	{
		doc.check();
		doc.walk(native, &mut |node| {
			if node.kind() == Kind::Text {
				out.push((node.id().to_owned(), node.version(), node.subtree()));
			}
		});
	}
	out
}

/// Panics unless the two screens show the same grid, cursor and text.
fn assert_same(lensed: &Screen, plain: &Screen) {
	assert!(block(lensed).is_none(), "the block is gone");
	assert_eq!(lensed.grid, plain.grid);
	assert_eq!(lensed.scroll.main_stash, plain.scroll.main_stash);
	assert_eq!(
		(lensed.cursor.row, lensed.cursor.col, lensed.cursor.wrap_pending),
		(plain.cursor.row, plain.cursor.col, plain.cursor.wrap_pending)
	);
	assert_eq!(
		lensed.capture(CaptureFormat::Text, crate::Capture { scrollback: true, surfaces: false },),
		plain.capture(CaptureFormat::Text, crate::Capture { scrollback: true, surfaces: false },)
	);
}

#[test]
fn output_is_diverted_into_a_block_with_a_native_view() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls -la").as_bytes());
	s.feed(b"a.txt\r\n\x1b[1mb.txt\x1b[m\r\n");
	assert_eq!(prop(&s, "state"), "running");
	assert_eq!(prop(&s, "cmd"), "ls -la");
	assert_eq!(block(&s).and_then(Surface::role), Some("lens.test.list"));
	assert_eq!(block(&s).and_then(Surface::block_raw), Some("a.txt\r\n\x1b[1mb.txt\x1b[m\r\n"));
	assert!(
		(0..s.rows()).all(|row| !s.runs(row).iter().any(|r| r.text.contains("a.txt"))),
		"the grid never sees the output"
	);
	// Queries are still answered by the screen, and the capture goes on.
	s.feed(b"\x1b[c");
	assert!(!s.take_replies().is_empty());
	assert!(s.shell.lens.is_some());
	// Blocks are no program's: nothing listens, nothing owns the pane.
	assert!(!s.surfaces().listening());
	assert!(s.owning_anchor().is_none());
	s.feed(b"\x1b]133;D;3\x07");
	assert_eq!(prop(&s, "state"), "done");
	assert_eq!(prop(&s, "exit"), 3);
	assert_eq!(native(&s), ["a.txt", "b.txt"]);
	let seen = lenses.seen.lock();
	assert_eq!(seen[1].styles.len(), 1, "bold is a style: {:?}", seen[1].styles);
	assert_eq!(seen[1].styles[0].0, 0..5);
	assert!(!s.surfaces().listening());
	assert_eq!(s.anchors().len(), 1);
}

#[test]
fn selection_includes_the_lens_from_either_edge_of_its_anchor() {
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"a.txt\r\n\x1b[1mb.txt\x1b[m\r\n\x1b]133;D;0\x07");
	let row = u16::try_from(s.anchors()[0].0).unwrap();
	s.select((row, 0), (0, 2));
	assert_eq!(s.selection_text().as_deref(), Some("ls\na.txt\nb.txt"));
	s.select((row, 19), (row + 1, 0));
	assert_eq!(s.selection_text().as_deref(), Some("a.txt\nb.txt"));
}

#[test]
fn lines_join_wraps_resolve_overwrites_and_keep_links() {
	let (mut s, lenses) = lensed(10, 4, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"abcdefghijklmno\r\n50%\r100%\r\n\x1b[31mred\x1b[m \x1b]8;;http://x\x07link\x1b]8;;\x07   \r\n");
	s.feed(b"\x1b]133;D;0\x07");
	let seen = lenses.seen.lock();
	let texts: Vec<&str> = seen.iter().map(|l| l.text.as_str()).collect();
	assert_eq!(texts, ["abcdefghijklmno", "100%", "red link"]);
	assert_eq!(seen[2].styles.len(), 1);
	assert_eq!(seen[2].styles[0].0, 0..3);
	assert_eq!(seen[2].links, [(4..8, "http://x".to_owned())]);
}

#[test]
fn views_are_throttled_while_running() {
	let (mut s, lenses) = lensed(20, 4, 100);
	s.set_surface_clock(1000);
	s.feed(run("ls").as_bytes());
	// Lines reach the lens once they scroll off the scratch screen.
	s.feed("x\r\n".repeat(12).as_bytes());
	assert_eq!(lenses.views.load(Ordering::Relaxed), 1);
	s.set_surface_clock(1100);
	s.feed(b"y\r\n");
	assert_eq!(lenses.views.load(Ordering::Relaxed), 1, "within the tick");
	s.set_surface_clock(1300);
	s.feed(b"z\r\n");
	assert_eq!(lenses.views.load(Ordering::Relaxed), 2);
	s.set_surface_clock(2000);
	s.feed(b"");
	assert_eq!(lenses.views.load(Ordering::Relaxed), 2, "no new output, no view");
	s.feed(b"\x1b]133;D;0\x07");
	assert_eq!(lenses.views.load(Ordering::Relaxed), 3, "always at the finish");
	assert_eq!(native(&s).len(), 14);
}

#[test]
fn a_view_that_grew_changes_only_what_it_gained() {
	let (mut s, _) = lensed(20, 4, 100);
	s.set_surface_clock(1000);
	s.feed(run("ls").as_bytes());
	s.feed("x\r\n".repeat(12).as_bytes());
	let before = stamps(&s);
	assert_eq!(before.len(), 12);
	s.set_surface_clock(1300);
	s.feed(b"y\r\nz\r\n");
	let after = stamps(&s);
	assert_eq!(native(&s)[12..], ["y", "z"]);
	assert_eq!(after[..12], before, "the lines it had keep their nodes, untouched");
	s.feed(b"\x1b]133;D;0\x07");
	assert_eq!(stamps(&s)[..14], after);
}

#[test]
fn a_prompt_waiting_for_input_shows_once_the_tick_allows() {
	let (mut screen, _) = lensed(20, 4, 100);
	screen.set_surface_clock(1000);
	let inbox = Inbox::new();
	let mut term = Terminal::remote(screen, crate::pty::Silent, &inbox);
	inbox.push(format!("{}==> Upgrading\r\n", run("ls")).as_bytes());
	term.pump();
	assert_eq!(native(term.screen()), ["==> Upgrading"], "the live tail shows");
	assert_eq!(term.sync_deadline(), None, "nothing held back");
	// The prompt comes within the tick, with no newline, and output stops.
	term.set_surface_clock(SurfaceClock::Fixed(1100));
	inbox.push(b"Proceed? [y/N] ");
	term.pump();
	assert_eq!(native(term.screen()), ["==> Upgrading"]);
	assert!(term.sync_deadline().is_some(), "the host wakes for it");
	term.set_surface_clock(SurfaceClock::Fixed(1350));
	assert!(term.pump(), "the block changed with no output");
	assert_eq!(native(term.screen()), ["==> Upgrading", "Proceed? [y/N]"]);
	assert_eq!(term.sync_deadline(), None);
	// Answered and finished, the tail's lines are delivered once.
	inbox.push(b"y\r\ndone\r\n\x1b]133;D;0\x07");
	term.pump();
	assert_eq!(native(term.screen()), ["==> Upgrading", "Proceed? [y/N] y", "done"]);
}

#[test]
fn a_prompt_in_a_block_is_the_one_the_program_rests_at() {
	let (mut s, _) = lensed(20, 6, 100);
	s.set_surface_clock(1000);
	s.feed(run("ls").as_bytes());
	assert!(block(&s).is_some());
	s.feed(b"==> Installing\r\n");
	assert!(!s.after_prompt());
	s.set_surface_clock(1300);
	s.feed(b"[sudo] password for me: ");
	assert!(s.after_prompt());
	// The next one reads the same.
	let printed = s.printed();
	s.feed(b"\r\n[sudo] password for me: ");
	assert!(s.after_prompt());
	assert_ne!(s.printed(), printed);
	// Going back to the grid, it is still that prompt.
	let printed = s.printed();
	s.feed(b"\x1b[6n");
	assert!(block(&s).is_none());
	assert!(s.after_prompt());
	assert_eq!(s.printed(), printed);
}

#[test]
fn interactive_output_aborts_and_replays_into_an_identical_grid() {
	let triggers: [&[u8]; 6] = [
		b"\x1b[?1049hfull\x1b[?1049l",
		b"\x1b[?2004h",
		b"\x1b[6n",
		b"\x1bP$qm\x1b\\",
		b"\x1b[>1u",
		b"\x1b=",
	];
	// Where the anchor goes. At the bottom row, so that anchoring scrolls:
	// after a prompt ending its line, after one leaving the cursor on it
	// (ending it scrolls once more), and with a wide character ending the
	// row that scrolls off. Mid-screen, scrolling nothing: below a prompt,
	// on the cursor's row, and over text below the cursor.
	let prompts = [
		"1\r\n2\r\n3\r\n\x1b]133;A\x07$ ls\r\n",
		"1\r\n2\r\n3\r\n\x1b]133;A\x07$ ls",
		"0123456789\u{4e16}\r\n2\r\n\x1b]133;A\x07$ ls\r\n",
		"\x1b]133;A\x07$ ls\r\n",
		"\x1b]133;A\x07$ ls",
		"1\r\n2\r\n3\r\n\x1b[H\x1b]133;A\x07$ ls",
	];
	// Output before the trigger, or none: the grid it replays into is the
	// one before anchoring, row for row.
	let outputs: [&[u8]; 2] = [b"one\r\n\x1b[32mtwo", b""];
	for trigger in triggers {
		for prompt in prompts {
			for output in outputs {
				let (mut s, _) = lensed(12, 4, 100);
				let mut p = plain(12, 4, 100);
				let mut bytes = prompt.as_bytes().to_vec();
				bytes.extend_from_slice(run("ls").as_bytes());
				let chunks: [&[u8]; 4] = [&bytes, output, trigger, b" after\r\n"];
				for (i, chunk) in chunks.into_iter().enumerate() {
					s.feed(chunk);
					p.feed(chunk);
					if i == 1 {
						assert!(block(&s).is_some(), "diverting before the trigger");
					}
					if i >= 2 {
						assert_same(&s, &p);
					}
				}
				assert_eq!(s.take_replies(), p.take_replies());
				s.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
				p.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
				assert_same(&s, &p);
			}
		}
	}
}

#[test]
fn output_no_lens_reads_unwraps_into_an_identical_grid() {
	let (mut s, lenses) = lensed(12, 5, 100);
	let mut p = plain(12, 5, 100);
	let bytes = [
		"\x1b]133;A\x07$ cat f\r\n".to_owned(),
		run("cat f"),
		"line one is long\r\n\x1b[31mtwo\x1b[m\r\n".to_owned(),
		"\x1b]133;D;1\x07\x1b]133;A\x07$ ".to_owned(),
	];
	for chunk in &bytes {
		s.feed(chunk.as_bytes());
		p.feed(chunk.as_bytes());
	}
	assert_eq!(lenses.seen.lock().len(), 2, "the lens read it");
	assert_same(&s, &p);
	assert_eq!(s.prompt_mark(4), p.prompt_mark(4));
}

#[test]
fn a_command_that_printed_nothing_unwraps_into_an_identical_grid() {
	// `ls` in an empty directory: the lens has a view, an empty listing, but
	// the cursor goes back where the shell left it (a `ConPTY` draws the
	// prompt and its echo from its own screen, which has no anchor row).
	for output in ["", "\r\n", "  \r\n\r\n"] {
		let (mut s, lenses) = lensed(12, 5, 100);
		let mut p = plain(12, 5, 100);
		let bytes = [
			"\x1b]133;A\x07$ ls\r\n".to_owned(),
			run("ls"),
			output.to_owned(),
			"\x1b]133;D;0\x07\x1b]133;A\x07$ ".to_owned(),
		];
		for chunk in &bytes {
			s.feed(chunk.as_bytes());
			p.feed(chunk.as_bytes());
		}
		assert!(lenses.seen.lock().iter().all(|l| l.text.is_empty()), "{output:?}");
		assert_same(&s, &p);
	}
}

#[test]
fn a_keeping_lens_without_a_view_ends_done() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.set_surface_clock(1000);
	s.feed(run("keep f").as_bytes());
	s.feed(b"one\r\ntwo\r\n");
	s.set_surface_clock(1500);
	s.feed(b"\x1b]133;D;2\x07");
	assert_eq!(lenses.seen.lock().len(), 2);
	assert_eq!(prop(&s, "state"), "done");
	assert_eq!(prop(&s, "exit"), 2);
	assert!(prop(&s, "took").is_u64(), "took: {}", prop(&s, "took"));
	assert!(native(&s).is_empty());
	assert_eq!(block(&s).and_then(Surface::block_raw), Some("one\r\ntwo\r\n"));
}

#[test]
fn opened_gets_the_block_and_set_lens_view_drives_native() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.feed(run("keep f").as_bytes());
	let key = block(&s).map(Surface::key).expect("block");
	assert_eq!(*lenses.opened.lock(), [key]);
	s.feed(b"x\r\n");
	assert!(s.set_lens_view(key, Some(json!({"k": "text", "p": {"text": "first"}}))));
	assert_eq!(native(&s), ["first"]);
	s.feed(b"\x1b]133;D;0\x07");
	assert!(s.set_lens_view(key, Some(json!({"k": "text", "p": {"text": "second"}}))));
	assert_eq!(native(&s), ["second"]);
	assert!(s.set_lens_view(key, None));
	assert!(native(&s).is_empty());
	assert!(block(&s).and_then(|b| b.doc().get("native")).is_none());
	assert_eq!(prop(&s, "state"), "done");

	let missing = SurfaceId::new(key.get() + 100).expect("nonzero");
	assert!(!s.set_lens_view(missing, None));
	s.feed(b"\x1b_tsp;o;{\"id\":\"p1\"}\x1b\\");
	let inline = s
		.surfaces()
		.iter()
		.find(|x| x.mode() == SurfaceMode::Inline)
		.map(Surface::key)
		.expect("inline surface");
	assert!(!s.set_lens_view(inline, Some(json!({"k": "text"}))));
}

#[test]
fn a_view_replaces_the_nodes_it_cannot_patch() {
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("keep f").as_bytes());
	let key = block(&s).map(Surface::key).expect("block");
	let col = |texts: &[Value]| json!({"k": "col", "c": texts});
	let text = |t: &str| json!({"k": "text", "p": {"text": t}});
	let prop_of = |s: &Screen, id: &str, key: &str| {
		block(s)
			.and_then(|b| b.doc().get(id))
			.and_then(|n| n.prop(key))
			.cloned()
	};

	let muted = json!({"k": "text", "p": {"text": "b", "s": "muted"}});
	s.set_lens_view(key, Some(col(&[text("a"), muted])));
	let first = stamps(&s);
	s.set_lens_view(key, Some(col(&[text("a"), text("b"), text("c")])));
	assert_eq!(native(&s), ["a", "b", "c"]);
	assert_eq!(stamps(&s)[0], first[0], "the same node stays");
	assert_ne!(stamps(&s)[1], first[1]);
	assert_eq!(prop_of(&s, &first[1].0, "s"), None, "a dropped prop goes");

	s.set_lens_view(key, Some(col(&[text("a")])));
	assert_eq!(native(&s), ["a"]);
	assert_eq!(stamps(&s), first[..1], "what it lost goes");

	// The root changing kind, a node's kind changing in its place, and ids
	// of the lens's own.
	s.set_lens_view(key, Some(text("t")));
	assert_eq!(native(&s), ["t"]);
	s.set_lens_view(key, Some(col(&[json!({"k": "md", "p": {"text": "m"}}), text("u")])));
	s.set_lens_view(key, Some(col(&[text("v"), text("u")])));
	assert_eq!(native(&s), ["v", "u"]);
	s.set_lens_view(key, Some(col(&[json!({"id": "mine", "k": "text", "p": {"text": "w"}})])));
	assert_eq!(native(&s), ["w"]);
	s.set_lens_view(key, Some(col(&[text("a")])));
	assert_eq!(native(&s), ["a"]);
	assert_eq!(stamps(&s).len(), 1, "the lens's own node went");
	assert_eq!(prop_of(&s, "mine", "text"), None);
}

#[test]
fn output_lines_match_what_a_lens_reads() {
	for bytes in [
		&b"abcdefghijklmnopqrstuvwxyz\r\nshort\r\n"[..],
		b"50%\r100%\r\nab\rX\r\n\x1b[1mbold\x1b[m tail",
	] {
		let (mut s, lenses) = lensed(10, 4, 100);
		s.feed(run("ls").as_bytes());
		s.feed(bytes);
		s.feed(b"\x1b]133;D;0\x07");
		let raw = block(&s)
			.and_then(Surface::block_raw)
			.expect("raw")
			.to_owned();
		assert_eq!(output_lines(&raw, block(&s).unwrap().block_layout()), *lenses.seen.lock());
	}
}

#[test]
fn a_pane_of_progress_rows_replaces_each_frame_without_losing_finished_lines() {
	let (mut s, lenses) = lensed(112, 32, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"\x1b[?7l");
	let finished = (0..35)
		.map(|i| format!("Bottle {i:<80} Downloaded 12.7MB"))
		.collect::<Vec<_>>();
	for done in &finished[..3] {
		let frame = format!(
			"\x1b[?2026h{done}\x1b[K\r\n{}pending\x1b[K\x1b[31F\x1b[?2026l",
			"pending\x1b[K\r\n".repeat(31),
		);
		s.feed(frame.as_bytes());
	}
	s.feed(finished[3..].join("\x1b[K\r\n").as_bytes());
	s.feed(b"\x1b[K\x1b[?7h\x1b]133;D;0\x07");
	assert_eq!(native(&s), finished);
	let surface = block(&s).unwrap();
	let text = finished.join("\n");
	assert_eq!(surface.block_text().as_deref(), Some(text.as_str()));
	assert_eq!(s.scrollback_text(), format!("{text}\n"));
	assert_eq!(
		output_lines(surface.block_raw().unwrap(), surface.block_layout()),
		*lenses.seen.lock()
	);
}

#[test]
fn a_line_reader_gets_live_updates_without_waiting_for_a_tall_pane_to_fill() {
	let (mut s, lenses) = lensed(100, 40, 100);
	s.feed(run("keep").as_bytes());
	let replies = (1..=12).map(|n| format!("reply {n}")).collect::<Vec<_>>();
	s.feed(replies.join("\r\n").as_bytes());
	assert_eq!(lenses.seen.lock().first().unwrap().text, replies[0]);
	s.feed(b"\x1b]133;D;0\x07");
	let seen = lenses.seen.lock();
	assert!(seen.iter().map(|line| &line.text).eq(&replies));
}

#[test]
fn a_line_reader_gets_the_complete_prefix_before_a_long_unfinished_line() {
	let (mut s, lenses) = lensed(8, 10, 100);
	s.feed(run("keep").as_bytes());
	s.feed(b"ready\r\n");
	let long = "01234567".repeat(14);
	s.feed(long.as_bytes());
	assert_eq!(lenses.seen.lock().first().unwrap().text, "ready");
	s.feed(b"\x1b]133;D;0\x07");
	let seen = lenses.seen.lock();
	assert_eq!(seen.iter().map(|l| &*l.text).collect::<Vec<_>>(), ["ready", &long]);
}

#[test]
fn a_wrapped_line_keeps_its_prefix_past_the_scratch_history_limit() {
	let (mut s, lenses) = lensed(4, 2, 100);
	s.feed(run("keep").as_bytes());
	let cap = s.shell.lens.as_mut().expect("capturing");
	cap.scratch.set_scrollback_lines(2);
	s.feed(b"\x1b[31mfirst\x1b[0m chunk ");
	s.feed(b"and another chunk");
	s.feed(b"\r\nnext\r\nlast\x1b]133;D;0\x07");
	let seen = lenses.seen.lock();
	assert_eq!(seen.iter().map(|l| &*l.text).collect::<Vec<_>>(), [
		"first chunk and another chunk",
		"next",
		"last"
	]);
	assert_eq!(seen[0].styles[0].0, 0..5);
}

#[test]
fn temporary_narrowing_preserves_retired_lines_for_copy_and_export() {
	let raw = "first123\r\nsecond12\r\nthird123\r\nlast";
	let layout =
		crate::BlockLayout { initial: (8, 2), resizes: vec![(raw.len(), 2, 2), (raw.len(), 8, 2)] };
	// Model a large history with a small cap. Two retired lines must not
	// become eight, evicting the start just to reflow it back again.
	let mut scratch = layout.screen(4);
	layout.feed_more(&mut scratch, raw, 0, 0, &mut []);
	let capture = crate::Capture { scrollback: true, surfaces: false };
	let text = "first123\nsecond12\nthird123\nlast\n";
	assert_eq!(scratch.capture(CaptureFormat::Text, capture), text);
	assert!(scratch.capture(CaptureFormat::Html, capture).contains(text));
}

#[test]
fn replay_keeps_wrapped_prefixes_but_honors_erasing_scrollback_after_a_resize() {
	let raw = "0123456789abcdefghijklmnop";
	let layout = crate::BlockLayout { initial: (8, 2), resizes: vec![(raw.len(), 2, 2)] };
	let mut scratch = layout.screen(3);
	layout.feed_more(&mut scratch, raw, 0, 0, &mut []);
	let capture = crate::Capture { scrollback: true, surfaces: false };
	assert_eq!(scratch.capture(CaptureFormat::Text, capture), format!("{raw}\n"));
	assert!(scratch.capture(CaptureFormat::Html, capture).contains(raw));
	let raw = "old\r\nlost\r\npast\r\nmore";
	let layout = crate::BlockLayout { initial: (8, 2), resizes: vec![(raw.len(), 9, 2)] };
	let replay = Screen::block_screen(&format!("{raw}\x1b[3J\x1b[2J\x1b[Hdone"), &layout);
	assert_eq!(replay.capture(CaptureFormat::Text, capture), "done\n");
	assert!(!replay.capture(CaptureFormat::Html, capture).contains("old"));
}

#[test]
fn erasing_scrollback_cannot_retract_lines_already_read_by_a_lens() {
	// Retire "old" by shrinking or by scrolling. An unfinished wrap in
	// history, unlike "old", must still disappear with the cleared grid.
	for (rows, tail) in [(8, "keep\r\nnew"), (2, "keep\r\nnew"), (8, "0123456789abcdefghij")] {
		let (mut live, lenses) = lensed(8, rows, 100);
		live.feed(run("ls").as_bytes());
		live.feed(format!("old\r\n{tail}").as_bytes());
		live.resize(8, 2);
		live.feed(b"\x1b[3J\x1b[Hdone");
		let config = Config { lenses: Some(Arc::new(TestLenses::default())), ..Config::default() };
		let mut restored = Screen::restore(&live.save(), config).unwrap();
		for screen in [&mut live, &mut restored] {
			screen.feed(b"\x1b]133;D;0\x07");
			assert_eq!(native(screen), ["old", "done"]);
			let surface = block(screen).unwrap();
			assert_eq!(surface.block_text().as_deref(), Some("done"));
			assert_eq!(
				output_lines(surface.block_raw().unwrap(), surface.block_layout()),
				*lenses.seen.lock()
			);
		}
	}
}

#[test]
fn resizing_captured_sized_text_keeps_the_text_and_intact_rectangles() {
	let raw = "==> Installing\r\n\x1b]66;s=2;ZIP\x07";
	for (cols, rows) in [(100, 31), (80, 30), (100, 1)] {
		let layout =
			crate::BlockLayout { initial: (100, 30), resizes: vec![(raw.len(), cols, rows)] };
		let replay = Screen::block_screen(&format!("{raw}!"), &layout);
		let text = replay.scrollback_text();
		assert!(text.contains("Installing\nZIP!"), "{cols}×{rows}: {text:?}");
		if cols == 100 && rows == 31 {
			assert!(replay.has_tall_multicell_at_range(1));
		}
	}
}

#[test]
fn captured_sized_text_survives_growing_past_a_wrapped_history_boundary() {
	for (prefix, h, next) in [("123456789", 3, 4), ("A\r\nB", 4, 3)] {
		let raw = format!("{prefix}\r\n\x1b]66;s=2;Z\x07");
		let layout = crate::BlockLayout { initial: (8, h), resizes: vec![(raw.len(), 8, next)] };
		let replay = Screen::block_screen(&format!("{raw}\x1b[2G!"), &layout);
		assert_eq!(replay.scrollback_text().trim_end(), format!("{}\n !", prefix.replace('\r', "")));
	}
}

#[test]
fn shrinking_past_one_glyph_does_not_dismantle_the_next() {
	for (raw, rows, expected) in [
		("\x1b]66;s=2;A\x07\x1b[3;1H\x1b]66;s=2;Z\x07", 4, "A\n\n !"),
		("\x1b[5G\x1b]66;s=2;A\x07\x1b[2;1H\x1b]66;s=2;Z\x07", 3, "    A\n !"),
	] {
		let layout =
			crate::BlockLayout { initial: (8, rows), resizes: vec![(raw.len(), 8, rows - 1)] };
		let replay = Screen::block_screen(&format!("{raw}\x1b[2G!"), &layout);
		assert_eq!(replay.scrollback_text().trim_end(), expected);
	}
}

#[test]
fn an_unused_savepoint_cannot_join_a_hard_line_break() {
	let raw = "abc\x1b[7G\x1b7\r";
	let layout = crate::BlockLayout { initial: (8, 4), resizes: vec![(raw.len(), 4, 4)] };
	let replay = Screen::block_screen(&format!("{raw}\nX"), &layout);
	assert_eq!(replay.scrollback_text().trim_end(), "abc\nX");
}

#[test]
fn an_erased_saved_tail_does_not_retire_live_output() {
	let raw = "old\r\nabcdefghijklm\x1b[2K\x1b7\x1b[H";
	for cols in [8, 10, 16] {
		let layout = crate::BlockLayout { initial: (8, 4), resizes: vec![(raw.len(), cols, 2)] };
		let replay = Screen::block_screen(&format!("{raw}\x1b[2J\x1b[Hdone"), &layout);
		assert_eq!(replay.scrollback_text().trim_end(), "done");
	}
}

#[test]
fn saved_insertion_on_an_erased_continuation_rejoins_the_prefix() {
	let raw = "abcdefghijklm\x1b[2K\x1b7\x1b[H";
	let layout = crate::BlockLayout { initial: (8, 4), resizes: vec![(raw.len(), 16, 4)] };
	let replay = Screen::block_screen(&format!("{raw}\x1b8X"), &layout);
	assert_eq!(replay.scrollback_text().trim_end(), "abcdefgh     X");
}

#[test]
fn repeated_resizes_keep_the_cursor_gap_before_new_text() {
	let raw = "abcdefghijklm\x1b[2K";
	for width in [4, 16] {
		let layout = crate::BlockLayout {
			initial: (8, 4),
			resizes: vec![(raw.len(), width, 4), (raw.len(), 8, 4)],
		};
		let replay = Screen::block_screen(&format!("{raw}X"), &layout);
		assert_eq!(replay.scrollback_text().trim_end(), "abcdefgh     X");
	}
	let first = "a\x1b[6GX";
	let erased = format!("{first}\r\x1b[K");
	let layout = crate::BlockLayout {
		initial: (8, 4),
		resizes: vec![(first.len(), 4, 4), (erased.len(), 8, 4)],
	};
	let replay = Screen::block_screen(&format!("{erased}Y"), &layout);
	assert_eq!(replay.scrollback_text().trim_end(), "a   Y");
}

#[test]
fn resizing_an_erased_continuation_preserves_the_preceding_text() {
	for (raw, expected) in [("abcdefghi\r\x1b[K", "abcdefghX"), ("abcdefghi\x1b[2K", "abcdefgh X")] {
		for cols in [4, 8, 10] {
			let layout = crate::BlockLayout { initial: (8, 3), resizes: vec![(raw.len(), cols, 3)] };
			let replay = Screen::block_screen(&format!("{raw}X"), &layout);
			assert_eq!(replay.scrollback_text().trim_end(), expected, "{cols} columns");
		}
	}
}

#[test]
fn captured_sized_text_keeps_its_position_across_a_wrap() {
	let raw = "a\x1b[8G\x1b]66;s=2;Z\x07";
	let layout = crate::BlockLayout { initial: (8, 3), resizes: vec![(raw.len(), 10, 3)] };
	assert_eq!(
		Screen::block_screen(raw, &layout)
			.scrollback_text()
			.trim_end(),
		"a      Z"
	);
}

#[test]
fn a_resize_at_the_right_margin_does_not_overwrite_the_last_character() {
	let capture = crate::Capture { scrollback: true, surfaces: false };
	for (before, after) in [(8, 8), (8, 12), (8, 4), (10, 8), (10, 4)] {
		let layout = crate::BlockLayout { initial: (before, 30), resizes: vec![(8, after, 35)] };
		for layout in [layout.clone().for_lines(), layout] {
			let replay = Screen::block_screen("abcdefghi", &layout);
			assert_eq!(replay.capture(CaptureFormat::Text, capture), "abcdefghi\n");
		}
	}
}

#[test]
fn restoring_the_cursor_keeps_the_insertion_point_across_a_resize() {
	let prefix = "abcdefgh\x1b7\r";
	let capture = crate::Capture { scrollback: true, surfaces: false };
	for (before, after) in [(10, 8), (8, 12), (8, 4)] {
		let layout =
			crate::BlockLayout { initial: (before, 3), resizes: vec![(prefix.len(), after, 3)] };
		let replay = Screen::block_screen(&format!("{prefix}\x1b8i"), &layout);
		assert_eq!(replay.capture(CaptureFormat::Text, capture), "abcdefghi\n");
	}
}

#[test]
fn a_resize_preserves_blank_rows_through_a_positioned_cursor() {
	for (save, restore) in [("", ""), ("\x1b7\x1b[H", "\x1b8")] {
		let raw = format!("one\r\n\r\n\x1b[5G{save}");
		let layout = crate::BlockLayout { initial: (10, 4), resizes: vec![(raw.len(), 10, 5)] };
		let replay = Screen::block_screen(&format!("{raw}{restore}tail"), &layout);
		let capture = crate::Capture { scrollback: true, surfaces: false };
		assert_eq!(replay.capture(CaptureFormat::Text, capture), "one\n\n    tail\n");
	}
}

#[test]
fn a_saved_blank_row_does_not_scroll_away_a_progress_redraw() {
	for (cols, saved, expected) in
		[(12, "8;2", "new\n\n\n X"), (6, "8;1", "new\n\n\nX"), (6, "3;2", "new\n\n X")]
	{
		let (mut s, _) = lensed(12, 8, 100);
		s.feed(run("ls").as_bytes());
		s.feed(format!("\x1b[{saved}H\x1b7\x1b[Hold").as_bytes());
		s.resize(cols, 4);
		s.feed(b"\rnew");
		assert_eq!(block(&s).unwrap().block_text().as_deref(), Some("new"));
		s.feed(b"\x1b8X\x1b]133;D;0\x07");
		assert_eq!(native(&s).join("\n"), expected);
		assert_eq!(block(&s).unwrap().block_text().as_deref(), Some(expected));
	}
}

#[test]
fn a_resize_splitting_a_tab_keeps_later_cursor_edits_at_the_pty_column() {
	let prefix = format!("{}\tX", "a".repeat(57));
	let layout = crate::BlockLayout { initial: (80, 24), resizes: vec![(prefix.len(), 60, 24)] };
	let raw = format!("{prefix}\x1b[5GY");
	let replay = Screen::block_screen(&raw, &layout);
	assert_eq!(replay.scrollback_text(), format!("{}       Y\n", "a".repeat(57)));
}

#[test]
fn a_selected_wrap_does_not_expand_to_include_the_next_wide_character() {
	let layout = crate::BlockLayout { initial: (4, 3), resizes: Vec::new() };
	let mut scratch = Screen::block_screen("abc界d", &layout);
	let mut cells = [(0, 0), (0, 4)];
	scratch.resize_tracking(8, 3, &mut cells);
	scratch.select((0, 0), (cells[1].0 as u16, cells[1].1 as u16 - 1));
	assert_eq!(scratch.selection_text().as_deref(), Some("abc"));
}

#[test]
fn wrapping_inside_a_cursor_gap_preserves_the_download_column_in_all_captures() {
	let what = crate::Capture { scrollback: true, surfaces: false };
	let expected = format!("{:<59}Downloaded 12.7MB\n", "mise");
	for position in ["\x1b[60G", "\x1b[55C"] {
		let mut screen = Screen::new(80, 24);
		screen.feed(format!("mise{position}Downloaded 12.7MB").as_bytes());
		for (cols, rows) in [(40, 24), (12, 2), (80, 24)] {
			screen.resize(cols, rows);
			assert_eq!(screen.capture(CaptureFormat::Text, what), expected);
			assert_eq!(screen.capture(CaptureFormat::Ansi, what), expected);
			assert!(
				screen
					.capture(CaptureFormat::Html, what)
					.contains(&expected)
			);
			let mut restored = Screen::restore(&screen.save(), Config::default()).unwrap();
			restored.restore_history(&screen.save_history()).unwrap();
			screen = restored;
			assert_eq!(screen.capture(CaptureFormat::Text, what), expected);
		}
	}
}

#[test]
fn wrapping_a_wide_glyph_preserves_a_cursor_gap_but_not_the_unused_margin() {
	for initial in [8, 20] {
		for glyph in ["界", "\u{2764}\u{fe0f}"] {
			let mut screen = Screen::new(initial, 3);
			screen.feed(format!("a\x1b[8G{glyph}b").as_bytes());
			for cols in [8, 5, 20] {
				screen.resize(cols, 3);
				assert_eq!(screen.scrollback_text(), format!("a      {glyph}b\n"));
			}
		}
	}
}

#[test]
fn selecting_a_cursor_gap_stops_before_the_wide_margin_across_resizes() {
	let layout = crate::BlockLayout { initial: (8, 3), resizes: Vec::new() };
	let mut s = Screen::block_screen("a\x1b[8G界", &layout);
	let mut cells = [(0, 0), (0, 8)];
	for cols in [8, 10, 4, 12] {
		s.resize_tracking(cols, 3, &mut cells);
		let (row, end) = cells[1];
		let last = if end == 0 {
			(row as u16 - 1, cols - 1)
		} else {
			(row as u16, end as u16 - 1)
		};
		s.select((0, 0), last);
		assert_eq!(s.selection_text().as_deref(), Some("a      "), "{cols} columns: {cells:?}");
	}
}

#[test]
fn wrap_padding_is_not_part_of_a_wide_glyph_in_history_or_a_sized_block() {
	let config = Config { scrollback_fill_enlarged_window: true, ..Config::default() };
	let mut screen = Screen::with_config(8, 1, config);
	screen.feed("abc界d".as_bytes());
	screen.resize(4, 1);
	screen.resize(4, 2);
	assert_eq!(screen.scrollback_text(), "abc界d\n");

	let mut screen = Screen::new(5, 2);
	screen.feed(b"abc\x1b]66;w=3;XYZ\x07");
	assert_eq!(screen.scrollback_text(), "abcXYZ\n");
}

#[test]
fn inserting_blanks_does_not_move_a_wrapped_gap_into_the_margin() {
	let mut screen = Screen::new(8, 3);
	screen.feed(b"a\x1b[6Gb");
	screen.resize(4, 3);
	screen.feed(b"\x1b[1;2H\x1b[@");
	assert_eq!(screen.scrollback_text(), "a    b\n");
	screen.resize(8, 3);
	assert_eq!(screen.scrollback_text(), "a    b\n");
}

#[test]
fn a_restored_pending_wrap_retains_the_last_blank_column() {
	let prefix = "a\x1b[8G界\x1b[1;8H";
	let layout = crate::BlockLayout { initial: (8, 3), resizes: vec![(prefix.len(), 7, 3)] };
	for edit in ["", "\x1b7\x1b[7G\x1b[K\x1b8"] {
		let screen = Screen::block_screen(&format!("{prefix}{edit}X"), &layout);
		assert_eq!(screen.scrollback_text(), "a      X\n");
	}
}

#[test]
fn an_erased_continuation_keeps_the_insertion_point_after_the_remaining_text() {
	for (save, restore) in [("", ""), ("\x1b7\r", "\x1b8")] {
		let prefix = format!("abcd\x1b[8G界\r\x1b[K\x1b[1;5H{save}");
		let layout = crate::BlockLayout { initial: (8, 3), resizes: vec![(prefix.len(), 4, 3)] };
		let raw = format!("{prefix}{restore}X");
		assert_eq!(Screen::block_screen(&raw, &layout).scrollback_text(), "abcdX\n");
		let (mut screen, lenses) = lensed(8, 3, 100);
		screen.feed(run("ls").as_bytes());
		screen.feed(prefix.as_bytes());
		screen.resize(4, 3);
		screen.feed(format!("{restore}X\x1b]133;D;0\x07").as_bytes());
		assert_eq!(lenses.seen.lock()[0].text, "abcdX");
	}
}

#[test]
fn a_gap_is_not_copied_after_its_continuation_is_erased() {
	let mut screen = Screen::new(80, 3);
	screen.feed("a\x1b[80G界\r\x1b[K".as_bytes());
	assert_eq!(screen.scrollback_text(), "a\n");
	screen.feed(b"\r\nB");
	assert_eq!(screen.scrollback_text(), "a\nB\n");
	screen.resize(10, 3);
	assert_eq!(screen.history_len(), 0);
	assert_eq!(screen.scrollback_text(), "a\nB\n");
}

#[test]
fn erasing_after_a_second_wrap_clears_all_trailing_gap_columns() {
	let mut screen = Screen::new(8, 3);
	screen.feed("a\x1b[8G界\x1b[1;8HX\x1b[1;8H\x1b[@\x1b[2;1H\x1b[K\r\nB".as_bytes());
	screen.resize(4, 2);
	assert_eq!(screen.history_len(), 0);
	assert_eq!(screen.scrollback_text(), "a\nB\n");

	let mut screen = Screen::new(4, 3);
	screen.feed("ab 界\r\x1b[K".as_bytes());
	assert_eq!(screen.scrollback_text(), "ab\n");
}

#[test]
fn erasing_a_gap_before_only_whitespace_does_not_leave_a_phantom_line() {
	let mut screen = Screen::new(8, 3);
	screen.feed("a\x1b[8G界\r\x1b[K ".as_bytes());
	assert_eq!(screen.scrollback_text(), "a\n");

	let raw = "done\r\n\x1b[8G界\r\x1b[K\r\n";
	let (mut s, lenses) = lensed(8, 2, 100);
	s.feed(run("ls").as_bytes());
	s.feed(raw.as_bytes());
	s.feed(b"\x1b]133;D;0\x07");
	let seen = lenses.seen.lock();
	assert_eq!(
		seen
			.iter()
			.map(|line| line.text.as_str())
			.collect::<Vec<_>>(),
		["done"]
	);
	let layout = crate::BlockLayout { initial: (8, 2), resizes: Vec::new() };
	assert_eq!(Screen::output_lines(raw, &layout), *seen);
}

#[test]
fn editing_a_wide_glyph_keeps_both_columns_before_a_wrap() {
	for (edit, expected) in [("3H\x1b[X", "ab  Z\n"), ("4H\x1b[@", "ab  Z\n"), ("3HX", "abX Z\n")] {
		let mut screen = Screen::new(4, 3);
		screen.feed(format!("ab界Z\x1b[1;{edit}").as_bytes());
		assert_eq!(screen.scrollback_text(), expected);
		screen.resize(8, 3);
		assert_eq!(screen.scrollback_text(), expected);
	}
}

#[test]
fn dropping_an_oversized_glyph_does_not_rewrap_its_leading_gap() {
	let mut screen = Screen::new(8, 3);
	screen.feed(b"a\x1b[8G\x1b]66;w=3;XYZ\x07\r\nB");
	screen.resize(2, 3);
	assert_eq!(screen.history_len(), 0);
	assert_eq!(screen.scrollback_text(), "a\nB\n");
}

#[test]
fn a_wide_glyph_can_replace_a_previous_gap_boundary_with_padding() {
	let mut screen = Screen::new(8, 3);
	screen.feed(b"abc\x1b[5Gd");
	screen.resize(4, 3);
	screen.feed("\x1b[1;4H界".as_bytes());
	assert_eq!(screen.scrollback_text(), "abc界\n");
}

#[test]
fn tab_over_an_erased_gap_copies_as_a_tab() {
	let layout = crate::BlockLayout { initial: (8, 3), resizes: Vec::new() };
	let mut screen = Screen::block_screen("a\x1b[8G界\x1b[1;2H\tX", &layout);
	screen.select((0, 0), (0, 7));
	assert_eq!(screen.selection_text().as_deref(), Some("a\tX"));
}

#[test]
fn erasing_a_wrap_does_not_turn_cursor_motion_into_printed_spaces() {
	let mut screen = Screen::new(8, 5);
	screen.feed("a\x1b[8G界\x1b[1;8H\x1b[J\r".as_bytes());
	screen.resize(4, 5);
	screen.feed(b"\x1b[2;1HX");
	assert_eq!(screen.scrollback_text(), "a\nX\n");
}

#[test]
fn wrapping_a_download_column_keeps_live_and_replayed_lens_lines_aligned() {
	let (mut s, lenses) = lensed(100, 30, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"Bottle mise\x1b[84GDownloaded 9MB\r\n");
	s.resize(60, 30);
	s.feed(b"\x1b]133;D;0\x07");
	let expected = format!("{:<83}Downloaded 9MB", "Bottle mise");
	let surface = block(&s).unwrap();
	assert_eq!(surface.block_text().unwrap(), expected);
	assert_eq!(lenses.seen.lock()[0].text, expected);
	assert_eq!(
		output_lines(surface.block_raw().unwrap(), surface.block_layout()),
		*lenses.seen.lock()
	);
}

#[test]
fn a_wrapped_gap_retired_before_a_second_resize_matches_replay() {
	let (mut s, lenses) = lensed(15, 5, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"start\x1b8\tabcdefghij  ");
	s.resize(12, 7);
	s.feed(b"\x1b[2S");
	s.resize(7, 6);
	s.feed(b"\x1b]133;D;0\x07");
	let surface = block(&s).unwrap();
	let seen = lenses.seen.lock();
	assert_eq!(seen[0].text, "start   abcdefghij");
	assert_eq!(output_lines(surface.block_raw().unwrap(), surface.block_layout()), *seen);
}

#[test]
fn wrapping_wide_text_keeps_printed_spaces_but_not_grid_padding() {
	let capture = crate::Capture { scrollback: true, surfaces: false };
	for raw in ["abc界d", "ab 界d"] {
		let layout = crate::BlockLayout { initial: (8, 3), resizes: vec![(raw.len(), 4, 3)] };
		let replay = Screen::block_screen(raw, &layout);
		assert_eq!(replay.capture(CaptureFormat::Text, capture), format!("{raw}\n"));
		assert!(replay.capture(CaptureFormat::Html, capture).contains(raw));
		assert_eq!(Screen::output_lines(raw, &layout)[0].text, raw);
	}
}

#[test]
fn clearing_a_colored_background_does_not_move_the_insertion_point() {
	let prefix = "\x1b[41mabcdefgh\x1b[K";
	let layout = crate::BlockLayout { initial: (10, 2), resizes: vec![(prefix.len(), 8, 2)] };
	let replay = Screen::block_screen(&format!("{prefix}i"), &layout);
	let capture = crate::Capture { scrollback: true, surfaces: false };
	assert_eq!(replay.capture(CaptureFormat::Text, capture), "abcdefghi\n");
}

#[test]
fn a_wrapped_line_remains_writable_when_widening_joins_it_to_its_history() {
	let layout = crate::BlockLayout { initial: (4, 2), resizes: vec![(9, 12, 2)] };
	let raw = "abcdefghij";
	let capture = crate::Capture { scrollback: true, surfaces: false };
	let replay = Screen::block_screen(raw, &layout);
	assert_eq!(replay.capture(CaptureFormat::Text, capture), "abcdefghij\n");
	let lines = Screen::output_lines(raw, &layout);
	assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["abcdefghij"]);
}

#[test]
fn a_selection_stays_on_the_same_raw_text_when_a_line_ages_out() {
	let layout = crate::BlockLayout { initial: (4, 3), resizes: Vec::new() };
	for next in ["\n", "\x1b[C"] {
		let mut scratch = layout.screen(3);
		let raw = "a\r\nb\r\nc\r\nd\r\ne\r\n";
		layout.feed_more(&mut scratch, raw, 0, 0, &mut []);
		let mut points = [(1, 0), (1, 1)];
		layout.feed_more(&mut scratch, &format!("{raw}{next}"), raw.len(), 0, &mut points);
		if next != "\n" {
			// A blank cursor row after the content needs one more scroll.
			scratch.resize_tracking(4, 2, &mut points);
		}
		let point =
			|(row, col): (usize, usize)| (row as i64 - scratch.history_len() as i64, col as u16);
		let (start, end) = (point(points[0]), point(points[1]));
		scratch.select_range(start, (end.0, end.1 - 1));
		assert_eq!(scratch.selection_text().as_deref(), Some("b"));
	}
}

#[test]
fn a_recorded_split_drag_settles_cold_history_before_the_next_output() {
	let raw = format!("{}last", "old row\r\n".repeat(700));
	for width in [12, 6] {
		let layout = crate::BlockLayout {
			initial: (12, 4),
			resizes: vec![(raw.len(), 8, 2), (raw.len(), 5, 4), (raw.len(), width, 4)],
		};
		let mut scratch = layout.screen(700);
		layout.feed_more(&mut scratch, &format!("{raw}\r\nA\r\nB\r\nC\r\nD\r\nE"), 0, 0, &mut []);
		let capture = crate::Capture { scrollback: true, surfaces: false };
		assert_eq!(
			scratch.capture(CaptureFormat::Text, capture),
			format!("{}last\nA\nB\nC\nD\nE\n", "old row\n".repeat(698)),
		);
	}
}

#[test]
fn resize_before_and_during_output_replays_the_same_progress() {
	let (mut s, lenses) = lensed(60, 12, 100);
	s.feed(run("ls").as_bytes());
	s.resize(100, 30);
	let first = format!("{:<85}Downloaded 9MB", "first");
	s.feed(format!("\x1b[?7l{first}\r\n").as_bytes());
	s.resize(110, 35);
	let last = format!("{:<95}Downloaded 4MB", "second");
	s.feed(
		format!(
			"{}pending\x1b[31F{last}\x1b[K\r\n\x1b[J\x1b[?7h\x1b]133;D;0\x07",
			"pending\r\n".repeat(31)
		)
		.as_bytes(),
	);
	assert_eq!(native(&s), [first.as_str(), last.as_str()]);
	let block = block(&s).unwrap();
	assert_eq!(block.block_text().unwrap(), format!("{first}\n{last}"));
	assert_eq!(output_lines(block.block_raw().unwrap(), block.block_layout()), *lenses.seen.lock());
	let html = s.capture(CaptureFormat::Html, crate::Capture::default());
	assert!(html.contains(&format!("{first}\n{last}\n</pre>")), "{html}");
}

#[test]
fn resizing_a_wrap_across_scrollback_keeps_the_cursor_on_the_same_cell() {
	let (mut s, _) = lensed(4, 2, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"abcdefghi");
	s.resize(8, 2);
	s.feed(b"\rX\x1b]133;D;0\x07");
	assert_eq!(native(&s), ["abcdefghX"]);
	assert_eq!(block(&s).unwrap().block_text().unwrap(), "abcdefghX");
}

#[test]
fn a_temporary_shrink_between_writes_retires_the_top_rows() {
	let (mut s, _) = lensed(40, 10, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"first\r\nsecond\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10");
	assert!(
		block(&s)
			.unwrap()
			.block_text()
			.unwrap()
			.contains("first\nsecond")
	);
	s.resize(40, 8);
	s.resize(40, 10);
	let config = Config { lenses: Some(Arc::new(TestLenses::default())), ..Config::default() };
	let mut restored = Screen::restore(&s.save(), config).unwrap();
	for screen in [&mut s, &mut restored] {
		screen.feed(b"\x1b[9F\x1b[Jdone\x1b]133;D;0\x07");
		assert_eq!(native(screen), ["first", "second", "done"]);
		assert_eq!(block(screen).unwrap().block_text().unwrap(), "first\nsecond\ndone");
	}
}

#[test]
fn a_block_survives_the_prompt_that_discards_program_surfaces() {
	let (mut s, _) = lensed(20, 8, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ prog\r\n");
	s.feed(run("prog").as_bytes());
	s.feed(b"\x1b_tsp;o;{\"id\":\"p1\"}\x1b\\");
	assert!(s.surfaces().listening(), "the program's surface listens");
	s.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
	let modes: Vec<SurfaceMode> = s.surfaces().iter().map(Surface::mode).collect();
	assert_eq!(modes, [SurfaceMode::Block]);
	assert!(!s.surfaces().listening());
	assert_eq!(prop(&s, "state"), "done");
}

#[test]
fn a_program_surface_opening_aborts_the_capture() {
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"half\r\n");
	s.feed(b"\x1b_tsp;o;{\"id\":\"p1\"}\x1b\\");
	assert!(s.shell.lens.is_none());
	let modes: Vec<SurfaceMode> = s.surfaces().iter().map(Surface::mode).collect();
	assert_eq!(modes, [SurfaceMode::Inline]);
	assert!(
		s.capture(CaptureFormat::Text, crate::Capture::default())
			.starts_with("half\n")
	);
}

#[test]
fn a_shell_timer_writing_back_above_the_prompt_keeps_the_block() {
	for (rows, hooks) in [(3, 0), (8, 0), (8, 1), (3, 2)] {
		let (mut s, _) = lensed(20, rows, 100);
		s.feed(b"\x1b]133;A\x07$ ls\r\n");
		s.feed(run("ls").as_bytes());
		s.feed(b"a.txt\r\nb.txt\r\n\x1b]133;D;0\x07");
		// Earlier hooks can write and clear the row below the block.
		for _ in 0..hooks {
			s.feed(b"X\r\x1b[K");
		}
		// Oh My Zsh's timer runs after the command end, before PS1.
		s.feed(b"\x1b[A\x1b[14C");
		s.feed(b" /0.0s\r\n\x1b]133;A\x07$ ");
		assert_eq!(native(&s), ["a.txt", "b.txt"]);
		assert_eq!(block(&s).and_then(Surface::block_raw), Some("a.txt\r\nb.txt\r\n"));
		assert_eq!(s.scrollback_text(), "$ ls\na.txt\nb.txt\n               /0.0s\n$\n");
	}
}

#[test]
fn restoring_the_cursor_reclaims_the_saved_output_row() {
	for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[s", "\x1b[u"), ("\x1b[?1048h", "\x1b[?1048l")]
	{
		let (mut s, _) = lensed(20, 6, 100);
		s.feed(b"$ ls\r\n");
		s.feed(save.as_bytes());
		s.feed(run("ls").as_bytes());
		s.feed(b"a.txt\r\n\x1b]133;D;0\x07");
		assert_eq!(native(&s), ["a.txt"]);
		s.feed(restore.as_bytes());
		s.feed(b"replacement");
		assert!(block(&s).is_none());
		assert_eq!(s.scrollback_text(), "$ ls\nreplacement\n");
	}
}

#[test]
fn a_write_back_does_not_overwrite_text_below_the_block() {
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a.txt\r\n\x1b]133;D;0\x07kept\r\x1b[Anew");
	assert_eq!(s.scrollback_text(), "new\nkept\n");
}

#[test]
fn a_cursor_move_alone_does_not_add_a_row_after_a_lens() {
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\n\x1b]133;D;0\x07\x1b[A\r\n\x1b]133;A\x07$ ");
	assert_eq!(s.scrollback_text(), "a\n$\n");
	// Once the prompt starts, a relative redraw can reclaim the row too.
	s.feed(b"\x1b[A\rnew");
	assert!(block(&s).is_none());
	assert_eq!(s.scrollback_text(), "new\n$\n");
}

#[test]
fn blocks_go_with_their_anchor_row() {
	let (mut s, _) = lensed(20, 3, 3);
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\n\x1b]133;D;0\x07");
	assert!(block(&s).is_some());
	s.feed("x\r\n".repeat(8).as_bytes());
	assert!(block(&s).is_none(), "evicted with its row from the scrollback");

	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\n\x1b]133;D;0\x07");
	s.feed(b"\x1b[H\x1b[2J\x1b[3J");
	assert!(block(&s).is_none(), "clear");

	// A full-screen program redrawing the main screen in place, as `top`
	// does: it homes the cursor and rewrites every row without clearing.
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\n\x1b]133;D;0\x07");
	assert!(block(&s).is_some());
	s.feed(b"\x1b[Hload 0.42\x1b[K\r\nPID USER\x1b[K\r\n1 root\x1b[K");
	assert!(block(&s).is_none(), "written over");
	assert!(s.anchors().is_empty());

	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\n\x1b]133;D;0\x07\x1bc");
	assert!(block(&s).is_none(), "RIS");
}

#[test]
fn a_done_block_survives_a_snapshot() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a\r\nb\r\n\x1b]133;D;0\x07");
	let saved = s.save();
	let config =
		Config { lenses: Some(Arc::clone(&lenses) as Arc<dyn Lenses>), ..Config::default() };
	let copy = Screen::restore(&saved, config).expect("restores");
	assert_eq!(block(&copy).map(Surface::key), block(&s).map(Surface::key));
	assert_eq!(block(&copy).and_then(Surface::block_raw), Some("a\r\nb\r\n"));
	assert_eq!(prop(&copy, "state"), "done");
	assert_eq!(native(&copy), ["a", "b"]);
	assert!(copy.shell.lens.is_none());
	assert!(!copy.surfaces().listening());
	assert_eq!(copy.anchors(), s.anchors());
	assert_eq!(copy.save(), saved);
}

#[test]
fn a_frozen_running_block_is_history_not_a_new_capture() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"output\r\n");
	let config = Config { lenses: Some(lenses), ..Config::default() };
	let copy = Screen::restore(&s.save_hibernated(None), config).unwrap();
	assert_eq!(prop(&copy, "state"), "done");
	assert!(copy.shell.lens.is_none());
	assert_eq!(block(&copy).and_then(Surface::block_raw), Some("output\r\n"));
	assert_eq!(prop(&s, "state"), "running", "the original may still abort hibernation");
}

#[test]
fn a_running_block_resumes_after_a_snapshot() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed("line\r\n".repeat(10).as_bytes());
	let saved = s.save();
	let config =
		Config { lenses: Some(Arc::clone(&lenses) as Arc<dyn Lenses>), ..Config::default() };
	let mut copy = Screen::restore(&saved, config).expect("restores");
	assert_eq!(prop(&copy, "state"), "running");
	assert!(copy.shell.lens.is_some(), "captures again");
	let key = block(&copy).map(Surface::key).expect("block");
	assert_eq!(*lenses.opened.lock(), [key, key], "opened on resume");
	for screen in [&mut s, &mut copy] {
		screen.feed(b"last\r\n\x1b]133;D;0\x07");
	}
	assert_eq!(prop(&copy, "state"), "done");
	assert_eq!(native(&copy), native(&s));
	assert_eq!(native(&copy).len(), 11);
	assert_eq!(block(&copy).and_then(Surface::block_raw), block(&s).and_then(Surface::block_raw));

	// Without lenses the running block is simply done.
	let copy = Screen::restore(&saved, Config::default()).expect("restores");
	assert_eq!(prop(&copy, "state"), "done");
	assert!(copy.shell.lens.is_none());
}

#[test]
fn the_expanded_command_line_is_recognized() {
	let (mut s, lenses) = lensed(20, 6, 100);
	s.feed(b"\x1b]133;C;cmdline=ll;cmdline_expanded=ls\\ -la\x07");
	assert_eq!(lenses.asked.lock()[0], ("ls -la".to_owned(), "ll".to_owned()));
	assert!(block(&s).is_some());
	assert!(
		s.take_events()
			.contains(&Event::CommandStarted { cmdline: "ll".to_owned(), cwd: None })
	);
	assert_eq!(prop(&s, "line"), "ls -la");
	assert_eq!(prop(&s, "cmd"), "ll");
	s.feed(b"\x1b]133;D;0\x07\x1b]133;C;cmdline=echo\\;ls\x07");
	assert_eq!(lenses.asked.lock()[1], ("echo;ls".to_owned(), "echo;ls".to_owned()));
}

#[test]
fn captures_and_copies_read_a_block_as_its_output() {
	let (mut s, _) = lensed(20, 8, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"\x1b[1ma\x1b[m\r\nb\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ");
	assert_eq!(
		s.capture(CaptureFormat::Text, crate::Capture { scrollback: true, surfaces: false },),
		"$ ls\na\nb\n$\n"
	);
	assert_eq!(s.scrollback_text(), "$ ls\na\nb\n$\n");
	let ansi =
		s.capture(CaptureFormat::Ansi, crate::Capture { scrollback: true, surfaces: false });
	assert!(ansi.contains("\x1b[1ma\x1b[m\r\nb\r\n"), "{ansi:?}");
	let html =
		s.capture(CaptureFormat::Html, crate::Capture { scrollback: true, surfaces: false });
	assert!(html.contains(">a</span>\nb\n$"), "{html}");
	assert_eq!(block(&s).and_then(Surface::block_text).as_deref(), Some("a\nb"));
}

/// `conpty_lensed` starts a screen behind a Windows `ConPTY` (`?9001h`).
fn conpty_lensed(cols: u16, rows: u16, scrollback: usize) -> (Screen, Arc<TestLenses>) {
	let (mut s, lenses) = lensed(cols, rows, scrollback);
	s.feed(b"\x1b[?9001h\x1b[?1004h");
	assert!(s.behind_conpty());
	(s, lenses)
}

#[test]
fn behind_conpty_opens_lens_and_syncs_cup_row_numbers() {
	let (mut s, lenses) = conpty_lensed(24, 8, 100);
	let mut p = plain(24, 8, 100);
	p.feed(b"\x1b[?9001h\x1b[?1004h");
	let seqs = [
		"\x1b]133;A\x07$ ls\r\n".to_owned(),
		run("ls"),
		"a.txt\r\nb.txt\r\nc.txt\r\n".to_owned(),
		"\x1b]133;D;0\x07\x1b]133;A;redraw=0\x07\x1b[6;5H".to_owned(),
	];
	for chunk in &seqs {
		s.feed(chunk.as_bytes());
		p.feed(chunk.as_bytes());
	}
	assert_eq!(lenses.asked.lock().len(), 1);
	let b = block(&s).expect("lens block opened behind ConPTY");
	assert_eq!(prop(&s, "state"), "done");
	assert_eq!(prop(&s, "exit"), 0);
	assert_eq!(b.covered_rows(), 3);
	assert_eq!(native(&s), ["a.txt", "b.txt", "c.txt"]);
	// Underlying grid rows keep output so PSReadLine CUP lands identically.
	assert_eq!(s.cursor_cell(), Some((5, 4)));
	assert_eq!(s.cursor_cell(), p.cursor_cell());
	// A reset keeps `behind_conpty()`.
	s.feed(b"\x1bc");
	assert!(block(&s).is_none());
	assert!(s.behind_conpty());
}

#[test]
fn behind_conpty_capture_selection_and_search_never_duplicate() {
	let (mut s, _) = conpty_lensed(24, 8, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"\x1b[1malpha\x1b[m\r\nbeta\r\ngamma\r\n\x1b]133;D;0\x07");
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"single\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ");

	assert_eq!(
		s.capture(CaptureFormat::Text, crate::Capture::default()),
		"$ ls\nalpha\nbeta\ngamma\n$ ls\nsingle\n$\n"
	);
	assert_eq!(s.scrollback_text(), "$ ls\nalpha\nbeta\ngamma\n$ ls\nsingle\n$\n");
	let ansi = s.capture(CaptureFormat::Ansi, crate::Capture::default());
	assert_eq!(ansi.matches("alpha").count(), 1, "{ansi:?}");
	assert_eq!(ansi.matches("single").count(), 1, "{ansi:?}");
	let html = s.capture(CaptureFormat::Html, crate::Capture::default());
	assert_eq!(html.matches("beta").count(), 1, "{html}");

	// Selecting across both anchor rows and trailing covered rows yields block
	// text once.
	let anchors = s.anchors();
	assert_eq!(anchors.len(), 2);
	s.select_range((0, 0), (anchors[1].0, 23));
	assert_eq!(s.selection_text().as_deref(), Some("$ ls\nalpha\nbeta\ngamma\n$ ls\nsingle"));

	// Both multi-row (anchor + covered tail) and single-row ConPTY blocks are
	// excluded from raw grid cell search so surface search matches are not
	// duplicated.
	for needle in ["alpha", "beta", "gamma", "single"] {
		s.set_marker(Some(crate::Marker::itext(needle, 1).unwrap()));
		assert_eq!(s.marker_matches(), 0, "unexpected grid match for {needle}");
		assert!(s.marker_hits().is_empty(), "unexpected grid hit for {needle}");
		let snap = s.search_snapshot();
		let hits = snap.find_hits(&crate::Marker::itext(needle, 1).unwrap(), &AtomicBool::new(false));
		assert_eq!(hits.as_deref(), Some(&[][..]), "unexpected snapshot hit for {needle}");
	}

	// Clearing blocks (via CSI 2 J) restores visibility of surviving lines or
	// drops cleanly; verify an aborted in-flight capture exposes grid matches
	// again.
	s.feed(b"\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"reclaimed\r\n");
	s.set_marker(Some(crate::Marker::itext("reclaimed", 1).unwrap()));
	assert_eq!(s.marker_matches(), 0);
	s.feed(b"\x1b[?1000h");
	assert!(
		block(&s)
			.iter()
			.all(|b| b.block_text().as_deref() != Some("reclaimed"))
	);
	assert_eq!(s.marker_matches(), 1);
	assert_eq!(s.marker_hits().len(), 1);
}

#[test]
fn behind_conpty_unwinds_and_aborts_without_duplicating_grid() {
	// Empty output drops block cleanly.
	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ");
	assert!(block(&s).is_none());

	// Lens returning `view == None` (`cat`) unwinds without replaying duplicate
	// rows.
	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ cat f\r\n");
	s.feed(run("cat f").as_bytes());
	s.feed(b"row1\r\nrow2\r\n\x1b]133;D;0\x07");
	assert!(block(&s).is_none());
	assert_eq!(s.capture(CaptureFormat::Text, crate::Capture::default()), "$ cat f\nrow1\nrow2\n");

	// Entering alt screen (`?1049h`) aborts and leaves no duplicate output on
	// return.
	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"before\r\n\x1b[?1049halt\x1b[?1049l");
	assert!(block(&s).is_none());
	assert_eq!(s.capture(CaptureFormat::Text, crate::Capture::default()), "$ ls\nbefore\n");

	// Mouse mode (`?1000h`) and moving cursor above anchor both abort cleanly.
	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"m1\r\n\x1b[?1000h");
	assert!(block(&s).is_none());

	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07row0\r\n$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"below\r\n\x1b[1;1H");
	assert!(block(&s).is_none(), "cursor moved above shadow anchor");

	// `CSI 2 J` erases screen rows and clips any scrollback block covering them.
	let (mut s, _) = conpty_lensed(20, 4, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"l1\r\nl2\r\nl3\r\nl4\r\nl5\r\n\x1b]133;D;0\x07");
	assert_eq!(block(&s).expect("scrollback block").covered_rows(), 5);
	s.feed(b"\x1b[2J\x1b[Hfresh\r\n");
	let pushed_before_grid = s.lines_pushed() as i64;
	let anchor = s.anchors()[0].0;
	let max_scrollback = usize::try_from(-anchor).unwrap_or(0);
	let b = block(&s).expect("anchor stayed in scrollback");
	assert!(
		b.covered_rows() <= max_scrollback,
		"clipped at grid boundary: {} vs {}",
		b.covered_rows(),
		max_scrollback
	);
	let _ = pushed_before_grid;
}

#[test]
fn behind_conpty_output_without_trailing_newline_leaves_prompt_visible() {
	// Single line without trailing newline: next `133;A` on same row drops
	// block.
	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"foo\x1b]133;D;0\x07\x1b]133;A\x07 $ ");
	assert!(block(&s).is_none(), "single-row block on prompt row is dropped");
	assert!(
		s.capture(CaptureFormat::Text, crate::Capture::default())
			.contains("foo $")
	);

	// Multi-row ending without trailing newline: `133;A` shrinks covered_rows
	// so the last row hosting the new prompt stays visible.
	let (mut s, _) = conpty_lensed(20, 6, 100);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	s.feed(b"foo\r\nbar\x1b]133;D;0\x07\x1b]133;A\x07 $ ");
	let b = block(&s).expect("first row stays lensed");
	assert_eq!(b.covered_rows(), 1);
	let text = s.capture(CaptureFormat::Text, crate::Capture::default());
	assert!(text.contains("bar $"), "new prompt row must remain visible: {text:?}");
}

#[test]
fn behind_conpty_scrolls_reflows_resizes_live_and_roundtrips_snapshot() {
	let (mut s, lenses) = conpty_lensed(20, 8, 200);
	s.feed(b"\x1b]133;A\x07$ ls\r\n");
	s.feed(run("ls").as_bytes());
	// Mid-capture resize shifting scrollback must NOT abort shadow capture.
	s.feed(b"first_long_token_12\r\n");
	s.resize(12, 8);
	assert!(s.shell.lens.is_some(), "mid-capture resize must keep ConPTY shadow capture active");
	for i in 2..=40 {
		s.feed(format!("line_{i:02}_abcdef\r\n").as_bytes());
	}
	s.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07PS> ");
	let b = block(&s).expect("tall ConPTY block");
	let rows_at_12 = b.covered_rows();
	assert!(rows_at_12 >= 40, "expected >= 40 physical rows, got {rows_at_12}");

	// Narrower reflow wraps long lines and expands `covered_rows` accordingly,
	// keeping the new prompt `PS>` uncovered.
	s.resize(8, 8);
	let rows_at_8 = block(&s).expect("block after reflow").covered_rows();
	assert!(
		rows_at_8 > rows_at_12,
		"wrapping at width 8 should increase covered_rows: {rows_at_8} <= {rows_at_12}"
	);
	let text = s.capture(CaptureFormat::Text, crate::Capture::default());
	assert!(text.ends_with("PS>\n"), "prompt should stay intact after reflow: {text:?}");

	// Snapshot save & restore preserves `covered_rows` via `;span=N`.
	let saved = s.save();
	let config =
		Config { lenses: Some(Arc::clone(&lenses) as Arc<dyn Lenses>), ..Config::default() };
	let copy = Screen::restore(&saved, config).expect("restores");
	assert_eq!(
		block(&copy).map(Surface::covered_rows),
		Some(rows_at_8),
		"restored covered_rows must match original"
	);
}

#[test]
fn behind_conpty_skips_non_blank_cursor_row_on_133c() {
	let (mut s, lenses) = conpty_lensed(24, 8, 100);
	s.feed(b"\x1b]133;A\x07$ ls");
	s.feed(run("ls").as_bytes());
	assert!(block(&s).is_none(), "non-blank prompt line must not be clobbered");
	assert!(lenses.asked.lock().is_empty());
}

#[cfg(all(windows, native))]
#[test]
fn real_conpty_opens_and_closes_lens_block() {
	use std::time::{Duration, Instant};

	if !crate::pty::conpty::uses_shipped_conpty() {
		return;
	}

	let lenses = Arc::new(TestLenses::default());
	let config = Config {
		scrollback_lines: 200,
		surfaces: true,
		lenses: Some(Arc::clone(&lenses) as Arc<dyn Lenses>),
		..Config::default()
	};
	let script = r#"
[Console]::Write("READY`r`n")
[void][Console]::ReadLine()
$e = [char]27
$a = [char]7
[Console]::Write("${e}]133;A${a}$ ls`r`n")
[Console]::Write("${e}]133;C;cmdline=ls${a}")
[Console]::Write("alpha`r`nbeta`r`ngamma`r`n")
[Console]::Write("${e}]133;D;0${a}${e}]133;A${a}AFTER`r`n")
"#;
	let mut term = Terminal::spawn_with(
		crate::SpawnOptions {
			program: "powershell.exe",
			args: &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script],
			launcher: &[],
			cwd: &std::env::temp_dir(),
			cols: 80,
			rows: 24,
			config,
			shell_integration: crate::ShellIntegration::Disabled,
			base_env: None,
			env: &[],
			resume: false,
		},
		stencil_thread::Wake::Noop,
	)
	.expect("spawn powershell.exe behind ConPTY");
	term.screen_mut().set_surface_env(SurfaceEnv {
		enabled: true,
		lenses: true,
		..SurfaceEnv::default()
	});

	let screen_text = |term: &Terminal| -> String {
		term
			.screen()
			.capture(CaptureFormat::Text, crate::Capture { scrollback: true, surfaces: false })
	};
	let deadline = Instant::now() + Duration::from_secs(20);
	while Instant::now() < deadline {
		term.pump();
		if term.screen().behind_conpty() && screen_text(&term).contains("READY") {
			break;
		}
		std::thread::sleep(Duration::from_millis(20));
	}
	assert!(term.screen().behind_conpty(), "expected ConPTY win32-input-mode");
	assert!(
		screen_text(&term).contains("READY"),
		"child never printed READY: {}",
		screen_text(&term)
	);

	term.write(b"\r\n");

	let deadline = Instant::now() + Duration::from_secs(20);
	while Instant::now() < deadline {
		term.pump();
		if block(term.screen()).is_some_and(|_b| prop(term.screen(), "state") == "done")
			&& screen_text(&term).contains("AFTER")
		{
			break;
		}
		std::thread::sleep(Duration::from_millis(20));
	}
	let s = term.screen();
	let b = block(s).expect("expected lens block through real ConPTY");
	assert_eq!(prop(s, "state"), "done");
	assert!(b.covered_rows() >= 3, "expected covered_rows >= 3, got {}", b.covered_rows());
	assert_eq!(native(s), ["alpha", "beta", "gamma"]);
}

/// A lost command's block shows what it had printed, an unfinished line too,
/// and stops running.
#[test]
fn a_lost_commands_block_keeps_its_output() {
	let (mut s, _) = lensed(20, 6, 100);
	s.feed(run("ls").as_bytes());
	s.feed(b"a.txt\r\nhalf");
	s.program_lost();
	assert!(s.shell.lens.is_none());
	assert_eq!(native(&s), ["a.txt", "half"]);
	assert_eq!((prop(&s, "state"), prop(&s, "exit")), (json!("done"), Value::Null));
}

/// Without a view a lost command's output replays into the grid: a
/// synchronized update it left open must not hold there, hiding that output.
#[test]
fn a_lost_commands_replayed_update_ends() {
	let (mut s, _) = lensed(20, 3, 100);
	s.feed(run("cat log").as_bytes());
	s.feed(b"start\r\n\x1b[?2026hprogress 40%");
	assert!(!s.synchronized(), "the block holds the update, not the screen");
	s.program_lost();
	assert!(block(&s).is_none());
	assert!(!s.synchronized());
	let shown = [0, 1].map(|row| {
		let runs = s.shown().runs(row).into_iter();
		runs.map(|run| run.text).collect::<String>()
	});
	assert_eq!(shown.each_ref().map(|text| text.trim_end()), ["start", "progress 40%"]);
}
