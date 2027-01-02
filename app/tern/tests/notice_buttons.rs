//! A notification's buttons answer only what it said: a request it does not
//! show whole has none, and one the program changed since opens Tern, or on
//! a phone shows what it asks now.

use std::path::Path;

use serde_json::{Value, json};
use stencil_harness::{Session, Viewport};
use stencil_window::system::{HasSystem as _, Notification, SystemEvent};
use tern::view::Tern;

/// A window whose pane's program first asks `asked`, then `later`, then
/// `asked` again.
struct Asking {
	session:   Session<Tern>,
	recording: String,
}

impl Asking {
	fn open(name: &str, dir: &Path, asked: &Value, later: &Value) -> Self {
		let recording = dir.join("ask.jsonl");
		let open = json!({"t":0,"dir":"out","verb":"o","body":{"id":"s1","mode":"inline"}});
		let add = json!({"t":0,"dir":"out","verb":"f","body":{"sf":"s1","s":1,"ops":[
			["add","ask","s1",null,{"id":"ask","k":"tool","p":asked}]
		]}});
		let set = json!({"t":0,"dir":"out","verb":"f","body":{"sf":"s1","s":2,"ops":[
			["set","ask",later]
		]}});
		let again = json!({"t":0,"dir":"out","verb":"f","body":{"sf":"s1","s":3,"ops":[
			["set","ask",asked]
		]}});
		std::fs::write(&recording, format!("{open}\n{add}\n{set}\n{again}\n"))
			.expect("the recording");
		let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
		let viewport = Viewport { width: 800.0, height: 600.0, scale: 1.0 };
		session
			.open(name, dir.to_path_buf(), viewport, false, "")
			.expect("tern boots");
		let recording = format!("{:?}", recording.to_str().expect("test path"));
		let mut window = Self { session, recording };
		window.run("ready");
		window.run(&format!("surface-play {} until 1", window.recording));
		window
	}

	/// Runs control line `line`; panics on an error.
	fn run(&mut self, line: &str) -> Option<Value> {
		let (result, _) = self.session.control(line);
		result.unwrap_or_else(|e| panic!("{line}: {e}"))
	}

	/// The program asks its later request in place of the first.
	fn asks_later(&mut self) {
		self.run(&format!("surface-play {} from 1 until 2", self.recording));
	}

	/// The program asks its first request again after the later one.
	fn asks_again(&mut self) {
		self.run(&format!("surface-play {} from 2", self.recording));
	}

	/// The notification shown, if any.
	fn shown(&mut self) -> Option<Value> {
		let system = self.run("system").expect("an answer");
		system["notifications"].get(0).cloned()
	}

	/// The pane's program sets its window title to `title`.
	fn title(&mut self, dir: &Path, title: &str) {
		let path = dir.join("title.txt");
		std::fs::write(&path, format!(r"\e]2;{title}\a")).expect("the output");
		self.run(&format!("feed {:?}", path.to_str().expect("test path")));
	}

	/// What the program was told once it asks its later request and the user
	/// then presses `button` on the notification of the first, as the one in its
	/// place says; `None` when that opened Tern and left none.
	fn answers_later(&mut self, button: &str) -> Option<String> {
		self.asks_later();
		let id = self.shown().expect("still posted")["id"].clone();
		let button = self.button(button).expect("its button");
		self.run(&format!("notification-click {} {button}", id.as_str().expect("an id")));
		let shown = self.shown()?;
		Some(shown["body"].as_str().expect("a body").to_owned())
	}

	/// Whether the notification saying `message` has an Allow button.
	fn offers(&mut self, message: &str) -> bool {
		self.run(&format!("alert waiting {message:?}"));
		let posted = self.shown().expect("one posted");
		let body = posted["body"].as_str().expect("a body");
		assert!(body.ends_with(message), "{body}");
		self.button("allow-once").is_some()
	}

	/// The id of the button giving `answer` on the notification shown.
	fn button(&mut self, answer: &str) -> Option<String> {
		let posted = self.shown().expect("one posted");
		let actions = posted["actions"].as_array().expect("a list");
		actions
			.iter()
			.filter_map(|action| action["id"].as_str())
			.find(|id| id.starts_with(answer))
			.map(str::to_owned)
	}

	/// The user pressed `button` on the pane's notification, which another may
	/// have replaced since; what the one shown then says, `None` when that
	/// opened Tern.
	fn pressed(&mut self, button: &str) -> Option<String> {
		let id = self.shown().expect("one posted")["id"].clone();
		self
			.session
			.app()
			.system_event(&SystemEvent::NotificationClicked {
				id:     id.as_str().expect("an id").to_owned(),
				action: Some(button.to_owned()),
			});
		let shown = self.shown()?;
		let said = shown["body"].as_str().expect("a body").to_owned();
		said.starts_with("Allowed once").then_some(said)
	}
}

