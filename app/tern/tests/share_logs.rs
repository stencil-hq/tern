//! Open logs and app state on a phone, which runs no shells of its own: the
//! log reaches the share sheet while the session shown stays.

use std::{
	path::PathBuf,
	thread,
	time::{Duration, Instant},
};

use serde_json::Value;
use stencil_harness::{Session, Viewport};
use tern::view::{Tern, commands::Command};

fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// The files the share sheet last got.
fn shared(session: &mut Session<Tern>) -> Option<Vec<PathBuf>> {
	let json = session.app().system.json();
	let entry = json["log"]
		.as_array()?
		.iter()
		.rev()
		.find(|entry| entry["op"] == "share")?;
	Some(
		entry["files"]
			.as_array()?
			.iter()
			.filter_map(Value::as_str)
			.map(PathBuf::from)
			.collect(),
	)
}

#[test]
fn a_phone_shares_its_logs_without_leaving_the_session() {
	let logs = tempfile::tempdir().expect("a log folder");
	let shots = tempfile::tempdir().expect("shots");
	std::fs::write(
		logs.path().join("tern.log"),
		"first line\nurl=https://example.com/c/AbCd?key=1\n",
	)
	.expect("a log");
	std::fs::write(logs.path().join("tern.1.log"), "older line\n").expect("a rotated log");
	stencil_trace::init(
		stencil_trace::Config::new("Tern", "tern")
			.with_targets(&["tern"])
			.with_log_dir(logs.path()),
	);

	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
	session
		.open("share-logs", shots.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	for line in ["phone", "phone no-host", "ready", "remote loopback can@devbox"] {
		run(&mut session, line);
	}
	let host = session.app().session.current_host();
	// Links nothing here takes: Tern logs each as it refuses it.
	let refused =
		["tern://omp?v=9&pane=1", "tern://attach?v=9&host=devbox", "tern-missing:open?key=1"];
	for link in refused {
		run(&mut session, &format!("open-url {link}"));
	}

	Command::OpenLogs.run(session.app());
	// The copies are made in real time, which app time does not follow.
	let deadline = Instant::now() + Duration::from_secs(10);
	let files = loop {
		run(&mut session, "wait 0");
		if let Some(files) = shared(&mut session) {
			break files;
		}
		assert!(Instant::now() < deadline, "the share sheet did not show");
		thread::sleep(Duration::from_millis(10));
	};
	assert_eq!(session.app().session.current_host(), host, "the host's session stays");
	let [log, older] = &files[..] else {
		panic!("expected the log and the one before it, got {files:?}");
	};
	assert!(!log.starts_with(logs.path()), "a copy, not the live log");
	let text = std::fs::read_to_string(log).expect("a copy");
	assert!(text.starts_with("first line\nurl=https://example.com\n"), "{text}");
	let live = std::fs::read_to_string(logs.path().join("tern.log")).expect("the live log");
	for link in refused {
		assert!(live.contains(link), "the log itself names {link}: {live}");
		assert!(!text.contains(link), "the copy leaves out {link}: {text}");
	}
	assert_eq!(std::fs::read_to_string(older).expect("a copy"), "older line\n");
	assert!(!logs.path().join("tern-state.json").exists(), "no snapshot is written");

	run(&mut session, "share-finish cancel");
	assert!(files.iter().all(|file| !file.exists()), "the copies go with the sheet");
}
