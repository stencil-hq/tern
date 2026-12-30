//! The flipped content view exposes the app's incremental accessibility tree
//! directly to AppKit. Nodes have stable, lazily created Objective-C
//! identities; an update never builds another snapshot or enumerates the
//! exposed hierarchy.

mod node;
mod roles;
#[cfg(test)]
mod tests;
mod text;
mod tree;

use std::{
	cell::{Cell, RefCell},
	rc::Rc,
	time::{Duration, Instant},
};

use accesskit::{Live, Node, NodeId, Point, Rect};
use objc2::{
	rc::{Retained, Weak},
	runtime::AnyObject,
};
use objc2_app_kit::{
	NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
	NSAccessibilityFocusedUIElementChangedNotification, NSAccessibilityPostNotification,
	NSAccessibilityPostNotificationWithUserInfo, NSAccessibilityPriorityKey,
	NSAccessibilityPriorityLevel, NSAccessibilitySelectedRowsChangedNotification,
	NSAccessibilitySelectedTextChangedNotification, NSAccessibilityTitleChangedNotification,
	NSAccessibilityUIElementDestroyedNotification, NSAccessibilityValueChangedNotification,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString};
use stencil_hash::HashMap;

use self::{
	node::StencilA11yNode,
	tree::{Change, Events, Tree, Update},
};
use super::view::StencilView;
use crate::Event;

const QUIET: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Accessibility {
	view:        RefCell<Option<Weak<StencilView>>>,
	tree:        RefCell<Tree>,
	proxies:     RefCell<HashMap<NodeId, Retained<StencilA11yNode>>>,
	read:        Cell<Option<Instant>>,
	/// True while the current `AccessibilityRead` asked for a focused-only
	/// snapshot rather than the full tree.
	shallow_req: Cell<bool>,
	/// True after a client has read the full tree (`accessibilityChildren`,
	/// `accessibilityHitTest:`, or a proxy's children/linked list). Only then
	/// does [`Self::is_active`] stay true for per-frame updates.
	full_active: Cell<bool>,
	busy:        Cell<bool>,
}
impl Accessibility {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn init(&self, view: &StencilView) {
		self.view.replace(Some(Weak::new(view)));
	}

	pub fn close(&self) {
		self.view.take();
		self.read.set(None);
		self.shallow_req.set(false);
		self.full_active.set(false);
		self.tree.take();
		let proxies = self.proxies.take();
		for proxy in proxies.values() {
			proxy.invalidate();
		}
		for proxy in proxies.into_values() {
			post(&proxy, Change::Destroyed);
		}
	}

	pub fn is_active(&self) -> bool {
		if !self.full_active.get() {
			return false;
		}
		if self.read.get().is_some_and(|at| at.elapsed() < QUIET) {
			return true;
		}
		self.full_active.set(false);
		false
	}

	fn refresh(&self, view: &StencilView, focused_only: bool) -> bool {
		if self.view.borrow().is_none() {
			return false;
		}
		if !self.busy.replace(true) {
			let now = Instant::now();
			let shallow = focused_only && !self.is_active();
			let full = {
				let tree = self.tree.borrow();
				tree.root.is_none() || (!shallow && tree.shallow)
			};
			self.read.set(Some(now));
			if !shallow {
				self.full_active.set(true);
			}
			self.shallow_req.set(shallow);
			view.dispatch(Event::AccessibilityRead { full, focused_only: shallow });
			self.shallow_req.set(false);
			self.busy.set(false);
		}
		true
	}

	/// A client can keep a proxy without going through the view again. Wake
	/// the producer on its first read after a quiet interval, or promote a
	/// focused-only snapshot to the full tree when the client walks children,
	/// linked elements, or hit testing.
	fn touch(&self, view: &StencilView, need_full: bool) {
		if !self.busy.get() {
			if need_full && self.tree.borrow().shallow {
				self.refresh(view, false);
			} else if self.is_active() {
				self.read.set(Some(Instant::now()));
			} else if need_full {
				self.refresh(view, false);
			} else if !self.tree.borrow().shallow {
				self.refresh(view, false);
			}
		}
	}

	pub fn attached(&self, view: &StencilView) {
		if self.read.get().is_some() && self.tree.borrow().root.is_none() {
			self.refresh(view, !self.full_active.get());
		}
	}

	pub fn update(
		&self,
		view: &StencilView,
		nodes: Vec<(NodeId, Rc<Node>)>,
		tree: Option<accesskit::TreeInfo>,
		focus: NodeId,
	) {
		let update = Update { nodes, tree, focus };
		if self.read.get().is_none() {
			return;
		}
		let shallow = self.shallow_req.get();
		let events = {
			let proxies = self.proxies.borrow();
			let mut tree = self.tree.borrow_mut();
			tree.shallow = shallow;
			tree.apply(update, &proxies)
		};
		if shallow {
			let mut proxies = self.proxies.borrow_mut();
			for (id, kind) in events.changes {
				if kind == Change::Destroyed
					&& let Some(p) = proxies.remove(&id)
				{
					p.invalidate();
				}
			}
		} else {
			self.raise(view, events);
		}
	}