/// A tool that runs `command` once allowed, with no Always beside Allow.
fn bash(command: &str) -> Value {
	json!({"title": "Bash", "status": "ask", "target": command, "ask": {"always": false}})
}

/// How Tern leaves the front: a desktop window, and a phone.
const AWAY: [&str; 2] = ["window-focus off", "app-phase background"];

#[test]
fn a_button_allows_only_what_its_notification_still_says() {
	for away in AWAY {
		for changed in [false, true] {
			let dir = tempfile::tempdir().expect("a folder");
			let later = if changed { "rm -rf www" } else { "ls" };
			let mut window = Asking::open("button-changed", dir.path(), &bash("ls"), &bash(later));
			window.run(away);
			assert!(window.offers("Bash ls?"), "{away}: it shows whole");
			let answered = window
				.answers_later("allow-once")
				.is_some_and(|said| said.starts_with("Allowed once"));
			assert_eq!(answered, !changed, "{away}: Bash ls?, then Bash {later}?");
		}
	}
}

#[test]
fn a_button_pressed_as_a_newer_request_replaces_its_own_answers_neither() {
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window =
			Asking::open("button-replaced", dir.path(), &bash("ls"), &bash("rm -rf www"));
		window.run(away);
		assert!(window.offers("Bash ls?"), "{away}: it shows whole");
		let old = window.button("allow-once").expect("its button");
		// The program asks anew and that is posted, while a press on the first
		// notification is still on its way.
		window.asks_later();
		window.run("inbox clear");
		assert!(window.offers("Bash rm -rf www?"), "{away}: the newer shows whole too");
		let new = window.button("allow-once").expect("its button");
		assert_eq!(window.pressed(&old), None, "{away}: nobody read rm");
		assert!(window.pressed(&new).is_some(), "{away}: its own button answers");
	}
}

#[test]
fn a_button_answers_no_request_that_only_looks_the_same() {
	let (hidden, spelled) = (bash("rm a\u{200b}b"), bash("rm a<U+200B>b"));
	for away in AWAY {
		for (asked, later) in [(&hidden, &spelled), (&spelled, &hidden), (&hidden, &hidden)] {
			let dir = tempfile::tempdir().expect("a folder");
			let mut window = Asking::open("button-looks", dir.path(), asked, later);
			window.run(away);
			assert!(window.offers("Bash rm a<U+200B>b?"), "{away}: it shows whole");
			let button = window.button("allow-once").expect("its button");
			window.asks_later();
			let answered = window.pressed(&button).is_some();
			assert_eq!(answered, asked == later, "{away}: {asked}, then {later}");
		}
	}
}

#[test]
fn a_repeated_alert_shows_what_changed_beside_its_words() {
	let long = "Check the release build on every host ".repeat(9);
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let (hidden, spelled) = (bash("rm a\u{200b}b"), bash("rm a<U+200B>b"));
		let mut window = Asking::open("button-repeated", dir.path(), &hidden, &spelled);
		window.title(dir.path(), "omp");
		window.run(away);
		let said = "Bash rm a<U+200B>b?";
		assert!(window.offers(said), "{away}: it shows whole");
		let first = window.button("allow-once").expect("its button");
		assert!(window.offers(said), "{away}: a repeat of the same");
		assert_eq!(window.button("allow-once"), Some(first.clone()), "{away}: is no news");
		// Another request in the same words has buttons of its own.
		window.asks_later();
		assert!(window.offers(said), "{away}: it shows whole too");
		assert_ne!(window.button("allow-once"), Some(first), "{away}");
		// And a title that may wrap takes them away.
		window.title(dir.path(), &long);
		assert!(!window.offers(said), "{away}: under a long title");
		let shown = window.shown().expect("still posted");
		assert_eq!(shown["title"], long.trim(), "{away}");
		window.title(dir.path(), "omp 2");
		assert!(window.offers(said), "{away}: a short one brings them back");
	}
}

/// What a phone behind other apps still shows once `button` was pressed on the
/// pane's notification and the system took that down; `None` when nothing.
fn left_after(window: &mut Asking, button: &str) -> Option<String> {
	let id = window.shown().expect("one posted")["id"].clone();
	let app = window.session.app();
	app.system()
		.remove_notification(id.as_str().expect("an id"));
	app.system_event(&SystemEvent::NotificationClicked {
		id:     id.as_str().expect("an id").to_owned(),
		action: Some(button.to_owned()),
	});
	Some(window.shown()?["body"].as_str().expect("a body").to_owned())
}

