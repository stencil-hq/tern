//! System notifications for what calls for you while Tern is in the
//! background.
//!
//! A program in a pane starting to wait on you (an agent blocked or asking, a
//! command that stopped to ask for a password; Settings › Agents ›
//! Notifications › Needs attention, `agents.notify_needs_attention`, on by
//! default) and, when asked for, one
//! saying its turn ended (Turn finished, `agents.notify_turn_finished`).
//!
//! They follow the needs-attention inbox ([`crate::inbox`]): an entry
//! recorded while none of Tern's windows is the key window posts one through
//! [`stencil_window::system::System::notify`] (Notification Center, a
//! freedesktop notification, a Windows toast, the web Notification API), titled
//! with the pane's label, under its session when that is another one, and
//! saying what happened. Its id names the pane (`pane:12`), so a newer one
//! about the same pane replaces it. Clicking it brings Tern forward, this
//! window in front, on that pane (switching tab and session). While Tern is the
//! active app nothing posts: the banners ([`super::banners`]) say it, with a
//! sound when asked for (Sound while Tern is in front,
//! `agents.sound_in_front`, off by default): one for what would have posted
//! ([`calls`]), so the two never sound together.
//! Entries already in the inbox when the window opens never post. A
//! notification goes with its entry ([`outlived`]): once the program no
//! longer waits, or the user saw it, dismissed it or closed its pane.
//!
//! **On a phone** (iOS, Android) the one window's focus does not say the app
//! left the screen, so "Tern is active" is the app's last phase
//! ([`AppPhase`], [`phase`]) instead: nothing posts while it is
//! [`AppPhase::Active`]. Coming back to it removes the delivered
//! notifications of the panes now in sight, as the inbox clears their
//! entries. A phone asks for permission to notify ahead, once, when the
//! first remote host is connected with Needs attention or Turn finished on
//! ([`asks_ahead`]): its first notification is due while it is in the
//! background, where the system would not ask. From the same moment its
//! hosts can notify it while Tern is closed (`super::push`), and each
//! attached host hears whether the app is in front. These notifications
//! only cover the moments the app still runs: iOS suspends it a fraction of
//! a second after it leaves the screen, a little later while a program on
//! a host is under way and the app asks for the system's grace
//! (`super::push`'s `grace`); past that, only a host's push reaches the
//! user. So what a pane's host pushes to this phone by itself is not
//! posted here as well ([`posts_here`], [`Pushes`]): the push arrives
//! whatever state the app is in, and the two would show side by side. A
//! host that takes no grant, or has not acknowledged it on the connection
//! it is on, is posted for as on a desktop. A waiting pane's
//! notification is filed under the Needs you channel (urgent), a finished
//! or failed turn's under Turn finished (Android's channels).
//!
//! **Approvals answer from the notification** (the lock screen's long press):
//! a program waiting on you with a structured approval (an omp tool asking,
//! `status:"ask"`) posts Allow once, Session (when it offers scopes), Deny
//! and Open in Tern, under the request alone. An answer goes to the program as
//! the approval's own buttons send it, without bringing Tern forward, and the
//! notification is replaced by the outcome ("Allowed once · omp
//! continues"). Only a notification posted here answers ([`clicked`]): one
//! a host pushed is whatever the push gateway sent, and a click on it, on
//! any button, only opens its pane ([`bring_forward`]). A phone holds that by
//! more than the id, which a push can choose: a button answers only for a pane
//! this process posted a notification about and has not shown since
//! ([`own_answer`]). On a desktop too the buttons are there only for an
//! approval the notification says whole ([`says_all`]), under a title and a
//! session that keep to a line each and with labels that fit, and answer only
//! while the pane still asks the same. A press says which post it was made on
//! ([`Offer::post`]): one on a notification that a newer one has replaced since
//! answers neither.
//!
//! A press that answers nothing brings Tern forward, except on a phone behind
//! other apps: a button leaves Tern there and may take its notification along,
//! so the pane's request as it now stands is posted again ([`repost`]).
//!
//! **Plugins post their own** (`cx:notify`, [`post_for_plugin`]), under
//! Tern's name and only while Tern is not the active app, whatever the
//! agent settings say. Their id names the plugin and the plugin's own id
//! (`plugin:simul:agent-3`), so the plugin's next one with that id replaces
//! it and it can take one back ([`remove_for_plugin`]). A click brings Tern
//! forward, on the block the plugin named when it is still open, and tells
//! the plugin (`notification_action`, [`plugin_clicked`]).

use std::collections::HashMap;

use stencil_i18n::tr;
use stencil_term::{Screen, Terminal};
use stencil_window::system::{
	AppPhase, Notification, NotificationAction, NotificationChannel, Sound,
};

use super::{
	Tern,
	inbox::Row,
	reactive::{self, Change, Phase, Reaction},
};
use crate::{
	attention::{self, Answer, Prompt},
	inbox::{Entry, Kind, notice_body, notice_request, notice_words},
	session::{
		Alert, Session,
		hosts::{Host, HostId, HostState, host_of},
	},
	settings::agents::AgentSettings,
};

/// What a pane's host pushes to this phone by itself, through the push
/// gateway.
///
/// Nothing on a desktop, for this machine's panes and for a host that has
/// not acknowledged the phone's grant (`super::push`'s `pushing`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pushes {
	/// A pane that starts waiting.
	pub needs: bool,
	/// Finished and failed turns.
	pub turns: bool,
}

impl Pushes {
	/// Whether the host pushes `alert`.
	pub const fn covers(self, alert: Alert) -> bool {
		match alert {
			Alert::Waiting => self.needs,
			Alert::Finished | Alert::Failed => self.turns,
			Alert::Bell | Alert::Done(_) | Alert::Exited(_) => false,
		}
	}
}

/// What a pane's notification id starts with (`pane:12`).
const PREFIX: &str = "pane:";
/// What a plugin's notification id starts with (`plugin:<plugin>:<id>`).
#[cfg(native)]
const PLUGIN_PREFIX: &str = "plugin:";

/// The sound while Tern is in front, and its key: a newer one replaces it.
const CHIME: (&str, Sound) = ("attention", Sound {
	data:   include_bytes!("../../assets/sounds/attention.wav"),
	volume: 0.5,
	looped: false,
});

