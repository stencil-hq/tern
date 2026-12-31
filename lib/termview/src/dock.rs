//! The live surface's dock: its seat over a slot, how the blocks lie under it
//! ([`Docked`]) and the scroll edge on what runs on under it ([`Rise`]).

use stencil_ui::css::{
	self, Calc, ColorStop, CssBox, FilterFn, Image, LinearDirection, LinearGradient, Rgba, Value,
};

use super::*;

/// The fade follows the first row (px above the blocks' end). The blur
/// stays put so the canvas can reuse its filtered band.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Edge {
	top:  f32,
	row:  f32,
	blur: [f32; 2],
}

impl Grid {
	/// `.tv-dock`: the live surface's `dock` region mounts here, pinned to
	/// the pane's bottom edge; the content ends above it.
	pub const fn dock(&self) -> NodeId {
		self.dock.el
	}

	/// Lets the surface blocks run on under the dock down to its floor
	/// ([`Grid::set_floor`]; without one, `fade` px under its top edge),
	/// or under all of a floating one ([`Docking::Floating`]), fading out
	/// toward their end ([`Docked::edge`]; a chat: messages slide behind the
	/// rows floating over the composer), or ends them at the dock's top
	/// edge with `None`. `fade` is the band the dock keeps clear at its top.
	/// The viewport (tail lock, reveals) still ends above the dock. Applies
	/// from the next [`Grid::draw`].
	pub const fn set_underlap(&mut self, fade: Option<f32>) {
		self.dock.underlap = fade;
	}

	/// Sets the dock element whose top underlapping blocks end at under a
	/// flush dock (a chat's composer; [`Grid::set_underlap`]): what the dock
	/// shows above it floats over the blocks, which blur and fade behind
	/// the first row so the two layers of text don't compete. Applies from the
	/// next [`Grid::draw`].
	pub const fn set_floor(&mut self, floor: Option<NodeId>) {
		self.dock.floor = floor;
	}

	/// Sets how the dock sits in the pane ([`Docking`]): how far
	/// underlapping blocks run on under it. Applies from the next
	/// [`Grid::draw`].
	pub const fn set_docking(&mut self, docking: Docking) {
		self.dock.docking = docking;
	}

	/// Seats the dock over `slot`, an element in a surface block (an empty
	/// chat's place for its composer), instead of on the pane's bottom, or
	/// lets it go with `None`. Seated, the block takes a top padding that
	/// puts the slot's middle at the pane's (no more than keeps the block's
	/// end in the pane) and the dock's height as `--tv-dock-h`, which the
	/// slot sizes itself by (`.tv-block.lifted`); the dock centers on the
	/// slot (`.tv-dock.seated`), reserving no room at the pane's bottom, and
	/// nothing runs on under it. A block taller than the pane, its top cut,
	/// is `.cramped`, so it can hide what would show cut. Let go, the
	/// padding and the dock glide back (`termview.css`). Applies from the
	/// next [`Grid::draw`].
	pub const fn set_slot(&mut self, slot: Option<NodeId>) {
		self.dock.slot = slot;
	}

	/// Shows only the pane's top `h` px, or all of it with `None`: a card
	/// shorter than its pane, growing with its content (the quick
	/// terminal's Summon), so that the terminal keeps its rows as the card
	/// grows. The dock and the viewport end that high, and a seated slot
	/// stays where its block puts it instead of lifting to the pane's
	/// middle. True when that moved what shows by half a px or more: the
	/// grid lays out again on its next [`Grid::draw`].
	pub fn set_shown(&mut self, h: Option<f32>) -> bool {
		let moved = match (self.dock.shown, h) {
			(Some(was), Some(now)) => (was - now).abs() >= 0.5,
			(was, now) => was.is_some() != now.is_some(),
		};
		self.dock.shown = h;
		moved
	}

	/// The pane's px below what shows of it ([`Grid::set_shown`]).
	pub(super) fn cut(&self, ui: &Document) -> f32 {
		self
			.dock
			.shown
			.map_or(0.0, |h| (ui.box_size(self.root).h - h).max(0.0))
	}

