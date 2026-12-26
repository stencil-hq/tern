//! Summoned panes on screen ([`Session::summon`]): a pane that starts
//! waiting on you comes to the middle of the window.
//!
//! An inbox entry saying a pane waits on you ([`Alert::Waiting`]: an agent
//! blocked or asking, or a program that reports no status sending a
//! notification) summons the pane when it lives outside the tab shown
//! (another tab or session, the deck) and Settings › Agents ›
//! Notifications › Bring to the middle is on
//! (`agents.summon_needs_attention`); never on the phone shell. The front
//! one stands over the stage as a glimpse does ([`RECT`], on the glimpse's
//! dim; `.tn-pane.summoned`, glimpse.css) and has the keys. Those summoned
//! after it wait behind it, their cards peeking out above it with the
//! pane's label and what it asks (the nearest [`BEHIND`], `.tn-sm-stack`);
//! a press on one brings it forward. A pane that would arrive into an empty
//! stack while you type (in a terminal, an editor or any other field) waits
//! for the typing to pause ([`QUIET_MS`]), so keys meant for what has them
//! never answer it.
//!
//! A card leaves one of three ways:
//! - **Answered**: its program no longer waits (one reporting its status leaves
//!   `blocked`; one that waited with a notification takes a Return,
//!   [`sending`]), or it or the command it ran ended ([`Needs::waits`]). The
//!   pane goes back, and when it was at the front in sight, its inbox entries
//!   go with it.
//! - **Later**: Esc ([`escape`]) or its Later button puts the front one off, a
//!   press on the dim every one; their entries stay in the inbox.
//! - **Visited**: its Go to tab button or a double click on its header goes to
//!   it where it lives ([`visit`]).
//!
//! A summoned pane's banners and toasts stay down ([`holds`]): its card
//! says it.
//!
//! [`Session::summon`]: crate::session::Session::summon
//! [`Needs::waits`]: crate::needs::Needs::waits

use stencil_i18n::tr;
use stencil_kit::{AttachedPopover, Popover};
use stencil_term::Key as TermKey;
use stencil_termview::Sending;
use stencil_ui::{
	EventKind, InlineStyle, NodeId, TimerId,
	css::{Length, Property},
	ui,
};

use super::{
	Tern, glimpse, phone,
	reactive::{self, Change, Phase, Reaction},
};
use crate::{layout::Rect, session::Alert};

/// Where the front card sits, in fractions of the stage: a glimpse's width,
/// lowered by the room the cards behind it peek out in.
pub const RECT: Rect = Rect { x: 0.06, y: 0.12, w: 0.88, h: 0.835 };
/// How long the keys rest before a pane summoned into an empty stack
/// arrives (ms).
const QUIET_MS: f64 = 1000.0;
/// Most cards that peek out behind the front one.
const BEHIND: usize = 3;

#[derive(Clone, Copy)]
enum SummonAction {
	Wake,
	Render,
	Later,
	Focus(u64),
}

/// The summoned panes' view state.
#[derive(Default)]
pub struct Summons {
	/// Inbox entries numbered below it were considered already.
	next:    u64,
	/// Panes to summon once the typing pauses, oldest first.
	pending: Vec<u64>,
	/// When a key last went to a grid (document clock, ms).
	typed:   Option<f64>,
	/// Panes summoned on demand ([`peek`]), with whether each waited on you
	/// then: one that did goes back once answered, one that did not stays
	/// until put off or visited.
	peeked:  Vec<(u64, bool)>,
	/// The render that summons the pending panes once the typing pauses.
	wake:    Option<TimerId>,
}

fn stack(app: &mut Tern) -> NodeId {
	let stage = app.stage.root();
	ui!(retain &mut app.ui, stage => <div class="tn-sm-stack"/>)
}

