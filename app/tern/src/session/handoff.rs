//! Handing program panes from one of this process's windows to another
//! ([`Handoff`]): the quick terminal keeping its shell as a tab of the main
//! window, a pane or a whole tab moved to another window (Move pane to
//! window…, Move tab to window…, a tab dragged out).
//!
//! The programs never stop: they run in one host's daemon (this machine's
//! or a remote one's), which both windows attach to under window keys of
//! their own. A window numbers its hosts itself, so the panes go in the
//! daemon's ids and take the taking window's as they arrive. The giving window
//! takes the panes out of its structure ([`Session::release_pane`],
//! [`Session::release_tab`]) and forgets their mirrors without ending them;
//! the taking window puts them in a new tab ([`Session::adopt_pane`]),
//! a moved tab keeping its splits, and publishes a structure naming them.
//! The daemon then moves the panes to the taking window's key and lists
//! them to that key's windows again ([`crate::daemon::wire::HANDOFF_LEVEL`]),
//! which sync their screens and scrollback as for any pane they run, while
//! the giving key's windows hear no more of them.

use super::{Pane, Session, Tab, TabColor, hosts, pip};
use crate::{
	daemon::client::Client,
	layout::{Node, Pip},
	limits::Limits,
};

/// Program panes on their way from one of this process's windows to
/// another ([`Session::release_pane`] or [`Session::release_tab`] →
/// [`Session::adopt_pane`]).
///
/// It holds the panes as the giving window knew them (directory, command,
/// title, alerts, note) without their terminals: the taking window's own
/// daemon connection brings the screens. Dropped instead of adopted, the
/// programs run on in the daemon, out of every window.
#[must_use = "panes released and never adopted run on out of every window"]
pub struct Handoff {
	/// The address of the remote host whose daemon runs them
	/// ([`Host::address`]); empty: this machine.
	///
	/// [`Host::address`]: hosts::Host::address
	host:  String,
	/// The panes, their terminals dropped.
	panes: Vec<Pane>,
	/// The tab they made up, when a whole tab moves; `None`: one pane,
	/// which gets a tab of its own.
	tab:   Option<Shape>,
}

/// Why a pane or tab can't move to another window
/// ([`Session::pane_stays`], [`Session::tab_stays`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stays {
	/// It is, or holds, something other than a running program of its own:
	/// another kind of block, one that ended, a tmux client Tern follows, a
	/// block over another.
	Kind,
	/// This host's daemon isn't connected now.
	Unreachable(hosts::HostId),
	/// This host's daemon predates handing panes over.
	Outdated(hosts::HostId),
}

/// A tab moving whole ([`Session::release_tab`]): what it keeps besides
/// its panes.
struct Shape {
	/// Its id, which stays (ids are the daemon's, unique across windows).
	id:     u64,
	/// The name the user gave it.
	name:   Option<String>,
	/// Its color label.
	color:  Option<TabColor>,
	/// Its resource ceilings.
	limits: Limits,
	/// Its split tree.
	root:   Node,
	/// Its focused pane.
	focus:  u64,
	/// The focused pane fills it.
	zoomed: bool,
	/// Its pictures in picture.
	pips:   Vec<Pip>,
}

impl Handoff {
	/// Whether this machine's daemon runs its panes.
	pub const fn is_local(&self) -> bool {
		self.host.is_empty()
	}

	/// Renames its panes, tab and splits through `f`.
	fn map_ids(&mut self, f: impl Fn(u64) -> u64 + Copy) {
		for pane in &mut self.panes {
			pane.id = f(pane.id);
		}
		if let Some(Shape { id, root, focus, pips, .. }) = &mut self.tab {
			*id = f(*id);
			*focus = f(*focus);
			root.map_ids(f);
			for pip in pips {
				pip.map_ids(f);
			}
		}
	}
}

impl Session {
	/// Whether pane `pane` (tagged id) can move to another window of this
	/// process ([`Session::release_pane`]): a program its host's daemon,
	/// connected now, runs, alive, not a tmux client Tern follows (its mirrors
	/// stay with this window's key), and the daemon lists a pane to the window
	/// it moves to ([`crate::daemon::client::Client::hands_off`]).
	pub fn can_hand_off(&self, pane: u64) -> bool {
		self.pane_stays(pane).is_none()
	}

