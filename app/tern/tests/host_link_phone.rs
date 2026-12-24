//! The phone while a host is added or its connection is lost: that the key
//! check stands out, and that the pane, the keyboard and Retry go on working.

use std::time::{Duration, Instant};

use stencil_harness::{Session, Viewport};
use stencil_math::Vec2;
use stencil_ui::{NodeId, css::Property};
use tern::view::Tern;

const LOST: &str = "remote state devbox reconnecting in 60 the network went away";

fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// The smallest phone, showing a shell on host devbox.
fn phone(dir: &tempfile::TempDir) -> Session<Tern> {
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width: 320.0, height: 568.0, scale: 3.0 };
	session
		.open("host-link", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	for line in ["phone", "ready", "remote loopback can@devbox", "ready"] {
		run(&mut session, line);
	}
	session
}

/// The elements matching `selector` a user sees.
fn seen(session: &mut Session<Tern>, selector: &str) -> Vec<NodeId> {
	let ui = &session.app().ui;
	let mut nodes = ui.query_all(selector).expect("selector");
	nodes.retain(|&n| {
		let r = ui.rect_now(n).raw();
		r.w > 0.0 && r.h > 0.0
	});
	nodes
}

fn says(session: &mut Session<Tern>, selector: &str) -> String {
	let nodes = seen(session, selector);
	let ui = &session.app().ui;
	nodes.iter().map(|&n| ui.text_content(n)).collect()
}

/// Pastes into the focused pane, as the window does.
fn paste(session: &mut Session<Tern>, text: &str) {
	let app = session.app();
	let pane = app.session.focus_id().expect("a pane");
	app.paste_into(pane, text, Vec::new());
}

/// How many keys and pastes wait for the focused pane's host.
fn waiting(session: &mut Session<Tern>) -> u32 {
	let s = &session.app().session;
	s.held_keys(s.focus_id().expect("a pane"))
}

/// The notice over the pane that says `words`, wherever its layout puts it.
fn notice(session: &mut Session<Tern>, words: &str) -> Option<NodeId> {
	let nodes = seen(session, "#tn-ph-win > *");
	let ui = &session.app().ui;
	nodes
		.into_iter()
		.find(|&n| ui.text_content(n).contains(words))
}

fn center(session: &mut Session<Tern>, node: NodeId) -> Vec2 {
	session.app().ui.rect_now(node).raw().center()
}

/// A finger from `at` down (or up, `by` negative) the screen.
fn swipe(session: &mut Session<Tern>, at: Vec2, by: f32) {
	run(session, &format!("touch down 1 {} {}", at.x, at.y));
	run(session, &format!("touch move 1 {} {} steps 8", at.x, at.y + by));
	run(session, &format!("touch up 1 {} {}", at.x, at.y + by));
	run(session, "wait 900");
}

/// Swipes the notice that says `words` up and away.
fn dismiss(session: &mut Session<Tern>, words: &str) {
	let node = notice(session, words).expect("a notice to swipe away");
	let at = center(session, node);
	swipe(session, at, -50.0);
	assert!(notice(session, words).is_none(), "swiped away");
}

/// Types into the focused pane with the keyboard up, until the bar's next
/// tick counted it.
fn type_text(session: &mut Session<Tern>, text: &str) {
	run(session, "click 160 300");
	run(session, &format!("type \"{text}\""));
	run(session, "wait 1100");
}

/// Opens the bar's menu and picks Drop.
fn drop_waiting(session: &mut Session<Tern>) {
	run(session, "click \".lk-tx\"");
	run(session, "wait 400");
	let mut items = seen(session, ".mi[role='menuitem']");
	let ui = &session.app().ui;
	items.retain(|&n| ui.text_content(n).contains("Drop"));
	assert_eq!(items.len(), 1, "one way to drop them");
	let at = center(session, items[0]);
	run(session, &format!("click {} {}", at.x, at.y));
	run(session, "wait 400");
}

