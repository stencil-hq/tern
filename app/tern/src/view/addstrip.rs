//! The block strip of the New tab buttons ([`Place`]): the tab bar's +, the
//! one under the current session's last side tab, and the one that shows
//! between two side tabs ([`super::tabgap`]).
//!
//! A click on + opens a new tab, holding what new tabs open (a terminal, an
//! agent, or the block chooser, `super::chooser`); a pane dropped on + moves
//! into a new tab of its own (`panedrag::attach_space`), and files dropped on
//! it open each in a new tab (`files::drag::attach_new_tab`). Holding it, its
//! secondary press, resting the pointer on it, or ↓ / → while it has focus
//! stretches an icon-only strip out of it: the blocks a new tab can hold
//! (terminal, agent, files, browser, …), each opening its block in a tab
//! of its own ([`open_block`]), and last a new session. The agent is the one
//! agent blocks run; ▾ beside it lists the others Tern found
//! ([`Block::Agents`]). The first, the terminal ([`LEAD`]), is + itself while
//! the strip is out: it turns into the terminal's icon and opens one. An icon
//! dragged onto a pane instead opens its block on the side of that pane the
//! drop overlay shows ([`land`]; the drag is `panedrag`'s). Esc, input
//! elsewhere, or (when hovering opened it) the pointer leaving folds it back.
//! The morph itself is CSS (`styles/layouts.css`, `.tb-add.open`,
//! `.tb-blocks.open`; the side list's `styles/tabs.css`, `.tn-vt-add`).

use stencil_i18n::tr;
use stencil_icons::IconHandle;
use stencil_kit::MenuItem;
use stencil_math::Vec2;
use stencil_ui::{
	Document, Event, EventKind, Key, NodeId, PointerButton, Tag, TimerId,
	top_layer::{InputTrap, LayerTier},
	ui,
};

use super::{
	Tern,
	commands::Command,
	menus,
	panedrag::{self, Dragged},
	tabgap,
};
use crate::{layout::Dir, program::Program, session::Landing, settings::DEFAULT_AGENT};

/// How long a press on + is held before the strip opens (ms).
const HOLD_MS: f64 = 400.0;

/// How long the pointer rests on + before the strip opens (ms).
const HOVER_MS: f64 = 600.0;

/// How long a hover-opened strip stays after the pointer left + and the
/// strip, so it can come back (ms). On its way from + into the strip, +
/// stays hovered (the strip is its aim target).
const LEAVE_MS: f64 = 250.0;

/// Blocks shared with the chooser. After the terminal both offer the agent
/// agent blocks run.
pub const BLOCKS: [(&str, Command); 11] = [
	("stage.addstrip.terminal", Command::NewShellBlock),
	("stage.crumbs.files", Command::NewFilesBlock),
	("stage.addstrip.browser", Command::NewBrowserBlock),
	("stage.addstrip.note", Command::NewNote),
	("stage.addstrip.database", Command::NewMemoryDatabase),
	("stage.addstrip.notebook", Command::NewNotebook),
	("stage.addstrip.board", Command::NewBoardBlock),
	("stage.addstrip.canvas", Command::NewCanvasBlock),
	("stage.addstrip.task_manager", Command::NewTaskManagerBlock),
	("stage.addstrip.screen", Command::NewScreenBlock),
	("stage.addstrip.git", Command::NewGitBlock),
];

/// The block + turns into while the strip is out, what a new tab holds by
/// default: the terminal.
const LEAD: (&str, Command) = BLOCKS[0];

/// What a strip button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
	/// Opens a block by its regular command.
	Command(Command),
	/// Opens the agent agent blocks run ([`preferred`]).
	Agent,
	/// Lists the agents Tern found, to open one of them.
	Agents,
	/// Opens a new session.
	Session,
}

impl Block {
	/// The block's drag payload, without the `tern-block:` prefix.
	pub const fn id(self) -> &'static str {
		match self {
			Self::Command(command) => command.id(),
			Self::Agent => Command::NewAgentBlock.id(),
			Self::Agents => "agents",
			Self::Session => Command::NewSession.id(),
		}
	}

	/// Whether it is a block, which a pane takes when it is dropped there.
	const fn drags(self) -> bool {
		matches!(self, Self::Command(_) | Self::Agent)
	}

	/// Only accept blocks offered by the strip, never arbitrary commands.
	pub fn from_id(id: &str) -> Option<Self> {
		std::iter::once(Self::Command(LEAD.1))
			.chain(icons().map(|(_, block)| block))
			.find(|block| block.drags() && block.id() == id)
	}
}