	/// How tall the pane must be to show the live surface's content as last
	/// laid out ([`ContentFit`]): from its start, or from its last mark (a
	/// chat's latest prompt), to its end, with the dock when it sits on
	/// the pane's bottom and the paddings. `None` without a surface block.
	pub fn content_fit(&self, ui: &Document) -> Option<ContentFit> {
		if self.surfaces.blocks.is_empty() {
			return None;
		}
		let seated = self.dock.seat.is_some();
		let dock = if seated {
			0.0
		} else {
			ui.box_size(self.dock.el).h
		};
		let pad = 2.0f32.mul_add(self.options.padding.y, dock);
		let total = self.view.layout.total();
		let (mut marks, mut last) = (0usize, None::<f64>);
		for block in &self.surfaces.blocks {
			let Some(y) = self.block_y(block.key) else {
				continue;
			};
			for mark in &block.marks {
				let top = y + f64::from(mark.top);
				marks += 1;
				last = Some(last.map_or(top, |l| l.max(top)));
			}
		}
		let latest = last.map_or(total, |y| total - y.clamp(0.0, total));
		Some(ContentFit { whole: px(total) + pad, latest: px(latest) + pad, marks, seated })
	}

	/// Whether the dock sits where the slot as laid out wants it
	/// ([`Grid::seat_for`]).
	pub(super) fn seat_held(&self, ui: &Document) -> bool {
		match (self.seat_for(ui, ui.box_size(self.dock.el).h), self.dock.seat) {
			(None, None) => true,
			(Some(want), Some(seat)) => !seat.moved(want),
			_ => false,
		}
	}

	/// The slot ([`Grid::set_slot`]) as last laid out and the block it is
	/// in; `None` while it isn't drawn in a block placed in the pane.
	pub(super) fn slotted(&self, ui: &Document) -> Option<(NodeId, &Block)> {
		let slot = self
			.dock
			.slot
			.filter(|&s| ui.contains(s) && ui.node(s).layout().has_box)?;
		let block = self
			.surfaces
			.blocks
			.iter()
			.find(|b| b.shown.is_some() && ui.ancestors(slot).any(|a| a == b.el))?;
		Some((slot, block))
	}

	/// Where a dock `dock` px tall sits over the slot as last laid out: the
	/// lift that puts the slot's middle at the pane's (no more than keeps
	/// the block's end above the pane's bottom padding), the dock's
	/// `bottom` that centers it on the slot so lifted, kept inside the
	/// pane, and whether the block outgrows the pane between its paddings.
	/// `None` while the slot isn't drawn ([`Grid::slotted`]).
	fn seat_for(&self, ui: &Document, dock: f32) -> Option<Seat> {
		let (slot, block) = self.slotted(ui)?;
		let lifted = self
			.dock
			.seat
			.filter(|s| s.block == block.el)
			.map_or(0.0, |s| s.lift);
		let py = self.options.padding.y;
		let pane = ui.box_size(self.root).h;
		let cut = self.cut(ui);
		let top = py + block.shown?.0;
		let height = ui.box_size(block.el).h - lifted;
		let mid = ui.offset_in(slot, block.el)[1] + ui.box_size(slot).h / 2.0 - lifted;
		// Compute lift in content coordinates. Fitting against the scrolled
		// block would turn every pixel of overflow into room for more lift.
		let start = top + px(self.view.scroll);
		let lift = if self.dock.shown.is_some() {
			// The pane follows the content, so there is no middle to lift to.
			0.0
		} else {
			(pane / 2.0 - start - mid)
				.round()
				.max(0.0)
				.min((pane - cut - py - start - height).max(0.0))
		};
		let bottom = (pane - (top + mid + lift) - dock / 2.0)
			.min(pane - py - dock)
			.max(py + cut)
			.round();
		let cramped = height > pane - cut - 2.0 * py + 0.5;
		Some(Seat { block: block.el, lift, dock, bottom, cramped })
	}

