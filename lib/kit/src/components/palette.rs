//! Command palette chrome backed by a reusable listbox and a document-driven
//! source.

use std::{collections::HashMap, rc::Rc};

use stencil_icons::AnyIcon;
use stencil_textbuf::fuzzy::{self, Match};
use stencil_ui::{
	Document, Event, EventKind, Handle, Key, NodeId, RetainedComponent, Sheet, Tag, sheet,
};

use super::{
	Activation, Kbd, Listbox, ListboxAction, ListboxGroupSlot, ListboxHandle, ListboxMatcher,
	ListboxQuery, ListboxRow, popover::show_overlay,
};

/// The `data-component` identity of the retained palette shell (`#pal`): its
/// card, top row, input, list and status carry `::part()` hooks
/// (`card`/`top`/`input`/`list`/`status`/`foot`) for a theme or app sheet.
pub const PALETTE_HOST: &str = "kit-palette";

/// The [`Palette`] component sheet (`:host`/`::part`).
pub const PALETTE_SHEET: Sheet = sheet!("kit-palette.css", "../../styles/palette.css");

/// Typed actions emitted by a retained [`Palette`] on its root `#pal` node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteEvent {
	/// The palette opened.
	Open,
	/// The palette closed (after activation or dismissal).
	Close,
	/// The palette was dismissed without activating an item.
	Dismiss,
	/// The search input changed to this query.
	Input(String),
	/// Source row at `index` was activated.
	Activate(usize, Activation),
}

/// Supplied palette entries and optional group ordering.
pub trait PaletteSource: 'static {
	/// Returns candidates for the raw query, including any pre-ranked entries.
	fn rows(&self, doc: &Document, query: &str) -> Vec<PaletteRow>;
	/// Orders groups when scores tie; `None` preserves source order.
	fn group_rank(&self, _group: &str) -> Option<u32> {
		None
	}
}

/// Callback run when a palette entry is activated or the palette closes.
pub type PaletteAction = Rc<dyn Fn(&mut Document)>;

/// A palette row action receives the activation's input context.
pub type PaletteRun = Rc<dyn Fn(&mut Document, &Activation)>;

/// What happens after a palette entry runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaletteAfter {
	/// Close, run the action, then restore the opener's focus.
	#[default]
	CloseRestore,
	/// Close and run the action without restoring the opener.
	CloseKeepFocus,
	/// Run the action without closing the palette.
	StayOpen,
}

/// A palette entry and its action.
pub struct PaletteRow {
	/// Group heading.
	pub group:    String,
	/// Decorative icon.
	pub icon:     Option<AnyIcon>,
	/// Searchable label.
	pub label:    String,
	/// Dim trailing detail.
	pub detail:   String,
	/// Keycap labels.
	pub keys:     Vec<String>,
	/// Destructive styling.
	pub danger:   bool,
	/// Current-value check marker.
	pub selected: bool,
	/// Precomputed rank; bypasses fuzzy filtering.
	pub score:    Option<f64>,
	/// Precomputed matched character indices.
	pub marks:    Option<Vec<usize>>,
	/// The entry's identity across listings ([`ListboxRow::key`]).
	pub key:      Option<u64>,
	/// Stamp of the data the row slot draws ([`ListboxRow::revision`]):
	/// a change rebuilds the retained option and runs the slot again.
	pub revision: u64,
	/// Action invoked when the row is activated.
	pub on_run:   PaletteRun,
	/// Close and focus policy applied around the action.
	pub after:    PaletteAfter,
}

impl PaletteRow {
	/// Creates a labeled row with an activation action.
	pub fn new(
		label: impl Into<String>,
		on_run: impl Fn(&mut Document, &Activation) + 'static,
	) -> Self {
		Self {
			group:    String::new(),
			icon:     None,
			label:    label.into(),
			detail:   String::new(),
			keys:     Vec::new(),
			danger:   false,
			selected: false,
			score:    None,
			marks:    None,
			key:      None,
			revision: 0,
			on_run:   Rc::new(on_run),
			after:    PaletteAfter::default(),
		}
	}