/// The icons that stretch out of +, in display and keyboard order.
fn icons() -> impl Iterator<Item = (&'static str, Block)> {
	let rest = BLOCKS[1..]
		.iter()
		.map(|&(key, command)| (key, Block::Command(command)));
	[("stage.chooser.agent", Block::Agent), ("stage.chooser.agent", Block::Agents)]
		.into_iter()
		.chain(rest)
		.chain([("", Block::Session)])
}

/// An agent the strip can open.
struct Agent {
	name:    String,
	icon:    tern_icons::Icon,
	command: String,
}

/// The agents beside `shown`, the one the strip opens.
fn others(agents: Vec<Agent>, shown: Option<&Agent>) -> Vec<Agent> {
	agents
		.into_iter()
		.filter(|agent| shown.is_none_or(|shown| shown.command != agent.command))
		.collect()
}

/// The agents that can start now.
fn agents(app: &Tern) -> Vec<Agent> {
	#[cfg(desktop)]
	return app
		.session
		.agents
		.ready()
		.map(|agent| Agent {
			name:    agent.name.to_owned(),
			icon:    Program::named(agent.id).icon(),
			command: agent.command,
		})
		.collect();
	#[cfg(not(desktop))]
	{
		let _ = app;
		vec![Agent {
			name:    DEFAULT_AGENT.into(),
			icon:    Program::named(DEFAULT_AGENT).icon(),
			command: DEFAULT_AGENT.into(),
		}]
	}
}

/// The agent the strip opens: the one agent blocks run, as Tern found it or
/// as the settings give it, else (none is set) the first of those it found.
fn preferred(app: &Tern) -> Option<Agent> {
	let set = app.session.settings.agent_command.trim();
	let set = if set.is_empty() { DEFAULT_AGENT } else { set };
	let mut found = agents(app);
	if let Some(at) = found.iter().position(|agent| agent.command == set) {
		return Some(found.swap_remove(at));
	}
	if set != DEFAULT_AGENT {
		let program = set.split_whitespace().next().unwrap_or(set);
		let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
		return Some(Agent {
			name:    name.to_owned(),
			icon:    Program::named(name).icon(),
			command: set.to_owned(),
		});
	}
	(!found.is_empty()).then(|| found.swap_remove(0))
}

/// Where a New tab button is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
	/// In the tab bar.
	Bar,
	/// Under the current session's last side tab.
	List,
	/// Between two side tabs.
	Gap,
}

impl Place {
	const ALL: [Self; 3] = [Self::Bar, Self::List, Self::Gap];

	/// Its strip's element id.
	const fn id(self) -> &'static str {
		match self {
			Self::Bar => "tb-blocks",
			Self::List => "vt-blocks",
			Self::Gap => "vt-gap-blocks",
		}
	}

	/// Where the tab it opens goes.
	fn landing(self, app: &Tern) -> Landing {
		match self {
			Self::Bar | Self::List => Landing::Tab,
			Self::Gap => tabgap::before(app).map_or(Landing::Tab, Landing::Before),
		}
	}
}

/// The strips, one per [`Place`].
#[derive(Default)]
pub struct AddStrips([AddStrip; 3]);

impl std::ops::Index<Place> for AddStrips {
	type Output = AddStrip;

	fn index(&self, at: Place) -> &AddStrip {
		&self.0[at as usize]
	}
}

impl std::ops::IndexMut<Place> for AddStrips {
	fn index_mut(&mut self, at: Place) -> &mut AddStrip {
		&mut self.0[at as usize]
	}
}