/// The approval a notification's buttons answer.
#[derive(Debug)]
struct Offer {
	/// As it asked when posted.
	prompt: Prompt,
	/// What the ids of this post's answer buttons end in, and no other's: the
	/// notification's own id names just the pane.
	post:   String,
}

/// The last notification posted for a pane.
#[derive(Debug)]
struct Posted {
	/// The inbox entry it goes with ([`Entry::first`]).
	first:    u64,
	/// The title and session it stands under.
	heads:    (String, Option<String>),
	/// What it said ([`notice_body`]).
	body:     String,
	/// The approval the pane asked then, with buttons for it or not.
	asked:    Option<Prompt>,
	/// What its buttons answer; `None` without buttons, or once one did.
	offer:    Option<Offer>,
	/// An approval's outcome took its place, which stays when the entry
	/// goes.
	answered: bool,
}

/// What the window posted.
#[derive(Debug, Default)]
pub struct Notices {
	/// Inbox entries numbered below it were considered already.
	next:    u64,
	/// A click on a notification asked for this window to come to the front:
	/// a desktop window shows itself on its next turn ([`take_raise`]).
	raise:   bool,
	/// The last notification posted per pane, while the inbox holds its
	/// entry: a repeat of it does not post again.
	posted:  HashMap<u64, Posted>,
	/// What each inbox entry ([`Entry::first`]) last said while the sound was
	/// on, in front or not: a repeat of it does not sound ([`news`]).
	heard:   HashMap<u64, String>,
	/// The app's last phase; `None` until the system tells one (never on a
	/// desktop, where window focus says whether Tern is active).
	phase:   Option<AppPhase>,
	/// Panes with a notification posted since the app last was active (kept
	/// only where phases are told), to remove once their pane is in sight;
	/// a phone answers an approval from a notification's button only for
	/// these ([`own_answer`]).
	shown:   Vec<u64>,
	/// Permission to notify was asked for ahead ([`asks_ahead`]).
	#[cfg(not(hosts))]
	asked:   bool,
	/// The plugins' notifications posted from this window and not yet
	/// clicked or taken back: their id and the block a click brings
	/// forward.
	#[cfg(native)]
	plugins: Vec<(String, Option<u64>)>,
}

/// What a plugin asks to post (`cx:notify`).
#[cfg(native)]
#[derive(Debug, Default)]
pub struct PluginNotice {
	/// The plugin's own id for it: a newer one with the same id replaces it.
	pub id:     String,
	/// Its bold first line.
	pub title:  String,
	/// Its body.
	pub body:   String,
	/// Posts without a sound.
	pub silent: bool,
	/// The block a click brings Tern forward on.
	pub pane:   Option<u64>,
}

/// Posts plugin `plugin`'s `notice` unless Tern is the active app (its
/// [`active`] test, as for the agents'); true when it posted.
#[cfg(native)]
pub fn post_for_plugin(app: &mut Tern, plugin: &str, notice: PluginNotice) -> bool {
	if active(app.notices.phase, super::windows::any_focused(app)) {
		return false;
	}
	let id = plugin_notice_id(plugin, &notice.id);
	app.notices.plugins.retain(|(posted, _)| *posted != id);
	app.notices.plugins.push((id.clone(), notice.pane));
	app.system.notify(Notification {
		id,
		title: notice.title,
		body: notice.body,
		silent: notice.silent,
		..Notification::default()
	});
	true
}

/// Takes back plugin `plugin`'s notification `id`, shown or not.
#[cfg(native)]
pub fn remove_for_plugin(app: &mut Tern, plugin: &str, id: &str) {
	let id = plugin_notice_id(plugin, id);
	app.notices.plugins.retain(|(posted, _)| *posted != id);
	app.system.remove_notification(&id);
}

/// A click on a plugin's notification `id`: Tern comes forward, on the
/// block it named when that is still open, and the plugin hears
/// `notification_action`. False for another notification.
#[cfg(native)]
pub fn plugin_clicked(app: &mut Tern, id: &str) -> bool {
	let Some((plugin, own)) = id
		.strip_prefix(PLUGIN_PREFIX)
		.and_then(|rest| rest.split_once(':'))
	else {
		return false;
	};
	let pane = app
		.notices
		.plugins
		.iter()
		.position(|(posted, _)| posted == id)
		.and_then(|at| app.notices.plugins.remove(at).1)
		.filter(|&pane| app.session.pane(pane).is_some());
	bring_forward(app, pane);
	crate::plugins::notification_action(app, plugin, own, pane);
	true
}

/// The system id of plugin `plugin`'s notification `id`.
#[cfg(native)]
fn plugin_notice_id(plugin: &str, id: &str) -> String {
	format!("{PLUGIN_PREFIX}{plugin}:{id}")
}

/// Starts after the entries the inbox holds as the window opens.
pub const fn mount(app: &mut Tern) {
	app.notices.next = app.session.inbox.next();
}

pub(in crate::view) fn install(app: &mut Tern) {
	reactive::install::<Notices>(&mut app.ui, app.stage.root(), ());
}

impl Reaction for Notices {
	type Props = ();

	const PHASE: Phase = Phase::Overlays;

	fn react(app: &mut Tern, _: stencil_ui::NodeId, _: &(), _: Change) {
		sync(app);
	}
}

/// Posts a notification for each inbox entry recorded since the last sync
/// that [`posts_here`] lets through, oldest first (so a pane's newest
/// stays).
///
/// Then takes back those that [`outlived`] their entry. While Tern is active,
/// the entries play one sound instead, when the user asked for it.
pub fn sync(app: &mut Tern) {
	#[cfg(not(hosts))]
	if !app.notices.asked && asks_ahead(&app.session.settings.agents, app.session.hosts()) {
		app.notices.asked = true;
		app.system.request_notifications();
	}
	let next = app.session.inbox.next();
	let from = std::mem::replace(&mut app.notices.next, next);
	let active = active(app.notices.phase, super::windows::any_focused(app));
	// With nothing new, `due` has nothing to post, and what the hosts push
	// does not matter.
	#[cfg(native)]
	let pushed = if from < next {
		super::push::pushing(app)
	} else {
		Vec::new()
	};
	#[cfg(wasm)]
	let pushed: Vec<(HostId, Pushes)> = Vec::new();
	for notification in due(&app.session, from, active, &pushed, &mut app.notices.posted) {
		if app.notices.phase.is_some()
			&& let Some(pane) = pane_of(&notification.id)
			&& !app.notices.shown.contains(&pane)
		{
			app.notices.shown.push(pane);
		}
		app.system.notify(notification);
	}
	if from < next
		&& app.session.settings.agents.sound_in_front
		&& news(&app.session, from, &mut app.notices.heard)
		&& active
	{
		let (key, sound) = CHIME;
		app.system.play_sound(key, sound);
	}
	for (pane, last) in outlived(&app.session, &mut app.notices.posted) {
		if !last.answered {
			app.system.remove_notification(&id(pane));
			app.notices.shown.retain(|&shown| shown != pane);
		}
	}
}

