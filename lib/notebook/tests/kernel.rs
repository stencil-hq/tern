//! Drives a real kernel through the public API. Uses `$TERN_TEST_PYTHON`, or
//! `python3`/`python` on `PATH`; skips (with a message) when neither exists.

use std::{
	path::PathBuf,
	time::{Duration, Instant},
};

use stencil_notebook::{
	MimeBundle, Output, Stream,
	kernel::{Done, Event, Execute, FigureFormat, Kernel, RequestId, Spec, Status},
};
use tempfile::TempDir;

const TIMEOUT: Duration = Duration::from_secs(30);

fn python() -> Option<PathBuf> {
	if let Some(path) = std::env::var_os("TERN_TEST_PYTHON") {
		return Some(PathBuf::from(path));
	}
	stencil_notebook::python::default_for(&std::env::temp_dir(), None)
}

struct Session {
	kernel:  Kernel,
	log:     Vec<Event>,
	seen:    usize,
	woken:   flume::Receiver<()>,
	wake:    stencil_thread::Wake,
	python:  PathBuf,
	runtime: TempDir,
	cwd:     TempDir,
}

/// What one execute request produced.
struct Run {
	count:   Option<u32>,
	started: Option<u32>,
	status:  Done,
	outputs: Vec<Output>,
	events:  Vec<Event>,
}

impl Run {
	fn stdout(&self) -> String {
		self.stream(Stream::Stdout)
	}

	fn stream(&self, which: Stream) -> String {
		self
			.outputs
			.iter()
			.filter_map(|output| match output {
				Output::Stream { name, text } if *name == which => Some(text.as_str()),
				_ => None,
			})
			.collect()
	}

	fn result(&self) -> Option<(Option<u32>, &MimeBundle)> {
		self.outputs.iter().find_map(|output| match output {
			Output::ExecuteResult { count, data, .. } => Some((*count, data)),
			_ => None,
		})
	}

	fn error(&self) -> Option<(&str, &str, String)> {
		self.outputs.iter().find_map(|output| match output {
			Output::Error { ename, evalue, traceback } => {
				Some((ename.as_str(), evalue.as_str(), traceback.join("\n")))
			},
			_ => None,
		})
	}

	fn displays(
		&self,
	) -> Vec<(&MimeBundle, &serde_json::Map<String, serde_json::Value>, Option<&str>)> {
		self
			.outputs
			.iter()
			.filter_map(|output| match output {
				Output::DisplayData { data, metadata, display_id } => {
					Some((data, metadata, display_id.as_deref()))
				},
				_ => None,
			})
			.collect()
	}
}

fn text(bundle: &MimeBundle, mime: &str) -> String {
	bundle
		.0
		.get(mime)
		.and_then(|value| value.as_str())
		.unwrap_or_default()
		.to_owned()
}

impl Session {
	fn start() -> Option<Self> {
		let Some(python) = python() else {
			eprintln!("skipping: no python3 on PATH (set TERN_TEST_PYTHON to pick one)");
			return None;
		};
		let runtime = tempfile::tempdir().unwrap();
		let cwd = tempfile::tempdir().unwrap();
		let (sender, woken) = flume::bounded(1);
		let wake = stencil_thread::Wake::Channel(sender);
		let kernel = Kernel::start(spec(&python, &runtime, &cwd), wake.clone()).unwrap();
		let mut session =
			Self { kernel, log: Vec::new(), seen: 0, woken, wake, python, runtime, cwd };
		session.wait_for(|event| matches!(event, Event::Ready(_)));
		Some(session)
	}

	fn restart(&mut self) {
		let fresh =
			Kernel::start(spec(&self.python, &self.runtime, &self.cwd), self.wake.clone()).unwrap();
		std::mem::replace(&mut self.kernel, fresh).shutdown();
		self.wait_for(|event| matches!(event, Event::Ready(_)));
	}