/// The strip's state.
#[derive(Default)]
pub struct AddStrip {
	/// The pending hold or hover timer.
	timer:   Option<TimerId>,
	/// The strip is out.
	open:    bool,
	/// Resting the pointer on + opened it: it folds once the pointer leaves
	/// both.
	hovered: bool,
	/// A held press opened it: the release's click opens no tab.
	held:    bool,
	/// The pointer is over + or the strip.
	over:    bool,
	/// The agents' menu hangs from it: it waits for a choice.
	menu:    bool,
	/// The New tab button.
	button:  Option<NodeId>,
	/// Its icon: + while the strip is folded, [`LEAD`]'s while it is out.
	icon:    Option<IconHandle>,
	/// The strip.
	strip:   Option<NodeId>,
	/// The agent's button and icon: the agent it opens is read as the strip
	/// opens.
	agent:   Option<(NodeId, IconHandle)>,
}

/// Fills `strip` with the blocks' icons but [`LEAD`]'s and wires New tab
/// button `button` at `at`, whose icon is `icon` ([`click`] stays its click
/// handler). The pointer is over both while it is over one of `hover`.
pub fn mount(
	ui: &mut Document,
	at: Place,
	button: NodeId,
	icon: IconHandle,
	strip: NodeId,
	hover: &[NodeId],
) -> AddStrip {
	let mut agent = None;
	for (i, (key, block)) in icons().enumerate() {
		let (name, glyph) = match block {
			Block::Command(command) => (tr!(key).to_string(), command.icon()),
			Block::Agent => (tr!(key).to_string(), tern_icons::Icon::AppOmp),
			Block::Agents => (tr!(key).to_string(), tern_icons::Icon::Chev),
			Block::Session => (Command::NewSession.label().to_string(), tern_icons::Icon::Layers),
		};
		let tip = match block {
			Block::Command(command) => title(&name, command),
			Block::Session => title(&name, Command::NewSession),
			Block::Agent | Block::Agents => name.clone(),
		};
		let btn = ui.create(Tag::Button);
		ui.append(strip, btn);
		ui!(patch ui, btn =>
			<button class="icon-btn tb-blk" style:--i={i} aria-label={name} title={tip}
				on:pointerdown={move |doc, ev| {
					if block.drags() {
						let ev = ev.clone();
						super::defer_tracked(doc, move |app| panedrag::arm(app, Dragged::Block(block), &ev));
					}
				}}
				on:click={move |doc, ev| {
					let button = ev.current;
					super::defer(doc, move |app| match block {
						Block::Agents => list_agents(app, at, button),
						_ => choose(app, at, block),
					});
				}}/>
		);
		let glyph = IconHandle::mount(glyph, ui, btn);
		match block {
			Block::Agent => agent = Some((btn, glyph)),
			Block::Agents => ui.add_class(btn, "tb-more"),
			Block::Session => ui.add_class(btn, "tb-session"),
			Block::Command(_) => {},
		}
	}
	// The pointer heading from + into the strip keeps + hovered on the way
	// (an inert, folded strip takes no pointer and holds nothing).
	ui.set_aim_host(strip, Some(button));
	ui.set_attr(strip, "id", at.id());
	ui.set_attr(strip, "inert", true);
	ui.set_attr(button, "aria-haspopup", "true");
	ui.set_attr(button, "aria-controls", at.id());
	ui.set_attr(button, "aria-expanded", "false");
	ui.on_layer_dismiss(strip, move |doc| super::defer_tracked(doc, move |app| close(app, at)));
	ui.on_event(button, EventKind::PointerDown, move |doc, ev| press(doc, at, ev));
	for kind in [EventKind::PointerUp, EventKind::PointerCancel] {
		ui.on_event(button, kind, move |doc, _| {
			super::defer_tracked(doc, move |app| stop_timer(app, at));
		});
	}
	for node in [button, strip] {
		ui.on_event(node, EventKind::KeyDown, move |doc, ev| key(doc, at, button, strip, ev));
	}
	for &node in hover {
		ui.on_event(node, EventKind::PointerEnter, move |doc, _| {
			super::defer_tracked(doc, move |app| enter(app, at));
		});
		ui.on_event(node, EventKind::PointerLeave, move |doc, _| {
			super::defer_tracked(doc, move |app| {
				exit(app, at);
			});
		});
	}
	AddStrip {
		button: Some(button),
		icon: Some(icon),
		strip: Some(strip),
		agent,
		..AddStrip::default()
	}
}

/// Whether a strip is out.
pub fn is_open(app: &Tern) -> bool {
	Place::ALL.iter().any(|&at| open_at(app, at))
}

/// Whether the strip at `at` is out.
pub fn open_at(app: &Tern, at: Place) -> bool {
	app.tabbar.add[at].open
}

