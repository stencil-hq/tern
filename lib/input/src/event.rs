//! The events a document's handlers subscribe to, with their DOM names: the
//! one table both the document (`stencil_ui`) and `ui!` markup (`on:<name>`)
//! read.

/// Declares [`EventKind`], [`EventKind::ALL`] and [`EventKind::dom_name`]
/// from one list, so no variant can miss either.
macro_rules! event_kinds {
	($($(#[$doc:meta])* $variant:ident = $dom:literal,)*) => {
		/// Events handlers can subscribe to (`on:<name>` in markup, `<name>`
		/// being [`EventKind::dom_name`]).
		#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
		pub enum EventKind {
			$($(#[$doc])* $variant,)*
		}

		impl EventKind {
			/// Every event kind in declaration order; `ui!` builds its
			/// `on:<name>` table from it.
			pub const ALL: &[Self] = &[$(Self::$variant),*];

			/// The event's DOM name (`click`, `pointerdown`, `beforeinput`):
			/// the `<name>` of `on:<name>` in markup.
			pub const fn dom_name(self) -> &'static str {
				match self {
					$(Self::$variant => $dom,)*
				}
			}
		}
	};
}

event_kinds! {
	/// Primary button click (down + up on the same element).
	Click = "click",
	/// Second click of a double click.
	DblClick = "dblclick",
	/// Button pressed.
	PointerDown = "pointerdown",
	/// Button released.
	PointerUp = "pointerup",
	/// Pointer moved.
	PointerMove = "pointermove",
	/// Pointer entered the element (does not bubble).
	PointerEnter = "pointerenter",
	/// Pointer left the element (does not bubble).
	PointerLeave = "pointerleave",
	/// The pointer's press ended without a release (DOM `pointercancel`):
	/// the host took a pen or touch contact away, the document started
	/// panning a scroll container with a touch drag, or the pointer pressed
	/// the same button again with no release in between. Fired at the
	/// capture target; no `PointerUp` or `Click` follows.
	PointerCancel = "pointercancel",
	/// The element holding the pointer (the press target, or the
	/// `Document::set_pointer_capture` node) left the document while the
	/// button was down: fired at the root, once, before the next move or the
	/// release, which then go to the element under the pointer (DOM
	/// `lostpointercapture` at the document). A release that finds its
	/// capture target in place fires none.
	LostPointerCapture = "lostpointercapture",
	/// Wheel / trackpad scroll.
	Wheel = "wheel",
	/// Pinch zoom (trackpad pinch, two-finger touch pinch, Ctrl+wheel on
	/// hosts that report pinches so): `Event::scale` is this step's zoom
	/// factor about the anchor (`Event::x`, `Event::y`), `Event::phase` the
	/// gesture phase. A phased gesture stays with the element its `Began`
	/// hit. No default action.
	Magnify = "magnify",
	/// Two-finger rotation (trackpad or touch): `Event::rotation` is this
	/// step's increment in degrees, positive clockwise, `Event::phase` the
	/// gesture phase. No default action.
	Rotate = "rotate",
	/// Trackpad two-finger double tap at `Event::x`, `Event::y` (Safari's
	/// smart zoom): toggle between an overview and a close-up there. No
	/// default action.
	SmartMagnify = "smartmagnify",
	/// Navigation swipe (`Event::swipe` is the way the fingers moved,
	/// `Event::phase` and `Event::progress` its course). A horizontal
	/// trackpad scroll gesture that no scroll container could take (and no
	/// `Wheel` handler prevented) offers a `Began`; a handler that prevents it
	/// claims the gesture, which then reports `Changed` with the progress
	/// `0..=1` toward navigating and ends `Ended` (navigate) or `Canceled`
	/// (spring back) when the fingers lift; once a handler removed the
	/// element the gesture was offered at, its rest goes to the element
	/// whose handler claimed it. Unclaimed, the gesture stays a
	/// scroll. Three fingers moving together on the trackpad
	/// (`InputEvent::FingerSwipe`) are offered the same way, vertically
	/// too, whether or not anything scrolls under them (they never scroll).
	/// Discrete swipes (three-finger `swipeWithEvent:`) arrive as a lone
	/// `Ended` with progress 1. `Event::swipe_kind` says which fingers;
	/// `HostPrefs::finger_swipes` off, only two-finger ones arrive.
	Swipe = "swipe",
	/// Force click (Force Touch trackpad pressure reached stage 2 while the
	/// primary button is down; DOM `webkitmouseforcedown`). Preventing it
	/// suppresses the `Click` of the release.
	ForceClick = "forceclick",
	/// A scroll container's offset changed (does not bubble).
	Scroll = "scroll",
	/// Key pressed.
	KeyDown = "keydown",
	/// Key released.
	KeyUp = "keyup",
	/// A text field's value changed.
	Input = "input",
	/// Text input for the focused element with an `EditContext`:
	/// committed text, IME composition, an editing command, pasted text or
	/// an assistive selection (`Event::before_input`). The handler applies
	/// it and calls `Event::prevent`; bubbles.
	BeforeInput = "beforeinput",
	/// An input method began composing in a text field (DOM
	/// `compositionstart`). The marked text is no part of the field's value
	/// yet: handlers read it with `NodeInput::preedit`. Elements with an
	/// `EditContext` get their composition as `BeforeInput` instead.
	/// Bubbles.
	CompositionStart = "compositionstart",
	/// A text field's marked text or the input method's selection in it was
	/// set (DOM `compositionupdate`), the first time right after
	/// `CompositionStart`. Bubbles.
	CompositionUpdate = "compositionupdate",
	/// A text field's composition ended (DOM `compositionend`): committed
	/// (the `Input` of the committed text follows), canceled, or dropped
	/// because the field lost focus or the app replaced its text. Bubbles.
	CompositionEnd = "compositionend",
	/// Element gained focus (does not bubble).
	Focus = "focus",
	/// Element lost focus (does not bubble).
	Blur = "blur",
	/// Focus moved into the element or a descendant (DOM `focusin`): fired
	/// at the newly focused element right after its `Focus`, and bubbles.
	FocusIn = "focusin",
	/// Focus left the element or a descendant (DOM `focusout`): fired at
	/// the element losing focus right after its `Blur`, and bubbles. Check
	/// `Document::focused` to tell a move within a subtree from leaving it.
	FocusOut = "focusout",
	/// A system drag entered the element (HTML `dragenter`: fired at the
	/// element under the pointer when it changes, before the previous one's
	/// `DragLeave`).
	DragEnter = "dragenter",
	/// A system drag is over the element (HTML `dragover`, after every enter
	/// or move): answer with `Event::set_drop_operation`.
	DragOver = "dragover",
	/// A system drag left the element, left the window or dropped (HTML
	/// `dragleave`).
	DragLeave = "dragleave",
	/// A system drag was dropped on the element, which accepted it; the data
	/// is in `Event::data`.
	Drop = "drop",
	/// A drag out of the window started with `Document::start_drag` ended,
	/// at its source element (`Event::drop_operation` is what the target
	/// did).
	DragEnd = "dragend",
	/// The element's native view (`Document::native_slots`) reported
	/// something (`Event::native`; delivered by `Ui::native_event`).
	Native = "native",
	/// An Apple Pencil gesture (`Event::pencil`: a double tap on its side
	/// or a squeeze, with the action the user prefers; a squeeze's course
	/// in `Event::phase`), fired at the focused element (the root without
	/// one) and bubbling. No default action.
	Pencil = "pencil",
	/// A CSS transition on the element ran to its end (DOM `transitionend`;
	/// `Event::property` is the transitioned longhand). Bubbles. A
	/// transition that never runs (no change, `display: none`, a zero
	/// duration, `transition: none` under `prefers-reduced-motion`) fires
	/// nothing: code waiting for it completes directly when it skips motion.
	TransitionEnd = "transitionend",
	/// A running CSS transition on the element stopped short of its end
	/// (DOM `transitioncancel`): its property stopped transitioning, it was
	/// retargeted, or the element stopped rendering or left the document.
	/// `Event::property` is the longhand. Bubbles.
	TransitionCancel = "transitioncancel",
	/// A CSS `@keyframes` animation on the element finished its last
	/// iteration (DOM `animationend`; `Event::animation` is its
	/// `animation-name`). Bubbles. As for [`EventKind::TransitionEnd`], an
	/// animation that never runs fires nothing.
	AnimationEnd = "animationend",
	/// A running CSS `@keyframes` animation on the element stopped short of
	/// its end (DOM `animationcancel`): its name left `animation-name`, or
	/// the element stopped rendering or left the document (a reveal starts
	/// it afresh). `Event::animation` is its name. Bubbles.
	AnimationCancel = "animationcancel",
	/// A top-layer owner may prevent this request and choose how to close.
	Dismiss = "dismiss",
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn all_lists_every_variant_once_in_order() {
		for (i, kind) in EventKind::ALL.iter().enumerate() {
			assert_eq!(*kind as usize, i, "{kind:?}");
		}
	}

	#[test]
	fn dom_names_are_unique_lowercase_words() {
		for (i, kind) in EventKind::ALL.iter().enumerate() {
			let name = kind.dom_name();
			assert!(!name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase()), "{name}");
			assert!(
				EventKind::ALL[..i]
					.iter()
					.all(|other| other.dom_name() != name),
				"duplicate DOM name {name}"
			);
		}
	}
}