/// Takes out of `posted` the notifications whose inbox entry is gone,
/// whatever other entries their panes have.
fn outlived(s: &Session, posted: &mut HashMap<u64, Posted>) -> impl Iterator<Item = (u64, Posted)> {
	let entries = s.inbox.entries();
	posted.extract_if(|_, last| !entries.iter().any(|e| e.first == last.first))
}

/// Whether Tern is the active app: its last `phase` being
/// [`AppPhase::Active`] where the system tells phases (a phone, whose one
/// window keeps its focus in the background), else one of its windows
/// being `focused`.
const fn active(phase: Option<AppPhase>, focused: bool) -> bool {
	match phase {
		Some(phase) => matches!(phase, AppPhase::Active),
		None => focused,
	}
}

/// The app entered `phase`.
///
/// Back to [`AppPhase::Active`], the notifications of panes the user now
/// sees are removed: the focused pane's, and those whose inbox entries are
/// gone (seen, dismissed or closed meanwhile).
pub fn phase(app: &mut Tern, phase: AppPhase) {
	app.notices.phase = Some(phase);
	app.session.set_app_active(phase == AppPhase::Active);
	#[cfg(native)]
	super::push::presence(app, phase == AppPhase::Active);
	if phase != AppPhase::Active {
		return;
	}
	let shown = std::mem::take(&mut app.notices.shown);
	let (seen, kept) = shown
		.into_iter()
		.partition::<Vec<_>, _>(|&pane| in_sight(&app.session, pane));
	app.notices.shown = kept;
	for pane in seen {
		app.system.remove_notification(&id(pane));
	}
}

/// Whether the user, back in Tern, sees what pane `pane`'s notification
/// said: it has focus, or nothing in the inbox is about it any more.
fn in_sight(s: &Session, pane: u64) -> bool {
	s.focus_id() == Some(pane) || !s.inbox.entries().iter().any(|e| e.pane == pane)
}

/// Whether a phone asks for permission to notify now, and registers for
/// notifications that reach it while Tern is closed (`super::push`): Needs
/// attention or Turn finished is on and a remote host is connected, so a
/// program there may call for the user while the app is in the background.
#[cfg_attr(
	all(wasm, not(test)),
	expect(dead_code, reason = "a browser tab neither asks ahead nor registers for push")
)]
pub(super) fn asks_ahead(agents: &AgentSettings, hosts: &[Host]) -> bool {
	(agents.notify_needs_attention || agents.notify_turn_finished)
		&& hosts
			.iter()
			.any(|h| !h.is_local() && h.link.state == HostState::Connected)
}

/// The channel `alert`'s notification is filed under: Needs you (urgent)
/// for a program waiting, Turn finished for the rest.
fn channel(alert: Alert) -> NotificationChannel {
	let (id, name, urgent) = match alert {
		Alert::Waiting => ("needs-you", tr!("phone.notices.needs_you"), true),
		_ => ("turns", tr!("phone.notices.turn_finished"), false),
	};
	NotificationChannel { id: String::from(id), name: String::from(name), urgent }
}

/// The notifications session `s`'s inbox entries numbered `from` up post
/// ([`posts_here`]; Tern `active` or not, `pushed` what each host pushes to
/// this phone by itself), oldest first, skipping a repeat that says the same
/// as the last `posted` for its pane.
///
/// Only one sure to fit that [`says_all`] of an approval has its buttons, and
/// then says the request alone: "Waiting for you" before it would take most of
/// the one line Android's heads-up has for both. Android also leaves the
/// buttons out where that line cuts the request.
fn due(
	s: &Session,
	from: u64,
	active: bool,
	pushed: &[(HostId, Pushes)],
	posted: &mut HashMap<u64, Posted>,
) -> Vec<Notification> {
	let pushes = |e: &Entry| {
		// A host pushes what its programs say, not that one asks for a password.
		if e.kind() == Kind::PasswordWait {
			return Pushes::default();
		}
		let host = host_of(e.pane);
		pushed
			.iter()
			.find(|(of, _)| *of == host)
			.map_or_default(|(_, its)| *its)
	};
	s.inbox
		.entries()
		.iter()
		.rev()
		.filter(|e| e.seq >= from && posts_here(e.alert, active, &s.settings.agents, pushes(e)))
		.filter_map(|e| Some((e, notification(s, e)?)))
		.filter_map(|(e, mut n)| {
			let asked = approval(s, e.pane);
			let request = notice_request(&n.body);
			let offer = offer(&n, &n.body, request, asked.clone());
			let heads = (n.title.clone(), n.subtitle.clone());
			if let Some(last) = posted
				.get(&e.pane)
				.filter(|last| last.first == e.first && last.body == n.body)
			{
				// The same words may stand for another request, and buttons go with
				// the title and session they were posted under.
				let same = last.asked == asked;
				let buttons = last.offer.is_some() || offer.is_some();
				let stands = if same {
					last.answered || last.heads == heads
				} else {
					!buttons && !last.answered && last.heads == heads
				};
				if stands {
					return None;
				}
				// The request itself is no news.
				n.silent = same;
			}
			let body = if let Some(offer) = &offer {
				n.actions = offer.actions();
				let request = request.to_owned();
				std::mem::replace(&mut n.body, request)
			} else {
				n.body.clone()
			};
			posted.insert(e.pane, Posted {
				first: e.first,
				heads,
				body,
				asked,
				offer,
				answered: false,
			});
			Some(n)
		})
		.collect()
}

/// Whether session `s`'s inbox entries numbered `from` up hold one that
/// [`calls`] and says something not `heard` of it yet; notes what they say.
fn news(s: &Session, from: u64, heard: &mut HashMap<u64, String>) -> bool {
	let entries = s.inbox.entries();
	heard.retain(|first, _| entries.iter().any(|e| e.first == *first));
	let mut news = false;
	for e in entries {
		if e.seq < from || !calls(e.alert, &s.settings.agents) {
			continue;
		}
		let Some(row) = Row::of(s, e) else {
			continue;
		};
		let body = body(e, &row);
		if heard.get(&e.first) != Some(&body) {
			heard.insert(e.first, body);
			news = true;
		}
	}
	news
}

