//! Hosts, the root page of the phone (`#tn-ph-hosts`).
//!
//! Every computer this
//! phone reaches, each row with its status in it (connected, reconnecting,
//! offline) and its sessions and tabs; a tap opens its Home (the drawer, on
//! its sessions), a swipe left offers Update and Disconnect (Disconnect
//! says its tabs keep running there), and a long press offers the same
//! and its notices switch. Then the saved hosts not connected now and the
//! hosts your hosts' machines saved and share, a tap connecting each.
//! Under them: Connect a computer (scan its code) and Add a host by
//! address; then New session and Settings. The drawer's host card and the
//! welcome's `‹ Hosts` open it; it covers the window until a host is
//! chosen (Esc or Android Back go to the current host's Home).

use stencil_i18n::tr;
use stencil_ui::{Document, Key, NodeId, PointerButton, ui};
use tern_icons::Icon;

use super::{
	Tern,
	commands::Command,
	hosts,
	phone_sheet::{self, Row, Spec},
	phone_swipe::{self, Act},
	touch::{self, Haptic},
};
use crate::session::hosts::{HostId, HostKind, HostState};

/// The Hosts page (a field of the phone shell).
#[derive(Default)]
pub struct Page {
	/// `#tn-ph-hosts`.
	root:  NodeId,
	/// It shows.
	open:  bool,
	/// The last launch ended while it restored: this one restored nothing,
	/// and the page says so until a host is opened, once for the launch.
	early: bool,
	/// The page is still to open for that.
	due:   bool,
	/// The palette opened for that in a wide window, and still shows.
	pick:  bool,
	/// The computers being paired with, until each was reached or not.
	#[cfg(native)]
	pairs: Vec<HostId>,
}

/// The page's inputs, including changes to an offer under the same address.
#[derive(Default, PartialEq, Eq)]
struct Listing {
	/// Why no host was reopened ([`Page::early`]).
	early:  bool,
	hosts:  Vec<Item>,
	#[cfg(native)]
	saved:  Vec<OfferRow>,
	#[cfg(native)]
	shared: Vec<OfferRow>,
}

/// A host as the page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
	/// Its id.
	id:      HostId,
	/// Its name.
	name:    String,
	/// Where it is (`this computer`, its address).
	place:   String,
	/// Whom you act as there.
	user:    Option<String>,
	/// Its sessions and tabs.
	counts:  (usize, usize),
	/// Its status: words and tone.
	status:  (String, &'static str),
	/// The window shows it.
	current: bool,
	/// It is another machine (Update and Disconnect apply).
	remote:  bool,
	/// How many hosts its machine shares (the page lists those not saved
	/// here).
	shares:  usize,
	/// It was refused for presenting another key than the pinned one (Trust
	/// new key… applies).
	changed: bool,
}

/// A host the page offers to connect to: saved here, or saved and shared by
/// a host's machine.
#[cfg(native)]
#[derive(Clone, PartialEq, Eq)]
enum Offer {
	/// Saved here, not in the window.
	Saved(crate::daemon::remote::HostSpec),
	/// Shared by a host's machine.
	Shared(crate::session::hosts::Offered),
}

/// One row under a section offering a host to connect to.
#[cfg(native)]
#[derive(PartialEq, Eq)]
struct OfferRow {
	/// Its address (its key, and the line under its name).
	address: String,
	/// Its name.
	name:    String,
	/// What its status line says.
	status:  String,
	/// What a tap connects to.
	offer:   Offer,
}

/// Mounts the hidden page into `<body>`.
pub fn mount(app: &mut Tern) {
	let ui = &mut app.ui;
	let body = ui.body();
	app.phone_ui.bar.hosts.root = ui!(retain ui, body =>
		<section id="tn-ph-hosts" role="dialog" aria-modal="true" aria-labelledby="tn-ph-hosts-t"
			tabindex="-1" hidden on:keydown={|doc, ev| {
				if ev.key == Some(Key::Escape) {
					ev.prevent();
					ev.stop();
					crate::view::defer(doc, |app| {
						let id = app.session.current_host();
						choose(app, id);
					});
				}
			}}/>
	);
	render(ui, app.phone_ui.bar.hosts.root, &Listing::default());
}