#[test]
fn retry_tries_now_and_no_bar_outlives_its_loss() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, LOST);
	run(&mut session, "wait 400");
	assert_eq!(seen(&mut session, ".lk-pill").len(), 1);
	for control in [".lk-retry", ".ph-add"] {
		let node = seen(&mut session, control)[0];
		let r = session.app().ui.rect_now(node).raw();
		assert!(r.w >= 44.0 && r.h >= 44.0 && r.x >= 0.0 && r.x + r.w <= 320.0, "{control}: {r:?}");
	}
	let due = |session: &mut Session<Tern>| {
		let hosts = session.app().session.hosts();
		let host = hosts.iter().find(|h| h.name == "devbox").expect("devbox");
		host.link.retry_at.expect("a next try")
	};
	assert!(due(&mut session) > Instant::now() + Duration::from_secs(30));
	run(&mut session, "click \".lk-retry\"");
	run(&mut session, "wait 100");
	assert!(due(&mut session) <= Instant::now(), "Retry ends the wait");
	assert_eq!(says(&mut session, ".lk-retry"), "Retrying…");

	run(&mut session, "remote state devbox failed the host refused");
	run(&mut session, "wait 400");
	assert_eq!(seen(&mut session, ".lk-pill").len(), 1, "the same bar, not a second notice");
	assert!(says(&mut session, ".lk-pill").contains("the host refused"));
	run(&mut session, "remote state devbox connected");
	run(&mut session, "wait 400");
	assert!(seen(&mut session, ".lk-pill, .ph-link").is_empty());

	run(&mut session, LOST);
	run(&mut session, "wait 400");
	assert_eq!(seen(&mut session, ".lk-pill").len(), 1);
	assert!(!says(&mut session, ".lk-pill").contains("refused"));
	assert_eq!(says(&mut session, ".lk-retry"), "Retry");
	run(&mut session, "remote state devbox connected");
	run(&mut session, "wait 400");
	assert!(seen(&mut session, ".lk-pill, .ph-link").is_empty());
}

#[test]
fn the_host_key_check_has_a_colored_icon() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	for line in [
		"prefs hosts",
		"wait 500",
		"click \".tn-hl-bar .ps-primary\"",
		"wait 600",
		"remote stage can@forge SHA256:q1mKcN0iVx5sYbD0b1uR8w",
		"wait 400",
	] {
		run(&mut session, line);
	}
	let icons = seen(&mut session, ".tn-hd-ic");
	assert_eq!(icons.len(), 1, "one step shows");
	let style = &session.app().ui.node(icons[0]).style().computed;
	let accent = style.var_color("--accent-ink").expect("--accent-ink");
	assert_eq!(style.color(Property::Color), accent, "the key check stands out");
}

#[test]
fn a_lost_pane_stays_readable_and_typing_reaches_the_shell_once_the_host_is_back() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	for line in ["run \"seq 1 300\"", "expect \"300\"", "wait 300", LOST, "wait 900"] {
		run(&mut session, line);
	}
	let pane = seen(&mut session, "#panel .tn-pane")[0];
	let opacity = session
		.app()
		.ui
		.node(pane)
		.style()
		.computed
		.number(Property::Opacity);
	assert_eq!(opacity, Some(1.0), "a lost pane is not dimmed");
	// A finger scrolls it: its last line leaves the screen.
	swipe(&mut session, Vec2::new(160.0, 200.0), 220.0);
	run(&mut session, "expect-gone \"300\"");
	assert_eq!(waiting(&mut session), 0, "a swipe is not typing");

	type_text(&mut session, "echo held-$((40+2))");
	assert!(says(&mut session, ".lk-held").contains("Typing waits"));
	run(&mut session, "remote state devbox connected");
	run(&mut session, "key Enter");
	run(&mut session, "expect \"held-42\"");
	run(&mut session, "wait 300");
	assert!(seen(&mut session, ".lk-pill").is_empty());
}

#[test]
fn a_swipe_over_a_full_screen_program_never_reaches_it_as_keys() {
	// The alternate screen (a swipe is arrow keys there), then one whose
	// program also tracks the mouse (a swipe is wheel reports).
	for modes in ["?1049h", "?1049h\\\\033[?1000h\\\\033[?1006h"] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		run(&mut session, &format!("run \"printf '\\\\033[{modes}'; echo up; cat\""));
		run(&mut session, "expect \"up\"");
		run(&mut session, "expect-gone \"printf\"");
		run(&mut session, LOST);
		run(&mut session, "wait 400");
		swipe(&mut session, Vec2::new(160.0, 200.0), 220.0);
		swipe(&mut session, Vec2::new(160.0, 420.0), -220.0);
		assert_eq!(waiting(&mut session), 0, "{modes}: a swipe is not typing");

		run(&mut session, "remote state devbox connected");
		run(&mut session, "wait 300");
		paste(&mut session, "after");
		run(&mut session, "expect \"after\"");
		// The terminal echoes an escape its program is sent as `^[`.
		run(&mut session, "expect-gone \"^[\"");
		// With the link up the same swipe does reach it.
		swipe(&mut session, Vec2::new(160.0, 200.0), 220.0);
		run(&mut session, "expect \"^[\"");
	}
}