/// Whether `alert` about a pane posts a system notification from this
/// window.
///
/// It does when it [`posts`] at all and the pane's host does not push it to
/// this phone by itself (`pushed`), in which case the push is the one
/// notification.
pub const fn posts_here(
	alert: Alert,
	active: bool,
	agents: &AgentSettings,
	pushed: Pushes,
) -> bool {
	posts(alert, active, agents) && !pushed.covers(alert)
}

/// Whether `alert` posts a system notification: when it [`calls`], and
/// never while Tern is the `active` app.
pub const fn posts(alert: Alert, active: bool, agents: &AgentSettings) -> bool {
	!active && calls(alert, agents)
}

/// Whether the settings have `alert` call for the user: a program waiting
/// on you when Needs attention is on, one saying its turn finished or failed
/// when Turn finished is on. A bell, a long command finishing and a program
/// exiting never do.
const fn calls(alert: Alert, agents: &AgentSettings) -> bool {
	match alert {
		Alert::Waiting => agents.notify_needs_attention,
		Alert::Finished | Alert::Failed => agents.notify_turn_finished,
		Alert::Bell | Alert::Done(_) | Alert::Exited(_) => false,
	}
}

/// A click on notification `id` (on its `action` button, if any).
///
/// An approval's answer goes to its program and the outcome replaces the
/// notification, when the notification is this window's own
/// ([`own_answer`]). An answer refused on a phone behind other apps posts the
/// pane's request again ([`repost`]); anything else brings Tern forward, this
/// window in front, on that pane. False for another notification.
pub fn clicked(app: &mut Tern, id: &str, action: Option<&str>) -> bool {
	let Some(pane) = pane_of(id) else {
		return false;
	};
	if let Some(action) = action.filter(|&action| action != NotificationAction::OPEN) {
		if let Some(answer) = own_answer(app, pane, action) {
			say_outcome(app, pane, answer);
			return true;
		}
		// Only a phone tells its phases.
		if matches!(app.notices.phase, Some(AppPhase::Inactive | AppPhase::Background)) {
			repost(app, pane);
			return true;
		}
	}
	bring_forward(app, Some(pane));
	true
}

/// Whether the window is a phone's.
const fn on_phone(app: &Tern) -> bool {
	app.notices.phase.is_some() || super::phone::client(app)
}

/// Shows what pane `pane`'s program waits with now, after a phone behind other
/// apps refused a press on the pane's notification: the system or the platform
/// takes a pressed post down, and Tern cannot come forward to show the request.
///
/// It posts without a sound, with buttons by the same rules as the first post
/// ([`offer`]). A request with buttons that is no longer asked takes its
/// notification down and is news when asked again, one without is posted as it
/// was, and an answer's outcome is left alone. While Tern has no screen to read
/// the request from (its host is lost, or the pane is only an outline), it is
/// posted as it was, without buttons. A pane this process posted nothing about
/// is left alone too: after a relaunch Tern does not know what the program
/// asks.
fn repost(app: &mut Tern, pane: u64) {
	if !app.notices.shown.contains(&pane) {
		return;
	}
	let Some(last) = app
		.notices
		.posted
		.get_mut(&pane)
		.filter(|last| !last.answered)
	else {
		return;
	};
	let screen = app
		.session
		.pane(pane)
		.and_then(|p| p.term.as_ref().or(p.ended.as_ref()))
		.map(Terminal::screen)
		.filter(|screen| !screen.is_outline());
	let asked = screen.and_then(|screen| attention::prompt(screen, ""));
	if screen.is_some() && asked.is_none() && last.offer.is_some() {
		app.system.remove_notification(&id(pane));
		app.notices.posted.remove(&pane);
		app.notices.shown.retain(|&shown| shown != pane);
		return;
	}
	let posted = app
		.session
		.inbox
		.entries()
		.iter()
		.find(|e| e.pane == pane && e.first == last.first)
		.and_then(|e| notification(&app.session, e));
	let Some(mut n) = posted else {
		return;
	};
	n.silent = true;
	last.heads = (n.title.clone(), n.subtitle.clone());
	if let Some(asked) = asked {
		n.body = attention::shown(
			asked
				.detail
				.as_ref()
				.map_or_else(|| asked.text.clone(), |detail| format!("{} {detail}", asked.text)),
		);
		let approval = Some(asked).filter(Prompt::is_tool_approval);
		last.asked.clone_from(&approval);
		let same = last
			.offer
			.as_ref()
			.is_some_and(|last| Some(&last.prompt) == approval.as_ref());
		if !same {
			// So the next request is no repeat of one no longer shown.
			last.body.clone_from(&n.body);
		}
		// The same request keeps its buttons, since one may be pressed already,
		// but not under a title or session that changed to one that may wrap.
		if !same || !attention::heads_fit(&n.title, n.subtitle.as_deref()) {
			last.offer = offer(&n, &n.body, &n.body, approval);
		}
		if let Some(offer) = &last.offer {
			n.actions = offer.actions();
		}
	} else {
		last.offer = None;
		n.body.clone_from(&last.body);
	}
	app.system.notify(n);
}

/// The buttons notification `n` gets for approval `asked`, when it says
/// `body`, of which `request` is what the program waits with: only when its
/// title and session keep to a line each, the request to two, it says all of
/// the approval ([`says_all`]), and the buttons' labels fit
/// ([`attention::buttons_fit`]).
fn offer(n: &Notification, body: &str, request: &str, asked: Option<Prompt>) -> Option<Offer> {
	let fits =
		attention::heads_fit(&n.title, n.subtitle.as_deref()) && attention::in_two_lines(request);
	asked
		.filter(|asked| fits && says_all(body, asked))
		.and_then(|prompt| Some(Offer { prompt, post: format!("{:x}", crate::random()?) }))
		.filter(|offer| labels_fit(&offer.actions()))
}

