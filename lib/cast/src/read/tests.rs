//! What each format reads as, and what is refused.

use std::io::Write as _;

use super::*;

/// An `.ompcast` clip of a terminal of `size` holding `events`.
pub fn clip(size: (u16, u16), events: &[(u32, Event<'_>)]) -> Vec<u8> {
	let mut text = format!("{{\"ompcast\":2,\"cols\":{},\"rows\":{}}}\n", size.0, size.1);
	for (at, event) in events {
		let line = match event {
			Event::Output(bytes) => format!("[{at},\"x\",\"{}\"]\n", STANDARD.encode(bytes)),
			Event::Keyframe(bytes) => format!("[{at},\"k\",\"{}\"]\n", STANDARD.encode(bytes)),
			Event::Resize(cols, rows) => format!("[{at},\"r\",{cols},{rows}]\n"),
		};
		text.push_str(&line);
	}
	text.into_bytes()
}

/// A file that a program may have a terminal show, and delete once it is
/// read: kitty deletes temporary ones with such a name.
pub struct Lure(std::path::PathBuf);

impl Lure {
	/// A file for the test `name`.
	pub fn new(name: &str) -> Self {
		let name = format!("tty-graphics-protocol-stencil-cast-{name}-{}", std::process::id());
		let path = std::env::temp_dir().join(name);
		std::fs::write(&path, [0x7f; 16]).expect("writes");
		Self(path)
	}

	/// The sequence that shows its picture.
	pub fn image(&self) -> Vec<u8> {
		let path = STANDARD.encode(self.0.to_str().expect("a text path"));
		format!("\x1b_Ga=T,f=32,s=2,v=2,t=t;{path}\x1b\\").into_bytes()
	}

	/// Whether it is still there.
	pub fn is_there(&self) -> bool {
		self.0.exists()
	}
}

impl Drop for Lure {
	fn drop(&mut self) {
		drop(std::fs::remove_file(&self.0));
	}
}

/// `bytes`, gzipped.
fn gzipped(bytes: &[u8]) -> Vec<u8> {
	let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
	gz.write_all(bytes).expect("writes to memory");
	gz.finish().expect("writes to memory")
}

/// The recording in `text`.
fn read(text: &str) -> Recording {
	Recording::read(text.to_owned()).expect("a recording")
}

/// The events of `recording`.
fn events(recording: &Recording) -> Vec<(u32, Event<'_>)> {
	recording.events().collect()
}

/// The markers of `recording`, as their time and label.
fn markers(recording: &Recording) -> Vec<(u32, &str)> {
	recording
		.markers()
		.iter()
		.map(|marker| (marker.at, marker.label.as_str()))
		.collect()
}

#[test]
fn each_format_reads_as_the_same_session() {
	let ompcast = r#"{"ompcast":2,"cols":80,"rows":24,"title":"A session","createdAt":"2026-12-20T10:00:00Z","term":"tern 1.0"}
[0,"o","$ ls\r\n"]
[0,"o","a  b\r\n"]
[1500,"x","8J+Yug=="]
[2000,"r",100,30]
[2500,"o","done"]
"#;
	let cast2 = r#"{"version":2,"width":80,"height":24,"timestamp":1504467315,"title":"A session","env":{"TERM":"xterm"}}
[0.0,"o","$ ls\r\n"]
[0.0,"i","\r"]
[0,"o","a  b\r\n"]
[1.5,"o","\ud83d\ude3a"]
[2.0,"r","100x30"]
[2.5,"o","done"]
"#;
	let cast3 = r#"{"version":3,"term":{"cols":80,"rows":24,"type":"xterm"},"title":"A session"}
# What follows are intervals.
[0.0,"o","$ ls\r\n"]
[0.0,"o","a  b\r\n"]
[1.5,"o","😺"]
[0.5,"r","100x30"]

[0.5,"o","done"]
"#;
	for text in [ompcast, cast2, cast3] {
		for file in [text.as_bytes().to_vec(), gzipped(text.as_bytes())] {
			let recording = Recording::read(file).expect("a recording");
			assert_eq!(recording.size(), (80, 24));
			assert_eq!(recording.title(), "A session");
			assert_eq!(recording.duration(), 2500);
			assert_eq!(events(&recording), [
				(0, Event::Output(b"$ ls\r\na  b\r\n")),
				(1500, Event::Output("😺".as_bytes())),
				(2000, Event::Resize(100, 30)),
				(2500, Event::Output(b"done")),
			]);
		}
	}
}

#[test]
fn time_with_nothing_in_it_is_cut_to_the_recordings_own_limit() {
	let cast2 = r#"{"version":2,"width":80,"height":24,"idle_time_limit":2}
[1,"o","a"]
[11,"o","b"]
[12.5,"o","c"]
"#;
	let cast3 = r#"{"version":3,"term":{"cols":80,"rows":24},"idle_time_limit":2}
[1,"o","a"]
[10,"o","b"]
[1.5,"o","c"]
"#;
	for text in [cast2, cast3] {
		let recording = read(text);
		let times: Vec<u32> = recording.events().map(|(at, _)| at).collect();
		assert_eq!(times, [1000, 3000, 4500]);
		assert_eq!(recording.duration(), 4500);
	}
}

#[test]
fn time_never_runs_backwards_or_off_the_end() {
	let recording = read(
		r#"{"version":2,"width":80,"height":24}
[-5,"o","a"]
[2,"o","b"]
[1,"o","c"]
[3,"o","d"]
[1e300,"o","e"]
"#,
	);
	assert_eq!(events(&recording), [
		(0, Event::Output(b"a")),
		(2000, Event::Output(b"bc")),
		(3000, Event::Output(b"d")),
		(u32::MAX, Event::Output(b"e")),
	]);
}

#[test]
fn kinds_it_does_not_know_are_skipped_but_their_time_passes() {
	let recording = read(
		r#"{"version":3,"term":{"cols":80,"rows":24}}
[1,"o","a"]
[1,"z",{"a":[1,2]},null]
[1,"k","not a screen here"]
[1,"x","0"]
"#,
	);
	assert_eq!(events(&recording), [(1000, Event::Output(b"a"))]);
	assert_eq!(recording.duration(), 4000);
}

#[test]
fn a_broken_line_is_named_by_its_number_in_the_file() {
	let text =
		"{\"version\":2,\"width\":80,\"height\":24}\n\n[1,\"o\",\"a\"]\n[2,\"o\"\n[3,\"o\",\"c\"]\n";
	let error = Recording::read(text.as_bytes()).expect_err("line 4 is cut");
	assert!(matches!(error, Error::Line(4)), "{error:?}");
	assert!(error.to_string().contains('4'), "{error}");
	for line in [
		r#"["1","o","a"]"#,
		r#"[1,"o"]"#,
		r#"[1,"o",5]"#,
		r#"[1,"r","80"]"#,
		r#"[1,"r","0x24"]"#,
		r#"[1,"r","65535x65535"]"#,
		r#"{"at":1}"#,
		r#"[1,"o","a"] trailing"#,
	] {
		let text = format!("{{\"version\":2,\"width\":80,\"height\":24}}\n{line}\n");
		let error = Recording::read(text).expect_err(line);
		assert!(matches!(error, Error::Line(2)), "{line}: {error:?}");
	}
	for line in [r#"[1,"x","!"]"#, r#"[1,"k","bm9wZQ=="]"#, r#"[1,"r",80]"#] {
		let text = format!("{{\"ompcast\":2,\"cols\":80,\"rows\":24}}\n{line}\n");
		let error = Recording::read(text).expect_err(line);
		assert!(matches!(error, Error::Line(2)), "{line}: {error:?}");
	}
}

#[test]
fn a_recorder_stopped_halfway_leaves_a_recording_up_to_there() {
	let whole =
		"{\"version\":2,\"width\":80,\"height\":24}\n[1,\"o\",\"first\"]\n[2,\"o\",\"second\"]";
	let last = whole.rfind('\n').expect("three lines") + 1;
	for cut in last..whole.len() {
		let recording = read(&whole[..cut]);
		assert_eq!(events(&recording), [(1000, Event::Output(b"first"))], "cut at {cut}");
	}
	assert_eq!(read(whole).events().len(), 2, "whole, but for its newline");
}

#[test]
fn what_is_no_recording_is_refused_with_the_reason() {
	let refused = |text: &str| Recording::read(text.to_owned()).expect_err(text);
	for text in
		["", "\n\n", "hello", "[1,\"o\",\"a\"]", "{\"name\":\"tern\"}", "{\"version\":\"2\"}"]
	{
		assert!(matches!(refused(text), Error::Header), "{text:?}");
	}
	assert!(matches!(
		refused(r#"{"version":1,"width":80,"height":24,"stdout":[]}"#),
		Error::Version(1)
	));
	assert!(matches!(refused(r#"{"ompcast":3,"cols":80,"rows":24}"#), Error::Version(3)));
	for text in [
		r#"{"version":2}"#,
		r#"{"version":2,"width":0,"height":24}"#,
		r#"{"version":2,"width":-80,"height":24}"#,
		r#"{"version":3,"width":80,"height":24}"#,
		r#"{"ompcast":2,"cols":65535,"rows":65535}"#,
	] {
		assert!(matches!(refused(text), Error::Size), "{text:?}");
	}
	assert!(matches!(refused(r#"{"version":2,"width":80,"height":24}"#), Error::Empty));
	let cut = gzipped(b"{\"version\":2,\"width\":80,\"height\":24}\n[1,\"o\",\"a\"]\n");
	let cut = Recording::read(cut[..cut.len() - 9].to_vec()).expect_err("cut short");
	assert!(matches!(cut, Error::Unpack(_)), "{cut:?}");
}

#[test]
fn a_recording_reads_the_same_a_line_at_a_time() {
	let text = "{\"version\":2,\"width\":80,\"height\":24}\n\n[1,\"o\",\"a\"]\n# \
	            nothing\n[2,\"m\",\"b\"]\n[3,\"o\",\"c\"]\n";
	let mut reading = Reading::new(text).expect("a header");
	for line in 1..=3 {
		assert!(!reading.read(|| true).expect("an event"), "more after event {line}");
	}
	assert!(reading.read(|| true).expect("the end"));
	let recording = reading.finish().expect("a recording");
	assert_eq!(events(&recording), events(&read(text)));
	assert_eq!(markers(&recording), [(2000, "b")]);
}

#[test]
fn a_recording_that_grew_extends_what_it_was() {
	let cast = |cols: u8, events: &str| {
		read(&format!("{{\"version\":2,\"width\":{cols},\"height\":24}}\n{events}"))
	};
	let old = "[1,\"o\",\"one\"]\n[2,\"o\",\"two\"]\n";
	let end = "[3,\"m\",\"end\"]\n";
	let resize = "[2,\"r\",\"90x24\"]\n";
	let ended: &str = &format!("{old}{end}");
	let more = |of: &str, at: &str| format!("{of}[{at},\"o\",\"more\"]\n");
	for (from, to, extends) in [
		(old, old.to_owned(), true),
		// What comes at the moment it ended at is joined to its last output.
		(old, more(old, "2"), true),
		(old, more(&more(old, "2"), "3"), true),
		(old, more(&format!("{old}{resize}"), "2"), true),
		(ended, more(ended, "3"), true),
		(ended, more(old, "4"), true),
		// Nothing may have come before that.
		(ended, old.to_owned(), false),
		(ended, more(old, "2") + end, false),
		(ended, more(old, "2.5") + end, false),
		(old, "[1,\"o\",\"one\"]\n".to_owned(), false),
		(old, old.replace("two", "too"), false),
		(old, old.replace("[2", "[2.5"), false),
		(old, old.replace("two", "t\"]\n[3,\"o\",\"wo"), false),
		(old, old.replace("[2", &format!("{resize}[2")), false),
	] {
		let (from, to) = (cast(80, from), cast(80, &to));
		assert_eq!(to.extends(&from), extends, "{:?} from {:?}", events(&to), events(&from));
	}
	assert!(!cast(81, old).extends(&cast(80, old)), "another size");
}

#[test]
fn a_keyframe_a_stranger_wrote_touches_no_file() {
	let file = Lure::new("read");
	let mut screen = Screen::new(20, 4).save_public();
	// Field 27, a program's native blocks, is output that draws them again.
	let image = file.image();
	screen.extend([0xda, 0x01, 0x80 | (image.len() & 0x7f) as u8, (image.len() >> 7) as u8]);
	screen.extend(image);
	Recording::read(clip((20, 4), &[(0, Event::Keyframe(&screen))])).expect("a recording");
	assert!(file.is_there(), "reading the recording deleted a file");
}

#[test]
fn output_that_is_no_text_is_kept_as_it_is() {
	let mut file = b"{\"version\":2,\"width\":80,\"height\":24}\n[1,\"o\",\"a".to_vec();
	file.extend_from_slice(b"\xff\\ud800b\"]\n");
	let recording = Recording::read(file).expect("a recording");
	assert_eq!(events(&recording), [(1000, Event::Output(b"a\xff\xed\xa0\x80b"))]);
}

#[test]
fn markers_are_the_authors_and_the_commands_a_shell_marked() {
	let recording = read(
		r#"{"version":2,"width":80,"height":24}
[1,"o","$ \u001b]133;C;cmdline=ls\\ -la\u0007a  b\r\n"]
[2,"m","  Two lines\nof words "]
[3,"o","$ \u001b]133;C;cmdline_url=git%20sta"]
[4,"o","tus\u001b\\clean\r\n"]
[5,"m",""]
[6,"o","\u001b]133;C\u0007 \u001b]133;D;0\u0007 \u001b]133;Command\u0007 \u001b]133;C;cmdline=never"]
"#,
	);
	assert_eq!(markers(&recording), [
		(1000, "ls -la"),
		(2000, "Two lines"),
		(3000, "git status"),
		(5000, ""),
		(6000, ""),
	]);
}

#[test]
fn a_keyframe_comes_between_no_two_halves_of_a_mark() {
	let screen = Screen::new(10, 2).save_public();
	let recording = Recording::read(clip((10, 2), &[
		(0, Event::Keyframe(&screen)),
		(1, Event::Output(b"\x1b]133;C;cmdline=cut")),
		(2, Event::Keyframe(&screen)),
		(3, Event::Output(b"\x07\x1b]133;C;cmdline=whole\x07")),
	]))
	.expect("a recording");
	assert_eq!(markers(&recording), [(3, "whole")]);
}

#[test]
fn activity_shows_typing_beside_a_flood_and_silence_as_nothing() {
	let flood = vec![b'x'; 1 << 20];
	let recording = Recording::read(clip((80, 24), &[
		(0, Event::Output(b"ls -la --color")),
		(5000, Event::Output(&flood)),
		(10_000, Event::Output(b"$ ")),
	]))
	.expect("a recording");
	let activity = recording.activity();
	assert_eq!(activity.len(), ACTIVITY);
	let busy: Vec<usize> = (0..ACTIVITY).filter(|&at| activity[at] > 0.0).collect();
	assert_eq!(busy, [0, ACTIVITY / 2, ACTIVITY - 1]);
	assert!((activity[ACTIVITY / 2] - 1.0).abs() < 1e-6, "the most is 1");
	assert!(activity[0] > 0.1, "fourteen bytes beside a million: {}", activity[0]);
}

#[test]
fn the_next_change_is_known_ahead() {
	let recording = read(
		"{\"version\":2,\"width\":80,\"height\":24}\n[1,\"o\",\"a\"]\n[9,\"o\",\"b\"]\n[12,\"m\",\"\
		 end\"]\n",
	);
	assert_eq!(recording.still(0), 0..1000);
	assert_eq!(recording.still(1000), 1000..9000);
	assert_eq!(recording.still(8999), 1000..9000);
	// The marker after the last output is part of the recording.
	assert_eq!(recording.still(9000), 9000..12_000);
	assert_eq!(recording.duration(), 12_000);
}
