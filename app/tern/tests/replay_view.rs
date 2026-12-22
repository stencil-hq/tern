//! Terminal recordings opened in Tern play in the replay view (`.ed-replay`,
//! `Mode::Replay`), drawn by a terminal grid as the panes' own are: paused at
//! their start, on at Space, in the colors the window has now. A `.cast` that
//! is not compressed is a text file too, one mode switch away.

use std::io::Write as _;

use serde_json::json;
use stencil_harness::{Session, Viewport};
use stencil_image::{Format, Limits, decode};
use stencil_window::Json;
use tern::{settings::Permission, view::Tern};

/// The events of a recording that says something, then a second later fills
/// its screen with green.
const EVENTS: &str = concat!(
	"[0,\"o\",\"a recording of a terminal\\r\\nwith two lines of text\"]\n",
	"[1000,\"o\",\"\\u001b[48;2;30;220;60m\\u001b[2J\"]\n",
	"[1500,\"o\",\"\\u001b[H\"]\n",
);

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

/// Asserts that the one file block open is a recording that loaded and shows
/// in `mode`.
fn assert_mode(session: &mut Session<Tern>, mode: &str) {
	let state = run(session, "state").expect("state replies");
	let blocks = state["file_blocks"].as_array().expect("file_blocks array");
	assert_eq!(blocks.len(), 1, "one file block open: {blocks:?}");
	assert_eq!(blocks[0]["kind"], "recording", "{blocks:?}");
	assert_eq!(blocks[0]["load"], "ready", "{blocks:?}");
	assert_eq!(blocks[0]["mode"], mode, "{blocks:?}");
}

/// The text of the first element of `selector`.
fn says(session: &mut Session<Tern>, selector: &str) -> String {
	let ui = &session.app().ui;
	let found = ui.query_all(selector).expect("a selector");
	ui.text_content(found[0])
}

/// Where the recording's screen stands: its left and top edge, width and
/// height, in CSS pixels.
fn place(session: &mut Session<Tern>) -> [f64; 4] {
	let dump = run(session, "dump .ed-replay-screen").expect("dump replies");
	let rect = &dump["elements"][0]["rect"];
	let place = std::array::from_fn(|i| {
		rect[i]
			.as_f64()
			.unwrap_or_else(|| panic!("no screen: {dump}"))
	});
	let [_, _, w, h] = place;
	assert!(w > 100.0 && h > 50.0, "the screen is laid out: {dump}");
	place
}

/// The pixels where the recording's screen stands, drawn on the GPU.
fn screen(session: &mut Session<Tern>, shot: &str) -> Vec<[u8; 4]> {
	let [x, y, w, h] = place(session).map(|side| side as u32);
	let shot = run(session, &format!("shot {shot}")).expect("shot replies");
	let png = std::fs::read(shot["png"].as_str().expect("png path")).expect("read shot png");
	let picture = decode(Format::Png, &png, Limits::NONE).expect("decode shot png");
	(y..(y + h).min(picture.height))
		.flat_map(|y| (x..(x + w).min(picture.width)).map(move |x| (x, y)))
		.map(|(x, y)| picture.pixel(x, y).0)
		.collect()
}

/// How many of `pixels` are the recording's green.
fn green(pixels: &[[u8; 4]]) -> usize {
	pixels
		.iter()
		.filter(|&&[r, g, b, _]| g > 150 && r < 100 && b < 120)
		.count()
}

/// How many of `pixels` stand out from the first one, the screen's ground.
fn ink(pixels: &[[u8; 4]]) -> usize {
	let light = |&[r, g, b, _]: &[u8; 4]| i32::from(r) + i32::from(g) + i32::from(b);
	let ground = light(&pixels[0]);
	pixels
		.iter()
		.filter(|&pixel| (light(pixel) - ground).abs() > 300)
		.count()
}

#[test]
fn recordings_play_in_the_windows_colors() {
	let dir = tempfile::tempdir().expect("tempdir");
	let cast = dir.path().join("demo.cast");
	let clip = dir.path().join("Tern-1.ompcast.gz");
	let events = EVENTS.replace("[1000", "[1").replace("[1500", "[1.5");
	std::fs::write(&cast, format!("{{\"version\":2,\"width\":40,\"height\":10}}\n{events}"))
		.expect("write cast");
	let file = std::fs::File::create(&clip).expect("create clip");
	let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
	write!(gz, "{{\"ompcast\":2,\"cols\":40,\"rows\":10}}\n{EVENTS}")
		.and_then(|()| gz.finish())
		.expect("write clip");

	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1100.0, height: 800.0, scale: 1.0 };
	session
		.open("replay-view", dir.path().join("shots"), viewport, false, "")
		.expect("tern boots");
	run(&mut session, "ready");

	for path in [&clip, &cast] {
		for line in [&format!("file open {:?}", path.to_string_lossy()), "file wait", "wait 200"] {
			run(&mut session, line);
		}
		assert_mode(&mut session, "replay");
		assert_eq!(says(&mut session, ".ed-facts"), "40 × 10 · 00:01", "{path:?}");
		let start = screen(&mut session, "start");
		assert_eq!(green(&start), 0, "{path:?} is paused at its start");
		for line in ["key Space", "wait 1200"] {
			run(&mut session, line);
		}
		let played = screen(&mut session, "played");
		// All of it but the margin a pane has.
		assert!(green(&played) > played.len() * 3 / 4, "{path:?} played on at Space");
	}

	// Paused again, the text at the start stands out in either appearance,
	// though nothing plays that would draw it again.
	for line in ["key Space", "key Home", "wait 200"] {
		run(&mut session, line);
	}
	for appearance in ["light", "dark"] {
		for line in [&format!("appearance {appearance}"), "wait 400"] {
			run(&mut session, line);
		}
		let inked = ink(&screen(&mut session, appearance));
		assert!(inked > 200, "the text shows in {appearance} colors: {inked} px");
	}

	for mode in ["text", "replay"] {
		for line in [&format!("file mode {mode}"), "file wait", "wait 100"] {
			run(&mut session, line);
		}
		assert_mode(&mut session, mode);
	}

	// A word double-clicked on the recording's screen (the second one of its
	// first line) stays selected as more is recorded and is copied: pasted over
	// the text of the file, it is all there is.
	run(&mut session, "wait 200");
	let [x, y, w, h] = place(&mut session);
	let (x, y) = (x + w * 6.5 / 40.0, y + h / 10.0);
	let grown = std::fs::read_to_string(&cast).expect("read cast") + "[65,\"o\",\"more\"]\n";
	for line in [&format!("dblclick {x} {y}"), &format!("file disk {grown:?}"), "file wait"] {
		run(&mut session, line);
	}
	for (place, length) in [(".ed-replay-total", "/ 01:05"), (".ed-facts", "40 × 10 · 01:05")] {
		assert_eq!(says(&mut session, place), length, "it was read again");
	}
	for line in [
		"key Meta+c",
		"file mode text",
		"file wait",
		"key Meta+a",
		"key Meta+v",
		"file save",
		"file wait saved",
	] {
		run(&mut session, line);
	}
	let text = std::fs::read_to_string(&cast).expect("read cast");
	assert_eq!(text.trim_end(), "recording");
}