/// Gives the pane's approval the answer of button `action` on a notification
/// about pane `pane` with the local id: only when the notification is the last
/// this window posted ([`Offer::post`]) and the pane still asks exactly what
/// its buttons were posted for, as [`crate::needs::deliver`] checks. The answer
/// that went, if any.
///
/// The system may deliver a press on a notification after a newer one took its
/// place, which has the same id.
///
/// On a desktop nothing else posts under Tern's name. A phone
/// also shows what a push service delivers, and a remote push chooses its
/// own identifier (APNs' collapse id), so the id proves nothing: there a
/// button answers only for a pane this process posted a notification about
/// since the app last was active ([`Notices::shown`]). Any other press
/// answers nothing. That includes an app the system ended and relaunched for
/// the button: nothing is remembered then, and a fresh launch has no session
/// state to answer from.
fn own_answer(app: &mut Tern, pane: u64, action: &str) -> Option<Answer> {
	if on_phone(app) && !app.notices.shown.contains(&pane) {
		return None;
	}
	let last = app.notices.posted.get_mut(&pane)?;
	let offer = last.offer.as_ref()?;
	let (answer, post) = action.rsplit_once(':')?;
	let answer = Answer::of(answer).filter(|_| post == offer.post)?;
	let read = |screen: &Screen| attention::prompt(screen, "");
	if !crate::needs::deliver(&mut app.session, pane, &offer.prompt, answer, read) {
		return None;
	}
	last.answered = true;
	last.offer = None;
	Some(answer)
}

/// Whether a notification saying `body` says all of what allowing `asked`
/// agrees to. Both have what hides marked, the approval also the joiners
/// [`notice_body`] leaves to spelling: with one of those it is answered in
/// Tern.
fn says_all(body: &str, asked: &Prompt) -> bool {
	// The question ends it, but for its detail: inside another one it is not
	// what was read.
	let said = asked
		.detail
		.as_ref()
		.map_or(Some(body), |detail| body.strip_suffix(detail.as_str()));
	asked.answers_on_lock_screen()
		&& said
			.and_then(|said| said.trim_end().strip_suffix(asked.text.as_str()))
			.is_some_and(|before| before.is_empty() || before.ends_with(": "))
}

/// Brings Tern forward, this window in front.
///
/// On pane `pane` when it names one the window holds (switching tab and
/// session): what a click on a notification about it does, posted here or
/// pushed by the pane's host (`super::push`), and the tray's Open Tern and
/// waiting panes ([`super::windows::tray_asked`]). Without one, where its
/// session is: what a tap on a host's live surface does when none of the
/// host's panes waits on the user.
///
/// It takes no button, so a pushed notification cannot answer an approval:
/// what arrives by push is whatever the push gateway sent, and only a
/// notification this window posted itself ([`clicked`]) shows buttons the
/// user was offered by the program.
pub fn bring_forward(app: &mut Tern, pane: Option<u64>) {
	app.system.activate_app();
	app.notices.raise = true;
	if let Some(pane) = pane.filter(|&pane| app.session.pane(pane).is_some()) {
		app.session.focus(pane);
	}
	app.render();
}

/// Whether a click asked for this window to come to the front since the
/// last call.
pub fn take_raise(app: &mut Tern) -> bool {
	std::mem::take(&mut app.notices.raise)
}

/// What a notification says of entry `e`, shown as `row`: of a password
/// prompt its line alone, which says already that it waits.
fn body(e: &Entry, row: &Row) -> String {
	if e.kind() == Kind::PasswordWait {
		row.detail.clone()
	} else {
		notice_body(row.alert, &row.label, &row.detail)
	}
}

/// The notification for entry `e`, without buttons; `None` once its pane is
/// gone.
fn notification(s: &Session, e: &Entry) -> Option<Notification> {
	let row = Row::of(s, e)?;
	let body = body(e, &row);
	let session = s
		.pane_tab(row.pane)
		.map(|t| t.space)
		.filter(|&space| space != s.space)
		.and_then(|space| s.space_of(space))
		.map(|sp| notice_words(row.alert, sp.name.clone()));
	Some(Notification {
		id: id(row.pane),
		title: notice_words(row.alert, row.label),
		subtitle: session,
		body,
		channel: Some(channel(row.alert)),
		..Notification::default()
	})
}

impl Answer {
	/// What the notification says once answered.
	fn outcome(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Once | Self::Option(_) => tr!("phone.notices.allowed_once"),
			Self::Session => tr!("phone.notices.allowed_for_this_session"),
			Self::Deny => tr!("phone.notices.denied"),
		}
	}
}

impl Offer {
	/// The notification's buttons for it, as [`own_answer`] reads them. The
	/// answers that let the program go on need the device unlocked; denying and
	/// opening Tern do not. Open in Tern, which a click on the notification does
	/// too, leaves where the labels do not fit beside it.
	fn actions(&self) -> Vec<NotificationAction> {
		let action =
			|answer: Answer, label: std::borrow::Cow<'static, str>, unlock| NotificationAction {
				id: format!("{}:{}", answer.as_str(), self.post),
				label: label.into_owned(),
				unlock,
			};
		let mut out = vec![action(Answer::Once, tr!("phone.notices.allow_once"), true)];
		if self.prompt.scopes {
			out.push(action(Answer::Session, tr!("phone.notices.session"), true));
		}
		out.push(action(Answer::Deny, tr!("phone.notices.deny"), false));
		out.push(NotificationAction {
			id:     String::from(NotificationAction::OPEN),
			label:  tr!("phone.notices.open_in_tern").into_owned(),
			unlock: false,
		});
		if !labels_fit(&out) {
			out.pop();
		}
		out
	}
}

/// Whether the labels of the buttons `actions` fit beside each other.
fn labels_fit(actions: &[NotificationAction]) -> bool {
	let labels: Vec<&str> = actions.iter().map(|action| &*action.label).collect();
	attention::buttons_fit(&labels)
}

/// The approval pane `pane`'s program waits on, if it asks one
/// ([`attention::prompt`]).
fn approval(s: &Session, pane: u64) -> Option<Prompt> {
	attention::prompt(s.pane(pane)?.term.as_ref()?.screen(), "").filter(Prompt::is_tool_approval)
}

/// Puts what `answer` did in place of pane `pane`'s notification.
fn say_outcome(app: &mut Tern, pane: u64, answer: Answer) {
	let label = app
		.session
		.pane(pane)
		.map_or_default(|p| notice_words(Alert::Waiting, p.label()));
	let body = if answer == Answer::Deny {
		String::from(answer.outcome())
	} else {
		tr!("phone.notices.approval_continues", outcome = answer.outcome(), label = &label)
	};
	app.system.notify(Notification {
		id: id(pane),
		title: label,
		body,
		silent: true,
		channel: Some(channel(Alert::Waiting)),
		..Notification::default()
	});
	app.render();
}