/// Mounts the cards' stack into the stage, after the glimpse's dim, whose
/// presses put every summoned pane off; entries already in the inbox
/// summon nothing.
pub fn mount(app: &mut Tern) {
	app.summon.next = app.session.inbox.next();
	let stack = stack(app);
	let Rect { x, y, w, h } = RECT;
	app.ui.set_style(
		stack,
		InlineStyle::new()
			.with(Property::Left, Length::Percent(x * 100.0))
			.with(Property::Top, Length::Percent(y * 100.0))
			.with(Property::Width, Length::Percent(w * 100.0))
			.with(Property::Height, Length::Percent(h * 100.0)),
	);
	app.ui.on_action::<SummonAction>(stack, |doc, action| {
		let action = *action;
		super::defer(doc, move |app| match action {
			SummonAction::Wake => {
				app.summon.wake = None;
				app.render();
			},
			SummonAction::Render => {
				app.render();
			},
			SummonAction::Later => {
				escape(app);
			},
			SummonAction::Focus(id) => {
				app.session.focus(id);
				app.render();
			},
		});
		true
	});
	let scrim = glimpse::scrim(app);
	app.ui
		.on_event(scrim, EventKind::PointerDown, |doc, _| super::defer(doc, later_all));
}

pub(in crate::view) fn install(app: &mut Tern) {
	let owner = stack(app);
	reactive::install::<Summons>(&mut app.ui, owner, ());
}

impl Reaction for Summons {
	type Props = ();

	const PHASE: Phase = Phase::Summon;

	fn react(app: &mut Tern, stack: NodeId, (): &(), _: Change) {
		update(app, stack);
		let s = &app.session;
		let behind = s
			.summoned()
			.iter()
			.skip(1)
			.take(BEHIND)
			.enumerate()
			.rev()
			.filter_map(|(k, &id)| {
				let pane = s.pane(id)?;
				let asks = s
					.inbox
					.entries()
					.iter()
					.find(|e| e.pane == id && e.alert == Alert::Waiting)
					.map_or("", |e| e.detail.as_str());
				Some((k, id, pane.label(), asks))
			});
		ui!(patch &mut app.ui, stack =>
			<div class:on={s.summoned().len() > 1}>
				for (k, id, label, asks) in behind, key = id {
					<button class="tn-sm-card" data-k={(k + 1).to_string()}
						aria-label={tr!("stage.summon.bring_label_forward", label = stencil_i18n::Arg::display(&label))}
						on:click={SummonAction::Focus(id)}>
						<span class="tn-sm-label">{label.as_str()}</span>
						<span class="tn-sm-asks">{asks}</span>
					</button>
				}
			</div>
		);
	}
}

/// Brings the stack up to date before the stage lays it out.
///
/// Runs after the needs-you model ([`crate::needs`]): the panes no longer
/// waiting go back, and the inbox's new waiting entries summon theirs, into
/// an empty stack once the typing pauses.
fn update(app: &mut Tern, stack: NodeId) {
	let next = app.session.inbox.next();
	let from = std::mem::replace(&mut app.summon.next, next);
	let s = &app.session;
	app.summon.peeked.retain(|&(id, _)| s.is_summoned(id));
	let needs = &app.needs.model;
	let peeked = &app.summon.peeked;
	let done: Vec<u64> = s
		.summoned()
		.iter()
		.copied()
		.filter(|&id| !needs.waits(id) && !peeked.iter().any(|&(p, waited)| p == id && !waited))
		.collect();
	for id in done {
		// Answered at the front, in sight: what it asked is read.
		if app.session.summoned().first() == Some(&id) && app.session.window_focused {
			app.session.mark_answered(id);
		}
		app.session.send_back(id);
	}
	let s = &app.session;
	let mut pending = std::mem::take(&mut app.summon.pending);
	if s.settings.agents.summon_needs_attention && !phone::on(app) {
		let news = s
			.inbox
			.entries()
			.iter()
			.rev()
			.filter(|e| e.seq >= from && e.alert == Alert::Waiting);
		for e in news {
			if !pending.contains(&e.pane) {
				pending.push(e.pane);
			}
		}
	} else {
		pending.clear();
	}
	let needs = &app.needs.model;
	pending
		.retain(|&id| !s.is_summoned(id) && !s.tab().is_some_and(|t| t.holds(id)) && needs.waits(id));
	let quiet = app.summon.typed.map_or(QUIET_MS, |at| app.ui.now - at);
	if pending.is_empty() || !s.summoned().is_empty() || quiet >= QUIET_MS {
		if let Some(timer) = app.summon.wake.take() {
			app.ui.cancel_timer_for(stack, timer);
		}
		for id in pending {
			app.session.summon(id);
		}
		return;
	}
	if app.summon.wake.is_none() {
		let wake = app.ui.after_for(stack, QUIET_MS - quiet, move |doc| {
			doc.emit(stack, SummonAction::Wake);
		});
		app.summon.wake = Some(wake);
	}
	app.summon.pending = pending;
}