/// The strip at `at`.
pub fn strip(app: &Tern, at: Place) -> Option<NodeId> {
	app.tabbar.add[at].strip
}

/// A block's tooltip: its name, with its command's keys when it has some.
fn title(name: &str, command: Command) -> String {
	let keys = command.shortcut();
	if keys.is_empty() {
		name.to_owned()
	} else {
		format!("{name}  {keys}")
	}
}

/// A click on the + at `at`: a new tab there; while the strip is out, + is
/// [`LEAD`]'s icon, which it opens in a tab of its own.
pub fn click(app: &mut Tern, at: Place) {
	if std::mem::take(&mut app.tabbar.add[at].held) {
		return;
	}
	if at == Place::Gap && tabgap::taken(app) {
		return;
	}
	if app.tabbar.add[at].open {
		choose(app, at, Block::Command(LEAD.1));
	} else {
		choose(app, at, Block::Command(Command::NewTab));
	}
}

/// A press on +: the secondary button (⌃ on macOS) opens the strip now, the
/// primary one once held [`HOLD_MS`]; with the strip out, it may start
/// dragging [`LEAD`] as the strip's icons do.
fn press(doc: &mut Document, at: Place, ev: &mut Event) {
	if ev.button == PointerButton::Secondary || (cfg!(target_os = "macos") && ev.mods.secondary) {
		ev.stop();
		super::defer_tracked(doc, move |app| {
			app.tabbar.add[at].held = false;
			open(app, at, false);
		});
		return;
	}
	let ev = ev.clone();
	super::defer_tracked(doc, move |app| arm(app, at, &ev));
}

fn arm(app: &mut Tern, at: Place, ev: &Event) {
	app.tabbar.add[at].held = false;
	stop_timer(app, at);
	if ev.button != PointerButton::Primary {
		return;
	}
	if app.tabbar.add[at].open {
		panedrag::arm(app, Dragged::Block(Block::Command(LEAD.1)), ev);
		return;
	}
	let Some(button) = app.tabbar.add[at].button else {
		return;
	};
	let timer = app.ui.after_for(button, HOLD_MS, move |doc| {
		super::defer_tracked(doc, move |app| {
			app.tabbar.add[at].timer = None;
			app.tabbar.add[at].held = true;
			open(app, at, false);
		});
	});
	app.tabbar.add[at].timer = Some(timer);
}

/// The pointer came over + or the strip: resting on + opens it after
/// [`HOVER_MS`].
pub fn enter(app: &mut Tern, at: Place) {
	app.tabbar.add[at].over = true;
	if app.tabbar.add[at].timer.is_some() || app.tabbar.add[at].open {
		return;
	}
	let Some(button) = app.tabbar.add[at].button else {
		return;
	};
	let timer = app.ui.after_for(button, HOVER_MS, move |doc| {
		super::defer_tracked(doc, move |app| {
			app.tabbar.add[at].timer = None;
			if app.tabbar.add[at].over && !app.tabbar.add[at].open {
				open(app, at, true);
			}
		});
	});
	app.tabbar.add[at].timer = Some(timer);
}

/// The pointer is over neither + nor the strip.
pub fn exit(app: &mut Tern, at: Place) {
	app.tabbar.add[at].over = false;
	stop_timer(app, at);
	leave(app, at);
}

/// The pointer left + or the strip: a hover-opened strip folds once the
/// pointer is over neither.
fn leave(app: &mut Tern, at: Place) {
	if !app.tabbar.add[at].hovered || !app.tabbar.add[at].open {
		return;
	}
	let Some(button) = app.tabbar.add[at].button else {
		return;
	};
	app.ui.debounce(button, LEAVE_MS, move |doc| {
		super::defer_tracked(doc, move |app| {
			let add = &app.tabbar.add[at];
			if add.open && add.hovered && !add.over && !add.menu {
				close(app, at);
			}
		});
	});
}

/// The open menu closed: a strip it hung from folds as when the pointer
/// leaves it, unless the pointer is back.
pub fn menu_closed(app: &mut Tern) {
	for at in Place::ALL {
		if std::mem::take(&mut app.tabbar.add[at].menu) && !app.tabbar.add[at].over {
			leave(app, at);
		}
	}
}