/// The shell and its section slots are retained together. A row is keyed
/// inside its own section so its gesture stays with the same host.
fn render(ui: &mut Document, root: NodeId, list: &Listing) {
	let here = list.hosts.iter().find(|h| h.current).map_or_else(
		|| tr!("phone.hosts.this_host").into_owned(),
		|h| tr!("phone.hosts.on_host", host = &h.name),
	);
	#[cfg(native)]
	let (saved, shared) = (!list.saved.is_empty(), !list.shared.is_empty());
	#[cfg(wasm)]
	let (saved, shared) = (false, false);
	let mut hosts_group = None;
	let mut saved_group: Option<NodeId> = None;
	let mut shared_group: Option<NodeId> = None;
	ui!(patch ui, root =>
		<section>
			<header class="hp-top">
				<button class="icon-btn hp-gear tp-press tp-btn" aria-label={tr!("phone.hosts.settings")} title={tr!("phone.hosts.settings")}
					on:click={|doc, _| crate::view::defer(doc, |app| {
						close(app);
						super::prefs::open(app, None);
					})}><i:gear/></button>
			</header>
			<div class="hp-body">
				<h1 id="tn-ph-hosts-t" class="hp-t">{tr!("phone.hosts.hosts")}</h1>
				if list.early {
					<p class="hp-early" role="status">{tr!("phone.hosts.ended_early")}</p>
				}
				<div class="hp-list">
					if !list.hosts.is_empty() {
						<h3 class="ps-section">{tr!("phone.hosts.your_computers")}</h3>
						<div class="ps-group hp-group" role="list" aria-label={tr!("phone.hosts.your_computers")}
							ref={&mut hosts_group}/>
					}
					if saved {
						<h3 class="ps-section">{tr!("phone.hosts.saved")}</h3>
						<div class="ps-group hp-group" role="list" aria-label={tr!("phone.hosts.saved")}
							ref={&mut saved_group}/>
					}
					if shared {
						<h3 class="ps-section">{tr!("phone.hosts.from_your_hosts")}</h3>
						<div class="ps-group hp-group" role="list" aria-label={tr!("phone.hosts.from_your_hosts")}
							ref={&mut shared_group}/>
					}
				</div>
				<h3 class="ps-section">{tr!("phone.hosts.add")}</h3>
				<div class="ps-group hp-group" role="group" aria-label={tr!("phone.hosts.add")}>
					<button class="ps-row hp-add tp-press" type="button" hidden={!stencil_platform::camera::SUPPORTED}
						on:click={|doc, _| crate::view::defer(doc, |app| {
							close(app);
							#[cfg(native)]
							super::scan::open(app);
						})}>
						<i:scan-qr/><span class="ps-lbl">{tr!("phone.hosts.connect_a_computer")}</span><span class="ps-val">{tr!("phone.hosts.scan_its_code")}</span>
					</button>
					<button class="ps-row hp-add tp-press" type="button"
						on:click={|doc, _| crate::view::defer(doc, |app| {
							close(app);
							Command::AddRemoteHost.run(app);
						})}>
						<i:server/><span class="ps-lbl">{tr!("phone.hosts.add_a_host_by_address")}</span><span class="ps-val">{tr!("phone.hosts.ssh_tailnet")}</span>
					</button>
				</div>
				<h3 class="ps-section">{here}</h3>
				<div class="ps-group hp-group" role="group" aria-label={tr!("phone.hosts.this_host")}>
					<button class="ps-row hp-add tp-press" type="button"
						on:click={|doc, _| crate::view::defer(doc, |app| {
							close(app);
							Command::NewSession.run(app);
							super::phone::open(app);
						})}>
						<i:plus/><span class="ps-lbl">{tr!("phone.hosts.new_session")}</span><span class="ps-chev"><i:chev-r/></span>
					</button>
					<button class="ps-row hp-add tp-press" type="button"
						on:click={|doc, _| crate::view::defer(doc, |app| {
							close(app);
							super::prefs::open(app, None);
						})}>
						<i:gear/><span class="ps-lbl">{tr!("phone.hosts.settings")}</span><span class="ps-chev"><i:chev-r/></span>
					</button>
				</div>
			</div>
		</section>
	);
	if let Some(group) = hosts_group {
		ui.reconcile_children(
			group,
			list.hosts.iter().map(|item| (group, item.id, item)),
			|doc, parent, _, item| {
				let wrap = phone_swipe::wrap(doc, parent);
				host_row(doc, wrap, item);
				wrap
			},
			|doc, wrap, _, item| host_row(doc, wrap, item),
		);
	}
	#[cfg(native)]
	{
		if let Some(group) = saved_group {
			ui.reconcile_children(
				group,
				list
					.saved
					.iter()
					.map(|row| (group, row.address.clone(), row)),
				|doc, parent, _, row| {
					let wrap = phone_swipe::wrap(doc, parent);
					let button = saved_button(doc, wrap, row);
					offer_acts(doc, wrap, button, row);
					wrap
				},
				|doc, wrap, _, row| {
					saved_button(doc, wrap, row);
				},
			);
		}
		if let Some(group) = shared_group {
			ui.reconcile_children(
				group,
				list
					.shared
					.iter()
					.map(|row| (group, row.address.clone(), row)),
				|doc, parent, _, row| {
					let button = doc.create(stencil_ui::Tag::Button);
					doc.append(parent, button);
					offer_button(doc, button, row);
					button
				},
				|doc, button, _, row| offer_button(doc, button, row),
			);
		}
	}
}

/// Opens the page over the window (the drawer closing under it).
pub fn open(app: &mut Tern) {
	if !super::phone::on(app) || app.phone_ui.bar.hosts.open {
		return;
	}
	super::phone::close(app);
	app.phone_ui.bar.hosts.open = true;
	let root = app.phone_ui.bar.hosts.root;
	app.ui.remove_attr(root, "hidden");
	app.ui.add_class(root, "on");
	sync(app);
	app.ui.focus(root);
}

/// Closes the page.
pub fn close(app: &mut Tern) {
	if !app.phone_ui.bar.hosts.open {
		return;
	}
	app.phone_ui.bar.hosts.open = false;
	let root = app.phone_ui.bar.hosts.root;
	app.ui.set_attr(root, "hidden", true);
	app.ui.remove_class(root, "on");
}

/// Whether the page shows.
pub const fn is_open(app: &Tern) -> bool {
	app.phone_ui.bar.hosts.open
}