/// Promotes the front pane once the stage has mounted its real root.
pub fn show(app: &mut Tern) {
	use stencil_ui::top_layer::{InputTrap, KeyScope, LayerTier};

	let stack = stack(app);
	let front = app
		.session
		.summoned()
		.first()
		.and_then(|&id| app.stage.pane_root(id));
	app.ui.memo::<Summons, _>(stack, front, |doc, stack| {
		if let Some(previous) = doc.take_state::<AttachedPopover>(stack) {
			previous.close(doc);
		}
		if let Some(root) = front {
			let layer = Popover::new()
				.layer(LayerTier::StageOverlay, InputTrap::OverStage)
				.attach_with(doc, root, move |doc| {
					doc.emit(stack, SummonAction::Later);
				});
			doc.set_layer_key_scope(root, KeyScope::Back);
			doc.set_state(stack, layer);
		}
	});
}

/// Esc or the front card's Later button: puts the front pane off, its
/// entries left in the inbox; false when none is summoned.
pub fn escape(app: &mut Tern) -> bool {
	let Some(&front) = app.session.summoned().first() else {
		return false;
	};
	app.session.send_back(front);
	app.render();
	true
}

/// A press on the dim: every summoned pane is put off for later.
fn later_all(app: &mut Tern) {
	if app.session.summoned().is_empty() {
		return;
	}
	while let Some(&id) = app.session.summoned().first() {
		app.session.send_back(id);
	}
	app.render();
}

/// Goes to the front pane where it lives, switching tab and session (a
/// parked one is dealt into the tab shown): its Go to tab button, a double
/// click on its header.
pub fn visit(app: &mut Tern) {
	let Some(&front) = app.session.summoned().first() else {
		return;
	};
	app.session.send_back(front);
	app.session.focus(front);
	app.render();
}

/// A key was typed in the window (into a grid, or any field): a pane
/// summoned into an empty stack waits for the typing to pause.
pub fn typed(app: &mut Tern) {
	app.summon.typed = Some(app.ui.now);
}

/// Whether you are typing: a key was typed within the last [`QUIET_MS`].
/// What arrives meanwhile arrives without motion (the needs-you cards,
/// [`super::needs`]).
pub fn typing(app: &Tern) -> bool {
	app.summon
		.typed
		.is_some_and(|at| app.ui.now - at < QUIET_MS)
}

/// Peeks at pane `pane` on demand: a needs-you card's body, Peek next waiting.
///
/// It comes to the middle at the front with the keys, whatever Bring to the
/// middle says; a pane of the tab shown is focused instead. Esc sends it
/// back; one waiting on you also goes back once answered. False for an
/// unknown pane.
pub fn peek(app: &mut Tern, pane: u64) -> bool {
	if app.session.pane(pane).is_none() {
		return false;
	}
	if !app.session.tab().is_some_and(|t| t.holds(pane)) {
		let waited = app.needs.model.waits(pane);
		app.session.summon(pane);
		if !app.summon.peeked.iter().any(|&(p, _)| p == pane) {
			app.summon.peeked.push((pane, waited));
		}
	}
	// Summoned behind others, focusing it brings it to the front.
	app.session.focus(pane);
	app.render();
	true
}

/// `input` is about to go to pane `id`'s program: a Return into a pane that
/// waited with a notification answers it ([`crate::needs::Needs::returned`]).
pub fn sending(app: &mut Tern, id: u64, input: Sending<'_>) {
	let submits = match input {
		Sending::Key(key, ..) => key == TermKey::Enter,
		Sending::Text(text) => text.contains(['\r', '\n']),
		Sending::Paste(_) => false,
	};
	if !submits {
		return;
	}
	if !app.needs.model.returned(id) {
		return;
	}
	// Once the key went: the card goes back on the render after.
	let stack = stack(app);
	app.ui.after_for(stack, 0.0, move |doc| {
		doc.emit(stack, SummonAction::Render);
	});
}