/// Cancels the pending hold or hover timer.
fn stop_timer(app: &mut Tern, at: Place) {
	let Some(timer) = app.tabbar.add[at].timer.take() else {
		return;
	};
	if let Some(button) = app.tabbar.add[at].button {
		app.ui.cancel_timer_for(button, timer);
	}
}

/// The strip's icons, in [`icons`]' order. A side strip also holds the space
/// + stands in, drawn before them.
fn buttons(ui: &Document, strip: NodeId) -> impl Iterator<Item = NodeId> + '_ {
	let children = ui.children(strip).iter().copied();
	children.filter(|&n| ui.node(n).tag() == Some(Tag::Button))
}

/// The strip's icons whose blocks can open now.
pub fn offered(ui: &Document, strip: NodeId) -> impl Iterator<Item = NodeId> + '_ {
	buttons(ui, strip).filter(|&n| !ui.has_class(n, "off"))
}

/// The blocks that can open now, in the strip's order: + ([`LEAD`]), then
/// the strip's icons.
fn shown(ui: &Document, button: NodeId, strip: NodeId) -> Vec<NodeId> {
	std::iter::once(button).chain(offered(ui, strip)).collect()
}

/// Stretches the strip out of + (`hovered`: by resting the pointer on it),
/// + turning into [`LEAD`]. Input outside it and + folds it.
fn open(app: &mut Tern, at: Place, hovered: bool) {
	stop_timer(app, at);
	let add = &app.tabbar.add[at];
	let (Some(button), Some(icon), Some(strip)) = (add.button, add.icon, add.strip) else {
		return;
	};
	let agent = preferred(app);
	let several = !others(agents(app), agent.as_ref()).is_empty();
	if let (Some(agent), Some((button, glyph))) = (&agent, app.tabbar.add[at].agent) {
		glyph.show(&mut app.ui, agent.icon);
		app.ui.set_attr(button, "aria-label", agent.name.clone());
		app.ui.set_attr(button, "title", agent.name.clone());
	}
	let children = buttons(&app.ui, strip).collect::<Vec<_>>();
	for (child, (_, block)) in children.into_iter().zip(icons()) {
		let available = match block {
			Block::Command(command) => command.available(app),
			Block::Agent => agent.is_some(),
			Block::Agents => several,
			Block::Session => Command::NewSession.available(app),
		};
		app.ui.toggle_class(child, "off", !available);
	}
	let (key, lead) = LEAD;
	let name = tr!(key);
	icon.show(&mut app.ui, lead.icon());
	app.ui.add_class(button, "open");
	app.ui.add_class(strip, "open");
	app.ui.remove_attr(strip, "inert");
	app.ui.set_attr(button, "aria-expanded", "true");
	app.ui.set_attr(button, "aria-label", name.clone());
	app.ui.set_attr(button, "title", title(&name, lead));
	app.ui
		.show_top_layer(strip, LayerTier::Popover, InputTrap::None);
	app.ui.set_layer_light_dismiss(strip, Some(button));
	let add = &mut app.tabbar.add[at];
	add.hovered = hovered;
	if !add.open {
		add.open = true;
		app.edited();
	}
	if at != Place::Bar {
		tabgap::spread(app, at);
	}
}

/// Folds the strip back into +, handing focus back to + if it was inside.
pub fn close(app: &mut Tern, at: Place) {
	stop_timer(app, at);
	let add = &app.tabbar.add[at];
	let (Some(button), Some(icon), Some(strip)) = (add.button, add.icon, add.strip) else {
		return;
	};
	if !add.open {
		return;
	}
	app.ui.hide_top_layer(strip);
	let had_focus = app
		.ui
		.focused()
		.is_some_and(|f| app.ui.inclusive_ancestors(f).any(|n| n == strip));
	app.ui.remove_class(button, "open");
	app.ui.remove_class(strip, "open");
	app.ui.set_attr(strip, "inert", true);
	icon.show(&mut app.ui, Command::NewTab.icon());
	app.ui.set_attr(button, "aria-expanded", "false");
	app.ui
		.set_attr(button, "aria-label", tr!("stage.addstrip.new_tab"));
	app.ui.set_attr(button, "title", Command::NewTab.title());
	let add = &mut app.tabbar.add[at];
	add.open = false;
	add.hovered = false;
	add.menu = false;
	if had_focus && at != Place::Gap {
		app.ui.focus(button);
	}
	if at != Place::Bar {
		tabgap::fold(app, at);
	}
	// An auto-hidden column it held out may go back in now.
	super::sidebar::sync(app);
	app.edited();
}

