//! A lost connection on the phone shell ([`super::phone`]): what the pane in
//! sight says while its host's link is down, and the screen a relaunch
//! shows while the host it showed last comes back.
//!
//! While the focused pane's remote host is stalled, reconnecting or failed,
//! **one bar** under the top bar (`.lk-pill`) says so. The pane keeps its
//! rows, scrolls and takes typing as before, and the top bar keeps its shape.
//! - **The bar** names the host and the try, and offers Retry, which goes busy
//!   in place. Once the host failed, or [`FAIL_MS`] passed without it, the same
//!   bar turns red and gives the tool's own reason (an error haptic once).
//! - **Typing is held and counted** ([`crate::session::Session::held_keys`]):
//!   the bar's second line says how many keys wait; they go once the host is
//!   back.
//! - **A press on the bar's words** opens the host's page (Details) or drops
//!   the held keys.
//! - **A swipe up** hides the bar of a failed host until something is typed
//!   there or it fails anew, whatever host is looked at in between; the title's
//!   line then says "devbox · offline" in its place.
//!
//! When the link is back the bar goes: the held keys type out, and a retry
//! that brought it back plays a success haptic.
//!
//! **Reconnecting at launch** ([`mount_cold`], [`cold_host`]): the phone's
//! welcome, while the host it showed last is on its way back (or failed to
//! come back), shows that host instead of how to connect a computer: its
//! mark in a ring, what Tern is doing, the host's address, state and who
//! you are there, then Switch host… and Retry now in the thumb zone.

use stencil_i18n::tr;
use stencil_ui::{
	Document, Event, NodeId, PointerButton, TimerId,
	css::{Property as P, Transform},
	ui,
};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	hosts, menus, phone,
	reactive::{self, Change, Phase, Reaction},
	touch::{self, Haptic},
};
use crate::session::{
	Session,
	hosts::{Host, HostId, HostState, host_of},
};

/// How long a link may stay lost before it reads as failed (ms).
pub const FAIL_MS: f64 = 30_000.0;
/// How often the elapsed time ticks while a link is lost (ms).
const TICK_MS: f64 = 1_000.0;
/// How long Retry stays busy at least, and at most without news (ms).
const BUSY_MS: (f64, f64) = (400.0, 2_400.0);
/// How far up a press drags a failed host's bar before it hides (px).
const HIDE: f32 = 28.0;

/// The phone's word on a lost connection (a field of the app).
#[derive(Debug, Default)]
pub struct Link {
	/// The hosts seen lost whose link is not back yet, in sight or not.
	losses: Vec<Loss>,
	/// The tick while a lost host is in sight.
	tick:   Option<TimerId>,
	/// The bar, or the title's line, speaks for a lost host in sight.
	up:     bool,
}

impl Link {
	fn loss(&self, host: HostId) -> Option<&Loss> {
		self.losses.iter().find(|loss| loss.host == host)
	}

	fn loss_mut(&mut self, host: HostId) -> Option<&mut Loss> {
		self.losses.iter_mut().find(|loss| loss.host == host)
	}
}

/// A host's lost link, until it is back.
#[derive(Debug)]
struct Loss {
	host:    HostId,
	/// When (document ms) it was first seen lost.
	since:   f64,
	/// When (document ms) Retry was pressed.
	retried: Option<f64>,
	/// Its bar was swiped away and is still out of sight.
	hid:     Option<Hidden>,
}

/// A bar swiped away: it stays so on every pane of its host until something
/// is typed or the host fails anew.
#[derive(Debug)]
struct Hidden {
	/// The host's pane last in sight and the keys it held then.
	pane:    u64,
	held:    u32,
	/// Why the host gave up; none while it still tried.
	gave_up: Option<String>,
}

#[derive(Clone, Copy)]
enum LinkAction {
	Tick,
	Sync,
	Retry,
	Menu(NodeId),
	Hide,
}