/// The hosts as the page lists them.
fn items(app: &Tern) -> Vec<Item> {
	let s = &app.session;
	let hostless = super::phone::hostless(app);
	s.hosts()
		.iter()
		.filter(|h| !(hostless && h.is_local()))
		.map(|h| {
			let sessions = s.host_spaces(h.id);
			let tabs = s
				.tabs
				.iter()
				.filter(|t| sessions.iter().any(|sp| sp.id == t.space))
				.count();
			Item {
				id:      h.id,
				name:    h.name.clone(),
				place:   match &h.kind {
					HostKind::Local => tr!("phone.hosts.this_computer").into_owned(),
					HostKind::Remote(address) => address.clone(),
				},
				user:    h
					.link
					.identity
					.as_ref()
					.map(|i| format!("@{}", i.acting().user)),
				counts:  (sessions.len(), tabs),
				status:  if h.changed_key.is_some() {
					(
						tr!("phone.hosts.its_key_changed").into_owned(),
						super::phone::link(&h.link.state).1,
					)
				} else {
					status(&h.link.state, h.is_local())
				},
				current: s.current_host() == h.id,
				remote:  !h.is_local(),
				shares:  h.shared().len(),
				changed: h.changed_key.is_some(),
			}
		})
		.collect()
}

/// A host's status line: its words and tone (`phone.css`).
fn status(state: &HostState, local: bool) -> (String, &'static str) {
	if local {
		return (tr!("phone.hosts.running_here").into_owned(), "ok");
	}
	let (words, tone) = super::phone::link(state);
	(words.into_owned(), tone)
}

/// Whether a host was opened since the launch: one answered, other than the
/// one a tapped notification is still to open its chat on.
fn opened(app: &Tern) -> bool {
	#[cfg(native)]
	let clicked = super::push::click_host(app);
	#[cfg(wasm)]
	let clicked: Option<HostId> = None;
	app.session
		.hosts()
		.iter()
		.any(|h| !h.is_local() && Some(h.id) != clicked && answered(&h.link.state))
}

/// Whether a host in `state` answered. One whose link drops for a while has.
const fn answered(state: &HostState) -> bool {
	matches!(state, HostState::Connected | HostState::Stalled | HostState::Reconnecting { .. })
}

/// The window launched; `ended_early`: without its hosts, as the launch
/// before ended while it restored them (`crate::restore_guard`).
pub const fn launched(app: &mut Tern, ended_early: bool) {
	app.phone_ui.bar.hosts.early = ended_early;
	app.phone_ui.bar.hosts.due = ended_early;
}

/// Whether the launch restored nothing and no host was opened since: what
/// needs a chat waits, and leaves the hosts to their user.
#[cfg(native)]
pub const fn restored_nothing(app: &Tern) -> bool {
	app.phone_ui.bar.hosts.early
}

/// Makes way for what the window shows now.
///
/// That is the chat a tapped notification opens or shared pictures go to, or
/// a paired computer's sessions: the page, or the palette the launch opened
/// in its place, would cover it. A launch still to start on the page does
/// not.
#[cfg(native)]
pub fn make_way(app: &mut Tern) {
	app.phone_ui.bar.hosts.due = false;
	if std::mem::take(&mut app.phone_ui.bar.hosts.pick)
		&& super::palette::scope(app) == super::palette::Scope::Hosts
	{
		super::palette::close(app);
	}
	close(app);
}

/// Host `id` is being paired with: once it is reached, its sessions show.
#[cfg(native)]
pub fn pairing(app: &mut Tern, id: HostId) {
	app.phone_ui.bar.hosts.pairs.push(id);
}

/// Whether a computer is being paired with. Makes way for the sessions of
/// one just reached.
#[cfg(native)]
fn watch_pairing(app: &mut Tern) -> bool {
	let session = &app.session;
	let mut reached = false;
	app.phone_ui
		.bar
		.hosts
		.pairs
		.retain(|&id| match session.host(id).map(|h| &h.link.state) {
			Some(HostState::Connecting | HostState::Resuming) => true,
			state => {
				reached |= state.is_some_and(answered);
				false
			},
		});
	if reached {
		make_way(app);
	}
	!app.phone_ui.bar.hosts.pairs.is_empty()
}

/// Opens the page a launch that restored nothing starts on, and tells the
/// launch's marker what the window holds (each frame).
///
/// The page waits until no pairing is under way, and nothing opens over the
/// question whether to pair.
pub fn watch_launch(app: &mut Tern) {
	#[cfg(native)]
	let (pairs, asks) = (watch_pairing(app), super::pair::asks(app));
	#[cfg(wasm)]
	let (pairs, asks) = (false, false);
	if !pairs && !asks && std::mem::take(&mut app.phone_ui.bar.hosts.due) {
		if super::phone::on(app) {
			open(app);
		} else {
			stencil_kit::toast_level(
				&mut app.ui,
				stencil_kit::ToastLevel::Info,
				&tr!("phone.hosts.ended_early"),
				"",
			);
			hosts::open_pick(app, hosts::Pick::Switch);
			app.phone_ui.bar.hosts.pick = true;
		}
	}
	if app.phone_ui.bar.hosts.pick && !super::palette::is_open(app) {
		app.phone_ui.bar.hosts.pick = false;
	}
	if !asks && app.phone_ui.bar.hosts.early && opened(app) {
		app.phone_ui.bar.hosts.early = false;
		app.phone_ui.bar.hosts.due = false;
		sync(app);
		#[cfg(native)]
		super::received::ask_waiting(app);
	}
	#[cfg(any(not(hosts), test))]
	mark_launch(app);
}