/// The program of a recorded chat is gone, but its viewer is not: its links
/// open, and its Copy buttons copy.
#[test]
fn a_recorded_chat_opens_links_and_copies() {
	let dir = tempfile::tempdir().expect("tempdir");
	let cast = dir.path().join("chat.cast");
	let text = "[the docs](https://example.test/a)\n\n```sh\ncargo test\n```\n";
	let chat = [
		("q", json!({"q": "hello", "v": [1], "app": "omp"})),
		("o", json!({"id": "s1", "mode": "inline", "role": "omp.session"})),
		(
			"f",
			json!({"sf": "s1", "s": 1, "ops": [
				["add", "main", "s1", null, {"id": "main", "k": "col"}],
				["add", "say", "main", null, {"id": "say", "k": "md", "p": {"text": text}}],
			]}),
		),
	]
	.map(|(verb, body)| format!("\u{1b}_tsp;{verb};{body}\u{1b}\\"))
	.concat();
	let header = json!({"version": 2, "width": 60, "height": 20});
	std::fs::write(&cast, format!("{header}\n{}\n", json!([0, "o", chat]))).expect("write cast");

	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1100.0, height: 800.0, scale: 1.0 };
	session
		.open("replay-chat", dir.path().join("shots"), viewport, false, "")
		.expect("tern boots");
	let open = format!("file open {:?}", cast.to_string_lossy());
	for line in ["ready", &open, "file wait", "wait 200"] {
		run(&mut session, line);
	}
	// A link's text need not say where it leads: the setting for such links of
	// programs decides.
	let asked = json!({"op": "open-url", "url": "https://example.test/a"});
	for (links, opened) in [(Permission::Deny, 0), (Permission::Allow, 1)] {
		session.app().session.settings.hyperlinks = links;
		run(&mut session, "click \".ed-replay a\" meta");
		run(&mut session, "wait 100");
		let system = run(&mut session, "system").expect("system replies");
		let log = system["log"].as_array().expect("a log");
		assert_eq!(log.iter().filter(|&op| *op == asked).count(), opened, "{links:?}: {system}");
	}

	// Pasted over the text of the file, what is copied is all there is.
	for line in [
		"click \".ed-replay .code-copy\"",
		"file mode text",
		"file wait",
		"key Meta+a",
		"key Meta+v",
		"file save",
		"file wait saved",
	] {
		run(&mut session, line);
	}
	let text = std::fs::read_to_string(&cast).expect("read cast");
	assert_eq!(text.trim_end(), "cargo test");
}

/// The menu for a word that a finger holds on a tablet opens under that
/// word's row.
#[test]
fn a_held_words_menu_opens_under_it() {
	let dir = tempfile::tempdir().expect("tempdir");
	let cast = dir.path().join("demo.cast");
	std::fs::write(
		&cast,
		"{\"version\":2,\"width\":40,\"height\":10}\n[0,\"o\",\"\\r\\n\\r\\na recording\"]\n",
	)
	.expect("write cast");

	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 1180.0, height: 820.0, scale: 2.0 };
	session
		.open("replay-touch", dir.path().join("shots"), viewport, false, "")
		.expect("tern boots");
	let open = format!("file open {:?}", cast.to_string_lossy());
	for line in ["phone", "layout tiles", "ready", &open, "file wait", "wait 200"] {
		run(&mut session, line);
	}

	// The word stands on the third of the ten rows.
	let [x, y, w, h] = place(&mut session);
	let (x, y) = (x + w * 6.5 / 40.0, y + h * 2.5 / 10.0);
	for line in
		[&format!("touch down 1 {x} {y}"), "wait 600", &format!("touch up 1 {x} {y}"), "wait 300"]
	{
		run(&mut session, line);
	}
	let ui = &session.app().ui;
	let menus = ui.query_all(".pop:not(.mi-subpop)").expect("selector");
	let [menu] = menus[..] else {
		panic!("one menu opens, not {}", menus.len());
	};
	let top = f64::from(ui.rect_now(menu).raw().y);
	assert!((y..y + h / 10.0).contains(&top), "held at {y}, the menu's top is at {top}");
}