pub(in crate::view) fn install(app: &mut Tern) {
	let win = window(app);
	app.ui.on_action(win, move |doc, action: &LinkAction| {
		let action = *action;
		super::defer(doc, move |app| match action {
			LinkAction::Retry => retry(app),
			LinkAction::Menu(anchor) => menu(app, anchor),
			LinkAction::Hide => {
				if let Some((host, hid)) = lost(app).map(|(host, pane)| {
					(host.id, Hidden {
						pane,
						held: held(app, pane),
						gave_up: gave_up(&host.link.state).map(str::to_owned),
					})
				}) && let Some(loss) = app.phone_ui.link.loss_mut(host)
				{
					loss.hid = Some(hid);
				}
				present(app, win);
			},
			LinkAction::Tick => {
				app.phone_ui.link.tick = None;
				present(app, win);
			},
			LinkAction::Sync => present(app, win),
		});
		true
	});
	reactive::install::<Link>(&mut app.ui, win, ());
}

impl Reaction for Link {
	type Props = ();

	const PHASE: Phase = Phase::Effects;

	fn react(app: &mut Tern, owner: NodeId, _: &(), _: Change) {
		if let Some(host) = cold_host(&app.session)
			&& let Some(title) = app.ui.get_element_by_id("tn-hello-w")
			&& let Some(root) = app.ui.parent(title)
		{
			cold_card(&mut app.ui, root, Some(host));
		}
		present(app, owner);
	}
}

fn window(app: &Tern) -> NodeId {
	app.ui
		.get_element_by_id("tn-ph-win")
		.expect("phone window mounted")
}

/// The controls slide with the window card when the drawer opens.
pub fn mount(app: &mut Tern) {
	let win = window(app);
	controls(app, win, None);
}

/// The host of the pane in sight on the phone, when its link is lost: the
/// host and the pane.
fn lost(app: &Tern) -> Option<(&Host, u64)> {
	if !phone::on(app) {
		return None;
	}
	let s = &app.session;
	let pane = s.focus_id()?;
	let host = s.remote_host_of(pane)?;
	let state = &host.link.state;
	(state.retryable() || retrying(state) && app.phone_ui.link.loss(host.id).is_some())
		.then_some((host, pane))
}

/// A failed host tried again: still lost until it answers.
const fn retrying(state: &HostState) -> bool {
	matches!(state, HostState::Connecting | HostState::Resuming)
}

/// Follows every lost host, whichever is in sight: a loss ends once its link
/// is back, and a bar swiped away returns once something was typed or its
/// host failed anew.
fn follow(app: &mut Tern) {
	let now = app.ui.now;
	let mut losses = std::mem::take(&mut app.phone_ui.link.losses);
	let mut brought_back = false;
	losses.retain_mut(|loss| {
		let Some(host) = app.session.host(loss.host) else {
			return false;
		};
		let state = &host.link.state;
		if !state.retryable() && !retrying(state) {
			brought_back |= loss.retried.is_some();
			return false;
		}
		let ms = now - loss.since;
		loss.hid.take_if(|hid| {
			held(app, hid.pane) > hid.held
				|| failure(state, ms).is_none()
				|| gave_up(state) != hid.gave_up.as_deref()
		});
		true
	});
	app.phone_ui.link.losses = losses;
	if brought_back && phone::on(app) {
		touch::haptic(app, Haptic::Success);
	}
}

/// The user edited a draft that pane `pane`'s composer keeps here, which
/// [`held`] never counts: its host's bar, swiped away, returns.
pub(super) fn drafted(app: &mut Tern, pane: u64) {
	if let Some(loss) = app.phone_ui.link.loss_mut(host_of(pane)) {
		loss.hid = None;
	}
}