	/// Seats the dock over the slot ([`Grid::seat_for`]) or lets it go: the
	/// slot's block takes the lift as its top padding and the dock's height
	/// as `--tv-dock-h` (`.lifted`), the dock its `bottom` (`.seated`). Let
	/// go, they lose them, and the sheet's transitions glide them back.
	pub(super) fn place_seat(&mut self, ui: &mut Document) {
		let want = self.seat_for(ui, ui.box_size(self.dock.el).h);
		let cut = self.cut(ui).round();
		let same = match (want, self.dock.seat) {
			(None, None) => true,
			(Some(want), Some(seat)) => !seat.moved(want),
			_ => false,
		};
		if same && cut == self.dock.cut {
			return;
		}
		// Unseated, the dock stands on what shows of the pane, over its
		// hidden foot ([`Grid::set_shown`]), glued to it (`.raised`).
		let raised = if want.is_some() { 0.0 } else { cut };
		if let Some(old) = self.dock.seat
			&& want.is_none_or(|w| w.block != old.block)
			&& ui.contains(old.block)
		{
			ui.style(old.block)
				.clear(P::PaddingTop)
				.clear_var("--tv-dock-h");
			ui.toggle_class(old.block, "lifted", false);
			ui.toggle_class(old.block, "cramped", false);
		}
		if let Some(seat) = want {
			ui.style(seat.block)
				.set(P::PaddingTop, seat.lift)
				.var("--tv-dock-h", Length::Px(seat.dock));
			ui.toggle_class(seat.block, "lifted", true);
			ui.toggle_class(seat.block, "cramped", seat.cramped);
			ui.style(self.dock.el).set(P::Bottom, seat.bottom);
		} else if raised > 0.0 {
			ui.style(self.dock.el)
				.set(P::Bottom, self.options.padding.y + raised);
		} else {
			ui.style(self.dock.el).clear(P::Bottom);
		}
		ui.toggle_class(self.dock.el, "seated", want.is_some());
		ui.toggle_class(self.dock.el, "raised", raised > 0.0);
		// Overlays place themselves in what shows of the pane: a card at the
		// caret flips toward the room the card has, a sheet centers in it.
		if cut > 0.0 {
			ui.style(self.surfaces.layer).set(P::Bottom, cut);
		} else {
			ui.style(self.surfaces.layer).clear(P::Bottom);
		}
		self.dock.seat = want;
		self.dock.cut = cut;
	}

	/// How the blocks lie under a dock `dock` px tall: under all of a
	/// floating one, else down to its floor's top ([`Grid::set_floor`]), else
	/// the underlap's own band under its top edge, fading out across that
	/// band above their end; none without an underlap or a dock.
	pub(super) fn docked_for(&self, ui: &Document, dock: f32) -> Docked {
		let docking = self.dock.docking;
		let cut = self.cut(ui);
		if self.slotted(ui).is_some() {
			// Seated over a slot (Grid::set_slot): the blocks end at the
			// pane's bottom, nothing running on under the dock.
			return Docked { h: dock, under: dock, fade: 0.0, floor: dock, docking, cut };
		}
		let Some(fade) = self.dock.underlap.filter(|_| dock > 0.0) else {
			return Docked { h: dock, under: 0.0, fade: 0.0, floor: 0.0, docking, cut };
		};
		let drawn = |&e: &NodeId| ui.contains(e) && ui.node(e).layout().has_box;
		let top = |e: NodeId| ui.offset_in(e, self.dock.el)[1];
		let floor = self
			.dock
			.floor
			.filter(drawn)
			.map(|f| top(f).clamp(0.0, dock));
		let under = match docking {
			Docking::Floating => dock,
			Docking::Flush => floor.unwrap_or(fade),
		};
		let floor = floor.unwrap_or(under);
		Docked { h: dock, under, fade: fade.min(under), floor, docking, cut }
	}

	/// Keep the inset on the blocks themselves: a changing custom property
	/// here would propagate to every message in the transcript.
	pub(super) fn place_blocks(&self, ui: &mut Document, docked: Docked, padding: f32) {
		ui.style(self.surfaces.blocks_el)
			.set(P::Bottom, docked.h - docked.under + docked.cut + padding);
	}

