//! Playing: any moment sought shows what playing to it shows.

use stencil_color::Rgb8;
use stencil_encoding::base64::{Engine as _, STANDARD};
use stencil_term::Terminal;

use super::*;
use crate::{
	Event,
	read::tests::{Lure, clip},
};

/// A deterministic xorshift generator.
struct Rng(u64);

impl Rng {
	fn next(&mut self) -> u64 {
		let mut x = self.0;
		x ^= x << 13;
		x ^= x >> 7;
		x ^= x << 17;
		self.0 = x;
		x
	}

	fn below(&mut self, limit: usize) -> usize {
		(self.next() % limit as u64) as usize
	}
}

/// A screen of `size` as the player makes its own.
fn screen(size: (u16, u16)) -> Screen {
	Screen::with_config(size.0, size.1, config(&Theme::default()))
}

/// The recording of a terminal of `size` holding `events`.
fn recording(size: (u16, u16), events: &[(u32, Event<'_>)]) -> Arc<Recording> {
	Arc::new(Recording::read(clip(size, events)).expect("a recording"))
}

/// A player of `recording` with as little as `least` bytes of output between
/// two checkpoints.
fn keeping(recording: Arc<Recording>, least: usize) -> Player {
	let mut player = Player::new(recording, Theme::default());
	(player.least, player.apart) = (least, least);
	player
}

/// Seeks `ms` and steps until it is there; whether that took another screen.
fn show(player: &mut Player, ms: u32) -> bool {
	player.seek(ms);
	let mut replaced = false;
	loop {
		let step = player.step();
		replaced |= step.replaced;
		if !step.more {
			return replaced;
		}
	}
}

/// A terminal with everything up to `ms` written to it from the start, one
/// event after the other as time goes on.
fn written(recording: &Recording, ms: u32) -> Terminal {
	let mut inbox = Inbox::new();
	let mut term = Terminal::remote(screen(recording.size()), Silent, &inbox);
	for (at, event) in recording.events().take_while(|&(at, _)| at <= ms) {
		pass(&mut term, at);
		match event {
			Event::Output(bytes) => {
				inbox.push(bytes);
				term.pump();
				while term.backlogged() {
					term.pump();
				}
			},
			Event::Keyframe(bytes) => {
				let screen = Screen::restore_public(bytes, config(&Theme::default()));
				inbox = Inbox::new();
				term = Terminal::remote(screen.expect("restores"), Silent, &inbox);
				pass(&mut term, at);
			},
			Event::Resize(cols, rows) => term.resize(cols, rows),
		}
	}
	pass(&mut term, ms);
	term.set_local_navigation(true);
	term
}

/// What `term` draws, without the blank ends of its rows.
fn drawn(term: &Terminal) -> String {
	let shown = term.screen().shown();
	let row = |row| -> String { shown.runs(row).iter().map(|run| &*run.text).collect() };
	let rows: Vec<_> = (0..term.screen().rows())
		.map(|at| row(at).trim_end().to_owned())
		.collect();
	rows.join("\n").trim_end().to_owned()
}

/// What a screen holds, but for the numbers its image store gives things.
#[derive(PartialEq)]
struct Seen {
	/// Its text, the scrollback's first.
	text:   String,
	/// Its cells and modes, its cursor and everything else a snapshot keeps.
	state:  Vec<u8>,
	/// The colors in use.
	colors: Vec<Rgb8>,
	/// Its images: their ids, sizes and pixels.
	images: Vec<(u32, u32, u32, Vec<u8>)>,
	/// Where they are: the image, its first cell and its cells.
	places: Vec<(u32, i32, i32, u32, u32)>,
}

/// What `screen` holds.
fn seen(screen: &mut Screen) -> Seen {
	let mut places: Vec<_> = screen
		.layers()
		.iter()
		.map(|place| (place.image_id, place.row, place.col, place.cols, place.rows))
		.collect();
	places.sort_unstable();
	let palette = screen.palette();
	let mut images: Vec<_> = screen
		.graphics_images()
		.iter()
		.map(|image| (image.id, image.width, image.height, image.pixels.to_vec()))
		.collect();
	images.sort();
	Seen {
		text: screen.scrollback_text(),
		state: screen.save(),
		colors: (0..=255)
			.map(|index| palette.palette(index))
			.chain([palette.default_fg(), palette.default_bg()])
			.collect(),
		images,
		places,
	}
}

/// A program's output: about everything that changes a screen, some of it
/// meaning something only after what came before.
fn session(rng: &mut Rng, len: usize) -> Vec<u8> {
	let image = STANDARD.encode([0x80; 16]);
	let pieces: [&[u8]; 43] = [
		b"plain words ",
		b"\r\n",
		b"\r\n\r\n",
		b"\t",
		b"\x08",
		"wide 日本 and 😺".as_bytes(),
		"e\u{301}".as_bytes(),
		b"\x1b[1;31m",
		b"\x1b[38;2;10;200;90;48;5;17m",
		b"\x1b[4:3;58;5;9m",
		b"\x1b[m",
		b"\x1b[5;7H",
		b"\x1b[A",
		b"\x1b[3B",
		b"\x1b[K",
		b"\x1b[1J",
		b"\x1b[2J",
		b"\x1b[2;6r",
		b"\x1b[r",
		b"\x1b[2L",
		b"\x1b[3M",
		b"\x1b[4@",
		b"\x1b[2P",
		b"\x1b[5b",
		b"\x1b7",
		b"\x1b8",
		b"\x1b(0lqk\x1b(B",
		b"\x1b[?1049h",
		b"\x1b[?1049l",
		b"\x1b[?1000;1004;2004h",
		b"\x1b[?25l",
		b"\x1b[?25h",
		b"\x1b[3 q",
		b"\x1b]2;a title\x07",
		b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
		b"\x1b]4;1;#abcdef\x07",
		b"\x1b]11;#203040\x07",
		b"\x1b[#P",
		b"\x1b[#Q",
		b"\x1b]133;A\x07$ \x1b]133;C;cmdline=ls\x07",
		b"\x1b[?2026h",
		b"\x1b[?2026l",
		b"\x1b[?2026l",
	];
	let mut out = Vec::new();
	while out.len() < len {
		match rng.below(pieces.len() + 2) {
			at if at < pieces.len() => out.extend_from_slice(pieces[at]),
			at if at == pieces.len() => {
				let id = 1 + rng.below(3);
				out.extend_from_slice(
					format!("\x1b_Ga=T,f=32,s=2,v=2,q=2,i={id};{image}\x1b\\").as_bytes(),
				);
			},
			_ => {
				// An image in two parts, other output between them.
				let (head, tail) = image.split_at(8);
				out.extend_from_slice(
					format!("\x1b_Ga=T,f=32,s=2,v=2,q=2,m=1;{head}\x1b\\").as_bytes(),
				);
				out.extend_from_slice(b"between ");
				out.extend_from_slice(format!("\x1b_Gm=0;{tail}\x1b\\").as_bytes());
			},
		}
	}
	out
}

/// The file of a recording of [`session`]s cut anywhere, with resizes and, now
/// and then, time to think or a keyframe of quite another screen, as one
/// pausing leaves.
fn recorded(rng: &mut Rng) -> Vec<u8> {
	let mut at = 0;
	let mut events = Vec::new();
	let output = session(rng, 300_000);
	let mut rest = &output[..];
	let mut other = screen((30, 8));
	other.feed(b"resumed\r\n\x1b[32mgreen");
	let other = other.save_public();
	while !rest.is_empty() {
		at += rng.below(3) as u32 * 10;
		match rng.below(700) {
			0 => events.push((at, Event::Resize(10 + rng.below(30) as u16, 3 + rng.below(9) as u16))),
			1 => events.push((at, Event::Keyframe(&other))),
			2..10 => at += 700 * rng.below(5) as u32,
			_ => {
				let (piece, after) = rest.split_at((1 + rng.below(120)).min(rest.len()));
				events.push((at, Event::Output(piece)));
				rest = after;
			},
		}
	}
	clip((24, 8), &events)
}

/// Asserts that `player` shows at `ms` what playing `recording` to it from the
/// start shows.
#[track_caller]
fn assert_shows(player: &mut Player, recording: &Recording, ms: u32) {
	show(player, ms);
	let linear = seen(written(recording, ms).screen_mut());
	let shown = seen(player.terminal().borrow_mut().screen_mut());
	assert_eq!(shown.text, linear.text, "at {ms}");
	assert!(shown == linear, "at {ms}: the text is the same, the rest is not");
}

/// What the random sessions start from.
const SEEDS: [u64; 3] = [0x9e37_79b9_7f4a_7c15, 0x1234_5678_9abc_def0, 0xdead_beef_cafe_f00d];

#[test]
fn any_moment_sought_shows_what_playing_to_it_shows() {
	for seed in SEEDS {
		let mut rng = Rng(seed);
		let recording = Arc::new(Recording::read(recorded(&mut rng)).expect("a recording"));
		let mut player = keeping(Arc::clone(&recording), 1500);
		let end = recording.duration();
		// Halfway first, then all over: forwards, back, and to the same place.
		let mut moments = vec![end / 2, end / 2, end, 0];
		moments.extend((0..40).map(|_| rng.below(end as usize + 1) as u32));
		for ms in moments {
			assert_shows(&mut player, &recording, ms);
		}
		assert!(player.checkpoints.len() > 4, "kept {}", player.checkpoints.len());
	}
}

#[test]
fn a_recording_that_grows_is_played_on() {
	// Enough output that the screen after it is worth keeping.
	let two = b"\x1b[Hone two".repeat(1000);
	let start = [(0, Event::Output(b"one")), (10, Event::Output(&two))];
	let mut player = keeping(recording((20, 3), &start), 1);
	show(&mut player, 10);
	assert_eq!(player.checkpoints.len(), 1);
	// More comes at the very moment shown, and after it.
	let more = [(10, Event::Output(b" three")), (20, Event::Output(b" four"))];
	player.extend(recording((20, 3), &[start, more].concat()));
	assert_eq!(player.step(), Step { replaced: false, changed: true, more: false });
	assert_eq!(player.step(), Step::default());
	for (ms, text) in
		[(10, "one two three"), (0, "one"), (20, "one two three four"), (10, "one two three")]
	{
		show(&mut player, ms);
		assert_eq!(drawn(&player.terminal().borrow()), text);
	}
}

#[test]
fn a_recording_that_grows_amid_an_event_is_played_on() {
	// More output than one step takes in.
	let flood = b"\x1b[Hone two".repeat(2 << 20);
	let events =
		[(0, Event::Output(b"one")), (10, Event::Output(&flood)), (10, Event::Output(b" three"))];
	let mut player = keeping(recording((20, 3), &events[..2]), 1);
	player.seek(10);
	for _ in 0..2 {
		assert!(player.step_for(Duration::ZERO).more);
	}
	player.extend(recording((20, 3), &events));
	// There, then there again from the screen kept on the way.
	for ms in [10, 0, 10] {
		show(&mut player, ms);
	}
	assert_eq!(player.checkpoints.len(), 1);
	assert_eq!(drawn(&player.terminal().borrow()), "one two three");
}

#[test]
fn a_recording_shows_the_same_however_it_grew() {
	for seed in SEEDS {
		let mut rng = Rng(seed);
		let file = recorded(&mut rng);
		let ends: Vec<_> = memchr::memchr_iter(b'\n', &file).collect();
		let read =
			|lines: usize| Recording::read(file[..=ends[lines]].to_vec()).expect("a recording");
		let mut lines = 1;
		let mut player = keeping(Arc::new(read(lines)), 1500);
		let mut kept = 0;
		while lines + 1 < ends.len() {
			lines = (lines + 1 + rng.below(400)).min(ends.len() - 1);
			let grown = Arc::new(read(lines));
			assert!(grown.extends(player.recording()), "{lines} lines");
			player.extend(Arc::clone(&grown));
			// Where it was first, which may be the moment that more came at.
			let end = grown.duration();
			for ms in [player.at(), rng.below(end as usize + 1) as u32, end] {
				assert_shows(&mut player, &grown, ms);
			}
			assert!(player.checkpoints.len() >= kept, "it keeps what it kept");
			kept = player.checkpoints.len();
		}
		assert!(kept > 4, "kept {kept}");
	}
}

#[test]
fn checkpoints_hold_a_quarter_of_the_output_at_most() {
	// Screens far larger than what draws them: images, sent once and shown
	// from then on.
	let pixels = STANDARD.encode(vec![0x7f; 64 * 64 * 4]);
	let mut output = Vec::new();
	for id in 1..=8 {
		output.extend(format!("\x1b_Ga=T,f=32,s=64,v=64,q=2,i={id};{pixels}\x1b\\\r\n").bytes());
		output.extend((0..400).flat_map(|line| format!("line {line} of {id}\r\n").into_bytes()));
	}
	let events: Vec<_> = output
		.chunks(700)
		.zip(0..)
		.map(|(piece, at)| (at, Event::Output(piece)))
		.collect();
	let recording = recording((40, 12), &events);
	let mut player = keeping(Arc::clone(&recording), 1000);
	let mut rng = Rng(0x0dd_ba11);
	for _ in 0..40 {
		show(&mut player, rng.below(recording.duration() as usize + 1) as u32);
		let worth: usize = player.checkpoints.iter().map(Checkpoint::worth).sum();
		assert!(worth <= output.len(), "{worth} of {}", output.len());
	}
	assert!(!player.checkpoints.is_empty());
}

#[test]
fn a_long_way_is_gone_in_steps_that_each_end_soon() {
	let line = b"\x1b[32mall work and no play\x1b[m makes a long recording\r\n";
	let output = line.repeat((24 << 20) / line.len());
	let events: Vec<_> = output
		.chunks(1 << 20)
		.zip(0..)
		.map(|(piece, at)| (at * 100, Event::Output(piece)))
		.collect();
	let recording = recording((80, 24), &events);
	let mut player = Player::new(Arc::clone(&recording), Theme::default());
	player.seek(recording.duration());
	let first = player.step();
	assert_eq!(first, Step { replaced: false, changed: true, more: true });
	// Another moment can be sought on the way.
	show(&mut player, 100);
	let text = |term: &Terminal| term.screen().scrollback_text();
	assert_eq!(text(&player.terminal().borrow()), text(&written(&recording, 100)));
	show(&mut player, recording.duration());
	assert_eq!(player.step(), Step::default(), "there already");
}

#[test]
fn a_step_gets_on_however_little_time_it_has() {
	let recording = recording((20, 3), &[
		(0, Event::Output(b"one")),
		(10, Event::Output(b" two")),
		(20, Event::Output(b" three")),
	]);
	let mut player = Player::new(recording, Theme::default());
	player.seek(20);
	for (text, more) in [("one", true), ("one two", true), ("one two three", false)] {
		let step = player.step_for(Duration::ZERO);
		assert_eq!(step, Step { replaced: false, changed: true, more });
		assert_eq!(drawn(&player.terminal().borrow()), text);
	}
}

#[test]
fn a_keyframe_replaces_the_screen_played_past_or_sought() {
	let resumed = |text: &str| {
		let mut screen = screen((20, 3));
		screen.feed(text.as_bytes());
		screen.save_public()
	};
	let (start, later) = (resumed("start"), resumed("later"));
	let recording = recording((20, 3), &[
		(0, Event::Keyframe(&start)),
		(0, Event::Output(b" one")),
		(10, Event::Output(b" two")),
		(20, Event::Keyframe(&later)),
		(20, Event::Output(b" three")),
		(30, Event::Output(b" four")),
	]);
	let mut player = Player::new(recording, Theme::default());
	let mut at = |ms: u32| {
		let replaced = show(&mut player, ms);
		let text = player.terminal().borrow().screen().scrollback_text();
		(text.trim_end().to_owned(), replaced)
	};
	assert_eq!(at(0), ("start one".to_owned(), true));
	assert_eq!(at(15), ("start one two".to_owned(), false));
	assert_eq!(at(20), ("later three".to_owned(), true));
	assert_eq!(at(35), ("later three four".to_owned(), false));
	assert_eq!(at(25), ("later three".to_owned(), true));
	assert_eq!(at(5), ("start one".to_owned(), true));
	assert_eq!(at(30), ("later three four".to_owned(), true));
}

#[test]
fn an_update_nobody_ends_shows_once_it_timed_out() {
	let held = {
		let mut screen = screen((20, 2));
		screen.feed(b"resumed\x1b[?2026h\r\x1b[Khalf");
		screen.save_public()
	};
	let recording = recording((20, 2), &[
		(0, Event::Output(b"before")),
		(1000, Event::Output(b"\x1b[?2026h\r\x1b[Kafter")),
		// Enough to keep a screen here, but for the update that holds.
		(2000, Event::Output(&b"\x1b[m".repeat(2000))),
		(9000, Event::Output(b"!\x1b[?2026h more")),
		(12_000, Event::Keyframe(&held)),
		(16_000, Event::Output(b" done")),
	]);
	let mut player = keeping(recording, 1000);
	let mut at = |ms: u32| {
		show(&mut player, ms);
		drawn(&player.terminal().borrow())
	};
	for (ms, text) in [
		(500, "before"),
		(2999, "before"),
		(3000, "after"),
		(8999, "after"),
		// Back to where it held.
		(2500, "before"),
		// The next one holds what the first left.
		(10_999, "after!"),
		(3500, "after"),
		(11_000, "after! more"),
		// One a keyframe holds is timed from there.
		(13_999, "resumed"),
		(14_000, "half"),
		(16_000, "half done"),
		(13_000, "resumed"),
	] {
		assert_eq!(at(ms), text, "at {ms}");
	}
}

#[test]
fn images_a_surface_names_come_back_with_it() {
	let picture = b"\x89PNG a picture";
	let mut output = b"\x1b_tsp;o;{\"id\":\"s\"}\x1b\\".to_vec();
	output.extend(format!("\x1b_tsp;b;mime=image/png;{}\x1b\\", STANDARD.encode(picture)).bytes());
	let id = {
		let config = Config { relay_blobs: true, ..config(&Theme::default()) };
		let mut screen = Screen::with_config(40, 6, config);
		screen.feed(&output);
		screen.take_relayed_blobs().remove(0).id
	};
	let frame = format!(
		r#"{{"sf":"s","s":1,"ops":[["add","main","s",null,{{"id":"main","k":"col"}}],["add","i","main",null,{{"id":"i","k":"image","p":{{"blob":"{id}"}}}}]]}}"#
	);
	output.extend(format!("\x1b_tsp;f;{frame}\x1b\\").bytes());
	let more = b"shell output\r\n".repeat(400);
	let recording = recording((40, 6), &[
		(0, Event::Output(&output)),
		(10, Event::Output(&more)),
		(20, Event::Output(b"a")),
		(30, Event::Output(b"b")),
	]);
	let mut player = keeping(recording, 1000);
	show(&mut player, 30);
	assert!(player.checkpoints.iter().any(|kept| kept.next == 2), "one before `a`");
	show(&mut player, 20);
	let term = player.terminal().borrow();
	let blobs = term.screen().surface_blobs();
	assert_eq!(blobs.len(), 1);
	assert_eq!(&*blobs[0].bytes, picture);
}

#[test]
fn playing_tells_nobody_and_touches_no_file() {
	let file = Lure::new("played");
	let mut output = b"\x07\x1b]2;title\x07\x1b]52;c;aGk=\x07\x1b]52;c;?\x07".to_vec();
	output.extend_from_slice(b"\x1b]9;news\x07\x1b[c\x1b[?1000h");
	output.extend(file.image());
	let mut player =
		Player::new(recording((20, 4), &[(0, Event::Output(&output))]), Theme::default());
	show(&mut player, 0);
	assert!(file.is_there(), "the recording deleted a file");
	let mut term = player.terminal().borrow_mut();
	assert!(term.events().is_empty());
	assert!(term.screen_mut().layers().is_empty(), "an image of this machine's");
	assert!(!term.screen().mouse_reporting(), "a click selects");
}

#[test]
fn a_new_theme_colors_everything_but_what_the_program_chose() {
	let recording = recording((20, 4), &[
		(0, Event::Output(b"before")),
		(10, Event::Output(b"\x1b]11;#102030\x07after")),
	]);
	let mut player = Player::new(recording, Theme::default());
	show(&mut player, 10);
	let light = Theme { foreground: Rgb8::BLACK, background: Rgb8::WHITE, ..Theme::default() };
	player.set_theme(light);
	let colors = |term: &Terminal| {
		let palette = term.screen().palette();
		(palette.default_fg(), palette.default_bg())
	};
	let chosen = Rgb8::from_u32(0x10_20_30);
	assert_eq!(colors(&player.terminal().borrow()), (Rgb8::BLACK, chosen));
	show(&mut player, 5);
	assert_eq!(colors(&player.terminal().borrow()), (Rgb8::BLACK, Rgb8::WHITE));
	show(&mut player, 10);
	assert_eq!(colors(&player.terminal().borrow()), (Rgb8::BLACK, chosen));
}
