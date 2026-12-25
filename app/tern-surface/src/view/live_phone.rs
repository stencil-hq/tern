//! omp's `/live` call on a phone ([`Env::phone`]): its Mute button is the
//! microphone, slashed on an inverted fill (`.sf-live-mic.on`) while muted.
//! The button that picks omp's microphone is hidden (its settings pick it
//! too); the one that picks the speaker stays, named for what it does.
//!
//! The microphone shows what omp last said, never what a tap should lead to.
//! While omp says nothing this reads, Mute keeps its text.

use super::*;
use crate::kinds::button::{self, Btn, Look};

/// What the view keeps of a call on a phone.
#[derive(Default)]
pub struct LiveCall {
	/// The Mute button drawn as the microphone and whether omp last said its
	/// call is muted; `None` while omp does not say. Another button, a new
	/// call's too, starts over.
	mic: Option<(NodeId, bool)>,
}

/// Draws the dock's call panel (see the module docs); true when the DOM
/// changed.
pub(super) fn sync_live(cx: &mut Cx<'_>) -> bool {
	let doc = cx.doc();
	let Some(card) = doc
		.get("dock")
		.filter(|_| cx.env.phone)
		.and_then(|dock| find(doc, dock, |n| n.role() == Some("omp.app.live")))
	else {
		return false;
	};
	let before = cx.ui.generation();
	let sends = |act: &'static str| {
		find(doc, card, move |n| n.kind() == Kind::Button && button::sends(n).as_deref() == Some(act))
	};
	let drawn = |cx: &Cx<'_>, act| Some(cx.st.nodes.get(sends(act)?.id())?.el);
	if let Some(mic) = drawn(cx, "mic") {
		cx.ui.add_class(mic, "sf-hidden");
	}
	if let Some(speaker) = drawn(cx, "speaker") {
		cx.ui
			.set_attr(speaker, "aria-label", tr!("live_phone.choose_speaker"));
	}
	if let Some(mute) = sends("mute")
		&& let Some(m) = cx.st.nodes.get_mut(mute.id())
	{
		let el = m.el;
		let b = m.state::<Btn>();
		let mic = &mut cx.st.live.mic;
		let was = mic
			.filter(|(drawn, _)| *drawn == el)
			.map(|(_, muted)| muted);
		let now = muted(doc, card, was);
		*mic = now.map(|muted| (el, muted));
		if let Some(muted) = now {
			let name = if muted {
				tr!("live_phone.microphone_muted")
			} else {
				tr!("live_phone.microphone_on")
			};
			// A redraw of omp's button took the name off with the icon.
			let drawn = cx.ui.attr(el, "aria-label").and_then(|v| v.text());
			if drawn.as_deref() != Some(&*name) {
				let icon = if muted { Icon::MicOff } else { Icon::Mic };
				let look = Look { icon: Some(icon), on: muted, ..Look::default() };
				button::sync(cx.ui, el, &look, Some(name.into_owned()), b, false);
				// The name says the state: a pressed one would say it twice.
				cx.ui.remove_attr(el, "aria-pressed");
			}
		} else if was.is_some() {
			let p = Props(mute.props());
			let title = button::node_tooltip(mute);
			button::sync(cx.ui, el, &Look::from_props(p), title, b, false);
			set_attr_opt(cx.ui, el, "aria-label", p.str("aria"));
		}
		cx.ui.toggle_class(el, "sf-live-mic", now.is_some());
	}
	cx.ui.generation() != before
}

/// Whether omp says the call in `card` is muted, by the dot before its phase
/// (the words are for people); `None` when it does not say. A failed call's
/// dot leaves it at what omp said `last`.
fn muted(doc: &Document, card: &Node, last: Option<bool>) -> Option<bool> {
	let Some(dot) = find(doc, card, |n| n.role() == Some("omp.app.live.dot")) else {
		// A working call has a spinner there; a muted one stays muted instead.
		let works = |n: &Node| {
			n.role() == Some("omp.actions") && doc.children(n).any(|k| k.kind() == Kind::Spinner)
		};
		return find(doc, card, works).map(|_| false);
	};
	match kinds::forms_phone::span_text(Props(dot.props())).as_str() {
		"×" => Some(true),
		"○" | "●" | "»" => Some(false),
		"!" => last,
		_ => None,
	}
}