/// Revisit the live connection on changes and while the elapsed clock runs.
fn present(app: &mut Tern, win: NodeId) {
	follow(app);
	let Some((host, pane)) = lost(app).map(|(h, pane)| (h.id, pane)) else {
		if !std::mem::take(&mut app.phone_ui.link.up) {
			return;
		}
		if let Some(t) = app.phone_ui.link.tick.take() {
			app.ui.cancel_timer_for(win, t);
		}
		controls(app, win, None);
		return;
	};
	let now = app.ui.now;
	let keys = held(app, pane);
	let link = &mut app.phone_ui.link;
	link.up = true;
	let since = if let Some(loss) = link.loss_mut(host) {
		if let Some(hid) = &mut loss.hid {
			// Another pane's keys were not typed since: they count from here.
			hid.pane = pane;
			hid.held = keys;
		}
		loss.since
	} else {
		link
			.losses
			.push(Loss { host, since: now, retried: None, hid: None });
		now
	};
	if app.phone_ui.link.tick.is_none() {
		app.phone_ui.link.tick = Some(app.ui.after_for(win, TICK_MS, move |doc| {
			doc.emit(win, LinkAction::Tick);
		}));
	}
	controls(app, win, Some((host, pane, now - since)));
}

/// Why a host that no longer tries by itself gave up.
fn gave_up(state: &HostState) -> Option<&str> {
	match state {
		HostState::Failed(error) => Some(error),
		_ => None,
	}
}

fn failure(state: &HostState, ms: f64) -> Option<String> {
	match state {
		HostState::Failed(error) => Some(error.clone()),
		HostState::Connecting | HostState::Resuming => None,
		HostState::Reconnecting { error, .. } if ms >= FAIL_MS => Some(error.clone()),
		_ if ms >= FAIL_MS => Some(tr!("stage.link.no_answer_for", elapsed_lost_ms = elapsed(ms))),
		_ => None,
	}
}

fn attempt(state: &HostState) -> Option<u32> {
	match state {
		HostState::Reconnecting { attempt, .. } => Some(*attempt),
		_ => None,
	}
}

fn held(app: &Tern, pane: u64) -> u32 {
	#[cfg(native)]
	{
		app.session.held_keys(pane)
	}
	#[cfg(wasm)]
	{
		let _ = (app, pane);
		0
	}
}

/// `ms` as the bar says it: `4s`, `1m 05s`.
fn elapsed(ms: f64) -> String {
	let secs = (ms / 1000.0) as u64;
	if secs < 60 {
		format!("{secs}s")
	} else {
		tr!("stage.link.m_s", secs_60 = secs / 60, secs_60_2 = format!("{:02}", secs % 60))
	}
}

/// The bar lives in the window card, the line standing in for a hidden one
/// under the title. Their templates own the dynamic text and buttons.
#[expect(
	clippy::redundant_closure,
	reason = "`ui!` listens with a closure; it emits a bare function as an action"
)]
fn controls(app: &mut Tern, win: NodeId, connection: Option<(HostId, u64, f64)>) {
	let top = phone::top_bar(app);
	let sub = phone::title_sub(app);
	let host = connection.and_then(|(id, ..)| app.session.host(id));
	let name = host.map_or("", |h| h.name.as_str());
	let ms = connection.map_or(0.0, |(_, _, ms)| ms);
	let failed = host.and_then(|h| failure(&h.link.state, ms));
	let failing = failed.is_some();
	let count = connection.map_or(0, |(_, pane, _)| held(app, pane));
	let loss = connection.and_then(|(id, ..)| app.phone_ui.link.loss(id));
	let hid = loss.is_some_and(|loss| loss.hid.is_some());
	let busy = loss
		.and_then(|loss| loss.retried)
		.is_some_and(|at| app.ui.now - at < BUSY_MS.1);
	let retry = if busy {
		tr!("stage.link.retrying")
	} else {
		tr!("stage.link.retry")
	};
	let ago = elapsed(ms);
	let tried = host
		.and_then(|h| attempt(&h.link.state))
		.map(|a| tr!("stage.link.try", a = a, value_2 = ago.as_str()));
	let why = failed.as_deref().unwrap_or_default();
	let keys = tr!("stage.link.held_keys", count = count);
	let waits = tr!("stage.link.typing_waits", keys = &keys);
	let said = if failing {
		tr!("stage.link.disconnected_2", w_name = name, why = why)
	} else {
		tr!("stage.link.reconnecting_to", w_name = name)
	};
	let ui = &mut app.ui;
	ui.toggle_class(top, "lk-off", hid);
	ui!(retain ui, sub =>
		<span class="ph-link" aria-live="polite">
			if hid {
				{name}" · offline"
			}
		</span>
	);
	let bar = ui!(retain ui, win =>
		<div class="lk-pill" role="status" hidden={host.is_none() || hid} aria-label={said}
			on:pointerdown={|doc, ev| bar_down(doc, ev)} on:pointermove={|doc, ev| bar_move(doc, ev)}
			on:pointerup={|doc, ev| bar_up(doc, ev)} on:pointercancel={|doc, ev| bar_cancel(doc, ev)}>
			<button class="lk-tx tp-press" type="button" aria-haspopup="menu"
				on:click={|doc, ev| {
					ev.stop();
					doc.emit(ev.current, LinkAction::Menu(ev.current));
				}}>
				if failing {
					<span class="lk-bad-ic" aria-hidden="true"><i:warn/></span>
				} else {
					<span class="lk-ring" aria-hidden="true"/>
				}
				<span class="lk-lines">
					if failing {
						<span class="lk-hd"><span class="lk-say">{name}</span><span class="lk-gone">{tr!("stage.link.disconnected")}</span></span>
						<span class="lk-why">{why}</span>
					} else {
						<span class="lk-say">{tr!("stage.link.reconnecting_to", w_name = name)}</span>
					}
					if count > 0 {
						<span class="lk-meta lk-held">{waits}</span>
					} else if !failing {
						<span class="lk-meta">{tried.as_deref().unwrap_or(&ago)}</span>
					}
				</span>
			</button>
			<button class="lk-retry tp-press tp-btn" class:busy={busy} type="button"
				aria-busy={if busy { "true" } else { "false" }} on:click={LinkAction::Retry}>
				<span class="lk-busy" aria-hidden="true"/><span class="lk-rl">{retry}</span>
			</button>
		</div>
	);
	let fails_now = failing && !hid && !ui.has_class(bar, "bad");
	ui.toggle_class(bar, "bad", failing);
	if fails_now {
		touch::haptic(app, Haptic::Error);
	}
}