#[test]
fn a_tap_on_a_program_that_tracks_the_mouse_never_reaches_it_late() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let modes = "?1049h\\\\033[?1000h\\\\033[?1006h";
	run(&mut session, &format!("run \"printf '\\\\033[{modes}'; echo up; cat\""));
	run(&mut session, "expect \"up\"");
	run(&mut session, "expect-gone \"printf\"");
	run(&mut session, LOST);
	run(&mut session, "wait 400");
	swipe(&mut session, Vec2::new(160.0, 300.0), 0.0);

	run(&mut session, "remote state devbox connected");
	run(&mut session, "wait 300");
	paste(&mut session, "after");
	run(&mut session, "expect \"after\"");
	run(&mut session, "expect-gone \"^[\"");
	// With the link up the same tap does reach it.
	swipe(&mut session, Vec2::new(160.0, 300.0), 0.0);
	run(&mut session, "expect \"^[[<0;\"");
}

#[test]
fn a_paste_made_while_the_link_is_lost_keeps_its_place_among_the_keys() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, LOST);
	run(&mut session, "wait 400");
	type_text(&mut session, "echo a");
	paste(&mut session, "$((1+1))");
	run(&mut session, "type \"c\"");
	run(&mut session, "wait 300");
	run(&mut session, "remote state devbox connected");
	run(&mut session, "key Enter");
	run(&mut session, "expect \"a2c\"");
}

#[test]
fn drop_discards_what_waits_for_the_pane_in_sight_and_nothing_else() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	for line in ["tab new", "ready", LOST, "wait 400"] {
		run(&mut session, line);
	}
	let hold = |session: &mut Session<Tern>, typed: &str, pasted: &str| {
		type_text(session, typed);
		let keys = waiting(session);
		paste(session, pasted);
		run(session, "wait 300");
		assert_eq!(waiting(session), keys + 1, "a paste waits with the keys");
	};
	hold(&mut session, "echo gone-", "$((40+1))");
	run(&mut session, "tab prev");
	run(&mut session, "wait 400");
	hold(&mut session, "echo kept-", "$((40+2))");
	run(&mut session, "tab next");
	run(&mut session, "wait 400");

	drop_waiting(&mut session);
	assert_eq!(waiting(&mut session), 0, "nothing waits for this pane");
	assert!(seen(&mut session, ".lk-held").is_empty(), "and the bar says so");

	run(&mut session, "remote state devbox connected");
	run(&mut session, "wait 400");
	type_text(&mut session, "echo after-$((40+3))");
	run(&mut session, "key Enter");
	run(&mut session, "expect \"after-43\"");
	run(&mut session, "expect-gone \"gone-\"");
	run(&mut session, "tab prev");
	run(&mut session, "wait 400");
	run(&mut session, "key Enter");
	run(&mut session, "expect \"kept-42\"");
}

#[test]
fn a_failed_hosts_name_and_state_stay_clear_of_a_long_retry() {
	// Languages whose word for disconnected is wider than what Retry leaves.
	for locale in ["nl", "hu"] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		run(&mut session, &format!("locale {locale}"));
		run(&mut session, "remote state devbox failed the host refused");
		run(&mut session, "wait 700");
		let retry = seen(&mut session, ".lk-retry")[0];
		let words = seen(&mut session, ".lk-lines span");
		let ui = &session.app().ui;
		let edge = ui.rect_now(retry).raw().x;
		let mut name = 0.0;
		for node in words {
			let r = ui.rect_now(node).raw();
			let text = ui.text_content(node);
			assert!(r.x + r.w <= edge, "{locale}: {text:?} runs under Retry: {r:?}");
			if text == "devbox" {
				name = r.w;
			}
		}
		assert!(name >= 40.0, "{locale}: the name stays readable, {name} wide");
	}
}

#[test]
fn a_failure_swiped_away_returns_with_the_next_one_or_with_typing_and_then_stays() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, "remote state devbox failed the host refused");
	run(&mut session, "wait 700");
	let bar = notice(&mut session, "the host refused").expect("the reason");
	let at = center(&mut session, bar);
	swipe(&mut session, at, -14.0);
	assert!(notice(&mut session, "the host refused").is_some(), "a short pull springs back");
	dismiss(&mut session, "the host refused");
	assert!(seen(&mut session, ".mi").is_empty(), "no menu opened");
	assert!(says(&mut session, ".ph-link").contains("devbox"), "the title says it instead");

	// Tried again (from its page in Settings), it fails for another reason.
	run(&mut session, "remote state devbox connecting");
	run(&mut session, "wait 400");
	run(&mut session, "remote state devbox failed no route to it");
	run(&mut session, "wait 700");
	assert!(notice(&mut session, "no route to it").is_some(), "a new failure says why");

	dismiss(&mut session, "no route to it");
	type_text(&mut session, "x");
	assert!(notice(&mut session, "no route to it").is_some(), "typing brings it back");
	assert!(seen(&mut session, ".ph-link").is_empty());
	drop_waiting(&mut session);
	assert_eq!(waiting(&mut session), 0);
	assert!(notice(&mut session, "no route to it").is_some(), "dropping the key keeps Retry");
}