/// Tells the launch's marker what the window holds of its remote hosts.
#[cfg(any(not(hosts), test))]
fn mark_launch(app: &mut Tern) {
	let Some(guard) = &mut app.launch.guard else {
		return;
	};
	let remote = || app.session.hosts().iter().filter(|h| !h.is_local());
	let held = remote()
		.next()
		.is_some()
		.then(|| crate::restore_guard::Held {
			hosts:   remote().filter(|h| answered(&h.link.state)).count(),
			screens: remote()
				.filter_map(|h| h.link.client())
				.map(crate::daemon::client::Client::screens_taken)
				.sum(),
		});
	if let Some(at) = guard.frame(held, app.ui.now) {
		app.ui.wake_at(at);
	}
	hold_restores(app);
}

/// Has the session take what remote hosts send only while the launch's
/// marker allows it. Before each poll, and whenever the marker changes.
#[cfg(any(not(hosts), test))]
pub fn hold_restores(app: &mut Tern) {
	let shut = app
		.launch
		.guard
		.as_ref()
		.is_some_and(|guard| !guard.clear());
	if app.session.hold_restores(shut) {
		// A sleeping chat in view is rebuilt as it renders.
		app.render_heard();
	}
}

/// Puts the launch's marker up when something from a host waits for it,
/// after each poll. The poll that follows takes it.
#[cfg(any(not(hosts), test))]
pub fn mark_waiting(app: &mut Tern) {
	if app.session.restores_wait()
		&& let Some(guard) = &mut app.launch.guard
	{
		let at = guard.arm(app.ui.now);
		app.ui.wake_at(at);
	}
}

/// Rebuilds the list when the hosts changed, reusing the row of a host or an
/// offer that is still there.
pub fn sync(app: &mut Tern) {
	if !app.phone_ui.bar.hosts.open {
		return;
	}
	#[cfg(native)]
	let (saved, shared) = offers(app);
	let next = Listing {
		early: app.phone_ui.bar.hosts.early,
		hosts: items(app),
		#[cfg(native)]
		saved,
		#[cfg(native)]
		shared,
	};
	let root = app.phone_ui.bar.hosts.root;
	if app.ui.state::<Listing>(root) != Some(&next) {
		render(&mut app.ui, root, &next);
		app.ui.set_state(root, next);
	}
}

/// The saved hosts not in the window now (none in a session that saves no
/// hosts).
#[cfg(native)]
fn saved(app: &Tern) -> Vec<crate::daemon::remote::SavedHost> {
	if app.session.is_ephemeral() {
		return Vec::new();
	}
	crate::daemon::remote::hosts()
		.into_iter()
		.filter(|h| {
			let address = h.spec.to_string();
			!app.session.hosts().iter().any(|w| w.address() == address)
		})
		.collect()
}

/// The saved hosts not in the window now, then the hosts your hosts'
/// machines saved and share, as the rows the page lists; a tap connects one.
/// No saved ones in a session that saves no hosts.
#[cfg(native)]
fn offers(app: &Tern) -> (Vec<OfferRow>, Vec<OfferRow>) {
	let saved = saved(app)
		.into_iter()
		.map(|h| OfferRow {
			address: h.spec.to_string(),
			name:    h.name.unwrap_or_else(|| h.spec.name()),
			status:  tr!("phone.hosts.saved_tap_to_connect").into_owned(),
			offer:   Offer::Saved(h.spec),
		})
		.collect();
	let shared = app
		.session
		.shared_hosts()
		.into_iter()
		.map(|o| {
			let from = app.session.host(o.from).map_or_default(|h| h.name.clone());
			OfferRow {
				address: o.address.clone(),
				name:    o.name.clone(),
				status:  tr!("phone.hosts.saved_on_host", host = &from),
				offer:   Offer::Shared(o),
			}
		})
		.collect();
	(saved, shared)
}

/// Saved offers have a swipe wrapper; the button stays above its actions.
#[cfg(native)]
fn saved_button(doc: &mut Document, wrap: NodeId, row: &OfferRow) -> NodeId {
	let button = ui!(retain doc, wrap => <button/>);
	offer_button(doc, button, row);
	button
}

/// Patches one offer in place. A tap connects; a hold opens its menu.
#[cfg(native)]
fn offer_button(doc: &mut Document, button: NodeId, row: &OfferRow) {
	let mut av = NodeId::default();
	let saved = match &row.offer {
		Offer::Saved(spec) => Some(spec.clone()),
		Offer::Shared(_) => None,
	};
	let offer = row.offer.clone();
	let label = tr!(
		"phone.hosts.saved_host_description",
		name = &row.name,
		status = &row.status,
		address = &row.address,
	);
	ui!(patch doc, button =>
		<button class="hp-host tp-press" role="listitem" aria-label={label}
			on:click={move |doc, _| {
				let offer = offer.clone();
				crate::view::defer(doc, move |app| {
					if phone_swipe::swallow(app) {
						return;
					}
					touch::haptic(app, Haptic::Light);
					let added = match &offer {
						Offer::Saved(spec) => app.session.add_host(&spec.to_string()),
						Offer::Shared(o) => app.session.add_shared_host(o),
					};
					if let Err(error) = added {
						stencil_kit::toast_level(
							&mut app.ui,
							stencil_kit::ToastLevel::Error,
							&tr!("phone.hosts.could_not_connect"),
							&error,
						);
					}
					app.render();
				});
			}}
			on:pointerdown={move |doc, ev| {
				if ev.button == PointerButton::Secondary
					&& let Some(spec) = saved.clone()
				{
					ev.prevent();
					let anchor = ev.current;
					crate::view::defer(doc, move |app| {
						touch::haptic(app, Haptic::Medium);
						saved_menu(app, anchor, spec);
					});
				}
			}}>
			<span ref={&mut av} class="hp-av" aria-hidden="true">{hosts::initial(&row.name)}</span>
			<span class="hp-tx">
				<span class="hp-nm"><span class="hp-name">{&row.name}</span></span>
				<span class="hp-line">{&row.address}</span>
				<span class="hp-st">{&row.status}</span>
			</span>
		</button>
	);
	doc.style(av)
		.set(stencil_ui::css::Property::BackgroundImage, stencil_kit::avatar_background(&row.name));
}