/// Keys on + and in the strip: ↓ or → on + opens it, focus staying on +
/// (now [`LEAD`]); while it is out, ← → Home End move between + and the
/// strip's icons, Esc folds it.
fn key(doc: &mut Document, at: Place, button: NodeId, strip: NodeId, ev: &mut Event) {
	if !doc.has_class(strip, "open") {
		// In the side list ↓ goes to the next row.
		let opens = ev.key == Some(Key::Right) || at == Place::Bar && ev.key == Some(Key::Down);
		if opens {
			ev.prevent();
			super::defer_tracked(doc, move |app| open(app, at, false));
		}
		return;
	}
	let items = shown(doc, button, strip);
	let focused = doc
		.focused()
		.and_then(|f| items.iter().position(|&n| n == f));
	let next = match (&ev.key, focused) {
		(Some(Key::Escape), _) => {
			ev.prevent();
			ev.stop();
			super::defer_tracked(doc, move |app| close(app, at));
			return;
		},
		(Some(Key::Right), Some(i)) => (i + 1) % items.len(),
		(Some(Key::Left), Some(i)) => (i + items.len() - 1) % items.len(),
		(Some(Key::Home), Some(_)) => 0,
		(Some(Key::End), Some(_)) => items.len() - 1,
		_ => return,
	};
	ev.prevent();
	ev.stop();
	doc.focus(items[next]);
}

/// A block's icon chosen: the strip folds and the block opens in a new tab.
fn choose(app: &mut Tern, at: Place, block: Block) {
	let landing = at.landing(app);
	settle(app, at);
	open_block(app, block, landing);
}

/// Before a tab opens from the + at `at`: the strip folds and the session
/// the + stands in becomes the current one. The gap between two tabs stays
/// until the list shows the new one in its place.
fn settle(app: &mut Tern, at: Place) {
	if at == Place::Gap {
		tabgap::take(app);
	}
	if let Some(space) = tabgap::space(app, at)
		&& space != app.session.space
	{
		app.session.switch_space(space);
	}
	close(app, at);
}

/// ▾ beside the agent: the other agents Tern found, each opening in a tab where
/// the strip's blocks do; which one agent blocks run stays as it is.
fn list_agents(app: &mut Tern, at: Place, button: NodeId) {
	let items = others(agents(app), preferred(app).as_ref())
		.into_iter()
		.map(|agent| {
			let command = agent.command;
			MenuItem::new(agent.name)
				.lead(agent.icon)
				.on_click(move |doc: &mut Document| {
					let command = command.clone();
					super::defer(doc, move |app| {
						let landing = at.landing(app);
						settle(app, at);
						open_agent(app, command, landing);
					});
				})
		})
		.collect();
	app.tabbar.add[at].menu = menus::toggle_below(app, button, items).is_some();
}

/// Folds every strip.
fn close_all(app: &mut Tern) {
	for at in Place::ALL {
		close(app, at);
	}
}

/// A block's icon dropped on pane `pane`: the strip folds and the block
/// opens on that pane's `dir` side, as though it had focus (a git block
/// shows its checkout, a terminal starts in its directory).
pub fn land(app: &mut Tern, block: Block, pane: u64, dir: Dir) {
	close_all(app);
	app.session.focus(pane);
	open_block(app, block, Landing::Edge(dir));
}

/// A block's icon dropped on a card of a Workplane: the strip folds and the
/// block opens hanging off the sheet `card` is or hangs off, as though the
/// card had focus. The tile it opened, if it opened one.
pub fn hang(app: &mut Tern, block: Block, card: u64) -> Option<u64> {
	close_all(app);
	app.session.focus(card);
	open_block(app, block, Landing::Over);
	app.session
		.focus_id()
		.filter(|&pane| pane != card && app.session.tile(pane).is_some())
}