	/// Why pane `pane` can't move ([`Session::can_hand_off`]); `None`: it
	/// can.
	pub fn pane_stays(&self, pane: u64) -> Option<Stays> {
		if !self
			.pane(pane)
			.is_some_and(|p| p.body.is_program() && p.alive() && p.tmux.is_none())
		{
			return Some(Stays::Kind);
		}
		let host = hosts::host_of(pane);
		match self.host(host).and_then(live) {
			None => Some(Stays::Unreachable(host)),
			Some(client) if !client.hands_off() => Some(Stays::Outdated(host)),
			Some(_) => None,
		}
	}

	/// Whether tab `tab` (id) can move whole to another window of this
	/// process ([`Session::release_tab`]): each of its blocks can
	/// ([`Session::can_hand_off`]), and no block lies over it (a glimpse, a
	/// block opened over one of its panes).
	pub fn can_hand_off_tab(&self, tab: u64) -> bool {
		self.tab_stays(tab).is_none()
	}

	/// Why tab `tab` can't move ([`Session::can_hand_off_tab`]); `None`: it
	/// can. What it holds comes before the state of its host: connecting
	/// that again wouldn't let it move.
	pub fn tab_stays(&self, tab: u64) -> Option<Stays> {
		let Some(t) = self.tab_by_id(tab) else {
			return Some(Stays::Kind);
		};
		let blocks = t.blocks();
		let covered = self
			.nav
			.covers
			.iter()
			.any(|(block, under)| blocks.contains(block) || blocks.contains(under));
		if t.glimpse.is_some() || covered {
			return Some(Stays::Kind);
		}
		let mut stays = None;
		for why in blocks.iter().filter_map(|&id| self.pane_stays(id)) {
			if why == Stays::Kind {
				return Some(why);
			}
			stays = Some(why);
		}
		stays
	}

	/// Takes pane `pane` (tagged id) out of this window without ending its
	/// program and publishes the structure without it. If it was its tab's
	/// only block the tab goes; if that leaves the window without a tab, a
	/// fresh shell tab takes its place (the window never closes for it).
	/// `None`, changing nothing, for a pane that can't move
	/// ([`Session::can_hand_off`]): an unknown id, a block that runs no
	/// program (file, browser, git, … blocks), a program that exited or
	/// could not start, a host without a connected daemon that hands panes
	/// off.
	///
	/// The view calls it to move a pane to another window of this process
	/// (the quick terminal's ⌘⏎ keeping its shell in the main window, Move
	/// pane to window…), then [`Session::adopt_pane`] on that window.
	pub fn release_pane(&mut self, pane: u64) -> Option<Handoff> {
		if !self.can_hand_off(pane) {
			return None;
		}
		let space = self.pane_space(pane)?;
		tracing::debug!(id = pane, space, "pane released to another window");
		// A block opened over a pane gives that pane its slot back.
		if !self.uncover(pane) {
			match self.tab_of(pane) {
				Some(at) => {
					let tab = &self.tabs[at];
					let lone = tab.root == Node::Leaf(pane);
					let leaf = tab.pip(pane).is_none() && tab.glimpse.is_none_or(|g| g.pane != pane);
					if lone {
						if !self.hand_over_pips(at, pane, pip::OVER_MOVED) {
							self.remove_tab(at);
						}
					} else {
						if leaf {
							self.hand_over_pips(at, pane, pip::OVER_MOVED);
						}
						// What hung off a sheet stays here, in a tab of its own.
						let tiles = self.detach(pane);
						self.part(at, pane, tiles, pip::OVER_MOVED);
					}
				},
				None => {
					self.unpark(pane);
				},
			}
		}
		let moving = self.let_go_pane(pane)?;
		self.released();
		Some(self.handoff(hosts::host_of(pane), vec![moving], None))
	}

	/// Takes tab `tab` (id) out of this window whole, without ending its
	/// programs, and publishes the structure without it; a fresh shell tab
	/// takes its place when it was the window's last. `None`, changing
	/// nothing, for a tab that can't move ([`Session::can_hand_off_tab`]).
	///
	/// The view calls it for Move tab to window…, then
	/// [`Session::adopt_pane`] on the window it goes to, where the tab keeps
	/// its splits, pictures in picture, focus, name, color and limits.
	pub fn release_tab(&mut self, tab: u64) -> Option<Handoff> {
		if !self.can_hand_off_tab(tab) {
			return None;
		}
		let at = self.tab_index(tab)?;
		tracing::debug!(id = tab, "tab released to another window");
		let Tab { id, name, color, limits, root, focus, zoomed, pips, .. } = self.remove_tab(at);
		let shape = Shape { id, name, color, limits, root, focus, zoomed, pips };
		let panes = shape
			.root
			.leaves()
			.into_iter()
			.chain(shape.pips.iter().map(|p| p.pane))
			.filter_map(|pane| self.let_go_pane(pane))
			.collect();
		self.released();
		Some(self.handoff(hosts::host_of(tab), panes, Some(shape)))
	}