	/// Sets what happens to the palette and focus when this row runs.
	#[must_use]
	pub const fn after(mut self, after: PaletteAfter) -> Self {
		self.after = after;
		self
	}

	fn list_row(&self) -> ListboxRow {
		ListboxRow {
			group:    self.group.clone(),
			icon:     self.icon,
			label:    self.label.clone(),
			detail:   self.detail.clone(),
			keys:     self.keys.clone(),
			danger:   self.danger,
			selected: self.selected,
			score:    self.score,
			marks:    self.marks.clone(),
			key:      self.key,
			revision: self.revision,
		}
	}
}

type Slot = Box<dyn FnOnce(&mut Document, NodeId)>;
type EmptySlot = Rc<dyn Fn(&mut Document, NodeId)>;
type RowSlot = Rc<dyn Fn(&mut Document, NodeId, usize)>;
type KeyHandler = Rc<dyn Fn(&mut Document, &mut Event) -> bool>;
/// Updates the footer status node with the visible result count.
pub type PaletteStatus = Rc<dyn Fn(&mut Document, NodeId, usize)>;

/// Configures a hidden `#pal` layer and its `.cmdk` card.
pub struct Palette {
	source:      Rc<dyn PaletteSource>,
	placeholder: String,
	label:       String,
	top:         Option<Slot>,
	lead:        Option<Slot>,
	foot:        Option<Slot>,
	empty:       Option<EmptySlot>,
	row_slot:    Option<RowSlot>,
	group_slot:  Option<ListboxGroupSlot>,
	on_key:      Option<KeyHandler>,
	matcher:     Option<ListboxMatcher>,
	on_close:    Option<PaletteAction>,
	status:      Option<PaletteStatus>,
	on_input:    Option<PaletteAction>,
	row_class:   String,
	on_dismiss:  Option<PaletteAction>,
}

impl Palette {
	/// Creates a palette driven by `source`.
	pub fn new(source: impl PaletteSource) -> Self {
		Self {
			source:      Rc::new(source),
			placeholder: String::new(),
			label:       stencil_i18n::tr!("palette.name").into(),
			top:         None,
			lead:        None,
			foot:        None,
			empty:       None,
			row_slot:    None,
			group_slot:  None,
			on_key:      None,
			matcher:     None,
			on_close:    None,
			status:      None,
			on_input:    None,
			row_class:   String::new(),
			on_dismiss:  None,
		}
	}

	/// Mounts this palette under `parent` and returns its handle.
	pub fn mount(self, doc: &mut Document, parent: NodeId) -> PaletteHandle {
		let root = doc.mount_component::<Self>(parent, self);
		doc.component_state::<Self>(root)
			.expect("mounted palette state")
			.handle()
	}

	/// Sets the search placeholder.
	#[must_use]
	pub fn placeholder(mut self, text: impl Into<String>) -> Self {
		self.placeholder = text.into();
		self
	}

	/// Names the dialog for assistive technology.
	#[must_use]
	pub fn label(mut self, text: impl Into<String>) -> Self {
		self.label = text.into();
		self
	}

	/// Mounts a scope strip between the input and list.
	#[must_use]
	pub fn top(mut self, slot: impl FnOnce(&mut Document, NodeId) + 'static) -> Self {
		self.top = Some(Box::new(slot));
		self
	}

	/// Replaces the search glyph with caller-provided content.
	#[must_use]
	pub fn lead(mut self, slot: impl FnOnce(&mut Document, NodeId) + 'static) -> Self {
		self.lead = Some(Box::new(slot));
		self
	}

	/// Fills the footer with caller-provided hints.
	#[must_use]
	pub fn foot(mut self, slot: impl FnOnce(&mut Document, NodeId) + 'static) -> Self {
		self.foot = Some(Box::new(slot));
		self
	}

	/// Supplies the empty result content.
	#[must_use]
	pub fn empty(mut self, slot: impl Fn(&mut Document, NodeId) + 'static) -> Self {
		self.empty = Some(Rc::new(slot));
		self
	}