/// Retry: the host connects again now; the button goes busy in place.
fn retry(app: &mut Tern) {
	let Some((host, _)) = lost(app).map(|(h, p)| (h.id, p)) else {
		return;
	};
	touch::haptic(app, Haptic::Light);
	if let Some(loss) = app.phone_ui.link.loss_mut(host) {
		loss.retried = Some(app.ui.now);
	}
	#[cfg(native)]
	app.session.retry_host(host);
	#[cfg(wasm)]
	let _ = host;
	// Busy at least a moment, and no longer than its news takes.
	let win = window(app);
	for delay in [BUSY_MS.0, BUSY_MS.1] {
		app.ui.after_for(win, delay, move |doc| {
			doc.emit(win, LinkAction::Sync);
		});
	}
	app.render();
}

/// A press on the bar's words: Details (the host's page in Settings: its
/// connection, the full error to copy, Switch host, Disconnect…), and Drop
/// the held keys, which go when the link is back unless dropped.
fn menu(app: &mut Tern, anchor: NodeId) {
	let Some((host, pane)) = lost(app).map(|(h, pane)| (h.id, pane)) else {
		return;
	};
	touch::haptic(app, Haptic::Selection);
	let mut items = vec![
		stencil_kit::MenuItem::new(tr!("stage.link.details"))
			.lead(Icon::Server)
			.on_click(move |doc| {
				crate::view::defer(doc, move |app| super::prefs::open_host(app, host));
			}),
	];
	let count = held(app, pane);
	if count > 0 {
		items.push(
			stencil_kit::MenuItem::new(tr!("stage.link.drop_held_keys", count = count))
				.lead(Icon::Trash)
				.danger()
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| {
						#[cfg(native)]
						app.session.drop_held(pane);
						#[cfg(wasm)]
						let _ = pane;
						touch::haptic(app, Haptic::Rigid);
						app.render();
					});
				}),
		);
	}
	let r = app.ui.rect(anchor).raw();
	menus::open_at(app, r.x, r.y + r.h + 8.0, items);
}

#[derive(Clone, Copy)]
struct BarPress(f32);

