//! The navigator against a backend whose answers arrive when a test says so.

use std::collections::HashSet;

use stencil_disasm::{DisasmOp, supervisor::DisasmPeer};
use stencil_ui::{InputEvent, Key, Modifiers, NodeId, ScrollBehavior};

use super::{
	DisasmView, StageSurface, pages, sidebar,
	world::{self, Database, FIRST_EA, FUNCTIONS, STRIDE},
};
use crate::{session::Session, settings::Settings, view::Tern};

struct Bench {
	app:      Tern,
	id:       u64,
	peer:     DisasmPeer,
	database: Database,
	now:      f64,
}

impl Bench {
	fn new(folders: bool) -> Self {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		let (id, peer) = world::open(&mut app);
		let database = Database::new(folders);
		peer.send(database.opened());
		let mut bench = Self { app, id, peer, database, now: 0.0 };
		bench.settle();
		bench
	}

	/// Takes in what the backend sent, and draws.
	fn draw(&mut self) {
		super::poll(&mut self.app);
		self.now += 100.0;
		stencil_window::update(&mut self.app, self.now);
		self.app.drain_deferred();
		self.app.render();
	}

	/// What the block asked for and has no answer to yet.
	fn asked(&mut self) -> Vec<(u64, DisasmOp)> {
		self.draw();
		std::iter::from_fn(|| self.peer.try_recv()).collect()
	}

	/// Answers one operation and draws; the rows never hold a function twice.
	fn answer(&mut self, (ticket, op): &(u64, DisasmOp)) {
		self.peer.send(self.database.reply(*ticket, op));
		self.draw();
		let labels = self.labels();
		let distinct: HashSet<&String> = labels.iter().collect();
		assert_eq!(distinct.len(), labels.len(), "a row shows twice after {op:?}");
	}

	/// Answers everything asked for, in order, until nothing is.
	fn settle(&mut self) {
		loop {
			let asked = self.asked();
			if asked.is_empty() {
				return;
			}
			for op in &asked {
				self.answer(op);
			}
		}
	}

	fn view(&self) -> &DisasmView {
		self.app.stage.registered::<DisasmView>(self.id).unwrap()
	}

	/// The loaded rows' labels.
	fn labels(&self) -> Vec<String> {
		let root = self.view().sidebar.root.unwrap();
		sidebar::rows(&self.app.ui, root)
			.into_iter()
			.flatten()
			.map(|(_, label)| label)
			.collect()
	}

	/// Names of the database's functions that `keep` keeps.
	fn names(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
		self
			.database
			.functions
			.iter()
			.map(|f| f.name.clone())
			.filter(|name| keep(name))
			.collect()
	}

	fn node(&self, selector: &str) -> NodeId {
		self.app.ui.query_all(selector).unwrap()[0]
	}

	/// Scrolls the list to the end of what is loaded.
	fn scroll_to_end(&mut self) {
		let list = self.node(".da-side-list");
		self
			.app
			.ui
			.scroll_to(list, 0.0, 1e9, ScrollBehavior::Instant);
	}

	fn filter(&mut self, text: &str) {
		sidebar::on_filter_changed(&mut self.app, self.id, text.to_owned());
	}

	fn press(&mut self, key: Key) {
		self.app.ui.handle_input(InputEvent::KeyDown {
			key,
			mods: Modifiers::default(),
			repeat: false,
			physical: Default::default(),
		});
		self.app.drain_deferred();
		self.settle();
	}

	/// The label of the row the arrow keys are on.
	fn cursor(&self) -> Option<String> {
		let input = self.node(".da-side-filter");
		let id = self
			.app
			.ui
			.attr(input, "aria-activedescendant")?
			.text()?
			.into_owned();
		let row = self.app.ui.get_element_by_id(&id)?;
		assert!(self.app.ui.matches(row, "[aria-selected=true]"));
		let label = self.app.ui.query_all_in(row, ".da-srow-lbl").unwrap()[0];
		Some(self.app.ui.text_content(label))
	}
}

