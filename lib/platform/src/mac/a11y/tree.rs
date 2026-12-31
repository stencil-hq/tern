use std::rc::Rc;

use accesskit::{Affine, Live, Node, NodeId, Point, Rect, Role};
use stencil_hash::{HashMap, HashSet};

use super::roles;

pub(super) struct Entry {
	/// Shared with the document that sent it.
	pub node:   Rc<Node>,
	pub parent: Option<NodeId>,
}

/// An update of the root tree as
/// [`Host::update_accessibility`](crate::Host::update_accessibility) takes
/// it.
pub(super) struct Update {
	pub nodes: Vec<(NodeId, Rc<Node>)>,
	pub tree:  Option<accesskit::TreeInfo>,
	pub focus: NodeId,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum Change {
	Title,
	Value,
	Selection,
	Rows,
	Destroyed,
}

#[derive(Default)]
pub(super) struct Events {
	pub changes:       HashSet<(NodeId, Change)>,
	pub announcements: Vec<(String, Live)>,
	pub focus:         bool,
}

#[derive(Default)]
pub(super) struct Tree {
	pub nodes:   HashMap<NodeId, Entry>,
	pub root:    Option<NodeId>,
	pub focus:   Option<NodeId>,
	pub key:     bool,
	/// True while `nodes` holds only a focused-element chain snapshot rather
	/// than the complete document tree.
	pub shallow: bool,
}

impl Tree {
	pub fn focused(&self) -> Option<NodeId> {
		self.focus.filter(|_| self.key)
	}

	pub fn set_key(&mut self, key: bool) -> Events {
		let before = self.focused();
		self.key = key;
		Events { focus: before != self.focused(), ..Events::default() }
	}

	pub fn apply<P>(&mut self, update: Update, proxies: &HashMap<NodeId, P>) -> Events {
		let observed = |id| proxies.contains_key(&id);
		let mut events = Events::default();
		if self.root.is_none() && update.tree.is_none() {
			return events;
		}
		let before = self.focused();
		self.focus = Some(update.focus);
		events.focus = before != self.focused();
		let mut detached = Vec::new();
		let mut attached = Vec::new();
		let mut selection = Vec::new();
		if let Some(info) = update.tree {
			if let Some(old) = self.root.replace(info.root)
				&& old != info.root
			{
				detached.push((None, old));
			}
			// A replacement tree may omit nodes that a previous full or shallow
			// snapshot held under a different parent chain; detach any node not
			// present in the replacement update so it is pruned cleanly below.
			// Only prune unmentioned nodes when the replacement update carries
			// nodes (a root-reparent update with empty `nodes` keeps existing
			// descendants attached under the promoted root).
			if !update.nodes.is_empty() {
				let keep: HashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
				for (&id, entry) in &self.nodes {
					if id != info.root && !keep.contains(&id) {
						detached.push((entry.parent, id));
					}
				}
			}
		}
		for (id, node) in update.nodes {
			let old = self.nodes.get(&id);
			let parent = old.and_then(|e| e.parent);
			let old = old.map(|e| &*e.node);
			if let Some(live) = node.live().filter(|l| *l != Live::Off)
				&& old.is_none_or(|o| {
					o.live() != Some(live) || o.label() != node.label() || o.value() != node.value()
				})
				&& let Some(text) = node
					.label()
					.filter(|s| !s.is_empty())
					.or(node.value())
					.filter(|s| !s.is_empty())
			{
				events.announcements.push((text.to_owned(), live));
			}
			// A transcript append or a sliding virtual window should not
			// unlink and relink a long common prefix/suffix.
			let old_children = old.map_or(&[][..], Node::children);
			let children = node.children();
			let prefix = old_children
				.iter()
				.zip(children)
				.take_while(|(a, b)| a == b)
				.count();
			let (removed, added) = (&old_children[prefix..], &children[prefix..]);
			let edges_changed = !removed.is_empty() || !added.is_empty();
			if edges_changed {
				let suffix = removed
					.iter()
					.rev()
					.zip(added.iter().rev())
					.take_while(|(a, b)| a == b)
					.count();
				detached.extend(
					removed[..removed.len() - suffix]
						.iter()
						.map(|&child| (Some(id), child)),
				);
				attached.extend(
					added[..added.len() - suffix]
						.iter()
						.map(|&child| (id, child)),
				);
			}
			if !proxies.is_empty()
				&& old.and_then(Node::is_selected).unwrap_or(false)
					!= node.is_selected().unwrap_or(false)
			{
				selection.push(id);
			}
			// New/removed run edges are covered by the parent's children diff.
			if node.role() == Role::TextRun
				&& let Some(parent) = parent
				&& observed(parent)
				&& old.is_some_and(|o| o.value() != node.value())
			{
				events.changes.insert((parent, Change::Value));
			}
			if let Some(old) = old
				&& observed(id)
			{
				if roles::title(old) != roles::title(&node) {
					events.changes.insert((id, Change::Title));
				}
				if roles::value(old) != roles::value(&node) || (edges_changed && roles::text(&node)) {
					events.changes.insert((id, Change::Value));
				}
				if old.text_selection() != node.text_selection() {
					events.changes.insert((id, Change::Selection));
				}
			}
			self.nodes.insert(id, Entry { node, parent });
		}
		// Detach before linking: updates may send parents/children in any order,
		// including a subtree moving out of a parent that is itself removed.
		for &(old, id) in &detached {
			if let Some(e) = self.nodes.get_mut(&id)
				&& e.parent == old
			{
				e.parent = None;
			}
		}
		for (parent, id) in attached {
			if let Some(e) = self.nodes.get_mut(&id) {
				e.parent = Some(parent);
			}
		}
		if let Some(root) = self.root.and_then(|id| self.nodes.get_mut(&id)) {
			root.parent = None;
		}
		for (_, id) in detached {
			if Some(id) != self.root && self.nodes.get(&id).is_some_and(|e| e.parent.is_none()) {
				self.prune(id, &observed, &mut events);
			}
		}
		for id in selection {
			if let Some(parent) = self.container(id)
				&& observed(parent)
			{
				events.changes.insert((parent, Change::Rows));
			}
		}
		events
	}