	/// Adds app-specific content to each option (`node`, source row) as it
	/// mounts and whenever its row's revision changes: the list mounts the
	/// options near its scrollport, so this runs for those, and for others
	/// as they scroll in. It reads the projection the source filled for the
	/// row and sends effects as typed actions ([`Document::emit`]).
	#[must_use]
	pub fn row_slot(mut self, slot: impl Fn(&mut Document, NodeId, usize) + 'static) -> Self {
		self.row_slot = Some(Rc::new(slot));
		self
	}

	/// Patches app-specific controls when a group heading mounts or is listed
	/// again.
	#[must_use]
	pub fn group_slot(mut self, slot: impl Fn(&mut Document, NodeId, &str) + 'static) -> Self {
		self.group_slot = Some(Rc::new(slot));
		self
	}

	/// Intercepts input keys before palette navigation; return true when
	/// handled.
	#[must_use]
	pub fn on_key(mut self, f: impl Fn(&mut Document, &mut Event) -> bool + 'static) -> Self {
		self.on_key = Some(Rc::new(f));
		self
	}

	/// Runs whenever the palette closes, including dismissal and activation.
	#[must_use]
	pub fn on_close(mut self, f: impl Fn(&mut Document) + 'static) -> Self {
		self.on_close = Some(Rc::new(f));
		self
	}

	/// Runs when the palette is closed without activating a row.
	#[must_use]
	pub fn on_dismiss(mut self, f: impl Fn(&mut Document) + 'static) -> Self {
		self.on_dismiss = Some(Rc::new(f));
		self
	}

	/// Adds a footer status slot updated after each list refresh.
	#[must_use]
	pub fn status(mut self, f: impl Fn(&mut Document, NodeId, usize) + 'static) -> Self {
		self.status = Some(Rc::new(f));
		self
	}

	/// Runs before refreshing a changed query; it may edit the input or close
	/// the palette.
	#[must_use]
	pub fn on_input(mut self, f: impl Fn(&mut Document) + 'static) -> Self {
		self.on_input = Some(Rc::new(f));
		self
	}

	/// Adds an application-specific class to every option.
	#[must_use]
	pub fn row_class(mut self, class: impl Into<String>) -> Self {
		self.row_class = class.into();
		self
	}

	/// Overrides filtering and ordering, including application-specific pinned
	/// groups.
	#[must_use]
	pub fn matcher(
		mut self,
		f: impl Fn(&str, &[ListboxRow]) -> Vec<(usize, Match)> + 'static,
	) -> Self {
		self.matcher = Some(Rc::new(f));
		self
	}
}

/// Retained component state for a mounted [`Palette`].
pub struct PaletteState {
	root:       NodeId,
	input:      NodeId,
	card:       NodeId,
	foot:       NodeId,
	source:     Rc<dyn PaletteSource>,
	actions:    Vec<(PaletteRun, PaletteAfter)>,
	restore:    Option<NodeId>,
	list:       ListboxHandle,
	on_close:   Option<PaletteAction>,
	on_dismiss: Option<PaletteAction>,
	status:     Option<(NodeId, PaletteStatus)>,
	on_input:   Option<PaletteAction>,
}

impl PaletteState {
	/// Returns a handle to this mounted palette.
	pub const fn handle(&self) -> PaletteHandle {
		PaletteHandle { root: self.root, input: self.input, card: self.card, foot: self.foot }
	}
}

/// Mounted palette nodes and operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteHandle {
	/// Overlay layer.
	pub root:  NodeId,
	/// Search input.
	pub input: NodeId,
	/// Card container.
	pub card:  NodeId,
	/// Footer slot.
	pub foot:  NodeId,
}

impl Handle for PaletteHandle {
	fn root(&self) -> NodeId {
		self.root
	}
}

/// Hides palette layer `root`, after its exit when its stylesheet gives one
/// ([`crate::motion::leave`]).
fn hide(doc: &mut Document, root: NodeId) {
	doc.retire_top_layer(root);
	crate::motion::leave(doc, root, move |doc| {
		doc.hide_top_layer(root);
		doc.set_attr(root, "hidden", true);
	});
}