/// A press on a failed host's bar may become a swipe up that hides it.
fn bar_down(doc: &mut Document, ev: &mut Event) {
	if ev.button != PointerButton::Primary || !doc.has_class(ev.current, "bad") {
		return;
	}
	doc.set_state(ev.current, BarPress(ev.y));
}

/// The bar follows a finger going up, resisting a little going down.
fn bar_move(doc: &mut Document, ev: &mut Event) {
	let Some(BarPress(y0)) = doc.state::<BarPress>(ev.current).copied() else {
		return;
	};
	let dy = ev.y - y0;
	let y = if dy > 0.0 { dy * 0.2 } else { dy };
	let bar = ev.current;
	doc.add_class(bar, "held");
	doc.style(bar).set(P::Transform, Transform::translate_y(y));
}

/// Let go: past [`HIDE`] up it hides, short of that it springs back.
fn bar_up(doc: &mut Document, ev: &mut Event) {
	let Some(BarPress(y0)) = doc.take_state::<BarPress>(ev.current) else {
		return;
	};
	let bar = ev.current;
	doc.remove_class(bar, "held");
	doc.style(bar).clear(P::Transform);
	if y0 - ev.y >= HIDE {
		ev.prevent();
		doc.emit(bar, LinkAction::Hide);
	}
}

/// The press went away: the bar springs back.
fn bar_cancel(doc: &mut Document, ev: &mut Event) {
	doc.take_state::<BarPress>(ev.current);
	let bar = ev.current;
	doc.remove_class(bar, "held");
	doc.style(bar).clear(P::Transform);
}

/// The link for `state`: the host lost in sight, its words, the time and the
/// held keys.
pub fn state(app: &Tern) -> serde_json::Value {
	let Some((host, pane)) = lost(app) else {
		return serde_json::Value::Null;
	};
	let loss = app.phone_ui.link.loss(host.id);
	let ms = loss.map_or(0.0, |loss| app.ui.now - loss.since);
	serde_json::json!({
		"host": host.name,
		"failed": failure(&host.link.state, ms),
		"attempt": attempt(&host.link.state),
		"seconds": (ms / 1000.0) as u64,
		"held": held(app, pane),
		"hidden": loss.is_some_and(|loss| loss.hid.is_some()),
	})
}

// ------------------------------------------------------------------ the
// reconnecting welcome

/// The host a relaunch reconnects to, for the phone's welcome
/// ([`Session::returning`]).
pub fn cold_host(s: &Session) -> Option<&Host> {
	s.returning()
}

/// Mounts the welcome's reconnecting card into `hello` (before `before`);
/// returns it and its title, which the shell names
/// ([`super::phone`]'s welcome toggles them).
pub fn mount_cold(app: &mut Tern, hello: NodeId, before: NodeId) -> (NodeId, NodeId) {
	let ui = &mut app.ui;
	let root = ui!(retain ui, hello => <div class="hl-card hl-wait lk-cold" role="status" hidden/>);
	ui.insert_before(hello, root, Some(before));
	let title = cold_card(ui, root, cold_host(&app.session));
	ui.set_text(title, &tr!("stage.link.connecting"));
	(root, title)
}