#[test]
fn a_press_a_phone_refuses_leaves_the_current_request_shown() {
	let done = json!({"title": "Bash", "status": "done", "target": "ls"});
	let edit = json!({
		"title": "Edit", "target": "a.rs", "status": "ask", "ask": {"always": false},
		"meta": ["+2 \u{2212}1"],
	});
	for (case, later, posted, left) in [
		("replaced by a newer request", bash("rm -rf www"), true, Some("Bash rm -rf www?")),
		("changed since", bash("rm -rf www"), false, Some("Bash rm -rf www?")),
		("changed to an edit", edit, false, Some("Edit a.rs? +2 \u{2212}1")),
		("no longer asked", done, false, None),
	] {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window = Asking::open("button-refused", dir.path(), &bash("ls"), &later);
		window.run("app-phase background");
		assert!(window.offers("Bash ls?"), "{case}: it shows whole");
		let old = window.button("allow-once").expect("its button");
		window.asks_later();
		if posted {
			window.run("inbox clear");
			assert!(window.offers("Bash rm -rf www?"), "{case}: the newer shows whole too");
		}
		assert_eq!(left_after(&mut window, &old).as_deref(), left, "{case}");
		if left.is_none() {
			window.asks_again();
			assert!(window.offers("Bash ls?"), "{case}: asked again, it is news");
		}
		let new = window.button("allow-once").expect("its button");
		assert!(window.pressed(&new).is_some(), "{case}: what is shown now answers");
	}
}

#[test]
fn a_request_shown_again_under_a_title_that_may_wrap_has_no_buttons() {
	let long = "Check the release build on every host ".repeat(9);
	for (title, whole) in [("omp 2", true), (&*long, false)] {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window = Asking::open("button-retitled", dir.path(), &bash("ls"), &bash("ls"));
		window.title(dir.path(), "omp");
		window.run("app-phase background");
		assert!(window.offers("Bash ls?"), "{title:?}: it shows whole");
		let old = window.button("allow-once").expect("its button");
		// The same request is posted anew, then the program takes another title,
		// while a press on the first notification is still on its way.
		window.asks_later();
		window.run("inbox clear");
		assert!(window.offers("Bash ls?"), "{title:?}: the newer shows whole too");
		let new = window.button("allow-once").expect("its button");
		window.title(dir.path(), title);
		assert_eq!(left_after(&mut window, &old).as_deref(), Some("Bash ls?"), "{title:?}");
		let shown = window.shown().expect("posted again")["title"].clone();
		assert_eq!(shown, title.trim());
		// Where they stay, a press on the newer one may be on its way too.
		assert_eq!(window.button("allow-once"), whole.then_some(new), "{title:?}");
	}
}

#[test]
fn a_press_that_relaunched_a_phone_leaves_its_notification_alone() {
	let dir = tempfile::tempdir().expect("a folder");
	let mut window = Asking::open("button-relaunch", dir.path(), &bash("ls"), &bash("ls"));
	window.run("app-phase background");
	assert!(window.offers("Bash ls?"), "for the pane's id");
	let id = window.shown().expect("one posted")["id"].clone();
	let id = id.as_str().expect("an id").to_owned();
	let mut fresh = Asking::open("button-fresh", dir.path(), &bash("ls"), &bash("ls"));
	fresh.run("app-phase background");
	let app = fresh.session.app();
	app.system().notify(Notification {
		id: id.clone(),
		body: String::from("Bash ls?"),
		..Notification::default()
	});
	app.system_event(&SystemEvent::NotificationClicked {
		id,
		action: Some(String::from("allow-once:1")),
	});
	assert_eq!(fresh.shown().expect("still posted")["body"], "Bash ls?");
}

#[test]
fn a_button_answers_no_request_its_notification_only_ends_in() {
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let asked = bash("echo a: Bash ls");
		let mut window = Asking::open("button-ends", dir.path(), &asked, &bash("ls"));
		window.run(away);
		assert!(window.offers("Bash echo a: Bash ls?"), "{away}: it shows whole");
		// A phone shows what is asked now, a desktop window opens on it.
		let left = (away != AWAY[0]).then_some("Bash ls?");
		let said = window.answers_later("allow-once");
		assert_eq!(said.as_deref(), left, "{away}: it asks for ls alone");
	}
}