	/// `panes` of host `host` on their way out, in its daemon's ids.
	fn handoff(&self, host: hosts::HostId, panes: Vec<Pane>, tab: Option<Shape>) -> Handoff {
		let address = self.host(host).map_or("", hosts::Host::address).to_owned();
		let mut handoff = Handoff { host: address, panes, tab };
		handoff.map_ids(hosts::native);
		handoff
	}

	/// Pane `pane`, already out of every tab, leaves this window for
	/// another: returned without its terminal, its daemon mirror forgotten
	/// and plugins told it closed here.
	fn let_go_pane(&mut self, pane: u64) -> Option<Pane> {
		self
			.nav
			.covers
			.retain(|&(block, under)| block != pane && under != pane);
		let at = self.panes.iter().position(|p| p.id == pane)?;
		let mut moving = self.panes.remove(at);
		// The omp session its screen reported goes along: the next window's
		// screen starts without it.
		#[cfg(desktop)]
		{
			moving.agent.listed_omp_session = moving.omp_session().map(str::to_owned);
		}
		moving.term = None;
		self.let_go(pane);
		self
			.plugin
			.events
			.push(crate::plugins::Event::PaneClosed { pane });
		Some(moving)
	}

	/// Panes left this window ([`Session::release_pane`],
	/// [`Session::release_tab`]): a window left without a tab gets a fresh
	/// shell tab, and the structure without them is published.
	fn released(&mut self) {
		if self.tabs.is_empty() {
			let cwd = self.tab_dir();
			self.open_tab_running(self.space, cwd, None);
		}
		self.touch();
		self.publish();
	}

	/// Shows `handoff`'s panes in a new tab of this window's current
	/// session (a moved tab as it was, else the pane alone), focused, and
	/// publishes it; their screens come from this window's own daemon
	/// connection as the daemon moves the panes to this window's key.
	///
	/// The view calls it on the window the panes go to, with what
	/// [`Session::release_pane`] or [`Session::release_tab`] gave on the
	/// window they left. The panes wait without a terminal (never started
	/// here: their programs run in the daemon) until the daemon lists them
	/// to this window, which then syncs their screens and scrollback
	/// ([`Session::poll`] puts them on them). A current session on another
	/// host than theirs gives way to the first session on theirs (a new one
	/// when there is none): the programs run there. A window not connected
	/// to their host's daemon now cannot show them ([`Session::can_adopt`])
	/// and gives `handoff` back, for another that can.
	#[must_use = "panes given back run on out of every window until one adopts them"]
	pub fn adopt_pane(&mut self, handoff: Handoff) -> Option<Handoff> {
		let Some((host, daemon)) = self.adopter(&handoff) else {
			return Some(handoff);
		};
		let mut handoff = handoff;
		handoff.map_ids(|id| hosts::tagged(host, id));
		let Handoff { panes, tab, .. } = handoff;
		if tab.is_none()
			&& let [pane] = panes.as_slice()
			&& self.pane(pane.id).is_some()
		{
			self.focus(pane.id);
			return None;
		}
		// Mirrors left from an earlier stay here start over.
		for pane in &panes {
			daemon.forget(hosts::native(pane.id));
		}
		let space = if hosts::host_of(self.space) == host {
			self.space
		} else {
			let first = self.host_spaces(host).first().map(|s| s.id);
			first.unwrap_or_else(|| self.new_space_on(host, None))
		};
		let Some(first) = panes.first().map(|p| p.id) else {
			return None;
		};
		for pane in panes {
			self.push_pane(pane);
		}
		let tab = match tab {
			Some(Shape { id, name, color, limits, root, focus, zoomed, pips }) => {
				Tab { pips, name, color, limits, root, focus, zoomed, ..Tab::alone(id, space, focus) }
			},
			None => Tab {
				id: self.id_on(host),
				space,
				name: None,
				color: None,
				limits: Limits::NONE,
				root: Node::Leaf(first),
				focus: first,
				zoomed: false,
				pips: Vec::new(),
				sheets: Vec::new(),
				glimpse: None,
			},
		};
		let (id, focus) = (tab.id, tab.focus);
		tracing::debug!(id, space, "tab created for panes handed over");
		self
			.plugin
			.events
			.push(crate::plugins::Event::TabCreated { tab: id });
		self.tabs.push(tab);
		self.focus(focus);
		self.publish();
		None
	}

