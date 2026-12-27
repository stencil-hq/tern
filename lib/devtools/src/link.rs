//! The agent's published [`Model`], the front-end's [`View`] and its queued
//! [`Request`]s. Desktop windows keep a link on each side of a private pipe;
//! headless companions share one in the session.

use std::{cell::RefCell, rc::Rc};

use stencil_thread::Wake;
use stencil_ui::{NodeId, gfx::Rect};

#[cfg(feature = "sources")]
use crate::sources;
use crate::{
	a11y, animations, application, audits, console, device, elements, layers, memory, perf,
	recorder, rendering, styles,
};

/// A [`Link`] as both sides hold it.
pub type Shared = Rc<RefCell<Link>>;

/// The channel between [`crate::Inspector`] and [`crate::Front`].
#[derive(Default)]
pub struct Link {
	#[cfg(any(target_os = "macos", linux_desktop, windows))]
	pub(crate) peer: Option<crate::remote::Peer>,
	/// Requests the front-end queued, applied at the inspected driver's
	/// next [`crate::Inspector::serve`].
	pub requests:    Vec<Request>,
	/// What the agent published.
	pub model:       Model,
	/// What the front-end shows: the agent computes only what it needs.
	pub view:        View,
	/// Wakes the inspected window's driver.
	pub wake_target: Wake,
	/// Wakes the devtools window.
	pub wake_front:  Wake,
	/// The devtools window closed: the inspected driver detaches the agent
	/// and drops it.
	pub closed:      bool,
}

impl Link {
	/// Queues `request` for the agent and wakes the inspected driver.
	pub fn send(&mut self, request: Request) {
		self.requests.push(request);
		self.wake_target();
	}

	/// Wakes the inspected driver (the front-end changed [`Link::view`]).
	pub fn wake_target(&mut self) {
		#[cfg(any(target_os = "macos", linux_desktop, windows))]
		if let Some(peer) = &self.peer {
			peer.input(self.view, std::mem::take(&mut self.requests));
			return;
		}
		self.wake_target.wake();
	}

	/// Wakes the devtools window (the agent published).
	pub fn wake_front(&self) {
		self.wake_front.wake();
	}
}

/// What the front-end asks of the agent.
#[cfg_attr(desktop, derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug)]
pub enum Request {
	/// Selects an element (`$0`), or nothing.
	Select(Option<NodeId>),
	/// Highlights an element or a viewport rect in the inspected window
	/// while the pointer rests on its row, link or layer; `None` hides it.
	Highlight(Option<Highlight>),
	/// Starts or stops picking an element in the inspected window (⇧⌘C).
	Pick(bool),
	/// [`elements`].
	Elements(elements::Request),
	/// [`styles`].
	Styles(styles::Request),
	/// [`console`].
	Console(console::Request),
	/// [`sources`].
	#[cfg(feature = "sources")]
	Sources(sources::Request),
	/// [`perf`].
	Perf(perf::Request),
	/// [`memory`].
	Memory(memory::Request),
	/// [`application`].
	Application(application::Request),
	/// [`layers`].
	Layers(layers::Request),
	/// [`a11y`].
	A11y(a11y::Request),
	/// [`audits`].
	Audits(audits::Request),
	/// [`recorder`].
	Recorder(recorder::Request),
	/// [`animations`].
	Animations(animations::Request),
	/// [`rendering`].
	Rendering(rendering::Request),
	/// [`device`].
	Device(device::Request),
}

/// What [`Request::Highlight`] shows in the inspected window.
#[cfg_attr(desktop, derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq)]
pub enum Highlight {
	/// An element's box model (margin, border, padding, content) and its
	/// label.
	Node(NodeId),
	/// A rect in viewport CSS px (a compositing layer), with a label.
	Rect {
		/// The rect in viewport CSS px.
		rect:  Rect,
		/// Shown beside it.
		label: String,
	},
}

/// What the agent published.
#[derive(Debug, Default)]
pub struct Model {
	/// Bumped whenever the fields below change.
	pub version:     u64,
	/// The inspected window's title.
	pub title:       String,
	/// The selected element (`$0`).
	pub selected:    Option<NodeId>,
	/// Picking is on.
	pub picking:     bool,
	/// [`elements`].
	pub elements:    elements::Model,
	/// [`styles`].
	pub styles:      styles::Model,
	/// [`console`].
	pub console:     console::Model,
	/// [`sources`].
	#[cfg(feature = "sources")]
	pub sources:     sources::Model,
	/// [`perf`].
	pub perf:        perf::Model,
	/// [`memory`].
	pub memory:      memory::Model,
	/// [`application`].
	pub application: application::Model,
	/// [`layers`].
	pub layers:      layers::Model,
	/// [`a11y`].
	pub a11y:        a11y::Model,
	/// [`audits`].
	pub audits:      audits::Model,
	/// [`recorder`].
	pub recorder:    recorder::Model,
	/// [`animations`].
	pub animations:  animations::Model,
	/// [`rendering`].
	pub rendering:   rendering::Model,
	/// [`device`].
	pub device:      device::Model,
}