/// Whether a summoned pane is up: Esc is its.
pub fn shown(app: &Tern) -> bool {
	!app.session.summoned().is_empty()
}

/// Whether pane `id` is summoned or about to be: its banners and toasts
/// would only repeat its card.
pub fn holds(app: &Tern, id: u64) -> bool {
	app.session.is_summoned(id) || app.summon.pending.contains(&id)
}

#[cfg(test)]
mod tests {
	use stencil_term::{Inbox, Screen, Terminal};
	use stencil_ui::{InputEvent, Key, Modifiers};

	use super::*;
	use crate::{
		session::{Session, tests::Played},
		settings::Settings,
	};

	/// An agent saying it is blocked on a question, at work, and a program
	/// that reports no status notifying.
	const BLOCKED: &[u8] = b"\x1b]7501;state=blocked:app=omp:msg=QWxsb3cgZWRpdD8=\x07";
	const WORKING: &[u8] = b"\x1b]7501;state=working:app=omp\x07";
	const NOTICE: &[u8] = b"\x1b]9;Allow edit?\x07";

	/// A window with Bring to the middle on (off by default) and three tabs,
	/// the last shown, each tab's pane running a program fed through its
	/// inbox: two away, then the one shown.
	fn window() -> (Tern, [(u64, Inbox); 3]) {
		let mut settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		settings.agents.summon_needs_attention = true;
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.session.new_tab();
		app.session.new_tab();
		let fed: Vec<(u64, Inbox)> = (0..app.session.tabs.len())
			.map(|at| {
				let id = app.session.tabs[at].focus;
				let feed = Inbox::new();
				let term = Terminal::remote(Screen::new(80, 24), Played, &feed);
				app.session.pane_mut(id).expect("a pane").term = Some(term);
				(id, feed)
			})
			.collect();
		app.render();
		let Ok(fed) = <[(u64, Inbox); 3]>::try_from(fed) else {
			unreachable!("three tabs");
		};
		(app, fed)
	}

	/// Pane `fed`'s program writes `bytes`; the window polls and renders.
	fn play(app: &mut Tern, fed: &(u64, Inbox), bytes: &[u8]) {
		fed.1.push(bytes);
		app.session.poll();
		app.render();
	}

	/// A plain `key` pressed where the keys are.
	fn press(app: &mut Tern, key: Key) {
		app.ui.handle_input(InputEvent::KeyDown {
			key,
			mods: Modifiers::default(),
			repeat: false,
			physical: Default::default(),
		});
		app.ui.dispatch_pending();
		app.drain_deferred();
	}

	/// Whether pane `id`'s grid reads the keys.
	fn keyed(app: &mut Tern, id: u64) -> bool {
		let Tern { ui, stage, .. } = app;
		stage.grid(ui, id).is_some_and(|g| g.focused(ui))
	}

	fn listed(app: &Tern, id: u64) -> bool {
		app.session.inbox.entries().iter().any(|e| e.pane == id)
	}

	#[test]
	fn a_pane_waiting_elsewhere_comes_to_the_middle_until_it_is_answered() {
		let (mut app, [agent, _, here]) = window();
		let tab = app.session.tab().map(|t| t.id);
		play(&mut app, &agent, BLOCKED);
		assert_eq!(app.session.summoned(), [agent.0]);
		assert_eq!(app.session.tab().map(|t| t.id), tab, "the tab shown stays");
		assert!(keyed(&mut app, agent.0), "it has the keys");
		assert!(!keyed(&mut app, here.0));
		let root = app.stage.pane_root(agent.0).expect("its view");
		assert!(app.ui.has_class(root, "summoned") && !app.ui.has_class(root, "off"));
		assert!(listed(&app, agent.0));
		play(&mut app, &agent, WORKING);
		assert!(app.session.summoned().is_empty(), "answered, it goes back");
		assert!(app.ui.has_class(root, "off"));
		assert!(!listed(&app, agent.0), "what it asked was read");
		assert!(keyed(&mut app, here.0), "the keys go back to the tab's pane");
	}