	/// Pulls events until one matches (searching only events not yet seen).
	fn wait_for(&mut self, matches: impl Fn(&Event) -> bool) -> Event {
		let deadline = Instant::now() + TIMEOUT;
		loop {
			self.log.extend(self.kernel.events());
			if let Some(offset) = self.log[self.seen..].iter().position(&matches) {
				self.seen += offset + 1;
				return self.log[self.seen - 1].clone();
			}
			assert!(Instant::now() < deadline, "timed out; events so far: {:#?}", self.log);
			let _ = self.woken.recv_timeout(Duration::from_millis(100));
		}
	}

	fn submit(&mut self, code: &str) -> RequestId {
		self.kernel.execute(code, Execute::default())
	}

	/// Collects a request's events until its `Done`, answering input requests
	/// with `answer`.
	fn finish(&mut self, request: RequestId, answer: Option<&str>) -> Run {
		let mut run = Run {
			count:   None,
			started: None,
			status:  Done::Aborted,
			outputs: Vec::new(),
			events:  Vec::new(),
		};
		loop {
			let event = self.wait_for(|event| match event {
				Event::Started { request: r, .. }
				| Event::Output { request: r, .. }
				| Event::Clear { request: r, .. }
				| Event::Input { request: r, .. }
				| Event::SetInput { request: r, .. }
				| Event::Done { request: r, .. } => *r == request,
				Event::Update { .. } => true,
				_ => false,
			});
			run.events.push(event.clone());
			match event {
				Event::Started { count, .. } => run.started = Some(count),
				Event::Output { output, .. } => run.outputs.push(output),
				Event::Input { .. } => self
					.kernel
					.reply_input(answer.expect("unexpected input request")),
				Event::Done { status, count, .. } => {
					run.status = status;
					run.count = count;
					return run;
				},
				_ => {},
			}
		}
	}

	fn run(&mut self, code: &str) -> Run {
		let request = self.submit(code);
		self.finish(request, None)
	}

	fn has_module(&mut self, name: &str) -> bool {
		let run = self.run(&format!(
			"import importlib.util\nprint(importlib.util.find_spec({name:?}) is not None)"
		));
		run.stdout().trim() == "True"
	}
}

fn spec(python: &std::path::Path, runtime: &TempDir, cwd: &TempDir) -> Spec {
	Spec {
		python:        python.to_path_buf(),
		cwd:           cwd.path().to_path_buf(),
		env:           None,
		runtime:       runtime.path().to_path_buf(),
		figure_format: FigureFormat::Retina,
	}
}

#[test]
fn load_and_set_next_input_ask_for_the_next_input() {
	let Some(mut session) = Session::start() else {
		return;
	};
	std::fs::write(session.cwd.path().join("snippet.py"), "a = 1\nb = 2\nc = 3\n").unwrap();
	let set_inputs = |run: &Run| -> Vec<(String, bool)> {
		run.events
			.iter()
			.filter_map(|e| match e {
				Event::SetInput { text, replace, .. } => Some((text.clone(), *replace)),
				_ => None,
			})
			.collect()
	};

	// `%load` replaces the running cell, headed by its own line, and prints
	// nothing.
	let run = session.run("%load snippet.py");
	assert_eq!(run.status, Done::Ok);
	assert_eq!(run.stdout(), "");
	assert_eq!(set_inputs(&run), [(
		String::from("# %load snippet.py\na = 1\nb = 2\nc = 3\n"),
		true
	)]);

	let run = session.run("%load -r 2-3 snippet.py");
	assert_eq!(set_inputs(&run), [(
		String::from("# %load -r 2-3 snippet.py\nb = 2\nc = 3\n"),
		true
	)]);

	// The helper adds a cell below unless asked to replace.
	let run = session.run("set_next_input('x = 1')\nset_next_input(42, replace=True)");
	assert_eq!(run.status, Done::Ok);
	assert_eq!(set_inputs(&run), [(String::from("x = 1"), false), (String::from("42"), true)]);

	let run = session.run("%load missing_file_nowhere");
	assert_eq!(run.status, Done::Error);
	assert!(set_inputs(&run).is_empty());
}