/// A swipe action outlives a rename: resolve the spec in the latest listing.
#[cfg(native)]
fn saved_name(app: &Tern, spec: &crate::daemon::remote::HostSpec) -> Option<String> {
	app.ui
		.state::<Listing>(app.phone_ui.bar.hosts.root)?
		.saved
		.iter()
		.find(|row| matches!(&row.offer, Offer::Saved(s) if s == spec))
		.map(|row| row.name.clone())
}

/// Mounts `row`'s swipe-left Forget under `wrap`, over its `button`.
#[cfg(native)]
fn offer_acts(doc: &mut Document, wrap: NodeId, button: NodeId, row: &OfferRow) {
	let Offer::Saved(spec) = &row.offer else {
		return;
	};
	let spec = spec.clone();
	let acts = vec![Act::new(tr!("phone.hosts.forget"), "close", move |app| {
		if let Some(name) = saved_name(app, &spec) {
			super::prefs::host::confirm_forget_saved(app, spec.clone(), name);
		}
	})];
	phone_swipe::actions(doc, wrap, button, acts);
}

/// Saved host `spec`'s long-press menu: Connect, Rename…, Forget….
#[cfg(native)]
fn saved_menu(app: &mut Tern, anchor: NodeId, spec: crate::daemon::remote::HostSpec) {
	let Some(title) = saved_name(app, &spec) else {
		return;
	};
	let sheet = Spec::new(title)
		.at(phone_sheet::Detent::Medium)
		.class("hp-menu");
	phone_sheet::open(app, sheet, move |app, parts| {
		let ui = &mut app.ui;
		let group = phone_sheet::group(ui, parts.page, &tr!("phone.hosts.host"));
		let address = spec.to_string();
		Row::new(tr!("phone.hosts.connect"))
			.icon(Icon::Plug)
			.key("connect")
			.on_click(move |doc| {
				let address = address.clone();
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					if let Err(error) = app.session.add_host(&address) {
						stencil_kit::toast_level(
							&mut app.ui,
							stencil_kit::ToastLevel::Error,
							&tr!("phone.hosts.could_not_connect"),
							&error,
						);
					}
					app.render();
				});
			})
			.mount(ui, group);
		let spec_rename = spec.clone();
		Row::new(tr!("phone.actions.rename"))
			.icon(Icon::Pen)
			.key("rename")
			.on_click(move |doc| {
				let spec = spec_rename.clone();
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					if let Some(current) = saved_name(app, &spec) {
						super::menus::rename_saved_host(app, anchor, spec, &current);
					}
				});
			})
			.mount(ui, group);
		Row::new(tr!("phone.hosts.forget_2"))
			.icon(Icon::Trash)
			.destructive()
			.key("forget")
			.on_click(move |doc| {
				let spec = spec.clone();
				crate::view::defer(doc, move |app| {
					phone_sheet::close(app);
					if let Some(name) = saved_name(app, &spec) {
						super::prefs::host::confirm_forget_saved(app, spec, name);
					}
				});
			})
			.mount(ui, group);
	});
}

/// Patches the button and available actions in the host's swipe wrapper.
fn host_row(doc: &mut Document, wrap: NodeId, item: &Item) {
	let id = item.id;
	let (sessions, tabs) = item.counts;
	let mut line = vec![item.place.clone()];
	if let Some(user) = &item.user {
		line.push(user.clone());
	}
	line.push(tr!("phone.hosts.session_count", count = sessions));
	line.push(tr!("phone.hosts.tab_count", count = tabs));
	let line = line.join(" · ");
	let mut av = NodeId::default();
	let button = ui!(retain doc, wrap =>
		<button class="hp-host tp-press" role="listitem" class:on={item.current}
			aria-current={if item.current { "true" } else { "false" }}
			aria-label={tr!(
				"phone.hosts.host_status",
				host = &item.name,
				status = &item.status.0,
				line = &line,
			)}
			on:click={move |doc, _| crate::view::defer(doc, move |app| {
				if is_open(app) && !phone_swipe::swallow(app) && app.session.host(id).is_some() {
					choose(app, id);
				}
			})}
			on:pointerdown={move |doc, ev| {
				if ev.button == PointerButton::Secondary {
					ev.prevent();
					let anchor = ev.current;
					crate::view::defer(doc, move |app| {
						touch::haptic(app, Haptic::Medium);
						menu(app, anchor, id);
					});
				}
			}}>
			<span ref={&mut av} class="hp-av" aria-hidden="true">{hosts::initial(&item.name)}</span>
			<span class="hp-tx">
				<span class="hp-nm"><span class="hp-name">{&item.name}</span><span class="hp-cur" hidden={!item.current}>{tr!("phone.hosts.current")}</span></span>
				<span class="hp-line">{line}</span>
				<span class="hp-st" data-tone={item.status.1}>{&item.status.0}</span>
			</span>
			<span class="hp-chev" aria-hidden="true"><i:chev-r/></span>
		</button>
	);
	doc.style(av)
		.set(stencil_ui::css::Property::BackgroundImage, stencil_kit::avatar_background(&item.name));
	host_acts(doc, wrap, button, item);
}