#[test]
fn scrolling_loads_every_function_once() {
	let mut bench = Bench::new(false);
	assert_eq!(bench.labels().len(), pages::PAGE);
	for _ in 0..=FUNCTIONS as usize / pages::PAGE {
		bench.scroll_to_end();
		bench.settle();
	}
	assert_eq!(bench.labels(), bench.names(|_| true));
}

#[test]
fn a_page_still_coming_never_joins_another_filters_rows() {
	let mut bench = Bench::new(false);
	bench.scroll_to_end();
	let second_page = bench.asked();
	assert_eq!(second_page.len(), 1, "{second_page:?}");

	bench.filter("socket");
	bench.answer(&second_page[0]);
	let search = bench.asked();
	assert_eq!(bench.labels().len(), pages::PAGE, "the late page is dropped");
	for op in &search {
		bench.answer(op);
	}
	let sockets = bench.names(|name| name.contains("socket"));
	assert_eq!(bench.labels(), sockets[..pages::PAGE]);

	// Cleared with the search's second page on its way, then scrolled before
	// the first page of everything is here.
	bench.scroll_to_end();
	let more_sockets = bench.asked();
	assert_eq!(more_sockets.len(), 1, "{more_sockets:?}");
	bench.filter("");
	bench.scroll_to_end();
	bench.answer(&more_sockets[0]);
	assert_eq!(bench.labels(), sockets[..pages::PAGE]);
	bench.scroll_to_end();
	bench.settle();
	let all = bench.names(|_| true);
	let shown = bench.labels();
	assert_eq!(shown, all[..shown.len()]);
}

#[test]
fn clearing_a_search_keeps_its_results_apart_from_the_folders() {
	let mut bench = Bench::new(true);
	pages::toggle_folder(&mut bench.app, bench.id, "/ui");
	bench.settle();
	let tree = bench.labels();
	assert_eq!(tree[..2], ["net", "ui"]);

	// One of the open folder's own functions.
	let held = bench.database.functions[741].name.clone();
	bench.filter(&held);
	bench.settle();
	assert_eq!(bench.labels(), std::slice::from_ref(&held));

	bench.filter("");
	bench.draw();
	assert_eq!(bench.labels(), [held], "the results stay until the tree is here");
	// `answer` checks the rows after every single reply.
	bench.settle();
	assert_eq!(bench.labels(), tree);
}

#[test]
fn a_moved_function_shows_only_where_it_went() {
	let mut bench = Bench::new(true);
	pages::toggle_folder(&mut bench.app, bench.id, "/ui");
	bench.settle();
	let (ea, name) = {
		let f = &bench.database.functions[741];
		(f.ea, f.name.clone())
	};
	for folder in ["/", "/ui"] {
		let op = DisasmOp::MoveFunctions { functions: vec![ea], folder: folder.into() };
		super::send_op(&mut bench.app, bench.id, op);
		bench.settle();
		let held = bench.view().sidebar.open_folders["/ui"]
			.items
			.iter()
			.any(|f| f.ea == ea);
		assert_eq!(held, folder == "/ui");
		assert_eq!(
			bench
				.labels()
				.iter()
				.filter(|label| **label == name)
				.count(),
			1
		);
	}
}

#[test]
fn jumping_into_a_closed_folder_loads_that_function() {
	for surface in [StageSurface::Graph, StageSurface::Pseudo] {
		let mut bench = Bench::new(true);
		super::set_primary_surface(&mut bench.app, bench.id, surface);
		bench.settle();
		let target = FIRST_EA + 10 * STRIDE;
		assert!(bench.view().sidebar.function(target).is_none(), "its folder is closed");
		super::jump_to(&mut bench.app, bench.id, target + 4);
		let mut loaded = Vec::new();
		loop {
			let asked = bench.asked();
			if asked.is_empty() {
				break;
			}
			for op in &asked {
				match &op.1 {
					DisasmOp::Cfg { func_ea } | DisasmOp::DecompileEx { func_ea, .. } => {
						loaded.push(*func_ea);
					},
					_ => {},
				}
				bench.answer(op);
			}
		}
		assert!(!loaded.is_empty() && loaded.iter().all(|ea| *ea == target), "{loaded:x?}");
		assert_eq!(bench.view().current_func_ea, Some(target));
	}
}