#[test]
fn prints_results_and_suppression() {
	let Some(mut session) = Session::start() else {
		return;
	};
	assert_eq!(session.kernel.status(), Status::Idle);
	let info = session.kernel.info().unwrap().clone();
	assert_eq!(info.language_info["name"], "python");
	assert!(info.pid().is_some());
	assert!(info.executable().is_some());
	assert_eq!(info.server_url(), None);
	assert_eq!(session.kernel.pid(), info.pid());

	let run = session.run("print('hello')");
	assert_eq!(run.status, Done::Ok);
	assert_eq!(run.stdout(), "hello\n");

	let run = session.run("x = 20\nx + 22");
	let (count, data) = run.result().expect("an execute result");
	assert_eq!(count, run.count);
	assert_eq!(run.started, run.count);
	assert_eq!(text(data, "text/plain"), "42");

	let run = session.run("x + 1;  # quiet");
	assert!(run.result().is_none(), "`;` suppresses the result: {:?}", run.outputs);

	let run = session.run("_ + 1, Out[2], _i2");
	assert_eq!(text(run.result().unwrap().1, "text/plain"), "(43, 42, 'x = 20\\nx + 22')");
}

#[test]
fn errors_show_ipython_tracebacks_and_stop_queued_cells() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let failing = session.submit("def f():\n    return 1 / 0\nf()");
	let queued = session.submit("print('never')");
	let run = session.finish(failing, None);
	assert_eq!(run.status, Done::Error);
	let (ename, evalue, traceback) = run.error().expect("an error output");
	assert_eq!((ename, evalue), ("ZeroDivisionError", "division by zero"));
	assert!(traceback.contains("Cell \x1b[32mIn["), "{traceback}");
	assert!(traceback.contains("return 1 / 0"), "{traceback}");
	assert!(!traceback.contains("tern_kernel"), "kernel frames are hidden: {traceback}");

	let run = session.finish(queued, None);
	assert_eq!((run.status, run.count, run.started), (Done::Aborted, None, None));
	assert!(run.outputs.is_empty());

	let run = session.run("x = (");
	let (ename, _, traceback) = run.error().unwrap();
	assert_eq!(ename, "SyntaxError");
	assert!(traceback.contains("x = ("), "{traceback}");

	let run = session.run("import sys\nsys.exit(3)");
	assert_eq!(run.error().unwrap().0, "SystemExit");
	assert_eq!(session.run("print('alive')").stdout(), "alive\n");
}

#[test]
fn interrupt_stops_a_sleep_and_keeps_the_kernel() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let request = session.submit("import time\nprint('asleep', flush=True)\ntime.sleep(30)");
	// The cell says when it reached the sleep.
	session.wait_for(|event| matches!(event, Event::Output { request: r, .. } if *r == request));
	assert_eq!(session.kernel.status(), Status::Busy);
	session.kernel.interrupt();
	let run = session.finish(request, None);
	assert_eq!(run.status, Done::Error);
	assert_eq!(run.error().unwrap().0, "KeyboardInterrupt");
	assert_eq!(session.run("print('still here')").stdout(), "still here\n");
	assert_eq!(session.kernel.status(), Status::Idle);
}

#[test]
fn captures_fd_output_shell_commands_and_magics() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let run = session.run("import os\n_ = os.system('echo hi')");
	assert_eq!(run.stdout(), "hi\n");

	let run = session.run("!echo shell\n%time y = 1");
	let stdout = run.stdout();
	assert!(stdout.starts_with("shell\n"), "{stdout}");
	assert!(stdout.contains("Wall time:"), "{stdout}");

	let run = session.run(
		"import sys\n!\"{sys.executable}\" -c \"import sys; sys.stdout.write('out'); \
		 sys.stderr.write('err'); sys.exit(7)\"\nprint(_exit_code)\nprint(_exit_code, \
		 file=sys.stderr)",
	);
	assert_eq!(run.stdout(), "out7\n");
	assert_eq!(run.stream(Stream::Stderr), "err7\n");

	let run = session.run("files = !echo a b\nfiles.s");
	assert_eq!(text(run.result().unwrap().1, "text/plain"), "'a b'");

	let run = session.run("%nope");
	assert_eq!(run.error().unwrap().0, "UsageError");
}

