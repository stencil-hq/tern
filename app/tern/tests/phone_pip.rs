use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

fn run(session: &mut Session<Tern>, line: &str) -> Json {
	session
		.control(line)
		.0
		.unwrap_or_else(|err| panic!("{line}: {err}"))
		.unwrap_or(Json::Null)
}

fn boot(name: &str) -> Session<Tern> {
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU");
	let viewport = Viewport { width: 390.0, height: 844.0, scale: 3.0 };
	session
		.open(name, std::env::temp_dir().join(format!("stencil-{name}")), viewport, false, "")
		.expect("Tern boots");
	session
}

fn rect(session: &mut Session<Tern>, selector: &str) -> [f64; 4] {
	let dump = run(session, &format!("dump {selector}"));
	std::array::from_fn(|i| {
		dump["elements"][0]["rect"][i]
			.as_f64()
			.unwrap_or_else(|| panic!("no {selector} box"))
	})
}

fn touch(session: &mut Session<Tern>, phase: &str, x: f64, y: f64) {
	run(session, &format!("touch {phase} 1 {:.0} {:.0}", x, y));
}

#[test]
fn phone_pip_body_scrolls_and_header_drags() {
	let mut session = boot("phone-pip-scroll");
	for cmd in [
		"split right",
		"focus left",
		"file fixture mdlong",
		"file wait",
		"pip float tr",
		"phone on",
		"wait 700",
	] {
		run(&mut session, cmd);
	}
	let card = run(&mut session, "state")["pips"][0]["rect"].clone();
	let [x, y, w, h] = rect(&mut session, ".pip .tn-body");
	let heading = rect(&mut session, ".pip .md h1");
	let x = x + w / 2.0;
	let y = y + h * 0.65;
	touch(&mut session, "down", x, y);
	run(&mut session, &format!("touch move 1 {x:.0} {:.0} steps 12", y - 80.0));
	touch(&mut session, "up", x, y - 80.0);
	assert_eq!(
		run(&mut session, "state")["pips"][0]["rect"],
		card,
		"body swipe leaves the card in place"
	);
	assert!(rect(&mut session, ".pip .md h1")[1] < heading[1] - 10.0, "body swipe scrolls the file");

	let [x, y, w, h] = rect(&mut session, ".pip .tn-head");
	let x = x + w * 0.4;
	let y = y + h / 2.0;
	touch(&mut session, "down", x, y);
	touch(&mut session, "move", x, y + 65.0);
	assert!(
		rect(&mut session, ".pip")[1] > card[1].as_f64().expect("card y") + 20.0,
		"the header still moves the card"
	);
	run(&mut session, "touch cancel 1");
}

#[test]
fn tapping_an_exposed_phone_pip_deck_edge_fans_out_the_cards() {
	let mut session = boot("phone-pip-deck");
	for _ in 0..5 {
		run(&mut session, "pip new tr about:blank");
	}
	for cmd in ["phone on", "wait 700", "click 70 500", "wait 700"] {
		run(&mut session, cmd);
	}
	let [x, y, w, h] = rect(&mut session, ".pip-peek");
	let x = x + w / 2.0;
	let y = y + h - 12.0;
	let hit = run(&mut session, &format!("pick {x:.0} {y:.0}"));
	assert!(
		hit["path"]
			.as_str()
			.is_some_and(|path| path.ends_with(".pip-peek")),
		"the tap starts on an exposed edge: {hit}"
	);
	touch(&mut session, "down", x, y);
	touch(&mut session, "up", x, y);

	let state = run(&mut session, "state");
	let cards = state["pips"].as_array().expect("PiP deck");
	assert_eq!(cards.len(), 5);
	assert!(cards.iter().all(|card| card["deck"] == "whole"), "the deck fans out: {cards:?}");
}