#[test]
fn a_late_answer_does_not_take_the_view_back() {
	let mut bench = Bench::new(true);
	super::set_primary_surface(&mut bench.app, bench.id, StageSurface::Graph);
	bench.settle();
	let (first, second) = (FIRST_EA + 10 * STRIDE, FIRST_EA + 20 * STRIDE);
	super::jump_to(&mut bench.app, bench.id, first);
	let asked = bench.asked();
	super::jump_to(&mut bench.app, bench.id, second);
	for op in &asked {
		bench.answer(op);
	}
	let graphs: Vec<_> = bench
		.asked()
		.into_iter()
		.inspect(|op| bench.answer(op))
		.collect();
	assert!(
		!graphs
			.iter()
			.any(|(_, op)| matches!(op, DisasmOp::Cfg { func_ea } if *func_ea == first))
	);
	bench.settle();
	assert_eq!(bench.view().current_func_ea, Some(second));
}

#[test]
fn the_keyboard_opens_closes_and_leaves_folders() {
	let mut bench = Bench::new(true);
	let input = bench.node(".da-side-filter");
	bench.app.ui.focus(input);
	bench.press(Key::Down);
	assert_eq!(bench.cursor().as_deref(), Some("net"));
	bench.press(Key::Right);
	assert_eq!(bench.labels()[..3], ["net", "dhcp", "parse_packet_0"]);
	assert_eq!(bench.cursor().as_deref(), Some("net"), "opening keeps the cursor");
	bench.press(Key::Right);
	assert_eq!(bench.cursor().as_deref(), Some("dhcp"));
	bench.press(Key::Down);
	assert_eq!(bench.cursor().as_deref(), Some("parse_packet_0"));
	bench.press(Key::Left);
	assert_eq!(bench.cursor().as_deref(), Some("net"), "left goes to the folder around");
	bench.press(Key::Left);
	assert_eq!(bench.labels()[..2], ["net", "ui"]);
	bench.press(Key::Enter);
	assert_eq!(bench.labels()[..2], ["net", "dhcp"]);
	bench.press(Key::Down);
	bench.press(Key::Down);
	bench.press(Key::Enter);
	assert_eq!(bench.view().cursor_ea, FIRST_EA, "enter jumps to a function");
}

#[test]
fn a_new_folder_is_named_in_a_field_row() {
	let mut bench = Bench::new(true);
	let button = bench.node("[aria-label='New folder…']");
	super::menus::new_folder(&mut bench.app, bench.id, button, "/net", vec![FIRST_EA]);
	bench.draw();
	assert!(bench.app.ui.query_all(".da-modal").unwrap().is_empty());
	let field = bench.app.ui.focused().expect("the name field");
	assert!(bench.app.ui.closest(field, ".tn-rename").is_some());
	bench.app.ui.handle_input(InputEvent::Text("http".into()));
	bench.app.ui.handle_input(InputEvent::KeyDown {
		key:      Key::Enter,
		mods:     Modifiers::default(),
		repeat:   false,
		physical: Default::default(),
	});
	bench.app.drain_deferred();
	let asked = bench.asked();
	assert!(
		asked.iter().any(|(_, op)| matches!(op,
			DisasmOp::CreateFunctionFolder { path, functions }
				if path == "/net/http" && functions == &[FIRST_EA])),
		"{asked:?}"
	);
	assert!(bench.app.menus.root().is_none(), "the field closed");
}