#[test]
fn input_round_trips() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let request = session.submit("name = input('name? ')\nprint('hi', name)");
	let run = session.finish(request, Some("Ada"));
	assert!(
		run.events
			.iter()
			.any(|e| matches!(e, Event::Input { prompt, password: false, .. } if prompt == "name? "))
	);
	assert_eq!(run.stdout(), "hi Ada\n");

	let request = session
		.kernel
		.execute("input()", Execute { allow_stdin: false, ..Execute::default() });
	let run = session.finish(request, None);
	assert_eq!(run.error().unwrap().0, "EOFError");
}

#[test]
fn rich_display_updates_and_clears() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let run = session.run("from IPython.display import HTML, display\ndisplay(HTML('<b>bold</b>'))");
	let displays = run.displays();
	assert_eq!(displays.len(), 1, "{:?}", run.outputs);
	assert_eq!(text(displays[0].0, "text/html"), "<b>bold</b>");

	let run = session.run(
		"h = display('first', \
		 display_id=True)\nh.update('second')\nclear_output(wait=True)\nprint('after')",
	);
	let displays = run.displays();
	let id = displays[0].2.expect("a display id").to_owned();
	assert!(run.events.iter().any(|event| matches!(
		event,
		Event::Update { display_id, data, .. } if *display_id == id && text(data, "text/plain") == "'second'"
	)));
	assert!(
		run.events
			.iter()
			.any(|event| matches!(event, Event::Clear { wait: true, .. }))
	);
	assert_eq!(run.stdout(), "after\n");
}

#[test]
fn print_shows_rich_arguments_as_displays_in_place() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let classes = [
		"import sys",
		"class Table:",
		"    def _repr_html_(self): return '<table></table>'",
		"class Note:",
		"    def _repr_markdown_(self): return '# note'",
		"class Picture:",
		"    def _repr_png_(self): return b'\\x89PNG'",
	]
	.join("\n");
	let cell = [
		classes.as_str(),
		"print('n =', Table())",
		"print('a', Note(), 'b', Picture())",
		"print('err', Table(), file=sys.stderr)",
		"print('plain', {'a': 1})",
	]
	.join("\n");
	let run = session.run(&cell);
	assert_eq!(run.status, Done::Ok, "{:?}", run.outputs);
	// Stdout chunks merged; stderr checked on its own (streams interleave
	// freely).
	let mut seen: Vec<String> = Vec::new();
	for output in &run.outputs {
		match output {
			Output::Stream { name: Stream::Stdout, text } => match seen.last_mut() {
				Some(last) if last.starts_with("out:") => last.push_str(text),
				_ => seen.push(format!("out:{text}")),
			},
			Output::DisplayData { data, .. } => seen.push(if data.0.contains_key("text/html") {
				format!("html:{}", text(data, "text/html"))
			} else if data.0.contains_key("text/markdown") {
				format!("markdown:{}", text(data, "text/markdown"))
			} else if data.0.contains_key("image/png") {
				String::from("png")
			} else {
				format!("other:{data:?}")
			}),
			_ => {},
		}
	}
	assert_eq!(seen, [
		"out:n =",
		"html:<table></table>",
		"out:a",
		"markdown:# note",
		"out:b",
		"png",
		"out:plain {'a': 1}\n",
	]);
	assert!(
		run.stream(Stream::Stderr)
			.starts_with("err <__main__.Table object at "),
		"another file gets plain text: {:?}",
		run.outputs
	);

	// `%%capture` keeps a printed display with the captured text.
	session.run(&format!("%%capture captured\n{classes}\nprint('x', Table())"));
	let run = session.run("len(captured.outputs), captured.stdout");
	assert_eq!(text(run.result().unwrap().1, "text/plain"), "(1, 'x')");
}