	/// Ends the blocks `docked.under` px under the dock's top edge, draws
	/// the scroll edge on them (its rows easing to their new height, at once
	/// for a first dock), and places the scrollbar and navigation buttons
	/// above the dock.
	pub(super) fn dock_styles(&mut self, ui: &mut Document, docked: Docked) {
		self.place_blocks(ui, docked, self.options.padding.y);
		let at_once = self.dock.docked.is_none();
		self.dock.rise.toward(docked.rows(), ui.now, at_once);
		self.edge_styles(ui, docked);
		// A track lifted above the dock (floating or flush) clears the dock
		// instead of the pane's bottom corner.
		let lift = docked.h + docked.cut;
		ui.toggle_class(self.track.bar, "docked", lift > 0.0);
		for el in [self.track.bar, self.pill.el, self.reading.button] {
			ui.style(el).var("--tv-dock-h", Length::Px(lift));
		}
		if let Some(inline) = &self.fingers.inline {
			ui.style(inline.step).var("--tv-dock-h", Length::Px(lift));
		}
	}

	/// Draws the scroll edge on the blocks for dock `docked`, its rows as
	/// risen by now ([`Docked::edge`]), while content runs on under the dock
	/// ([`Grid::sync_edge`]); clears it otherwise.
	fn edge_styles(&mut self, ui: &mut Document, docked: Docked) {
		let reach = self.dock.reach;
		let edge =
			(reach > 0.0 && docked.fade > 0.0).then(|| docked.edge(self.dock.rise.at(ui.now), reach));
		let old = self.dock.edge;
		if edge == old {
			return;
		}
		let mut style = ui.style(self.surfaces.blocks_el);
		if let Some(e) = edge {
			style.set(P::MaskImage, e.mask());
		} else {
			style.clear(P::MaskImage);
		}
		let blur = edge.map(|e| e.blur);
		if blur != old.map(|e| e.blur) {
			if let Some([start, span]) = blur
				&& let Some((id, _)) = css::filter_fn("variable-blur")
			{
				// Transparent on both sides: only this strip needs filter passes,
				// even when the composer below it is several hundred pixels tall.
				let row = start - span;
				let end = row - EDGE_TAIL * span;
				let mask = gradient([
					stop(0.0, start - span * 0.125),
					stop(0.25, row + span * 0.5),
					stop(1.0, row),
					stop(1.0, end + span),
					stop(0.0, end),
				]);
				let args = [Value::Length(Length::Px(EDGE_BLUR)), mask];
				style.set(P::Filter, FilterFn::Registered { id, args: args.into() });
			} else {
				style.clear(P::Filter);
			}
		}
		// The renderer reads the strip directly from the fragment's canvas
		// and keeps it while the tiles it samples are unchanged.
		if edge.is_some() != old.is_some() {
			let retention = if edge.is_some() {
				Retention::FRAGMENT
			} else {
				Retention::NONE
			};
			ui.set_retention(self.surfaces.blocks_el, retention);
		}
		self.dock.edge = edge;
	}

	/// Shows the scroll edge while content runs on under the dock (the view
	/// short of its end), its fade starting as far above the dock's top as
	/// the content runs on under it, up to [`EDGE_RUN`], and drops it at the
	/// end, where the content ends at the dock's top: the effect would
	/// change nothing there, and without a mask the blocks draw without an
	/// offscreen layer, so a view following streamed output redraws only
	/// what changed. Growing from nothing with the content under the dock,
	/// the edge comes and goes unseen.
	pub(super) fn sync_edge(&mut self, ui: &mut Document) {
		let under = self.view.layout.max_scroll(self.view.view_h) - self.view.scroll;
		#[expect(clippy::cast_possible_truncation, reason = "whole px within EDGE_RUN")]
		let reach = if under >= 0.5 {
			under.min(f64::from(EDGE_RUN)).round() as f32
		} else {
			0.0
		};
		if (reach - self.dock.reach).abs() < 0.5 {
			return;
		}
		self.dock.reach = reach;
		if let Some(docked) = self.dock.docked {
			self.edge_styles(ui, docked);
		}
	}

	/// One frame of the scroll edge following rows coming or going; true
	/// while it still eases.
	pub(super) fn step_edge(&mut self, ui: &mut Document) -> bool {
		let Some(docked) = self.dock.docked.filter(|_| self.dock.rise.live) else {
			return false;
		};
		self.edge_styles(ui, docked);
		self.dock.rise.live = ui.now - self.dock.rise.start < RISE_MS;
		self.dock.rise.live
	}
}