	/// Whether this window can show `handoff`'s panes now
	/// ([`Session::adopt_pane`]): it is connected to the daemon running them.
	pub fn can_adopt(&self, handoff: &Handoff) -> bool {
		self.adopter(handoff).is_some()
	}

	/// The host `handoff`'s panes run on, as this window numbers it, and its
	/// daemon, connected now.
	fn adopter(&self, handoff: &Handoff) -> Option<(hosts::HostId, &Client)> {
		let host = self.hosts.iter().find(|h| h.address() == handoff.host)?;
		Some((host.id, live(host)?))
	}
}

/// `host`'s daemon while it is connected: not a remote one whose link
/// stalled or dropped, which its client outlives.
fn live(host: &hosts::Host) -> Option<&Client> {
	host
		.link
		.client
		.as_ref()
		.filter(|_| host.is_local() || host.link.state == hosts::HostState::Connected)
}

#[cfg(all(test, desktop))]
mod tests {
	use std::sync::Arc;

	use bytes::Bytes;
	use parking_lot::Mutex;
	use stencil_thread::Wake;

	use super::*;
	use crate::{
		daemon::{
			client::{self, Welcome},
			identity::Identity,
			wire::{HANDOFF_LEVEL, Reply, Request},
		},
		session::{attach::Structure, file::Where},
		settings::Settings,
	};

	/// A window of key `key` attached to a daemon of the handoff level that
	/// kept nothing for it (a fresh shell tab), its ids from block `ids`;
	/// what it sends is recorded.
	fn window(key: &str, ids: u64) -> (Session, Client, Arc<Mutex<Vec<Request>>>) {
		let (client, sent) = client::recording(HANDOFF_LEVEL, None);
		let welcome = Welcome {
			ids,
			layout: None,
			identity: Identity::local(),
			conn: 1,
			build: None,
			version: HANDOFF_LEVEL,
			plugins: None,
			window: Some(key.to_owned()),
		};
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut s = Session::new(settings, std::env::temp_dir(), true);
		s.set_window_key(key.to_owned());
		s.attach(client.clone(), welcome);
		s.set_wake(Wake::Noop);
		(s, client, sent)
	}

	/// The panes (native ids) the last structure in `sent` names.
	fn published(sent: &Mutex<Vec<Request>>) -> Vec<u64> {
		let sent = sent.lock();
		let json = sent
			.iter()
			.rev()
			.find_map(|r| match r {
				Request::Layout(json) => Some(json.clone()),
				_ => None,
			})
			.expect("a structure published");
		let structure: Structure = serde_json::from_str(&json).expect("a structure");
		structure.panes.iter().map(|p| p.id).collect()
	}

	/// Whether `sent` started or ended pane `pane` (native id).
	fn touched(sent: &Mutex<Vec<Request>>, pane: u64) -> bool {
		sent.lock().iter().any(|r| match r {
			Request::Spawn(spawn) => spawn.pane == pane,
			Request::Kill { pane: p } => *p == pane,
			_ => false,
		})
	}