impl PaletteHandle {
	/// Whether the overlay is open: shown, and not leaving
	/// ([`crate::motion::leave`]).
	pub fn is_open(self, doc: &Document) -> bool {
		doc.attr(self.root, "hidden").is_none() && !doc.is_exiting(self.root)
	}

	/// The most recent opener, retained while an activated action transfers
	/// focus.
	pub fn opener(self, doc: &Document) -> Option<NodeId> {
		doc.component_state::<Palette>(self.root)
			.and_then(|s| s.restore)
	}

	/// Opens the palette, remembers focus and refreshes the source.
	pub fn open(self, doc: &mut Document) {
		if self.is_open(doc) {
			return;
		}
		// Opened again while it leaves: it stays.
		doc.cancel_exit(self.root);
		let restore = doc.focused();
		doc.update_component::<Palette, _>(self.root, |_, s| {
			s.restore = restore;
		});
		doc.set_input_value(self.input, "");
		doc.remove_attr(self.root, "hidden");
		doc.set_attr(self.input, "aria-expanded", "true");
		show_overlay(
			doc,
			self.root,
			None,
			stencil_ui::top_layer::LayerTier::Modal,
			stencil_ui::top_layer::InputTrap::Modal,
		);
		doc.set_layer_light_boundary(self.root, self.card, None);
		doc.on_layer_dismiss(self.root, move |doc| self.close(doc));
		doc.focus(self.input);
		self.relist(doc);
		doc.emit(self.root, PaletteEvent::Open);
	}

	/// Hides the palette and restores the opener when still present.
	pub fn close(self, doc: &mut Document) {
		if !self.is_open(doc) {
			return;
		}
		let (restore, on_close, on_dismiss) = doc
			.component_state::<Palette>(self.root)
			.map_or_default(|s| (s.restore, s.on_close.clone(), s.on_dismiss.clone()));
		hide(doc, self.root);
		doc.set_attr(self.input, "aria-expanded", "false");
		doc.remove_attr(self.input, "aria-activedescendant");
		if let Some(node) = restore.filter(|&node| doc.contains(node)) {
			doc.focus(node);
		} else {
			doc.blur();
		}
		if let Some(on_close) = on_close {
			on_close(doc);
		}
		if let Some(on_dismiss) = on_dismiss {
			on_dismiss(doc);
		}
		doc.emit(self.root, PaletteEvent::Dismiss);
		doc.emit(self.root, PaletteEvent::Close);
	}

	/// Toggles visibility.
	pub fn toggle(self, doc: &mut Document) {
		if self.is_open(doc) {
			self.close(doc);
		} else {
			self.open(doc);
		}
	}

	/// The raw search query, including prefixes.
	pub fn query(self, doc: &Document) -> String {
		doc.input_value(self.input).to_owned()
	}

	/// Changes the query and refreshes the source.
	pub fn set_query(self, doc: &mut Document, query: &str) {
		doc.set_input_value(self.input, query);
		self.input_changed(doc);
	}

	fn input_changed(self, doc: &mut Document) {
		let Some((list, on_input)) = doc
			.component_state::<Palette>(self.root)
			.map(|s| (s.list, s.on_input.clone()))
		else {
			return;
		};
		list.clear_selection(doc);
		let query = self.query(doc);
		doc.emit(self.root, PaletteEvent::Input(query));
		if let Some(on_input) = on_input {
			on_input(doc);
		}
		if self.is_open(doc) {
			self.relist(doc);
		}
	}

	/// Refreshes rows after the data changes, including asynchronous listings.
	pub fn relist(self, doc: &mut Document) {
		let query = self.query(doc);
		let Some(source) = doc
			.component_state::<Palette>(self.root)
			.map(|s| s.source.clone())
		else {
			return;
		};
		let rows = source.rows(doc, &query);
		let list_rows = rows.iter().map(PaletteRow::list_row).collect();
		let actions = rows
			.into_iter()
			.map(|row| (row.on_run, row.after))
			.collect();
		let mut list_and_status = None;
		doc.update_component::<Palette, _>(self.root, |_, s| {
			s.actions = actions;
			list_and_status = Some((s.list, s.status.clone()));
		});
		let Some((list, status)) = list_and_status else {
			return;
		};
		list.set_rows(doc, list_rows, &query);
		if let Some((node, status)) = status {
			let count = list.len(doc);
			status(doc, node, count);
		}
	}