impl Docked {
	/// Whether the blocks lie differently under `other` (by half a px or
	/// more).
	pub(super) fn moved(self, other: Self) -> bool {
		(self.h - other.h).abs() >= 0.5
			|| (self.under - other.under).abs() >= 0.5
			|| (self.floor - other.floor).abs() >= 0.5
			|| (self.cut - other.cut).abs() >= 0.5
	}

	/// How tall the rows floating over the floor are, past the fade the
	/// dock's top keeps clear (0: none float).
	fn rows(self) -> f32 {
		if self.floor - self.fade >= 0.5 {
			self.floor - self.fade
		} else {
			0.0
		}
	}

	/// Only the alpha ramp follows [`Rise`] and the distance scrolled
	/// from the end; the blur follows the dock's actual geometry.
	fn edge(self, rows: f32, reach: f32) -> Edge {
		let row = self.under - self.floor + rows;
		Edge { top: row + self.fade + reach, row, blur: [self.under, self.fade] }
	}
}

impl Edge {
	/// Soften into the first row, then leave a fainter trail beside the
	/// composer. A flush dock without rows fades to zero at its edge.
	fn mask(self) -> Value {
		let span = self.blur[1];
		let tail = self.row.min(EDGE_TAIL * span);
		let kept = 0.32 * (tail / span).min(1.0);
		let steps = f32::from(EDGE_STEPS);
		let fade = (0..=EDGE_STEPS).map(|i| {
			let t = f32::from(i) / steps;
			// Keep more ink through the first half of the fade.
			let u = t * 0.2f32.mul_add(t, 0.8);
			let eased = u * u * 2.0f32.mul_add(-u, 3.0);
			stop((kept - 1.0).mul_add(eased, 1.0), (self.row - self.top).mul_add(t, self.top))
		});
		gradient(fade.chain([stop(kept * 0.5, self.row - tail * 0.25), stop(0.0, self.row - tail)]))
	}
}

/// A vertical alpha gradient for the blocks' mask or their variable blur.
fn gradient(stops: impl IntoIterator<Item = ColorStop>) -> Value {
	Value::Images(
		[Image::Linear(LinearGradient {
			interpolation: css::GradientInterpolation::Srgb,
			direction:     LinearDirection::Angle(180.0),
			stops:         stops.into_iter().collect(),
			repeating:     false,
		})]
		.into(),
	)
}

impl Seat {
	/// Whether `other` styles anything differently (by half a px or more).
	fn moved(self, other: Self) -> bool {
		self.block != other.block
			|| (self.lift - other.lift).abs() >= 0.5
			|| (self.dock - other.dock).abs() >= 0.5
			|| (self.bottom - other.bottom).abs() >= 0.5
			|| self.cramped != other.cramped
	}
}

/// A gradient stop `up` px above the end of the box it spans.
fn stop(alpha: f32, up: f32) -> ColorStop {
	let end = Length::Percent(100.0);
	let at = if up > 0.0 {
		Length::Calc(CssBox::new(Calc::Difference(
			CssBox::new(Calc::Leaf(end)),
			CssBox::new(Calc::Leaf(Length::Px(up))),
		)))
	} else {
		end
	};
	ColorStop { color: Rgba::BLACK.with_alpha(alpha), position: Some(at) }
}

impl Rise {
	/// Heads for `to` px from where it is at `now`, or jumps there with
	/// `at_once`.
	fn toward(&mut self, to: f32, now: f64, at_once: bool) {
		if (to - self.to).abs() < 0.5 {
			return;
		}
		let from = if at_once { to } else { self.at(now) };
		*self = Self { from, to, start: now, live: !at_once };
	}

	/// Its height at `now` (px).
	fn at(self, now: f64) -> f32 {
		#[expect(clippy::cast_possible_truncation, reason = "a progress in 0..1")]
		let t = ((now - self.start) / RISE_MS).clamp(0.0, 1.0) as f32;
		(self.to - self.from).mul_add(stencil_kit::motion::OUT.evaluate(t), self.from)
	}
}