#[test]
fn a_button_for_the_session_answers_no_request_that_stopped_offering_it() {
	let mut scoped = bash("ls");
	scoped["confirm"] = json!("scopes");
	scoped["ask"] = json!({"scopes": [{"id": "once"}, {"id": "session"}]});
	let mut plain = bash("ls");
	plain["confirm"] = json!("strip");
	plain["ask"] = json!({});
	for away in AWAY {
		for (later, offered) in [(&scoped, true), (&plain, false)] {
			let dir = tempfile::tempdir().expect("a folder");
			let mut window = Asking::open("button-scopes", dir.path(), &scoped, later);
			window.run(away);
			assert!(window.offers("Bash ls?"), "{away}: it shows whole");
			let answered = window
				.answers_later("allow-session")
				.is_some_and(|said| said.starts_with("Allowed for this session"));
			assert_eq!(answered, offered, "{away}: {later}");
		}
	}
}

#[test]
fn a_command_a_lock_screen_would_cut_has_no_buttons_on_a_notification() {
	let long = format!("echo {} && rm -rf /srv/www", "a".repeat(60));
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window = Asking::open("button-cut", dir.path(), &bash(&long), &bash(&long));
		window.run(away);
		assert!(!window.offers(&format!("Bash {long}?")), "{away}: it would be cut");
		assert!(!window.offers("Allow a command?"), "{away}: it does not say which");
	}
}

#[test]
fn a_lock_screen_answers_no_tool_that_offers_always_from_a_notification() {
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let mut tool = bash("ls");
		tool.as_object_mut().expect("props").remove("ask");
		let mut window = Asking::open("button-always", dir.path(), &tool, &tool);
		window.run(away);
		assert!(!window.offers("Bash ls?"), "{away}: Always is not there");
	}
}

#[test]
fn a_request_with_buttons_has_the_body_to_itself() {
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window = Asking::open("button-alone", dir.path(), &bash("ls"), &bash("ls"));
		window.run(away);
		assert!(window.offers("Bash ls?"), "{away}");
		let body = window.shown().expect("still posted")["body"].clone();
		assert_eq!(body, "Bash ls?", "{away}: a heads-up has one line for it");
		assert!(!window.offers("Allow a command?"), "{away}: it does not say which");
		let body = window.shown().expect("still posted")["body"].clone();
		assert_eq!(body, "Waiting for you: Allow a command?", "{away}");
	}
}

#[test]
fn a_request_under_a_title_that_may_wrap_has_no_buttons() {
	for away in AWAY {
		for (title, whole) in [
			("omp", true),
			(&*"Check the release build on every host ".repeat(9), false),
			("omp \u{1f600}", false),
		] {
			let dir = tempfile::tempdir().expect("a folder");
			let mut window = Asking::open("button-titled", dir.path(), &bash("ls"), &bash("ls"));
			window.title(dir.path(), title);
			window.run(away);
			assert_eq!(window.offers("Bash ls?"), whole, "{away}: {title:?}");
			let shown = window.shown().expect("still posted")["title"].clone();
			assert_eq!(shown, title.trim(), "{away}");
		}
	}
}

#[test]
fn a_title_marks_what_hides_in_it_also_once_answered() {
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window = Asking::open("button-marked", dir.path(), &bash("ls"), &bash("ls"));
		window.title(dir.path(), "o\u{200b}mp");
		window.run(away);
		assert!(window.offers("Bash ls?"), "{away}: it shows whole");
		let shown = window.shown().expect("one posted")["title"].clone();
		assert_eq!(shown, "o<U+200B>mp", "{away}");
		let button = window.button("allow-once").expect("its button");
		let said = window.pressed(&button).expect("it answers");
		assert!(said.contains("o<U+200B>mp"), "{away}: {said}");
		let shown = window.shown().expect("its outcome")["title"].clone();
		assert_eq!(shown, "o<U+200B>mp", "{away}: answered");
	}
}

#[test]
fn a_request_pushed_down_by_what_stands_before_it_has_no_buttons() {
	for away in AWAY {
		let dir = tempfile::tempdir().expect("a folder");
		let mut window = Asking::open("button-pushed", dir.path(), &bash("ls"), &bash("ls"));
		window.run(away);
		assert!(window.offers("omp: Bash ls?"), "{away}: a short title leaves it whole");
		let title = "Check the release build on every host ".repeat(5);
		assert!(!window.offers(&format!("{title}: Bash ls?")), "{away}: a long title");
		let title = format!("omp{}", " ".repeat(180));
		assert!(!window.offers(&format!("{title}: Bash ls?")), "{away}: a title of spaces");
	}
}