/// Whether the swipe actions mounted on a host row still match its item.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HostActs(bool, bool);

/// Mounts host `item`'s swipe-left actions under `wrap` (Update, Trust key,
/// Disconnect, Forget), replacing them when what they offer changes.
fn host_acts(doc: &mut Document, wrap: NodeId, button: NodeId, item: &Item) {
	let sig = HostActs(item.remote, item.changed);
	if doc.state::<HostActs>(wrap) == Some(&sig) {
		return;
	}
	doc.set_state(wrap, sig);
	let existing = doc
		.children(wrap)
		.iter()
		.copied()
		.find(|&c| doc.has_class(c, "ph-sw-acts"));
	if let Some(acts) = existing {
		doc.remove(acts);
	}
	if !item.remote {
		return;
	}
	let id = item.id;
	let mut acts = Vec::new();
	if UPDATES {
		acts.push(Act::new(tr!("phone.hosts.update"), "park", move |app| update(app, id)));
	}
	if item.changed {
		acts.push(Act::new(tr!("phone.hosts.trust_key"), "park", move |app| {
			super::prefs::host::confirm_retrust(app, id);
		}));
	}
	acts.push(Act::new(tr!("phone.hosts.disconnect"), "park", move |app| disconnect(app, id)));
	acts.push(Act::new(tr!("phone.hosts.forget"), "close", move |app| forget(app, id)));
	phone_swipe::actions(doc, wrap, button, acts);
}

/// Whether this build updates a remote host's Tern (the phone apps can't).
const UPDATES: bool = !cfg!(not(desktop));

/// Updates host `id`'s Tern.
fn update(app: &mut Tern, id: HostId) {
	app.hosts.pick = hosts::Pick::Update;
	hosts::pick(app, id);
}

/// Disconnects from host `id` and says so; it stays saved, with Connect. A
/// cloud machine's host asks first, since disconnecting releases the
/// machine.
fn disconnect(app: &mut Tern, id: HostId) {
	let Some(name) = app
		.session
		.host(id)
		.filter(|h| !h.is_local())
		.map(|h| h.name.clone())
	else {
		return;
	};
	#[cfg(desktop)]
	if let Some(machine) = super::cloud::machine_of(app, id).map(|m| m.sandbox.clone()) {
		super::ask::discard(app, id, machine, &name);
		return;
	}
	#[cfg(native)]
	app.session.detach_host(id);
	stencil_kit::toast(
		&mut app.ui,
		&tr!("phone.hosts.disconnected_from", name = &name),
		&tr!("phone.hosts.its_sessions_keep_running_there_settings_hosts_can"),
	);
	app.render();
}

/// Forgets host `id` once the user confirms: it disconnects and leaves the
/// saved hosts.
fn forget(app: &mut Tern, id: HostId) {
	super::prefs::host::confirm_forget(app, id);
}