#[test]
fn a_failure_swiped_away_stays_away_on_the_hosts_other_tabs_until_one_is_typed_into() {
	const WHY: &str = "the host refused";
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	let go = |session: &mut Session<Tern>, to: &str| {
		run(session, &format!("tab {to}"));
		run(session, "wait 400");
	};
	for line in ["tab new", "ready", "remote state devbox failed the host refused", "wait 700"] {
		run(&mut session, line);
	}
	type_text(&mut session, "ab");
	go(&mut session, "prev");
	dismiss(&mut session, WHY);
	go(&mut session, "next");
	assert_eq!(waiting(&mut session), 2);
	assert!(notice(&mut session, WHY).is_none(), "keys typed before the swipe do not undo it");
	go(&mut session, "prev");
	assert!(notice(&mut session, WHY).is_none(), "nor does the way back");
	go(&mut session, "next");
	run(&mut session, "click 160 300");
	run(&mut session, "type \"c\"");
	go(&mut session, "prev");
	assert!(notice(&mut session, WHY).is_some(), "typing brings it back, on every tab");
}

#[test]
fn a_failure_swiped_away_stays_away_after_a_look_at_another_host() {
	// A host that gave up, then one that still tries after half a minute.
	for (state, wait, why) in [
		("failed the host refused", 700, "the host refused"),
		("reconnecting in 600 the network went away", 31_000, "the network went away"),
	] {
		let dir = tempfile::tempdir().expect("shots");
		let mut session = phone(&dir);
		let go = |session: &mut Session<Tern>, to: &str| {
			run(session, &format!("remote switch {to}"));
			run(session, "wait 400");
		};
		run(&mut session, "remote loopback can@forge");
		run(&mut session, "ready");
		go(&mut session, "devbox");
		run(&mut session, &format!("remote state devbox {state}"));
		run(&mut session, &format!("wait {wait}"));
		dismiss(&mut session, why);

		go(&mut session, "forge");
		assert!(seen(&mut session, ".lk-pill, .ph-link").is_empty(), "{why}: forge is connected");
		go(&mut session, "devbox");
		assert!(notice(&mut session, why).is_none(), "{why}: back from a connected host");
		assert!(says(&mut session, ".ph-link").contains("devbox"));

		// The other host is lost too, and its bar swiped away as well.
		go(&mut session, "forge");
		run(&mut session, "remote state forge failed no route to it");
		run(&mut session, "wait 700");
		dismiss(&mut session, "no route to it");
		go(&mut session, "devbox");
		assert!(notice(&mut session, why).is_none(), "{why}: back from a lost host");
		go(&mut session, "forge");
		assert!(notice(&mut session, "no route to it").is_none(), "each host keeps its own");

		// The host comes back and is lost the same way while out of sight.
		run(&mut session, "remote state devbox connected");
		run(&mut session, "wait 400");
		run(&mut session, &format!("remote state devbox {state}"));
		run(&mut session, "wait 400");
		go(&mut session, "devbox");
		run(&mut session, &format!("wait {wait}"));
		assert!(notice(&mut session, why).is_some(), "{why}: a new loss says why");
	}
}

#[test]
fn a_tap_on_a_program_told_of_its_focus_is_not_typing() {
	const WHY: &str = "the host refused";
	let dir = tempfile::tempdir().expect("shots");
	let mut session = phone(&dir);
	run(&mut session, "run \"printf '\\\\033[?1004h'; echo up-$((1+1)); cat\"");
	run(&mut session, "expect \"up-2\"");
	run(&mut session, "remote state devbox failed the host refused");
	run(&mut session, "wait 700");
	dismiss(&mut session, WHY);
	run(&mut session, "click 160 300");
	run(&mut session, "wait 1100");
	assert_eq!(waiting(&mut session), 0, "a focus report is no key");
	assert!(notice(&mut session, WHY).is_none(), "nothing was typed");

	type_text(&mut session, "k");
	assert_eq!(waiting(&mut session), 1);
	assert!(notice(&mut session, WHY).is_some(), "typing brings it back");
	// The report was held all the same, ahead of the key.
	run(&mut session, "remote state devbox connected");
	run(&mut session, "expect \"^[[Ik\"");
}