	/// Interrupted back to its shell's prompt, an agent asks nothing more.
	#[test]
	fn a_summoned_agent_back_at_the_prompt_goes_back() {
		let (mut app, [agent, _, here]) = window();
		play(&mut app, &agent, b"\x1b]133;A\x07$ \x1b]133;C;cmdline=omp\x07");
		play(&mut app, &agent, BLOCKED);
		assert_eq!(app.session.summoned(), [agent.0]);
		play(&mut app, &agent, b"^C\r\n\x1b]133;D;130\x07\x1b]133;A\x07$ ");
		assert!(app.session.summoned().is_empty());
		assert!(keyed(&mut app, here.0));
	}

	#[test]
	fn several_stack_and_esc_puts_the_front_one_off_for_later() {
		let (mut app, [first, second, here]) = window();
		play(&mut app, &first, BLOCKED);
		play(&mut app, &second, BLOCKED);
		assert_eq!(app.session.summoned(), [first.0, second.0], "a later one waits behind");
		let stack = super::stack(&mut app);
		assert!(app.ui.has_class(stack, "on"), "its card peeks out");
		assert!(keyed(&mut app, first.0));
		press(&mut app, Key::Escape);
		assert_eq!(app.session.summoned(), [second.0]);
		assert!(listed(&app, first.0), "put off, it stays in the inbox");
		assert!(!app.ui.has_class(stack, "on"));
		assert!(keyed(&mut app, second.0), "the next one has the keys");
		play(&mut app, &second, WORKING);
		assert!(app.session.summoned().is_empty());
		assert!(keyed(&mut app, here.0));
	}

	#[test]
	fn a_program_waiting_with_a_notice_goes_back_on_return() {
		let (mut app, [program, _, _]) = window();
		play(&mut app, &program, NOTICE);
		assert_eq!(app.session.summoned(), [program.0]);
		press(&mut app, Key::Char('y'));
		app.render();
		assert_eq!(app.session.summoned(), [program.0], "typing alone answers nothing");
		press(&mut app, Key::Enter);
		app.render();
		assert!(app.session.summoned().is_empty(), "Return answered it");
		assert!(!listed(&app, program.0));
	}

	#[test]
	fn a_pane_arriving_while_you_type_waits_for_the_typing_to_pause() {
		let (mut app, [agent, _, here]) = window();
		stencil_window::update(&mut app, 100.0);
		app.drain_deferred();
		press(&mut app, Key::Enter);
		play(&mut app, &agent, BLOCKED);
		assert!(app.session.summoned().is_empty(), "keys meant for the pane shown stay there");
		assert!(keyed(&mut app, here.0));
		stencil_window::update(&mut app, 100.0 + QUIET_MS);
		app.drain_deferred();
		assert_eq!(app.session.summoned(), [agent.0]);
	}

	#[test]
	fn typing_in_a_field_holds_a_waiting_pane_back_as_typing_in_a_terminal_does() {
		let (mut app, [agent, ..]) = window();
		stencil_window::update(&mut app, 100.0);
		app.drain_deferred();
		let ui = &mut app.ui;
		let body = ui.body();
		let field = ui!(retain ui, body => <input/>);
		app.ui.focus(field);
		press(&mut app, Key::Char('a'));
		play(&mut app, &agent, BLOCKED);
		assert!(app.session.summoned().is_empty(), "the next keys still go to the field");
		stencil_window::update(&mut app, 100.0 + QUIET_MS);
		app.drain_deferred();
		assert_eq!(app.session.summoned(), [agent.0]);
	}

	#[test]
	fn with_the_setting_off_a_waiting_pane_stays_where_it_is() {
		let (mut app, [agent, ..]) = window();
		app.session.settings.agents.summon_needs_attention = false;
		play(&mut app, &agent, BLOCKED);
		assert!(app.session.summoned().is_empty());
		assert!(listed(&app, agent.0), "the inbox has it");
	}
}