/// Host `id`'s long-press menu: Open, Windows… (which of its windows the
/// phone shows), Rename…, Update, Move up / down (where it can go),
/// Disconnect, Forget.
fn menu(app: &mut Tern, anchor: NodeId, id: HostId) {
	#[cfg(wasm)]
	let _ = anchor;
	let Some(host) = app.session.host(id) else {
		return;
	};
	let (name, remote) = (host.name.clone(), !host.is_local());
	let changed = host.changed_key.is_some();
	// A host showing every window here has no other one to switch to.
	#[cfg(native)]
	let windows = host.link.state == HostState::Connected
		&& !host
			.link
			.client()
			.is_some_and(crate::daemon::client::Client::shows_every);
	phone_sheet::open(
		app,
		Spec::new(name)
			.at(phone_sheet::Detent::Medium)
			.class("hp-menu"),
		move |app, parts| {
			let ui = &mut app.ui;
			let group = phone_sheet::group(ui, parts.page, &tr!("phone.hosts.host"));
			Row::new(tr!("phone.hosts.open"))
				.icon(Icon::Home)
				.on_click(move |doc| {
					crate::view::defer(doc, move |app| {
						phone_sheet::close(app);
						choose(app, id);
					})
				})
				.mount(ui, group);
			#[cfg(native)]
			if remote && windows {
				Row::new(tr!("phone.hosts.windows"))
					.icon(Icon::Monitor)
					.title(tr!("phone.hosts.show_another_of_its_windows"))
					.key("windows")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| {
							phone_sheet::close(app);
							super::picker::open_host_windows(app, id);
						})
					})
					.mount(ui, group);
			}
			#[cfg(native)]
			if remote {
				Row::new(tr!("phone.actions.rename"))
					.icon(Icon::Pen)
					.key("rename")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| {
							let Some(current) = app.session.host(id).map(|h| h.name.clone()) else {
								phone_sheet::close(app);
								return;
							};
							phone_sheet::close(app);
							super::menus::rename_host(app, anchor, id, &current);
						});
					})
					.mount(ui, group);
			}
			if changed {
				Row::new(tr!("phone.hosts.trust_new_key"))
					.icon(Icon::Lock)
					.title(tr!("phone.hosts.it_presented_another_key_than_the_pinned_one"))
					.key("retrust")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| {
							phone_sheet::close(app);
							super::prefs::host::confirm_retrust(app, id);
						})
					})
					.mount(ui, group);
			}
			if remote && UPDATES {
				Row::new(tr!("phone.hosts.update_tern_there"))
					.icon(Icon::Download)
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| {
							phone_sheet::close(app);
							update(app, id);
						})
					})
					.mount(ui, group);
			}
			if remote {
				let (up, down) =
					(app.session.can_move_host(id, true), app.session.can_move_host(id, false));
				let ui = &mut app.ui;
				if up {
					Row::new(tr!("phone.hosts.move_up"))
						.icon(Icon::ArrowUp)
						.key("move-up")
						.on_click(move |doc| {
							crate::view::defer(doc, move |app| {
								super::prefs::host::move_host(app, id, true);
							})
						})
						.mount(ui, group);
				}
				if down {
					Row::new(tr!("phone.hosts.move_down"))
						.icon(Icon::ArrowDown)
						.key("move-down")
						.on_click(move |doc| {
							crate::view::defer(doc, move |app| {
								super::prefs::host::move_host(app, id, false);
							})
						})
						.mount(ui, group);
				}
				let address = app
					.session
					.host(id)
					.map_or_default(|h| h.address().to_owned());
				let quiet = app.session.host_quiet(&address);
				let ui = &mut app.ui;
				Row::new(tr!("phone.hosts.notices"))
					.icon(Icon::Bell)
					.title(tr!("phone.hosts.say_when_it_can_t_be_reached_or"))
					.key("notices")
					.switch(!quiet, move |doc, on| {
						let address = address.clone();
						crate::view::defer(doc, move |app| {
							app.session.set_host_quiet(&address, !on);
							app.render();
						});
					})
					.mount(ui, group);
				Row::new(tr!("phone.hosts.disconnect"))
					.icon(Icon::Plug)
					.title(tr!("phone.hosts.it_stays_saved_its_tabs_keep_running_there"))
					.key("disconnect")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| {
							phone_sheet::close(app);
							disconnect(app, id);
						})
					})
					.mount(ui, group);
				Row::new(tr!("phone.hosts.forget_2"))
					.icon(Icon::Trash)
					.destructive()
					.key("forget")
					.on_click(move |doc| {
						crate::view::defer(doc, move |app| {
							phone_sheet::close(app);
							forget(app, id);
						})
					})
					.mount(ui, group);
			}
		},
	);
}