	pub fn set_view_focused(&self, focused: bool) {
		let events = self.tree.borrow_mut().set_key(focused);
		if events.focus {
			let view = self.view.borrow().as_ref().and_then(Weak::load);
			if let Some(view) = view {
				self.raise(&view, events);
			}
		}
	}

	fn proxy(&self, view: &StencilView, id: NodeId) -> Retained<StencilA11yNode> {
		if let Some(p) = self.proxies.borrow().get(&id) {
			return p.clone();
		}
		let p = StencilA11yNode::new(view, id);
		self.proxies.borrow_mut().insert(id, p.clone());
		p
	}

	pub fn children(&self, view: &StencilView) -> Option<*mut AnyObject> {
		if !self.refresh(view, false) {
			return None;
		}
		let root = self.tree.borrow().root?;
		Some(Retained::autorelease_ptr(NSArray::from_slice(&[&*self.proxy(view, root)])).cast())
	}

	pub fn focused(&self, view: &StencilView) -> Option<*mut AnyObject> {
		if !self.refresh(view, true) {
			return None;
		}
		let tree = self.tree.borrow();
		tree.root?;
		Some(
			tree.focused().map_or(std::ptr::null_mut(), |id| {
				Retained::autorelease_ptr(self.proxy(view, id)).cast()
			}),
		)
	}

	pub fn hit_test(&self, view: &StencilView, p: NSPoint) -> Option<*mut AnyObject> {
		if !self.refresh(view, false) {
			return None;
		}
		let p = to_view(view, p)?;
		let tree = self.tree.borrow();
		let root = tree.root?;
		Some(Retained::autorelease_ptr(self.proxy(view, tree.hit(root, p).unwrap_or(root))).cast())
	}

	fn raise(&self, view: &StencilView, events: Events) {
		if events.changes.is_empty() && events.announcements.is_empty() && !events.focus {
			return;
		}
		let busy = self.busy.replace(true);
		// Detach all dead identities before the first notification: posting
		// can synchronously re-enter AppKit and ask for children or focus.
		let mut pending = Vec::with_capacity(events.changes.len());
		{
			let mut proxies = self.proxies.borrow_mut();
			for (id, kind) in events.changes {
				let p = if kind == Change::Destroyed {
					proxies.remove(&id).inspect(|p| p.invalidate())
				} else if self.tree.borrow().node(id).is_some() {
					proxies.get(&id).cloned()
				} else {
					None
				};
				if let Some(p) = p {
					pending.push((p, kind));
				}
			}
		}
		for (p, kind) in pending {
			post(&p, kind);
		}
		if events.focus {
			let focus = self.tree.borrow().focused().map(|id| self.proxy(view, id));
			let target: &AnyObject = match &focus {
				Some(p) => p,
				None => view,
			};
			// SAFETY: target is a live AppKit accessibility element on the UI
			// thread.
			unsafe {
				NSAccessibilityPostNotification(
					target,
					NSAccessibilityFocusedUIElementChangedNotification,
				);
			}
		}
		if !events.announcements.is_empty()
			&& let Some(window) = view.window()
		{
			for (text, live) in events.announcements {
				let text = NSString::from_str(&text);
				let priority = NSNumber::new_isize(
					if live == Live::Assertive {
						NSAccessibilityPriorityLevel::High
					} else {
						NSAccessibilityPriorityLevel::Medium
					}
					.0,
				);
				// SAFETY: these AppKit keys are immutable; the dictionary contains
				// the required NSString/NSNumber and the window is retained.
				unsafe {
					let info = NSDictionary::<NSString, AnyObject>::from_slices(
						&[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey],
						&[&text, &priority],
					);
					NSAccessibilityPostNotificationWithUserInfo(
						&window,
						NSAccessibilityAnnouncementRequestedNotification,
						Some(&info),
					);
				}
			}
		}
		self.busy.set(busy);
	}
}
fn post(target: &StencilA11yNode, kind: Change) {
	// SAFETY: the retained target is an NSAccessibilityElement; the constants
	// are AppKit's immutable notification names.
	unsafe {
		NSAccessibilityPostNotification(target, match kind {
			Change::Title => NSAccessibilityTitleChangedNotification,
			Change::Value => NSAccessibilityValueChangedNotification,
			Change::Rows => NSAccessibilitySelectedRowsChangedNotification,
			Change::Selection => NSAccessibilitySelectedTextChangedNotification,
			Change::Destroyed => NSAccessibilityUIElementDestroyedNotification,
		});
	}
}
/// NSView handles its flipped coordinate system (and the window's placement).
/// Neither view nor screen points are backing pixels.
fn to_screen(view: &StencilView, r: Rect) -> NSRect {
	view
		.window()
		.map_or(NSRect::ZERO, |w| w.convertRectToScreen(view.convertRect_toView(view_rect(r), None)))
}
fn view_rect(r: Rect) -> NSRect {
	NSRect::new(NSPoint::new(r.x0, r.y0), NSSize::new(r.width(), r.height()))
}
fn to_view(view: &StencilView, p: NSPoint) -> Option<Point> {
	let point = view.convertPoint_fromView(view.window()?.convertPointFromScreen(p), None);
	Some(Point::new(point.x, point.y))
}
