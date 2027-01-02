//! A refused action's nudge: the card shakes sideways (`translate`, so it
//! composes with the card's own transform and entrance). The node plays it
//! itself on the document clock; each refusal restarts it from the start,
//! with no class toggled, no layout read and no app timer. Under reduced
//! motion nothing moves (the refusal's own state still shows).

use stencil_ui::{
	Document, NodeId,
	anim::{AnimId, Fill},
	css::{Property, TimingFunction, Transform},
};

use super::{Keyframe, timing};

/// The shake playing on its node.
struct Shaking(AnimId);

/// Where the card is at each point of the shake: (offset, px).
const PATH: [(f32, f32); 6] =
	[(0.0, 0.0), (0.2, -8.0), (0.4, 7.0), (0.6, -4.0), (0.8, 2.0), (1.0, 0.0)];

/// How long one shake lasts (ms).
const MS: f64 = 400.0;

/// A new position or refusal supersedes any animation at the old one.
pub(crate) fn stop_shake(doc: &mut Document, node: NodeId) {
	if let Some(Shaking(old)) = doc.take_state::<Shaking>(node) {
		doc.anim_cancel(old);
	}
}

/// Shakes `node` from the start, cutting short a shake still playing.
pub fn shake(doc: &mut Document, node: NodeId) {
	if !doc.contains(node) {
		return;
	}
	stop_shake(doc, node);
	if doc.reduced_motion {
		return;
	}
	// The house `--ease` on each swing, as a CSS animation's timing function
	// eases each keyframe segment.
	let ease = TimingFunction::CubicBezier(0.2, 0.7, 0.2, 1.0);
	let base = crate::drag::window::translation(doc, node);
	let keys = Vec::from(PATH.map(|(at, x)| {
		Keyframe::new()
			.at(at)
			.ease(ease)
			.set(Property::Translate, Transform::translate(base.x + x, base.y))
	}));
	let id = doc.animate(node, keys, timing(MS, TimingFunction::Linear, Fill::None));
	doc.set_state(node, Shaking(id));
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Document, Tag};

	use super::shake;

	/// The card's horizontal offset as drawn at `ms`.
	fn x_at(doc: &mut Document, node: stencil_ui::NodeId, ms: f64) -> f32 {
		doc.update(ms);
		doc.rect_now(node).raw().x
	}

	#[test]
	fn a_second_refusal_restarts_the_shake_and_reduced_motion_holds_still() {
		let mut doc = Document::new();
		doc.set_viewport(400.0, 300.0, 1.0);
		let card = doc.create(Tag::Div);
		doc.set_style(card, "position:absolute;left:100px;top:0;width:80px;height:40px");
		doc.append(doc.body(), card);
		doc.update(0.0);
		shake(&mut doc, card);
		assert!(x_at(&mut doc, card, 60.0) < 100.0, "it swings left first");
		let at_300 = x_at(&mut doc, card, 300.0);
		shake(&mut doc, card);
		let again = x_at(&mut doc, card, 360.0);
		assert!(again < 100.0 && (again - at_300).abs() > 0.5, "restarted from the start: {again}");
		assert_eq!(x_at(&mut doc, card, 900.0), 100.0, "and it settles back");
		doc.set_reduced_motion(true);
		shake(&mut doc, card);
		assert_eq!(x_at(&mut doc, card, 960.0), 100.0, "reduced motion: no shake");
	}
}