/// The terminal's icon dropped on Workplane `plane`: the strip folds and a
/// shell starts as a sheet at the free place nearest `at` of the plane, in
/// the Workplane's directory. The sheet, if the plane took one.
pub fn lay(app: &mut Tern, plane: u64, at: Vec2) -> Option<u64> {
	close_all(app);
	let cwd = app.session.pane(plane)?.dir.path.clone();
	app.session.dispatch(plane, Some(at), cwd, None)
}

/// Opens the block at `landing` rather than beside the focused pane or
/// right of the active tab.
fn open_block(app: &mut Tern, block: Block, landing: Landing) {
	let command = match block {
		Block::Command(command) => command,
		Block::Session => Command::NewSession,
		Block::Agent => {
			if let Some(agent) = preferred(app) {
				open_agent(app, agent.command, landing);
			}
			return;
		},
		Block::Agents => return,
	};
	app.session.nav.landing = landing;
	command.run(app);
	app.session.nav.landing = Landing::Beside;
}

/// Opens an agent block running `command` at `landing`.
fn open_agent(app: &mut Tern, command: String, landing: Landing) {
	app.session.nav.landing = landing;
	app.session.new_agent_block(command);
	app.session.nav.landing = Landing::Beside;
	app.render();
}

#[cfg(test)]
mod tests {
	use stencil_ui::{InputEvent, Modifiers, Pointer};

	use super::*;
	use crate::{
		session::Session,
		settings::{Settings, TabOrientation},
	};

	#[test]
	fn an_agent_from_the_gap_lands_between_the_two_tabs() {
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.session.new_tab();
		let (first, second) = (app.session.tabs[0].id, app.session.tabs[1].id);
		open_agent(&mut app, "tern acp codex".into(), Landing::Before(second));
		let ids: Vec<u64> = app.session.tabs.iter().map(|t| t.id).collect();
		assert_eq!(ids.len(), 3);
		assert_eq!((ids[0], ids[2]), (first, second));
		assert_eq!(app.session.nav.active, 1);
		let agent = app.session.focused().expect("the agent");
		assert_eq!(agent.agent.command.as_deref(), Some("tern acp codex"));
	}

	#[test]
	fn a_custom_agent_command_is_what_the_strip_opens() {
		let settings =
			Settings { agent_command: "/opt/bin/mine --fast".into(), ..Settings::default() };
		let app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		let agent = preferred(&app).expect("the agent set");
		assert_eq!((agent.name.as_str(), agent.command.as_str()), ("mine", "/opt/bin/mine --fast"));
	}