	/// The underlying listbox, for custom navigation or styling.
	pub fn list(self, doc: &Document) -> Option<ListboxHandle> {
		doc.component_state::<Palette>(self.root).map(|s| s.list)
	}

	/// Runs activated source row `index` under its row's close and focus
	/// policy ([`PaletteAfter`]), once the event that activated it is done.
	fn run(self, doc: &mut Document, index: usize, activation: &Activation) {
		let action = doc
			.component_state::<Palette>(self.root)
			.and_then(|s| s.actions.get(index))
			.cloned();
		let Some((action, after)) = action else {
			return;
		};
		doc.emit(self.root, PaletteEvent::Activate(index, activation.clone()));
		if after == PaletteAfter::StayOpen {
			action(doc, activation);
			return;
		}
		let (restore, on_close) = doc
			.component_state::<Palette>(self.root)
			.map_or_default(|s| (s.restore, s.on_close.clone()));
		hide(doc, self.root);
		doc.set_attr(self.input, "aria-expanded", "false");
		doc.remove_attr(self.input, "aria-activedescendant");
		if doc.focused() == Some(self.input) {
			doc.blur();
		}
		if let Some(on_close) = on_close {
			on_close(doc);
		}
		doc.emit(self.root, PaletteEvent::Close);
		action(doc, activation);
		if after == PaletteAfter::CloseRestore {
			if let Some(node) = restore.filter(|&node| doc.contains(node)) {
				doc.focus(node);
			}
		}
	}
}

impl RetainedComponent for Palette {
	type Action = PaletteEvent;
	type Props<'a> = Self;
	type State = PaletteState;

	const SHEET: Option<(&'static str, &'static Sheet)> = Some((PALETTE_HOST, &PALETTE_SHEET));

