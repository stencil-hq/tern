//! Long replies scroll in the grid, not in the surface's composer or work rows.

use stencil_harness::{Session, Viewport};
use stencil_termview::ReplyScroll;
use stencil_ui::gfx::Rect;
use tern::view::Tern;

const PLAY: &str = "surface-play \"goldens/fixtures/chat-reply-navigation.jsonl\"";
const ANSWER: &str = "[data-id='answer']";
const JUMP: &str = ".tv-reply.shown";

struct Chat {
	session: Session<Tern>,
	_dir:    tempfile::TempDir,
}

impl Chat {
	fn new(mode: ReplyScroll) -> Self {
		let dir = tempfile::tempdir().unwrap();
		let mut session =
			Session::<Tern>::new(vec!["--dir".into(), dir.path().display().to_string()]).unwrap();
		session
			.open(
				"reply-scroll",
				dir.path().to_path_buf(),
				Viewport { width: 900.0, height: 550.0, scale: 1.0 },
				false,
				"",
			)
			.unwrap();
		session.app().session.settings.reply_scroll = mode;
		let mut chat = Self { session, _dir: dir };
		chat.run("ready");
		chat
	}

	fn run(&mut self, command: &str) {
		self
			.session
			.control(command)
			.0
			.unwrap_or_else(|e| panic!("{command}: {e}"));
	}

	fn play(&mut self, range: &str) {
		self.run(&format!("{PLAY} {range}"));
		self.run("wait 500");
	}

	fn rect(&mut self, selector: &str) -> Option<Rect> {
		let ui = &self.session.app().ui;
		let node = ui
			.query_all(selector)
			.unwrap()
			.into_iter()
			.find(|&n| ui.visible(n))?;
		Some(ui.rect_now(node).raw())
	}

	fn at_latest(&mut self) -> bool {
		self.rect(".tv.scrolled").is_none()
	}

	fn start_in_view(&mut self) {
		let top = self.rect(ANSWER).expect("assistant text is laid out").y;
		let grid = self.rect(".tv-grid").expect("transcript is laid out");
		assert!(
			(grid.y - 1.0..grid.y + 24.0).contains(&top),
			"assistant starts at {top}, grid starts at {}",
			grid.y
		);
		assert!(self.rect(JUMP).is_none(), "the jump leaves once the start shows");
	}
}

#[test]
fn default_follows_and_offers_the_same_reply_start_as_the_shortcut() {
	let mut chat = Chat::new(ReplyScroll::FollowLatest);
	chat.play("until 3");
	assert!(chat.at_latest());
	assert!(chat.rect(JUMP).is_none(), "no jump while output streams");
	chat.play("from 3 until 5");
	assert!(chat.at_latest());
	let button = chat.rect(JUMP).expect("the completed reply offers a jump");
	assert!(button.bottom() <= chat.rect(".tv-dock").unwrap().y);
	let ui = &chat.session.app().ui;
	let jump = ui.query_all(JUMP).unwrap()[0];
	let hint = ui
		.attr(jump, "title")
		.and_then(stencil_ui::AttrValue::text)
		.expect("hover hint");
	let (name, shortcut) = hint.split_once(" · ").expect("a shortcut is shown");
	assert_eq!(
		ui.attr(jump, "aria-label")
			.and_then(stencil_ui::AttrValue::text)
			.as_deref(),
		Some(name)
	);
	assert!(!shortcut.is_empty());
	chat.run(&format!("click {JUMP}"));
	chat.run("wait 500");
	chat.start_in_view();
	let click = chat.rect(ANSWER).unwrap().y;
	chat.run("click .tv-back.scrolled");
	// Headless key scripts spell the platform's primary modifier `Meta`.
	chat.run(if cfg!(target_os = "macos") {
		"key Meta+Up"
	} else {
		"key Meta+Shift+Z"
	});
	chat.run("wait 500");
	assert!((chat.rect(ANSWER).unwrap().y - click).abs() < 1.0);
}

#[test]
fn the_phone_jump_clears_the_composer_and_responds_to_a_tap() {
	let mut chat = Chat::new(ReplyScroll::FollowLatest);
	chat.run("size 390 844");
	chat.run("phone");
	chat.run("home-indicator 34");
	chat.play("until 5");
	let button = chat.rect(JUMP).expect("the phone offers the jump");
	let dock = chat.rect(".tv-dock").unwrap();
	assert!(button.bottom() <= dock.y, "{button:?} overlaps the composer at {dock:?}");
	let at = button.center();
	chat.run(&format!("touch tap 1 {} {}", at.x, at.y));
	chat.run("wait 500");
	chat.start_in_view();
}

#[test]
fn completion_follows_until_a_long_reply_finishes_in_another_tab() {
	let mut chat = Chat::new(ReplyScroll::FollowLatest);
	chat.run("prefs agents");
	chat.run(r#"prefs search "Reply scrolling""#);
	chat.run(r#"click "button.pf-pick[aria-label='Reply scrolling']""#);
	chat.run(r#"click ".pop button.mi:nth-of-type(2)""#);
	chat.run("prefs close");
	chat.play("until 3");
	assert!(chat.at_latest());
	chat.run(&format!("{PLAY} from 3 until 5 paced"));
	chat.run("tab new");
	chat.run("wait 1700");
	chat.run("tab prev");
	chat.run("wait 800");
	assert!(!chat.at_latest());
	chat.start_in_view();
}

#[test]
fn manual_scrolling_wins_over_the_completion_jump() {
	let mut chat = Chat::new(ReplyScroll::OnCompletion);
	chat.play("until 3");
	chat.run("scroll 8");
	chat.run("wait 500");
	assert!(!chat.at_latest());
	let reading = chat.rect(ANSWER).unwrap().y;
	chat.play("from 3 until 5");
	assert!((chat.rect(ANSWER).unwrap().y - reading).abs() < 1.0);
}

#[test]
fn smart_anchoring_holds_the_text_while_it_streams_until_latest_is_pressed() {
	let mut chat = Chat::new(ReplyScroll::SmartAnchor);
	chat.play("until 2");
	assert!(chat.at_latest(), "the short opening does not stop following");
	chat.play("from 2 until 3");
	chat.start_in_view();
	assert!(!chat.at_latest());
	let reading = chat.rect(ANSWER).unwrap().y;
	chat.play("from 3 until 4");
	assert!((chat.rect(ANSWER).unwrap().y - reading).abs() < 1.0);
	chat.run("click .tv-back.scrolled");
	chat.play("from 4 until 5");
	assert!(chat.at_latest(), "Latest overrides anchoring for the rest of the turn");
}

#[test]
fn opt_in_modes_leave_a_short_reply_at_the_end() {
	for mode in [ReplyScroll::OnCompletion, ReplyScroll::SmartAnchor] {
		let mut chat = Chat::new(mode);
		chat.play("until 5");
		assert!(chat.at_latest(), "opening finished history must not jump");
		chat.play("from 5 until 6");
		assert!(chat.at_latest());
		chat.play("from 6 until 7");
		assert!(chat.at_latest());
		assert!(chat.rect(JUMP).is_none());
	}
}
