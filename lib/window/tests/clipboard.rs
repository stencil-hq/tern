//! The order pastes read off the UI thread land in
//! ([`stencil_window::read_clipboard`]).

use std::{
	cell::RefCell,
	rc::Rc,
	thread,
	time::{Duration, Instant},
};

use stencil_ui::{Document, Tag};
use stencil_window::{ClipboardData, read_clipboard};

const PATIENCE: Duration = Duration::from_secs(10);

/// Drains `ui` until `count` pastes landed.
fn drain_until(ui: &mut Document, landed: &RefCell<Vec<&str>>, count: usize) {
	let deadline = Instant::now() + PATIENCE;
	while landed.borrow().len() < count {
		assert!(Instant::now() < deadline, "never landed: {:?}", landed.borrow());
		ui.drain_work();
		thread::sleep(Duration::from_millis(1));
	}
}

/// The clipboard answers in the middle of a drain, after the first paste was
/// looked at and before the later ones are: they still land in the order
/// asked, also past one whose target closed meanwhile.
#[test]
fn pastes_answered_in_the_middle_of_a_drain_land_in_the_order_asked() {
	let mut ui = Document::new();
	let root = ui.root();
	let closing = ui.create(Tag::Div);
	ui.append(root, closing);
	let landed = Rc::new(RefCell::new(Vec::new()));
	let (answer, gate) = flume::bounded::<()>(0);
	let (read, all_read) = flume::bounded::<()>(1);
	let ask = |ui: &mut Document, owner, text: &'static str, read: Option<flume::Sender<()>>| {
		let (landed, gate) = (Rc::clone(&landed), gate.clone());
		read_clipboard(
			ui,
			owner,
			Box::new(ClipboardData::default()),
			move |_| {
				// Stalled until `answer` drops. The reads before this one were
				// handed over by the time it runs.
				let _ = gate.recv_timeout(PATIENCE);
				if let Some(read) = read {
					read.send(()).expect("the drain waits for it");
				}
				text
			},
			move |_, text| landed.borrow_mut().push(text),
		);
	};
	ask(&mut ui, root, "one", None);
	let mut answer = Some(answer);
	ui.after_work_for(root, move |_| {
		drop(answer.take());
		all_read.recv_timeout(PATIENCE).expect("every read ran");
		true
	});
	ask(&mut ui, closing, "closed", None);
	ask(&mut ui, root, "two", None);
	ask(&mut ui, root, "three", Some(read));
	ui.remove(closing);
	drain_until(&mut ui, &landed, 3);
	assert_eq!(*landed.borrow(), ["one", "two", "three"]);
}

/// A read that panics loses its own paste, not the ones asked after it, which
/// are still read off the UI thread.
#[test]
fn a_failed_read_keeps_the_pastes_after_it() {
	let mut ui = Document::new();
	let root = ui.root();
	let landed = Rc::new(RefCell::new(Vec::new()));
	let ui_thread = thread::current().id();
	for text in ["fails", "one", "two"] {
		let landed = Rc::clone(&landed);
		read_clipboard(
			&mut ui,
			root,
			Box::new(ClipboardData::default()),
			move |_| {
				assert_ne!(text, "fails", "the clipboard's owner sent nonsense");
				assert_ne!(thread::current().id(), ui_thread);
				text
			},
			move |_, text| landed.borrow_mut().push(text),
		);
	}
	drain_until(&mut ui, &landed, 2);
	assert_eq!(*landed.borrow(), ["one", "two"]);
}