/// Pane `pane`'s notification id.
fn id(pane: u64) -> String {
	format!("{PREFIX}{pane}")
}

/// The pane notification `id` is about.
fn pane_of(id: &str) -> Option<u64> {
	id.strip_prefix(PREFIX)?.parse().ok()
}

/// Allow once pressed on the last notification posted for pane `pane`, or, when
/// that has no such button, on one a push chose the id of.
#[cfg(test)]
pub(super) fn pressed(app: &mut Tern, pane: u64) -> bool {
	let offer = app
		.notices
		.posted
		.get(&pane)
		.and_then(|last| last.offer.as_ref());
	let button =
		offer.map_or_else(|| String::from("allow-once"), |offer| offer.actions().swap_remove(0).id);
	clicked(app, &id(pane), Some(&button))
}

#[cfg(test)]
mod tests {
	use stencil_platform::HostError;
	use stencil_window::system::{Call, HasSystem as _, SystemEvent};

	use super::*;

	fn agents(needs_attention: bool, turn_finished: bool) -> AgentSettings {
		AgentSettings {
			notify_needs_attention: needs_attention,
			notify_turn_finished: turn_finished,
			..AgentSettings::default()
		}
	}

	#[test]
	fn waiting_posts_only_in_the_background_with_needs_attention_on() {
		let on = agents(true, false);
		let off = agents(false, true);
		assert!(posts(Alert::Waiting, false, &on));
		assert!(!posts(Alert::Waiting, true, &on), "never while Tern is active");
		assert!(!posts(Alert::Waiting, false, &off));
		assert!(!posts(Alert::Waiting, true, &off));
	}

	#[test]
	fn a_finished_turn_posts_only_in_the_background_with_turn_finished_on() {
		let on = agents(false, true);
		let off = agents(true, false);
		for alert in [Alert::Finished, Alert::Failed] {
			assert!(posts(alert, false, &on), "{alert:?}");
			assert!(!posts(alert, true, &on), "{alert:?} never while Tern is active");
			assert!(!posts(alert, false, &off), "{alert:?}");
			assert!(!posts(alert, true, &off), "{alert:?}");
		}
	}

	#[test]
	fn defaults_post_waiting_but_not_finished_turns() {
		let defaults = AgentSettings::default();
		assert!(posts(Alert::Waiting, false, &defaults));
		assert!(!posts(Alert::Finished, false, &defaults));
		assert!(!posts(Alert::Failed, false, &defaults));
	}

	#[test]
	fn bells_commands_and_exits_never_post() {
		let all = agents(true, true);
		for alert in [Alert::Bell, Alert::Done(0), Alert::Done(1), Alert::Exited(130)] {
			assert!(!posts(alert, false, &all), "{alert:?}");
		}
	}

	/// A session whose shells never start (no wake).
	fn session(agents: AgentSettings) -> Session {
		let settings = crate::settings::Settings { agents, ..Default::default() };
		Session::new(settings, std::env::temp_dir(), true)
	}

	#[test]
	fn a_pane_waiting_out_of_sight_posts_under_its_session_unless_tern_is_active() {
		let mut s = session(AgentSettings::default());
		let home = s.space;
		s.new_space(Some(String::from("api")));
		let pane = s.focus_id().expect("a pane");
		let label = s
			.pane(pane)
			.map(crate::session::Pane::label)
			.expect("its label");
		// Back in the first session: the pane's is another one.
		s.switch_space(home);
		assert_ne!(s.focus_id(), Some(pane));
		let from = s.inbox.next();
		s.record(pane, Alert::Waiting, String::from("Allow edit?"));
		assert_eq!(due(&s, from, false, &[], &mut HashMap::new()), [Notification {
			id: format!("pane:{pane}"),
			title: label,
			subtitle: Some(String::from("api")),
			body: String::from("Waiting for you: Allow edit?"),
			channel: Some(NotificationChannel {
				id:     String::from("needs-you"),
				name:   String::from("Needs you"),
				urgent: true,
			}),
			..Notification::default()
		}]);
		assert!(
			due(&s, from, true, &[], &mut HashMap::new()).is_empty(),
			"never while Tern is active"
		);
		assert!(
			due(&s, s.inbox.next(), false, &[], &mut HashMap::new()).is_empty(),
			"each entry posts once"
		);
	}

	#[test]
	fn a_session_icon_the_system_cannot_draw_is_left_out() {
		let mut s = session(agents(true, true));
		let pane = s.focus_id().expect("a pane");
		let p = s.pane_mut(pane).expect("the pane");
		p.title = String::from("\u{f0e7} BUN: Fix CPU");
		// What a turn that ends without a message records.
		let label = p.label();
		let from = s.inbox.next();
		s.record(pane, Alert::Finished, label);
		let posted = due(&s, from, false, &[], &mut HashMap::new());
		let shown: Vec<_> = posted
			.iter()
			.map(|n| (n.title.as_str(), n.body.as_str()))
			.collect();
		assert_eq!(shown, [("BUN: Fix CPU", "Finished")]);
	}

	#[test]
	fn what_waits_marks_what_hides_in_its_title_and_session() {
		let mut s = session(AgentSettings::default());
		let home = s.space;
		s.new_space(Some(String::from("a\u{200b}pi")));
		let pane = s.focus_id().expect("a pane");
		s.pane_mut(pane).expect("the pane").title = String::from("o\u{202e}mp");
		// Back in the first session: the pane's is another one.
		s.switch_space(home);
		let from = s.inbox.next();
		s.record(pane, Alert::Waiting, String::from("Allow edit?"));
		let posted = due(&s, from, false, &[], &mut HashMap::new());
		assert_eq!(posted[0].title, "o<U+202E>mp");
		assert_eq!(posted[0].subtitle.as_deref(), Some("a<U+200B>pi"));
	}