	/// The quick terminal's shell kept in the main window: the quick window
	/// lets it go without ending it and gets a fresh shell; the main window
	/// shows it focused in a tab of its own, never starts it, and takes its
	/// screen once its daemon lists the pane to it.
	#[test]
	fn a_pane_handed_to_another_window_runs_on_and_takes_its_screen_there() {
		let (mut quick, quick_client, quick_sent) = window("quick", 1 << 20);
		let (mut main, main_client, main_sent) = window("", 2 << 20);
		let kept = quick.focus_id().expect("the quick window's shell");
		let own = main.focus_id().expect("the main window's shell");
		assert_ne!(kept, own, "each window takes ids from a block of its own");
		let native = hosts::native(kept);
		// Each window starts its shell: its daemon runs none yet.
		for (s, client) in [(&mut quick, &quick_client), (&mut main, &main_client)] {
			client.hear(Reply::Panes { epoch: 1, panes: Vec::new() });
			s.poll();
		}
		assert!(quick.pane(kept).is_some_and(|p| p.term.is_some()), "the shell runs");
		// Blocks that run no program here stay.
		let web = quick.new_browser("https://example.com/", Where::Beside);
		assert!(quick.release_pane(web).is_none());
		assert!(quick.release_pane(own).is_none(), "another window's pane");
		quick.close_pane(web);

		quick_sent.lock().clear();
		let handoff = quick.release_pane(kept).expect("the shell goes");
		assert!(quick.pane(kept).is_none());
		assert!(quick.release_pane(kept).is_none(), "gone from here");
		let fresh = quick.focus_id().expect("a fresh shell in its place");
		assert_ne!(fresh, kept);
		assert!(quick.pane(fresh).is_some_and(|p| p.agent.command.is_none()));
		assert!(touched(&quick_sent, hosts::native(fresh)), "the fresh shell starts");
		assert!(!published(&quick_sent).contains(&native));
		quick.poll();

		assert!(main.adopt_pane(handoff).is_none(), "it takes it");
		assert_eq!(main.focus_id(), Some(kept));
		assert_eq!(main.tab().map(|t| &t.root), Some(&Node::Leaf(kept)));
		assert_eq!(main.tabs.len(), 2, "a tab of its own");
		assert!(published(&main_sent).contains(&native));
		main.poll();
		assert!(main.pane(kept).is_some_and(|p| p.term.is_none()), "it waits for its screen");

		// The daemon took it for the main window's key.
		main_client.hear(Reply::Panes { epoch: 1, panes: vec![hosts::native(own), native] });
		main.poll();
		let asked = main_sent
			.lock()
			.iter()
			.any(|r| matches!(r, Request::Sync { pane, .. } if *pane == native));
		assert!(asked, "its screen is asked for");
		let screen = stencil_term::Screen::with_config(80, 24, stencil_term::Config::default());
		main_client.hear(Reply::Snapshot {
			pane:       native,
			cols:       80,
			rows:       24,
			exited:     None,
			keep_open:  false,
			screen:     Bytes::from(screen.save()),
			instance:   0,
			restart_id: 0,
		});
		main_client.hear(Reply::Synced {
			pane:       native,
			seq:        3,
			lines:      0,
			replayed:   false,
			gone:       false,
			generation: 0,
			child_pid:  None,
		});
		main.poll();
		assert!(main.pane(kept).is_some_and(|p| p.term.is_some()), "it shows its screen");
		assert!(!touched(&quick_sent, native), "never ended where it was");
		assert!(!touched(&main_sent, native), "never started where it went");
	}

	/// A pane that can't move says why: its host out of reach is no fault
	/// of the pane's, but a program that ended comes first.
	#[test]
	fn a_pane_that_stays_says_why() {
		let (mut s, ..) = window("2", 1 << 20);
		let (client, welcome) = {
			let (client, _) = client::recording(HANDOFF_LEVEL, None);
			(client, Welcome {
				ids:      2 << 20,
				layout:   None,
				identity: Identity::local(),
				conn:     1,
				build:    None,
				version:  HANDOFF_LEVEL,
				plugins:  None,
				window:   Some(String::from("2")),
			})
		};
		let host = s.attach_client("box", client, welcome).expect("a host");
		let (pane, tab) = (s.focus_id().expect("its shell"), s.tab().expect("its tab").id);
		assert_eq!(hosts::host_of(pane), host);
		assert_eq!((s.pane_stays(pane), s.tab_stays(tab)), (None, None));
		s.host_mut(host).expect("the host").link.state = hosts::HostState::Stalled;
		assert_eq!(s.pane_stays(pane), Some(Stays::Unreachable(host)));
		assert_eq!(s.tab_stays(tab), Some(Stays::Unreachable(host)));
		let (old, _) = client::recording(HANDOFF_LEVEL - 1, None);
		let link = &mut s.host_mut(host).expect("the host").link;
		link.attach(old, Identity::local());
		assert_eq!(s.tab_stays(tab), Some(Stays::Outdated(host)));
		s.pane_mut(pane).expect("its shell").exited = Some(0);
		assert_eq!(s.tab_stays(tab), Some(Stays::Kind));
	}
}