#[test]
fn pandas_series_show_as_tables() {
	let Some(mut session) = Session::start() else {
		return;
	};
	if !session.has_module("pandas") {
		eprintln!("skipping: pandas isn't installed for {}", session.python.display());
		return;
	}
	let run = session
		.run("import pandas as pd\ns = pd.Series([1, 2], name='v')\nprint('s', s)\ndisplay(s)\ns");
	assert_eq!(run.status, Done::Ok, "{:?}", run.outputs);
	assert_eq!(run.stdout(), "s");
	let displays = run.displays();
	assert_eq!(displays.len(), 2, "{:?}", run.outputs);
	for (data, ..) in displays {
		assert!(text(data, "text/html").contains("<table"), "{data:?}");
	}
	assert!(text(run.result().unwrap().1, "text/html").contains("<table"));
}

#[test]
fn embedded_image_uses_its_bytes_not_a_misleading_filename() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let gif = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
	let run = session.run(&format!(
		"import base64, tempfile\nfrom pathlib import Path\nfrom IPython.display import Image\nwith \
		 tempfile.TemporaryDirectory() as folder:\n    path = Path(folder) / 'picture.png'\n    \
		 path.write_bytes(base64.b64decode('{gif}'))\n    picture = Image(filename=path)\npicture"
	));
	assert_eq!(run.status, Done::Ok, "{:?}", run.outputs);
	let data = run.result().unwrap().1;
	assert_eq!(text(data, stencil_filetype::mime::IMAGE_GIF), gif);
	assert!(data.get(stencil_filetype::mime::IMAGE_PNG).is_none());
}

#[test]
fn a_printed_figure_is_not_shown_again_at_the_end_of_the_cell() {
	let Some(mut session) = Session::start() else {
		return;
	};
	if !session.has_module("matplotlib") {
		eprintln!("skipping: matplotlib isn't installed for {}", session.python.display());
		return;
	}
	let run = session.run(
		"import matplotlib.pyplot as plt\nfig, ax = plt.subplots()\nax.plot([1, 2])\nprint('fig:', \
		 fig)",
	);
	assert_eq!(run.status, Done::Ok, "{:?}", run.outputs);
	assert_eq!(run.stdout(), "fig:");
	let displays = run.displays();
	assert_eq!(displays.len(), 1, "{:?}", run.outputs);
	assert!(displays[0].0.0.contains_key("image/png"));

	// Changed after printing: shown again with the change.
	let run =
		session.run("fig, ax = plt.subplots()\nax.plot([1, 2])\nprint(fig)\nax.set_title('t');");
	assert_eq!(run.displays().len(), 2, "{:?}", run.outputs);
}

#[test]
fn matplotlib_figures_show_at_the_end_of_the_cell() {
	let Some(mut session) = Session::start() else {
		return;
	};
	if !session.has_module("matplotlib") {
		eprintln!("skipping: matplotlib isn't installed for {}", session.python.display());
		return;
	}
	let run = session.run("import matplotlib.pyplot as plt\nplt.plot([1, 3, 2])\nprint('drawn')");
	assert_eq!(run.status, Done::Ok, "{:?}", run.outputs);
	let last = run.outputs.last().unwrap();
	let Output::DisplayData { data, metadata, .. } = last else {
		panic!("{:?}", run.outputs)
	};
	assert!(data.0.contains_key("image/png"));
	assert!(metadata["image/png"]["width"].as_u64().unwrap() > 100, "retina size: {metadata:?}");
	assert_eq!(run.stdout(), "drawn\n");
	let run = session.run("print(len(plt.get_fignums()))");
	assert_eq!(run.stdout(), "0\n", "shown figures are closed");
}

