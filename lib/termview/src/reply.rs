//! Reading navigation for a surface's current reply. The host supplies its
//! laid-out bounds; the grid owns the viewport, gestures and follow state.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use stencil_term::{status::State, surface::InstanceUid};

use super::*;

/// How a chat's viewport follows a growing reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyScroll {
	/// Stay at the live end until the user scrolls away.
	#[default]
	FollowLatest,
	/// Follow while writing, then reveal the start of a long reply.
	OnCompletion,
	/// Hold the start of a long reply as soon as it would scroll out of view.
	SmartAnchor,
}

/// A chat's current turn, projected onto its surface block by the host.
#[derive(Clone, Copy)]
pub struct ReplyTurn {
	/// Identity of the transcript, distinct from a replay on the same surface.
	pub document:  InstanceUid,
	/// Identity of the prompt (or first answer for unsolicited replies).
	pub id:        u64,
	/// Top of the first and bottom of the last assistant content, block-relative
	/// px.
	pub bounds:    Option<[f32; 2]>,
	/// The surface is still streaming text, even if it reports no program
	/// status.
	pub streaming: bool,
}

#[derive(Default)]
pub(super) struct Reading {
	/// The floating jump button.
	pub(super) button:  NodeId,
	/// The current reply and the block it belongs to.
	pub(super) current: Option<(SurfaceId, ReplyTurn)>,
	/// The turn is streaming or waiting for the user.
	working:            bool,
	/// The policy has acted on this turn, or Latest overrode it.
	used:               bool,
	/// The jump button currently shows.
	shown:              bool,
}

impl Reading {
	pub(super) fn new(button: NodeId) -> Self {
		Self { button, ..Self::default() }
	}

	pub(super) const fn clear(&mut self) {
		self.current = None;
		self.working = false;
		self.used = false;
	}
}

pub(super) fn wire(ui: &mut Document, root: NodeId, button: NodeId) {
	IconHandle::mount(Icon::ArrowUp, ui, button);
	ui.on_event(button, EventKind::PointerDown, |_, ev| {
		ev.stop();
		ev.prevent();
	});
	ui.on_event(button, EventKind::Click, move |ui, ev| {
		ev.stop();
		lend(ui, root, |grid, ui, term| {
			if let Some(term) = term {
				grid.scroll_to_reply(ui, term);
			}
		});
	});
}

impl Grid {
	/// Sets the reply button's hover hint using the host's configured shortcut.
	pub fn set_reply_hint(&self, ui: &mut Document, label: Cow<'static, str>, shortcut: &str) {
		let button = self.reading.button;
		let title = if shortcut.is_empty() {
			label.clone()
		} else {
			format!("{label} · {shortcut}").into()
		};
		ui.set_attr(button, "aria-label", label);
		ui.set_attr(button, "title", title);
	}

	/// Observes the current turn after layout and applies the chosen policy only
	/// while the user is still following. A transcript first shown at rest is
	/// history, not a completion; a turn completed in a known tab is live work.
	pub fn update_reply(
		&mut self,
		ui: &mut Document,
		term: &mut Terminal,
		current: Option<(SurfaceId, ReplyTurn)>,
		mode: ReplyScroll,
	) {
		let before = std::mem::replace(&mut self.reading.current, current);
		let Some((key, turn)) = current else {
			self.reading.clear();
			self.sync_reply_button(ui);
			return;
		};
		let same_doc = before.is_some_and(|(k, t)| k == key && t.document == turn.document);
		let same_turn = same_doc && before.is_some_and(|(_, t)| t.id == turn.id);
		if !same_turn {
			self.reading.used = false;
			if matches!(self.scrolling.glide, Some(Glide { aim: Aim::Reply(_), .. })) {
				self.scrolling.glide = None;
			}
		}
		let status = term.screen().status().current().map(|record| record.state);
		let working = turn.streaming || status.is_some_and(State::under_way);
		let was_working = std::mem::replace(&mut self.reading.working, working);
		let finished = !working
			&& status != Some(State::Error)
			&& (if same_turn {
				was_working
			} else {
				same_doc && status == Some(State::Done)
			});
		let anchor = mode == ReplyScroll::SmartAnchor && (working || finished);
		let jump = mode == ReplyScroll::OnCompletion && finished;
		if (anchor || jump)
			&& !self.reading.used
			&& self.follows()
			&& self.scrolling.glide.is_none()
			&& !self.scrolling.motion.active()
			&& self.fingers.coast.is_none()
			&& !overview::held(ui, self.track.bar)
			&& let Some([start, end]) = turn.bounds
			&& f64::from(end - start) > self.view.view_h + 0.5
			&& let Some(origin) = self.block_y(key)
			&& origin + f64::from(start) < self.view.scroll - 0.5
		{
			self.reading.used = true;
			if anchor {
				self.scroll_to(ui, term, origin + f64::from(start));
			} else {
				self.glide_to_reply(ui, term, key);
			}
		}
		self.sync_reply_button(ui);
	}

	/// An explicit return to Latest overrides the current turn's policy.
	pub(super) const fn resume_reply(&mut self) {
		self.reading.used = true;
	}

	pub(super) fn reply_top(&self, key: SurfaceId) -> Option<f64> {
		let (_, turn) = self
			.reading
			.current
			.filter(|(current, _)| *current == key)?;
		Some(self.block_y(key)? + f64::from(turn.bounds?[0]))
	}

	pub(super) fn sync_reply_button(&mut self, ui: &mut Document) {
		let button = self.reading.button;
		let visible = !self.reading.working
			&& self.reading.current.is_some_and(|(key, _)| {
				self
					.reply_top(key)
					.is_some_and(|top| top < self.view.scroll - 0.5)
			});
		if std::mem::replace(&mut self.reading.shown, visible) != visible {
			ui.toggle_class(button, "shown", visible);
			if !visible && ui.focused() == Some(button) {
				self.focus(ui);
			}
		}
	}
}