	#[test]
	fn a_repeated_alert_posts_once_until_its_entry_is_cleared() {
		let mut s = session(AgentSettings::default());
		let pane = s.focus_id().expect("a pane");
		let mut posted = HashMap::new();
		let mut record = |s: &mut Session, alert, text: &str| {
			let from = s.inbox.next();
			s.record(pane, alert, String::from(text));
			due(s, from, false, &[], &mut posted).len()
		};
		assert_eq!(record(&mut s, Alert::Waiting, "Allow edit?"), 1);
		assert_eq!(record(&mut s, Alert::Waiting, "Allow edit?"), 0, "a repeat stays quiet");
		assert_eq!(record(&mut s, Alert::Waiting, "Allow write?"), 1, "a different one posts");
		assert!(s.inbox.clear_pane(pane));
		assert_eq!(record(&mut s, Alert::Waiting, "Allow write?"), 1, "posts again once cleared");
	}

	#[test]
	fn a_phone_follows_its_phase_and_a_desktop_its_focus() {
		assert!(active(None, true), "a desktop window with focus");
		assert!(!active(None, false));
		assert!(active(Some(AppPhase::Active), false));
		for phase in [AppPhase::Inactive, AppPhase::Background] {
			assert!(!active(Some(phase), true), "{phase:?}: the one window keeps its focus");
		}
	}

	#[test]
	fn a_phone_posts_in_the_background_and_clears_what_is_seen_on_return() {
		let mut s = session(AgentSettings::default());
		let first = s.focus_id().expect("a pane");
		s.new_space(Some(String::from("api")));
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		mount(&mut app);
		phase(&mut app, AppPhase::Active);
		app.session
			.record(first, Alert::Waiting, String::from("Allow edit?"));
		sync(&mut app);
		assert!(app.notices.shown.is_empty(), "nothing posts while the app is active");
		phase(&mut app, AppPhase::Background);
		app.session
			.record(first, Alert::Waiting, String::from("Allow push?"));
		sync(&mut app);
		assert_eq!(app.notices.shown, [first], "the window's focus does not hold it back");
		phase(&mut app, AppPhase::Active);
		assert_eq!(app.notices.shown, [first], "its pane is still out of sight");
		phase(&mut app, AppPhase::Background);
		app.session.focus(first);
		phase(&mut app, AppPhase::Active);
		assert!(app.notices.shown.is_empty(), "seen: its notification is removed");
	}

	#[cfg(native)]
	#[test]
	fn a_phone_asks_ahead_once_a_remote_host_is_connected_with_needs_attention_on() {
		let mut s = session(AgentSettings::default());
		assert!(!asks_ahead(&s.settings.agents, s.hosts()), "this machine alone");
		let host = s.stage_host("me@devbox").expect("a host");
		assert!(!asks_ahead(&s.settings.agents, s.hosts()), "still connecting");
		s.set_host_state(host, HostState::Connected);
		assert!(asks_ahead(&s.settings.agents, s.hosts()));
		s.settings.agents.notify_needs_attention = false;
		assert!(!asks_ahead(&s.settings.agents, s.hosts()));
		s.settings.agents.notify_turn_finished = true;
		assert!(asks_ahead(&s.settings.agents, s.hosts()), "a finished turn calls for the user too");
	}

	#[test]
	fn the_answers_that_let_a_program_go_on_need_the_device_unlocked() {
		let make = |scopes| Offer {
			prompt: Prompt {
				kind: attention::AskKind::Permission,
				text: String::from("Allow?"),
				short: String::from("Allow?"),
				detail: None,
				options: Vec::new(),
				scopes,
				whole: true,
				request: attention::Request::default(),
				action: attention::PromptAction::ToolApproval {
					surface: String::from("s:1"),
					node: String::from("n"),
					scopes,
				},
			},
			post:   String::from("7f"),
		};
		let asked = make(true);
		let flags: Vec<_> = asked
			.actions()
			.into_iter()
			.map(|a| (a.id, a.unlock))
			.collect();
		assert_eq!(flags[..3], [
			(String::from("allow-once:7f"), true),
			(String::from("allow-session:7f"), true),
			(String::from("deny:7f"), false),
		]);
		let open = (String::from("open"), false);
		assert!(flags[3..].iter().all(|flag| *flag == open), "it may leave for room: {flags:?}");
		// Beside Deny, Android's one line of buttons has 24 columns for them.
		let labels: String = asked
			.actions()
			.into_iter()
			.filter(|a| a.unlock)
			.map(|a| a.label)
			.collect();
		assert!(attention::fits(&labels, 24), "{labels}");
		let plain = make(false);
		let ids: Vec<_> = plain.actions().into_iter().map(|a| a.id).collect();
		assert_eq!(ids[..2], ["allow-once:7f", "deny:7f"]);
	}