	fn prune(&mut self, id: NodeId, observed: &impl Fn(NodeId) -> bool, events: &mut Events) {
		let Some(e) = self.nodes.remove(&id) else {
			return;
		};
		if observed(id) {
			events.changes.insert((id, Change::Destroyed));
		}
		for &child in e.node.children() {
			if self.parent(child) == Some(id) {
				self.prune(child, observed, events);
			}
		}
	}

	pub fn node(&self, id: NodeId) -> Option<&Node> {
		Some(&self.nodes.get(&id)?.node)
	}

	pub fn parent(&self, id: NodeId) -> Option<NodeId> {
		self.nodes.get(&id)?.parent
	}

	fn container(&self, id: NodeId) -> Option<NodeId> {
		std::iter::successors(self.parent(id), |&id| self.parent(id))
			.find(|&id| self.node(id).is_some_and(|n| roles::container(n.role())))
	}

	pub fn exposed(&self, id: NodeId, n: &Node) -> bool {
		!n.is_hidden()
			&& n.role() != Role::TextRun
			&& (n.role() != Role::GenericContainer
				|| self.focused() == Some(id)
				|| n.label().is_some()
				|| n.text_selection().is_some()
				|| n.live().is_some_and(|l| l != Live::Off)
				|| roles::scroll(n))
	}

	pub fn exposed_parent(&self, id: NodeId) -> Option<NodeId> {
		std::iter::successors(self.parent(id), |&id| self.parent(id))
			.find(|&id| self.node(id).is_some_and(|n| self.exposed(id, n)))
	}

	pub fn children(&self, id: NodeId, visit: &mut impl FnMut(NodeId)) {
		if let Some(n) = self.node(id) {
			for &id in n.children() {
				let Some(child) = self.node(id) else {
					continue;
				};
				if self.exposed(id, child) {
					visit(id);
				} else if !child.is_hidden() && child.role() != Role::TextRun {
					self.children(id, visit);
				}
			}
		}
	}

	pub fn items(&self, id: NodeId, visit: &mut impl FnMut(NodeId, &Node)) {
		self.children(id, &mut |child| {
			if let Some(n) = self.node(child) {
				if roles::item(n.role()) {
					visit(child, n);
				}
				if !roles::container(n.role()) {
					self.items(child, visit);
				}
			}
		});
	}

	pub fn transform(&self, id: NodeId) -> Affine {
		std::iter::successors(Some(id), |&id| self.parent(id))
			.filter_map(|id| self.node(id)?.transform())
			.fold(Affine::IDENTITY, |m, t| *t * m)
	}

	pub fn bounds(&self, id: NodeId) -> Option<Rect> {
		Some(
			self
				.transform(id)
				.transform_rect_bbox(self.node(id)?.bounds()?),
		)
	}

	/// `point` is in the parent's coordinate space. A rotated rectangle's
	/// bounding box alone is not sufficient for hit testing.
	pub fn hit(&self, id: NodeId, point: Point) -> Option<NodeId> {
		let n = self.node(id)?;
		if n.is_hidden() || n.role() == Role::TextRun {
			return None;
		}
		let p = n.transform().map_or(point, |t| t.inverse() * point);
		let inside = n.bounds().is_some_and(|r| r.contains(p));
		if n.clips_children() && !inside {
			return None;
		}
		n.children()
			.iter()
			.rev()
			.find_map(|&child| self.hit(child, p))
			.or_else(|| (inside && self.exposed(id, n)).then_some(id))
	}
}