	fn mount(doc: &mut Document, parent: NodeId, props: Self) -> (NodeId, PaletteState) {
		let root = doc.create(Tag::Div);
		doc.set_attr(root, "id", "pal");
		doc.set_attr(root, "hidden", true);
		doc.append(parent, root);
		let card = doc.create(Tag::Div);
		doc.add_class(card, "cmdk");
		doc.set_attr(card, "part", "card");
		doc.set_attr(card, "role", "dialog");
		doc.set_attr(card, "aria-label", props.label);
		doc.append(root, card);
		let top = doc.create(Tag::Div);
		doc.add_class(top, "ck-top");
		doc.set_attr(top, "part", "top");
		doc.append(card, top);
		if let Some(lead) = props.lead {
			lead(doc, top);
		} else {
			super::decorative_glyph(doc, |g| g.search, top);
		}
		let input = doc.create(Tag::Input);
		doc.set_attr(input, "autocomplete", "off");
		doc.set_attr(input, "spellcheck", "false");
		doc.set_attr(input, "placeholder", props.placeholder);
		doc.set_attr(input, "aria-label", stencil_i18n::tr!("search.label"));
		doc.set_attr(input, "part", "input");
		doc.set_attr(input, "role", "combobox");
		doc.set_attr(input, "aria-autocomplete", "list");
		doc.append(top, input);
		doc.mount_component::<Kbd>(top, Kbd::default().key("esc"));
		if let Some(slot) = props.top {
			slot(doc, card);
		}
		let source = props.source.clone();
		let mut list = Listbox::new(Vec::new())
			.virtual_rows(true)
			.class("ck-list")
			.row_class(props.row_class)
			.input(input)
			.matcher(move |query, rows| {
				let mut groups: Vec<(f64, u32, usize)> = Vec::new();
				let mut indices = HashMap::new();
				let mut hits = Vec::new();
				for (i, row) in rows.iter().enumerate() {
					let matched = if let Some(score) = row.score {
						Some(Match { score, hits: row.marks.clone().unwrap_or_default() })
					} else {
						fuzzy::fuzzy(query, &row.label).or_else(|| {
							let matched = fuzzy::fuzzy(query, &row.detail)?;
							Some(Match { score: matched.score - 3.0, hits: Vec::new() })
						})
					};
					let Some(matched) = matched else {
						continue;
					};
					let group = *indices.entry(row.group.as_str()).or_insert_with(|| {
						let index = groups.len();
						groups.push((
							matched.score,
							source.group_rank(&row.group).unwrap_or(u32::MAX),
							i,
						));
						index
					});
					groups[group].0 = groups[group].0.max(matched.score);
					hits.push((i, matched, group));
				}
				hits.sort_by(|a, b| {
					let ga = groups[a.2];
					let gb = groups[b.2];
					let best = if query.is_empty() {
						std::cmp::Ordering::Equal
					} else {
						gb.0.total_cmp(&ga.0)
					};
					best
						.then(ga.1.cmp(&gb.1))
						.then(ga.2.cmp(&gb.2))
						.then_with(|| {
							if query.is_empty() {
								std::cmp::Ordering::Equal
							} else {
								b.1.score.total_cmp(&a.1.score)
							}
						})
						.then(a.0.cmp(&b.0))
				});
				hits
					.into_iter()
					.map(|(index, matched, _)| (index, matched))
					.collect()
			});
		if let Some(matcher) = props.matcher {
			list = list.matcher(move |query, rows| matcher(query, rows));
		}
		if let Some(empty) = props.empty {
			list = list.empty(move |doc, parent| empty(doc, parent));
		}
		if let Some(slot) = props.row_slot {
			list = list.row_slot(move |doc, node, index| slot(doc, node, index));
		}
		if let Some(slot) = props.group_slot {
			list = list.group_slot(move |doc, node, group| slot(doc, node, group));
		}
		let list = list.mount(doc, card);
		doc.set_attr(list.root, "part", "list");
		doc.set_attr(input, "aria-expanded", "false");
		doc.remove_attr(input, "aria-activedescendant");
		let foot = doc.create(Tag::Div);
		doc.add_class(foot, "ck-foot");
		doc.set_attr(foot, "part", "foot");
		doc.append(card, foot);
		if let Some(slot) = props.foot {
			slot(doc, foot);
		}
		let status = props.status.map(|status| {
			let node = doc.create(Tag::Span);
			doc.set_attr(node, "part", "status");
			doc.append(foot, node);
			status(doc, node, 0);
			(node, status)
		});
		let handle = PaletteHandle { root, input, card, foot };
		// An activated row runs once the key or click that chose it is
		// done.
		doc.on_action::<ListboxAction>(root, move |doc, action| {
			let ListboxAction::Activate(index, activation) = *action else {
				return false;
			};
			handle.run(doc, index, &activation);
			true
		});
		doc.on_event(root, EventKind::PointerDown, move |doc, ev| {
			if ev.target == root {
				handle.close(doc);
			}
		});
		doc.on_event(input, EventKind::Input, move |doc, _| handle.input_changed(doc));
		let on_key = props.on_key;
		doc.on_event(input, EventKind::KeyDown, move |doc, ev| {
			if on_key.as_ref().is_some_and(|f| f(doc, ev)) {
				ev.prevent();
				ev.stop();
				return;
			}
			if ev.key == Some(Key::Escape) {
				handle.close(doc);
				ev.prevent();
				ev.stop();
				return;
			}
			let query = if doc.input_value(input).is_empty() {
				ListboxQuery::Empty
			} else {
				ListboxQuery::NonEmpty
			};
			if list.key(doc, ev, query) {
				ev.prevent();
				ev.stop();
			}
		});
		(root, PaletteState {
			root,
			input,
			card,
			foot,
			source: props.source,
			actions: Vec::new(),
			restore: None,
			list,
			on_close: props.on_close,
			on_dismiss: props.on_dismiss,
			status,
			on_input: props.on_input,
		})
	}

	fn patch(_doc: &mut Document, _root: NodeId, _state: &mut PaletteState, _props: Self) {}
}