	#[cfg(target_os = "linux")]
	#[test]
	fn a_notification_has_only_buttons_whose_translated_labels_fit() {
		let offered = |language: &str, scopes: bool| {
			let mut s = session(agents(true, false));
			let pane = s.focus_id().expect("a pane");
			let mut screen = Screen::with_config(80, 24, stencil_term::Config {
				surfaces: true,
				..stencil_term::Config::default()
			});
			let (confirm, ask) = if scopes {
				("scopes", r#"{"scopes":[{"id":"once"},{"id":"session"}]}"#)
			} else {
				("card", r#"{"always":false}"#)
			};
			let add = format!(
				r#"["add","t","s1",null,{{"id":"t","k":"tool","p":{{"title":"Bash","target":"ls","status":"ask","confirm":"{confirm}","ask":{ask}}}}}]"#
			);
			let open = r#"{"id":"s1","mode":"inline"}"#;
			let frame = format!(r#"{{"sf":"s1","s":1,"ops":[{add}]}}"#);
			for (verb, body) in [("o", open), ("f", &*frame)] {
				screen.feed(format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
			}
			let asked = attention::prompt(&screen, "");
			s.pane_mut(pane).expect("the pane").title = String::from("omp");
			s.record(pane, Alert::Waiting, String::from("Bash ls?"));
			let n = notification(&s, &s.inbox.entries()[0]).expect("its pane is there");
			let locale = stencil_i18n::Locale::parse(language).expect("a language");
			stencil_i18n::with_locale(locale, || {
				let buttons =
					offer(&n, "Bash ls?", "Bash ls?", asked).map_or_default(|offer| offer.actions());
				(
					buttons.len(),
					buttons
						.last()
						.is_some_and(|b| b.id == NotificationAction::OPEN),
				)
			})
		};
		assert_eq!(offered("en", false), (3, true));
		assert_eq!(offered("en", true), (3, false), "Open in Tern leaves first");
		assert_eq!(offered("de", false), (2, false));
		assert_eq!(offered("de", true), (0, false), "Einmal erlauben is cut beside two others");
		assert_eq!(offered("it", false), (0, false), "Consentire una sola volta");
	}

	#[test]
	fn a_finished_turn_posts_only_once_asked_for() {
		let mut s = session(AgentSettings::default());
		let pane = s.focus_id().expect("a pane");
		let from = s.inbox.next();
		s.record(pane, Alert::Finished, String::from("Refactored the parser"));
		assert!(due(&s, from, false, &[], &mut HashMap::new()).is_empty(), "off by default");
		s.settings.agents.notify_turn_finished = true;
		let posted = due(&s, from, false, &[], &mut HashMap::new());
		assert_eq!(posted.len(), 1);
		assert_eq!(posted[0].body, "Finished: Refactored the parser");
		assert_eq!(posted[0].subtitle, None, "the pane is in the current session");
	}

	#[test]
	fn what_a_host_pushes_is_not_posted_again() {
		let all = agents(true, true);
		let none = Pushes::default();
		let needs = Pushes { needs: true, turns: false };
		let both = Pushes { needs: true, turns: true };
		assert!(posts_here(Alert::Waiting, false, &all, none), "a desktop, or no grant");
		assert!(!posts_here(Alert::Waiting, false, &all, needs), "the host pushes its waits");
		for alert in [Alert::Finished, Alert::Failed] {
			assert!(posts_here(alert, false, &all, needs), "{alert:?}: its grant leaves turns out");
			assert!(!posts_here(alert, false, &all, both), "{alert:?}");
			assert!(!posts_here(alert, true, &all, none), "{alert:?} never while Tern is active");
		}
		assert!(!posts_here(Alert::Waiting, false, &agents(false, true), none), "the setting is off");
	}

	#[cfg(native)]
	#[test]
	fn a_pane_posts_here_only_for_what_its_host_does_not_push() {
		let mut s = session(agents(true, true));
		let home = s.space;
		let local = s.focus_id().expect("a pane");
		let host = s.stage_host("me@devbox").expect("a host");
		s.new_space_on(host, None);
		let remote = s
			.panes
			.iter()
			.find(|pane| host_of(pane.id) == host)
			.map(|pane| pane.id)
			.expect("a pane on the host");
		// A session of its own in front: neither pane is in sight.
		s.switch_space(home);
		s.new_space(Some(String::from("api")));
		let ids = |posted: Vec<Notification>| posted.into_iter().map(|n| n.id).collect::<Vec<_>>();
		let (here, there) = (format!("pane:{local}"), format!("pane:{remote}"));

		let from = s.inbox.next();
		s.record(remote, Alert::Waiting, String::from("Allow edit?"));
		s.record(local, Alert::Waiting, String::from("Allow push?"));
		assert_eq!(
			ids(due(&s, from, false, &[], &mut HashMap::new())),
			[there.clone(), here.clone()],
			"no grant"
		);
		let needs = [(host, Pushes { needs: true, turns: false })];
		assert_eq!(
			ids(due(&s, from, false, &needs, &mut HashMap::new())),
			[here],
			"the host's wait is its push's"
		);

		let from = s.inbox.next();
		s.record(remote, Alert::Finished, String::from("Refactored the parser"));
		assert_eq!(
			ids(due(&s, from, false, &needs, &mut HashMap::new())),
			[there],
			"its grant leaves turns out"
		);
		let both = [(host, Pushes { needs: true, turns: true })];
		assert!(
			due(&s, from, false, &both, &mut HashMap::new()).is_empty(),
			"the host pushes its turns too"
		);
	}

	#[test]
	fn a_blocked_notification_or_sound_does_not_raise_a_toast_but_a_failed_link_still_does() {
		let mut app = Tern::new(session(AgentSettings::default()));
		let refused = |call| SystemEvent::Failed {
			call,
			error: HostError::Failed(String::from("blocked by system settings")),
		};
		app.system_event(&refused(Call::Notify(String::from("pane:1"))));
		app.system_event(&refused(Call::PlaySound(CHIME.0)));
		assert!(app.ui.query_all(".toast").expect("toasts").is_empty());
		app.system_event(&refused(Call::OpenUrl(String::from("https://example.org"))));
		assert_eq!(app.ui.query_all(".toast").expect("toasts").len(), 1);
	}

	#[test]
	fn a_click_brings_the_window_forward_on_its_pane() {
		let mut s = session(AgentSettings::default());
		let first = s.focus_id().expect("a pane");
		s.new_space(Some(String::from("api")));
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		assert_ne!(app.session.focus_id(), Some(first));
		assert!(clicked(&mut app, &id(first), None));
		assert_eq!(app.session.focus_id(), Some(first), "the pane's session and tab come back");
		assert!(take_raise(&mut app), "the window comes to the front");
		assert!(!take_raise(&mut app), "once");
		assert!(!clicked(&mut app, super::super::carly::NOTIFICATION, None), "Carly's is hers");
		assert!(!take_raise(&mut app));
	}

	#[cfg(native)]
	#[test]
	fn a_plugins_notification_replaces_its_namesake_and_a_click_opens_its_block() {
		let mut s = session(AgentSettings::default());
		let block = s.focus_id().expect("a pane");
		s.new_space(Some(String::from("api")));
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.notices.phase = Some(stencil_platform::AppPhase::Background);
		let notice = |pane| PluginNotice {
			id: String::from("agent-3"),
			title: String::from("agent-3"),
			pane,
			..PluginNotice::default()
		};
		assert!(post_for_plugin(&mut app, "simul", notice(None)), "Tern is in the background");
		assert!(post_for_plugin(&mut app, "simul", notice(Some(block))));
		assert_eq!(app.notices.plugins, [(String::from("plugin:simul:agent-3"), Some(block))]);
		assert!(!plugin_clicked(&mut app, &id(block)), "an agent's is not a plugin's");
		assert!(plugin_clicked(&mut app, "plugin:simul:agent-3"));
		assert_eq!(app.session.focus_id(), Some(block), "its block's session and tab come back");
		assert!(take_raise(&mut app));
		assert!(app.notices.plugins.is_empty(), "a click uses it up");
		post_for_plugin(&mut app, "simul", notice(Some(block)));
		remove_for_plugin(&mut app, "simul", "agent-3");
		assert!(app.notices.plugins.is_empty());
	}
}