/// What the front-end shows.
#[cfg_attr(desktop, derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
	/// The main panel.
	pub tab:    Tab,
	/// The Elements panel's sidebar pane.
	pub side:   SideTab,
	/// The drawer's tab, while the drawer is open.
	pub drawer: Option<DrawerTab>,
	/// The device toolbar is shown.
	pub device: bool,
}

impl Default for View {
	fn default() -> Self {
		Self { tab: Tab::Elements, side: SideTab::Styles, drawer: None, device: false }
	}
}

impl View {
	/// Whether `drawer` is the drawer's open tab.
	pub fn drawer_shows(self, drawer: DrawerTab) -> bool {
		self.drawer == Some(drawer)
	}

	/// Whether the Elements sidebar shows `side`.
	pub fn side_shows(self, side: SideTab) -> bool {
		self.tab == Tab::Elements && self.side == side
	}

	/// Whether the console shows anywhere: its panel, or the drawer's tab
	/// under another panel.
	pub fn console_shows(self) -> bool {
		self.tab == Tab::Console || self.drawer_shows(DrawerTab::Console)
	}
}

/// Defines a tab enum with its labels and `ALL`; a tab followed by
/// `if "feature"` exists only with that cargo feature.
macro_rules! tabs {
	($(#[$meta:meta])* $name:ident {
		$($(#[$vmeta:meta])* $variant:ident => $key:literal, $message:literal $(if $feature:literal)?),+ $(,)?
	}) => {
		$(#[$meta])*
		#[cfg_attr(desktop, derive(serde::Serialize, serde::Deserialize))]
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
		pub enum $name {
			$($(#[$vmeta])* $(#[cfg(feature = $feature)])? $variant),+
		}

		impl $name {
			/// Every tab, in strip order.
			pub const ALL: &[Self] = &[$($(#[cfg(feature = $feature)])? Self::$variant),+];

			/// The tab's label.
			pub fn label(self) -> std::borrow::Cow<'static, str> {
				match self {
					$($(#[cfg(feature = $feature)])? Self::$variant => stencil_i18n::tr!($message)),+
				}
			}

			/// The tab's stable identifier.
			pub(crate) const fn key(self) -> &'static str {
				match self {
					$($(#[cfg(feature = $feature)])? Self::$variant => $key),+
				}
			}

			/// The tab's position in [`Self::ALL`].
			pub const fn index(self) -> usize {
				self as usize
			}
		}
	};
}

tabs! {
	/// A main panel.
	Tab {
		/// The DOM tree and its sidebar.
		Elements => "Elements", "tabs.elements",
		/// The log and the Luau REPL.
		Console => "Console", "tabs.console",
		/// Stylesheets and snippets.
		Sources => "Sources", "tabs.sources" if "sources",
		/// Frame timing.
		Performance => "Performance", "tabs.performance",
		/// Document memory.
		Memory => "Memory", "tabs.memory",
		/// The app's state, menus and system integration.
		Application => "Application", "tabs.application",
		/// Compositing layers.
		Layers => "Layers", "tabs.layers",
		/// The accessibility tree.
		Accessibility => "Accessibility", "tabs.accessibility",
		/// Issues found by the audits.
		Audits => "Audits", "tabs.audits",
		/// Recorded interactions.
		Recorder => "Recorder", "tabs.recorder",
	}
}

tabs! {
	/// A pane of the Elements panel's sidebar.
	SideTab {
		/// Matched rules.
		Styles => "Styles", "tabs.styles",
		/// Computed values and the box model.
		Computed => "Computed", "tabs.computed",
		/// Flex and grid containers.
		Layout => "Layout", "tabs.layout",
		/// Handlers on the element and its ancestors.
		Listeners => "Event Listeners", "tabs.event_listeners",
		/// The node's raw state.
		Properties => "Properties", "tabs.properties",
		/// The element's accessibility node.
		Accessibility => "Accessibility", "tabs.accessibility",
	}
}

tabs! {
	/// A tab of the drawer under the main panel (Esc).
	DrawerTab {
		/// The console, under another panel.
		Console => "Console", "tabs.console",
		/// Running animations.
		Animations => "Animations", "tabs.animations",
		/// Paint flashing, layer borders, emulated media.
		Rendering => "Rendering", "tabs.rendering",
		/// Stylesheet edits as diffs.
		Changes => "Changes", "tabs.changes" if "sources",
	}
}
