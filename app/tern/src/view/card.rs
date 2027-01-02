//! Floating block cards: retained pane hosts and mounted cards share chrome and
//! hooks.

use stencil_i18n::tr;
use stencil_kit::{AttachedPopover, Kbd, Popover, PopoverDismiss};
use stencil_ui::{Document, Event, EventKind, NodeId, PointerButton, ui};

use super::{Tern, defer, defer_tracked};

/// A mounted card and its body slot.
pub struct Card {
	pub root: NodeId,
	pub body: NodeId,
}

/// Classes for a mounted card's shell and content slots.
pub struct Skin<'a> {
	pub root: &'a [&'a str],
	pub body: &'a str,
	pub foot: &'a str,
}

/// Mounts a card shell around caller-provided header, body and footer slots.
pub fn mount(
	ui: &mut Document,
	parent: NodeId,
	role: &str,
	label: &str,
	skin: Skin<'_>,
	header: impl FnOnce(&mut Document, NodeId),
) -> Card {
	let root = ui!(retain ui, parent =>
		<div class="tn-float-card" role={role} aria-label={label}/>
	);
	for &class in skin.root {
		ui.add_class(root, class);
	}
	header(ui, root);
	let body = ui!(retain ui, root => <div class={skin.body}/>);
	ui!(retain ui, root => <div class={skin.foot}/>);
	Card { root, body }
}

/// Installs the floating footers. The pane's header patch owns its actions
/// so a title change keeps them in the same visual and keyboard order.
pub fn pane(ui: &mut Document, root: NodeId) {
	ui.add_class(root, "tn-float-card");
	ui!(retain ui, root =>
		<footer class="tn-gl-foot">{tr!("stage.card.click_outside_or_press")}<Kbd key="esc"/>{tr!("stage.card.to_close_drag_the_header_to_keep")}</footer>
	);
	ui!(retain ui, root =>
		<footer class="tn-sm-foot">{tr!("stage.card.answer_it_and_it_goes_back_or_press")}<Kbd key="esc"/>{tr!("stage.card.to_leave_it_in_the_inbox")}</footer>
	);
}

/// Pointer and gesture hooks supplied by a floating card's host. Hooks
/// patch the card directly and request a render for changes to other views.
pub struct Interactions {
	pub press:        fn(&mut Tern, u64, &mut Event),
	pub drag:         fn(&mut Tern, u64, &mut Event),
	pub release:      fn(&mut Tern, u64, &mut Event),
	pub cancel:       fn(&mut Tern, u64),
	pub double_click: fn(&mut Tern, u64, &mut Event),
	pub enter:        fn(&mut Tern, u64),
	pub leave:        fn(&mut Tern, u64),
	pub magnify:      fn(&mut Tern, u64, &mut Event),
}

/// Binds the shared card pointer lifecycle to host-owned drag and docking
/// behavior.
pub fn interactions(ui: &mut Document, root: NodeId, id: u64, hooks: Interactions) {
	for (kind, hook) in [
		(EventKind::PointerDown, hooks.press),
		(EventKind::PointerMove, hooks.drag),
		(EventKind::PointerUp, hooks.release),
		(EventKind::DblClick, hooks.double_click),
		(EventKind::Magnify, hooks.magnify),
	] {
		ui.on_event(root, kind, move |doc, ev| {
			if !doc.has_class(root, "pip") || doc.has_class(root, "summoned") {
				return;
			}
			// Claim the live event before bubbling reaches the window's zoom
			// and drag handlers. The host needs the original target and payload.
			let guest = doc.has_class(root, "pip-guest");
			match kind {
				EventKind::PointerDown => {
					if !guest && !doc.has_class(root, "pip-glance") {
						return;
					}
					ev.stop();
					if !guest
						&& (ev.button == PointerButton::Secondary
							|| (cfg!(target_os = "macos") && ev.mods.secondary))
					{
						ev.prevent();
					}
				},
				EventKind::Magnify | EventKind::DblClick => {
					if guest {
						return;
					}
					ev.stop();
					if kind == EventKind::Magnify {
						ev.prevent();
					}
				},
				EventKind::PointerMove if doc.has_class(root, "pip-dragging") => ev.stop(),
				EventKind::PointerUp if ev.button != PointerButton::Primary => return,
				EventKind::PointerUp if ev.target == root && doc.has_class(root, "pip-lift") => {
					ev.stop();
				},
				_ => {},
			}
			let mut event = ev.clone();
			defer_tracked(doc, move |app| hook(app, id, &mut event));
		});
	}
	for (kind, hook) in [
		(EventKind::PointerCancel, hooks.cancel),
		(EventKind::LostPointerCapture, hooks.cancel),
		(EventKind::PointerEnter, hooks.enter),
		(EventKind::PointerLeave, hooks.leave),
	] {
		ui.on_event(root, kind, move |doc, _| {
			if matches!(kind, EventKind::PointerEnter | EventKind::PointerLeave)
				&& !doc.has_class(root, "pip")
			{
				return;
			}
			defer_tracked(doc, move |app| hook(app, id));
		});
	}
}

/// Registers a card as a light-dismissable layer while the host retains its
/// node.
pub fn dismissible(
	ui: &mut Document,
	root: NodeId,
	invoker: Option<NodeId>,
	on_dismiss: impl Fn(&mut Tern) + Copy + 'static,
	on_escape: impl Fn(&mut Tern) + Copy + 'static,
) -> AttachedPopover {
	Popover::new()
		.layer(
			stencil_ui::top_layer::LayerTier::StageOverlay,
			stencil_ui::top_layer::InputTrap::OverStage,
		)
		.dismiss(PopoverDismiss::Light { invoker })
		.attach_with_light(
			ui,
			root,
			move |doc| defer(doc, on_escape),
			move |doc| {
				defer(doc, on_dismiss);
			},
		)
}