/// Opens host `id`'s Home: the window switches to it and the drawer shows
/// its sessions.
fn choose(app: &mut Tern, id: HostId) {
	close(app);
	if app.session.current_host() != id {
		touch::haptic(app, Haptic::Selection);
		app.hosts.pick = hosts::Pick::Switch;
		hosts::pick(app, id);
	}
	if !super::phone::hostless(app) || app.session.current_host() != crate::session::hosts::LOCAL {
		super::phone::open(app);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Disconnect on a phone host row takes it out of the window and keeps it
	/// saved, for Settings › Hosts to connect again.
	#[test]
	#[cfg(native)]
	fn disconnecting_a_host_row_keeps_it_saved() {
		use crate::{daemon::remote, session::Session, settings};

		let dir = tempfile::tempdir().expect("a config directory");
		// SAFETY: nextest runs each test in a process of its own; nothing
		// else reads the environment here.
		unsafe { std::env::set_var(settings::CONFIG_DIR_ENV, dir.path()) };
		std::fs::write(dir.path().join("hosts"), "me@devbox\n").expect("a hosts file");
		let session = Session::new(settings::Settings::default(), dir.path().to_path_buf(), false);
		let mut app = Tern::new(session);
		let host = app.session.stage_host("me@devbox").expect("a host");
		app.render();

		disconnect(&mut app, host);
		assert!(app.session.host(host).is_none(), "it left the window");
		let saved: Vec<String> = remote::hosts().iter().map(|h| h.spec.to_string()).collect();
		assert_eq!(saved, ["me@devbox"], "it stays saved");
	}
	/// A launch after one that ended early starts on the page, says why, and
	/// a tap on a saved host opens it as ever.
	#[test]
	#[cfg(native)]
	fn a_launch_after_an_early_end_starts_on_the_saved_hosts() {
		use crate::{session::Session, settings};

		// The saved hosts are read where the environment says, which other
		// tests of this process read too: a process of its own does the rest.
		const NAME: &str =
			"view::phone_hosts::tests::a_launch_after_an_early_end_starts_on_the_saved_hosts";
		const DIR: &str = "TERN_TEST_SAVED_HOSTS";
		let Some(dir) = std::env::var_os(DIR).map(std::path::PathBuf::from) else {
			let dir = tempfile::tempdir().expect("a config directory");
			std::fs::write(dir.path().join("hosts"), "me@devbox\n").expect("a hosts file");
			let ran = std::process::Command::new(std::env::current_exe().expect("this test"))
				.args(["--exact", NAME, "--nocapture"])
				.env(DIR, dir.path())
				.env(settings::CONFIG_DIR_ENV, dir.path())
				.output()
				.expect("the test runs");
			let out = String::from_utf8_lossy(&ran.stdout);
			assert!(
				ran.status.success() && out.contains("1 passed"),
				"{out}{}",
				String::from_utf8_lossy(&ran.stderr)
			);
			return;
		};
		stencil_platform::set_app_identity(<Tern as stencil_window::App>::identity());
		let session = Session::new(settings::Settings::default(), dir, false);
		let mut app = Tern::new(session);
		app.ui.set_viewport(390.0, 844.0, 3.0);
		for script in [super::super::phone::Script::Phone(None), super::super::phone::Script::NoHost]
		{
			script.run(&mut app).expect("the phone shell");
		}
		watch_launch(&mut app);
		assert!(!is_open(&app), "a good launch");

		launched(&mut app, true);
		watch_launch(&mut app);
		assert!(is_open(&app));
		let shown = |app: &Tern, what: &str| app.ui.query_all(what).unwrap().len();
		assert_eq!(shown(&app, ".hp-early"), 1, "it says why");
		assert_eq!(saved(&app).len(), 1, "the host is there to open");

		let host = app.session.stage_host("me@devbox").expect("the host opens");
		watch_launch(&mut app);
		sync(&mut app);
		assert_eq!(shown(&app, ".hp-early"), 1, "it is still connecting");
		app.session
			.set_host_state(host, HostState::Failed(String::from("unreachable")));
		watch_launch(&mut app);
		sync(&mut app);
		assert_eq!(shown(&app, ".hp-early"), 1, "it did not answer");
		app.session.set_host_state(host, HostState::Connected);
		watch_launch(&mut app);
		assert_eq!(shown(&app, ".hp-early"), 0);
		disconnect(&mut app, host);
		assert!(is_open(&app));
		assert_eq!(saved(&app).len(), 1, "it left the window");
		assert_eq!(shown(&app, ".hp-early"), 0, "it opened: nothing is left to explain");
		close(&mut app);
		watch_launch(&mut app);
		assert!(!is_open(&app), "it opens by itself once");

		launched(&mut app, true);
		make_way(&mut app);
		watch_launch(&mut app);
		assert!(!is_open(&app), "a tapped notification opens its chat instead");
	}

	/// The marker is on disk before a late screen is put into its pane, and
	/// one that replaces a frozen screen counts as one more.
	#[test]
	#[cfg(native)]
	fn a_late_screen_waits_for_the_marker_and_a_woken_one_counts() {
		use bytes::Bytes;

		use crate::{
			daemon::{
				client::{Client, Welcome},
				identity::Identity,
				wire::{self, Reply},
			},
			restore_guard::Guard,
			session::{
				Session,
				hosts::{host_of, native},
			},
			settings::Settings,
		};

		const FILE: &str = "restoring";
		let dir = tempfile::tempdir().expect("a state directory");
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let client = Client::replaying(wire::VERSION);
		let host = app
			.session
			.attach_client("me@devbox", client.clone(), Welcome {
				ids:      1,
				layout:   None,
				identity: Identity::local(),
				conn:     1,
				build:    None,
				version:  wire::VERSION,
				plugins:  None,
				window:   None,
			})
			.expect("the host attaches");
		let pane = app
			.session
			.panes
			.iter()
			.find(|p| host_of(p.id) == host)
			.map(|p| p.id)
			.expect("a pane on the host");
		let mut guard = Guard::for_test(dir.path());
		guard.phase(true);
		app.launch.guard = Some(guard);
		let marked = || dir.path().join(FILE).exists();
		let written = |app: &Tern| app.launch.guard.as_ref().expect("a guard").written();
		// A session wake, up to where the frame looks at the marker.
		let news = |app: &mut Tern| {
			hold_restores(app);
			app.session.poll();
			mark_waiting(app);
		};
		let frame = |app: &mut Tern, now: f64| {
			app.ui.now = now;
			watch_launch(app);
			written(app);
		};
		let has_term = |app: &Tern| app.session.pane(pane).is_some_and(|p| p.term.is_some());

		news(&mut app);
		frame(&mut app, 0.0);
		assert!(marked());
		frame(&mut app, 10_000.0);
		assert!(!marked(), "no screen came");
		assert!(!has_term(&app));

		// A frozen screen after that.
		client.replay(Reply::Hibernated {
			pane:             native(pane),
			snapshot:         1,
			title:            String::new(),
			cwd:              String::new(),
			cols:             20,
			rows:             4,
			omp_session_file: None,
			keep_awake:       false,
			header:           Bytes::new(),
			tail_screen:      Bytes::from(stencil_term::Screen::new(20, 4).save()),
			tail_chunks:      0,
			loaded_chunks:    Vec::new(),
			wake_error:       None,
			instance:         0,
			history_lines:    0,
		});
		app.ui.now = 20_000.0;
		news(&mut app);
		assert!(!has_term(&app), "the marker was not there yet");
		written(&app);
		assert!(marked());
		news(&mut app);
		assert!(has_term(&app));
		frame(&mut app, 20_000.0);

		// Its live screen takes its place just before the launch counts.
		client.replay(Reply::Snapshot {
			pane:       native(pane),
			cols:       20,
			rows:       4,
			exited:     None,
			keep_open:  false,
			screen:     Bytes::from(stencil_term::Screen::new(20, 4).save()),
			instance:   0,
			restart_id: 0,
		});
		news(&mut app);
		assert!(!app.session.pane(pane).expect("the pane").hibernated, "it woke");
		frame(&mut app, 29_900.0);
		frame(&mut app, 30_000.0);
		assert!(marked(), "it came 0.1 s ago");
		frame(&mut app, 39_900.0);
		assert!(!marked());
	}
}