#[test]
fn top_level_await() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let run = session.run("import asyncio\nawait asyncio.sleep(0)\n'done'");
	assert_eq!(text(run.result().unwrap().1, "text/plain"), "'done'");
}

#[test]
fn completes_inspects_and_lists_variables() {
	let Some(mut session) = Session::start() else {
		return;
	};
	session.run("import os\nitems = [1, 2, 3]\ndef helper(): pass");

	let request = session.kernel.complete("import o", 8);
	let Event::Completions { completions, .. } =
		session.wait_for(|e| matches!(e, Event::Completions { request: r, .. } if *r == request))
	else {
		unreachable!()
	};
	assert!(completions.matches.iter().any(|m| m.text == "os"), "{completions:?}");
	assert_eq!((completions.start, completions.end), (7, 8));

	let request = session.kernel.complete("os.pa", 5);
	let Event::Completions { completions, .. } =
		session.wait_for(|e| matches!(e, Event::Completions { request: r, .. } if *r == request))
	else {
		unreachable!()
	};
	assert!(completions.matches.iter().any(|m| m.text == "path"), "{completions:?}");
	assert_eq!((completions.start, completions.end), (3, 5));

	let request = session.kernel.inspect("len(items", 9, 0);
	let Event::Inspection { found, data, .. } =
		session.wait_for(|e| matches!(e, Event::Inspection { request: r, .. } if *r == request))
	else {
		unreachable!()
	};
	assert!(found);
	let help = text(&data, "text/plain");
	assert!(help.contains("Signature") && help.contains("len(obj, /)"), "{help}");

	let request = session.kernel.variables();
	let Event::Variables { variables, .. } =
		session.wait_for(|e| matches!(e, Event::Variables { request: r, .. } if *r == request))
	else {
		unreachable!()
	};
	let names: Vec<_> = variables.iter().map(|v| v.name.as_str()).collect();
	assert_eq!(names, ["items"], "modules and functions are left out");
	assert_eq!((variables[0].kind.as_str(), variables[0].size.as_deref()), ("list", Some("3")));
	assert_eq!(variables[0].summary, "[1, 2, 3]");
}

#[test]
fn restart_gives_a_fresh_namespace() {
	let Some(mut session) = Session::start() else {
		return;
	};
	session.run("kept = 1");
	let before = session.kernel.pid();
	session.restart();
	assert_ne!(session.kernel.pid(), before);
	let run = session.run("'kept' in globals()");
	assert_eq!(text(run.result().unwrap().1, "text/plain"), "False");
	assert_eq!(run.count, Some(1));
}

#[test]
fn a_crash_reports_died_and_aborts_pending_requests() {
	let Some(mut session) = Session::start() else {
		return;
	};
	let crashing = session.submit("import os\nos._exit(3)");
	let run = session.finish(crashing, None);
	assert_eq!(run.status, Done::Aborted);
	let Event::Died { code, message } = session.wait_for(|e| matches!(e, Event::Died { .. })) else {
		unreachable!()
	};
	assert_eq!(code, Some(3));
	assert!(message.contains('3'), "{message}");
	assert_eq!(session.kernel.status(), Status::Dead);
	assert_eq!(session.kernel.pid(), None);
	let late = session.submit("print(1)");
	assert_eq!(session.finish(late, None).status, Done::Aborted);
}

#[test]
fn a_missing_interpreter_fails_to_start() {
	let runtime = tempfile::tempdir().unwrap();
	let spec = Spec {
		python:        runtime.path().join("no-such-python"),
		cwd:           runtime.path().to_path_buf(),
		env:           None,
		runtime:       runtime.path().to_path_buf(),
		figure_format: FigureFormat::Png,
	};
	let error = Kernel::start(spec, stencil_thread::Wake::Noop)
		.err()
		.expect("an error");
	assert!(matches!(error, stencil_notebook::kernel::Error::Spawn { .. }), "{error}");
}