	/// Side tabs, with the + under them.
	fn side_tabs() -> Tern {
		let settings = Settings { tabs: TabOrientation::Vertical, ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		pass(&mut app, 1000.0);
		app
	}

	fn pass(app: &mut Tern, now: f64) {
		app.ui.update(now);
		app.ui.run_callbacks();
		app.ui.begin_layout_batch();
		app.ui.finish_layout(|_| {});
		app.drain_deferred();
		app.render();
	}

	/// Without agents to open, the side strip shows neither the agent's icon
	/// nor the list of others beside it, and keeps the blocks after them.
	#[cfg(desktop)]
	#[test]
	fn a_side_strip_without_agents_offers_only_blocks() {
		let mut app = side_tabs();
		open(&mut app, Place::List, false);
		let strip = app.tabbar.add[Place::List].strip.expect("the strip");
		let offered: Vec<_> = buttons(&app.ui, strip)
			.zip(icons())
			.filter(|&(node, _)| !app.ui.has_class(node, "off"))
			.map(|(_, (_, block))| block)
			.collect();
		assert!(!offered.contains(&Block::Agent) && !offered.contains(&Block::Agents));
		assert_eq!(offered.first(), Some(&Block::Command(Command::NewFilesBlock)));
		assert_eq!(offered.last(), Some(&Block::Session));
	}

	fn node(app: &Tern, block: Block) -> NodeId {
		let strip = strip(app, Place::List).expect("the strip");
		let at = buttons(&app.ui, strip).zip(icons());
		at.into_iter()
			.find_map(|(node, (_, b))| (b == block).then_some(node))
			.expect("the block's icon")
	}

	fn pointer(app: &mut Tern, node: NodeId, press: Option<bool>) {
		let c = app.ui.rect(node).raw().center();
		let (x, y, mods, pointer) = (c.x, c.y, Modifiers::default(), Pointer::MOUSE);
		let button = PointerButton::Primary;
		app.ui.handle_input(match press {
			None => InputEvent::PointerMove { x, y, pointer, mods },
			Some(true) => InputEvent::PointerDown { x, y, button, clicks: 1, pointer, mods },
			Some(false) => InputEvent::PointerUp { x, y, button, pointer, mods },
		});
		app.drain_deferred();
		app.render();
	}

	/// What shows is what a click opens, however new it is; a press that began
	/// on + stays +'s.
	#[test]
	fn a_click_opens_what_it_was_pressed_on() {
		let mut app = side_tabs();
		let tabs = app.session.tabs.len();
		let add = app.tabbar.add[Place::List].button.expect("the +");
		pointer(&mut app, add, None);
		pass(&mut app, 1000.0 + HOVER_MS + 1.0);
		assert!(open_at(&app, Place::List));
		pass(&mut app, 1000.0 + HOVER_MS + 50.0);
		let note = node(&app, Block::Command(Command::NewNote));
		pointer(&mut app, note, None);
		pointer(&mut app, note, Some(true));
		pass(&mut app, 1000.0 + HOVER_MS + 100.0);
		pointer(&mut app, note, Some(false));
		assert_eq!(app.session.tabs.len(), tabs + 1);
		let opened = app.session.focused().expect("the block");
		assert!(opened.file().is_some(), "the note shows, not a terminal");

		pass(&mut app, 3000.0);
		pointer(&mut app, add, None);
		pass(&mut app, 3000.0 + HOVER_MS - 20.0);
		pointer(&mut app, add, Some(true));
		pass(&mut app, 3000.0 + HOVER_MS + 100.0);
		assert!(!open_at(&app, Place::List), "a press holds the strip back");
		pointer(&mut app, add, Some(false));
		assert_eq!(app.session.tabs.len(), tabs + 2);
	}

	/// The list draws again whenever something in it changes: the keys stay on
	/// the icon they are on.
	#[test]
	fn a_draw_leaves_the_keys_on_the_strips_icon() {
		let mut app = side_tabs();
		open(&mut app, Place::List, false);
		let note = node(&app, Block::Command(Command::NewNote));
		app.ui.focus(note);
		app.session.new_space(Some("api".into()));
		let back = app.session.spaces[0].id;
		app.session.switch_space(back);
		app.render();
		assert!(open_at(&app, Place::List));
		assert_eq!(app.ui.focused(), Some(note));
	}

	fn agent(command: &str) -> Agent {
		Agent {
			name:    command.into(),
			icon:    Program::named(command).icon(),
			command: command.into(),
		}
	}

	#[test]
	fn the_menu_lists_every_found_agent_but_the_one_shown() {
		let commands = |found: &[&str], shown: Option<&str>| {
			let found = found.iter().map(|c| agent(c)).collect();
			let shown = shown.map(agent);
			let rest = others(found, shown.as_ref());
			rest.into_iter().map(|a| a.command).collect::<Vec<_>>()
		};
		assert_eq!(commands(&["claude", "codex"], Some("claude")), ["codex"]);
		assert_eq!(commands(&["codex"], Some("/opt/bin/mine")), ["codex"]);
		assert!(commands(&["codex"], Some("codex")).is_empty());
	}

	/// The strip's own menu keeps it out until it closes; another menu does
	/// not.
	#[test]
	fn only_its_own_menu_holds_a_strip_out() {
		let mut app = side_tabs();
		let items = || vec![MenuItem::new("One")];
		open(&mut app, Place::List, true);
		menus::open_at(&mut app, 600.0, 300.0, items());
		exit(&mut app, Place::List);
		pass(&mut app, 1000.0 + LEAVE_MS + 1.0);
		assert!(!open_at(&app, Place::List));

		open(&mut app, Place::List, true);
		let more = node(&app, Block::Agents);
		app.tabbar.add[Place::List].menu = menus::toggle_below(&mut app, more, items()).is_some();
		exit(&mut app, Place::List);
		pass(&mut app, 3000.0);
		assert!(open_at(&app, Place::List));
		menus::close(&mut app);
		pass(&mut app, 3010.0);
		pass(&mut app, 3010.0 + LEAVE_MS + 1.0);
		assert!(!open_at(&app, Place::List));
	}
}