/// The shell owns the heading and toggles this card with the welcome steps.
fn cold_card(ui: &mut Document, root: NodeId, host: Option<&Host>) -> NodeId {
	let name = host.map_or("", |h| h.name.as_str());
	let failed = host.is_some_and(|h| matches!(h.link.state, HostState::Failed(_)));
	let state = host.map(|h| match &h.link.state {
		HostState::Failed(error) => error.clone(),
		state => state.describe(),
	});
	let who = host
		.and_then(|h| h.link.identity.as_ref())
		.map(|i| format!("@{}", i.acting().user));
	let lead = if failed {
		tr!("stage.link.host_no_answer", host = name)
	} else {
		tr!("stage.link.your_sessions_resume_as_soon_as_answers", c_name = name)
	};
	let mut title = NodeId::default();
	let mut mark = NodeId::default();
	ui!(patch ui, root =>
		<div class="hl-card hl-wait lk-cold" class:failed={failed} role="status">
			<span class="lk-cold-ring" aria-hidden="true">
				<span ref={&mut mark} class="lk-cold-mark">{hosts::initial(name)}</span>
			</span>
			<h1 ref={&mut title} id="tn-hello-w" class="hl-t"/>
			<p class="hl-lead">{lead}</p>
			<dl class="lk-facts">
				<div class="lk-fact"><dt>{tr!("stage.link.host")}</dt><dd>{host.map(Host::address)}</dd></div>
				<div class="lk-fact"><dt>{tr!("stage.link.status")}</dt><dd class:bad={failed}>{state}</dd></div>
				<div class="lk-fact" hidden={who.is_none()}><dt>{tr!("stage.link.signed_in_as")}</dt><dd>{who}</dd></div>
			</dl>
			<div class="lk-cold-acts">
				<button class="lk-q tp-press tp-btn" type="button"
					on:click={|doc, _| super::defer(doc, |app| Command::SwitchHost.run(app))}>{tr!("stage.link.switch_host")}</button>
				<button class="lk-p tp-press tp-btn" class:busy={!failed} type="button"
					aria-busy={if failed { "false" } else { "true" }}
					on:click={|doc, _| super::defer(doc, cold_retry)}>
					<span class="lk-busy" aria-hidden="true"/>
					<span class="lk-rl">{if failed { tr!("stage.link.retry_now") } else { tr!("stage.link.connecting") }}</span>
				</button>
			</div>
		</div>
	);
	ui.style(mark)
		.set(P::BackgroundImage, stencil_kit::avatar_background(name));
	title
}

/// Retry now: a host that failed to come back connects again.
fn cold_retry(app: &mut Tern) {
	let Some(host) = cold_host(&app.session)
		.filter(|h| matches!(h.link.state, HostState::Failed(_)))
		.map(|h| h.id)
	else {
		return;
	};
	touch::haptic(app, Haptic::Light);
	#[cfg(native)]
	app.session.retry_host(host);
	#[cfg(wasm)]
	let _ = host;
	app.render();
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Key, KeyPress, Modifiers};

	use super::*;
	use crate::view::{
		composer, softkeys,
		stage::{
			self,
			tests::{Asleep, asleep_on},
		},
	};

	/// What is typed into a sleeping chat stays in its composer, uncounted: it
	/// brings a bar swiped away back all the same.
	#[test]
	fn a_draft_typed_into_a_sleeping_chat_brings_the_bar_back() {
		let Asleep { mut app, pane, .. } = asleep_on(|session, client, welcome| {
			session
				.attach_client("can@devbox", client, welcome)
				.expect("the host");
		});
		app.session.settings.hibernate.wake_on_type = false;
		phone::Script::Phone(None)
			.run(&mut app)
			.expect("the phone client");
		app.ui.set_viewport(390.0, 844.0, 1.0);
		let failed = HostState::Failed(String::from("the host refused"));
		app.session.set_host_state(host_of(pane), failed);
		let settle = |app: &mut Tern| {
			app.render();
			for t in [100.0, 200.0] {
				stencil_window::update(app, t);
				app.ui.dispatch_pending();
				app.drain_deferred();
			}
		};
		let hide = |app: &mut Tern| {
			let win = window(app);
			app.ui.emit(win, LinkAction::Hide);
			settle(app);
			assert_eq!(state(app)["hidden"], true, "swiped away");
		};
		settle(&mut app);
		// A tap on the composer raises the keyboard.
		softkeys::resume(&mut app, true);
		stage::focus_grid(&mut app);
		settle(&mut app);

		hide(&mut app);
		assert!(composer::insert(&mut app, "hello"), "the composer takes the text");
		settle(&mut app);
		assert_eq!(state(&app)["held"], 0, "the draft is not held for the link");
		assert_eq!(state(&app)["hidden"], false, "typing brings it back");

		hide(&mut app);
		assert!(composer::key(&mut app, &KeyPress::new(Key::Enter, Modifiers::default())));
		settle(&mut app);
		assert_eq!(state(&app)["hidden"], false, "sending it does too");
	}
}
