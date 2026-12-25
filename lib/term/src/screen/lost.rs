//! What stays of a screen whose program's far end is gone for good
//! ([`crate::Terminal::detach`]): everything it showed, as text of the main
//! screen. No program is left to draw again what a resize would cut, so
//! nothing here is fitted, dropped or taken out of the reflow: the alternate
//! screen's rows follow the main screen's, a prompt rewraps like any line,
//! and sized text (OSC 66), whose blocks a reflow cannot split, turns into
//! ordinary cells.

use super::{Screen, selection::SelectionState};
use crate::{
	cell::{Line, Width},
	graphics::Scroll,
	reflow,
	surface::{Buffer, Surface, SurfaceId, SurfaceMode},
	width::char_width,
};

/// The scrollback cap of a kept screen: nothing is printed any more, only
/// rewrapping adds lines, and those must not push others out. As many as a
/// placement's row can count.
const UNCAPPED: usize = (1 << 31) - 1;

impl Screen {
	/// The program's far end is gone for good: what the screen shows stays to
	/// be read, scrolled and copied at any size, and nothing in it waits for
	/// the program or reports to it any more.
	pub(crate) fn far_end_gone(&mut self) {
		self.clear_synchronized();
		self.ahead_end();
		// A running command's output goes back to the grid: its block would
		// close with it.
		self.lens_abort();
		self.scroll.history_cap = UNCAPPED;
		// No shell draws its prompt again.
		self.shell.prompt_settings.redraws_prompts = false;
		self.shell.prompt_redraw = false;
		self.shell.prompt_input = None;
		self.keep_surfaces();
		self.keep_alternate();
		self.keep_sized_text();
		self.program_exited();
		self.set_local_navigation(true);
		self.modes.mouse_tracking = crate::mouse::MouseTracking::Off;
		self.modes.show_cursor = false;
		drop(self.take_events());
	}

	/// Closes every open or hibernated surface, keeping what the pane showed:
	/// inline and flow ones as when their program exits, a page over the pane
	/// where it is ([`Surface::kept`]) unless a conversation lies under it, and
	/// one standing in for the inline surface as a transcript after that one's.
	fn keep_surfaces(&mut self) {
		self.touch();
		self.uncover_conversation();
		let surfaces = &mut self.tsp.surfaces;
		let shown = surfaces.live_id();
		let stand_in = surfaces.stand_in();
		surfaces.forget_program();
		let left: Vec<SurfaceId> = surfaces
			.list
			.iter()
			.filter(|s| s.is_open() || s.hibernated)
			.map(Surface::key)
			.collect();
		for key in left {
			let stand_in = stand_in.filter(|s| s.screen == key);
			let unseen = self.tsp.surfaces.get(key).is_none_or(|s| {
				s.mode == SurfaceMode::Screen
					&& (Some(key) != shown || s.doc.is_empty() || stand_in.is_some_and(|s| !s.drawn))
			});
			if unseen {
				self.remove_surface(key);
				continue;
			}
			let stood_in = stand_in.is_some();
			if stood_in {
				self.anchor_last(key);
			}
			let surface = self.tsp.surfaces.get_mut(key).expect("listed above");
			if stood_in {
				surface.mode = SurfaceMode::Inline;
			}
			surface.closed = true;
			surface.hibernated = false;
			// Chunks still out never come: a copy would wait for them.
			surface.paged = None;
			surface.kept = surface.mode == SurfaceMode::Screen;
			if surface.kept {
				surface.doc.keep_page();
			} else {
				surface.doc.close();
			}
			surface.doc.bump_doc();
			self.surface_changed(key);
		}
	}

	/// Removes the pages over a live or sleeping surface with something to
	/// read, as their program would: nothing else is left to close them. An
	/// alternate screen that held nothing but them goes too.
	fn uncover_conversation(&mut self) {
		let surfaces = &self.tsp.surfaces;
		if !surfaces
			.list
			.iter()
			.any(|s| s.mode != SurfaceMode::Screen && (s.is_open() || s.hibernated) && s.doc.filled())
		{
			return;
		}
		loop {
			while let Some(page) = self.tsp.surfaces.page().map(Surface::key) {
				self.remove_surface(page);
			}
			if !self.alt_screen()
				|| reflow::content_rows(self.grid.iter()) > 0
				|| !self.gfx.alt.visible_placements().is_empty()
			{
				return;
			}
			self.toggle_alt(false);
		}
	}

	/// Anchors surface `key` below everything on the grid.
	fn anchor_last(&mut self, key: SurfaceId) {
		self.vt.top = 0;
		self.vt.bottom = self.rows - 1;
		self.cursor.row = reflow::content_rows(self.grid.iter()).saturating_sub(1);
		self.cursor.col = 0;
		self.cursor.wrap_pending = false;
		self.anchor_inline(key);
	}

	/// Makes the alternate screen's rows the main screen's, whose own go to
	/// the scrollback above them.
	fn keep_alternate(&mut self) {
		let Some(main) = self.scroll.main_stash.take() else {
			return;
		};
		let shown = std::mem::replace(&mut self.grid, main);
		// Down to the last row with text or an image.
		let used = self
			.gfx
			.main
			.visible_placements()
			.iter()
			.filter_map(|p| usize::try_from(p.row + p.rows as i32).ok())
			.fold(reflow::content_rows(self.grid.iter()), usize::max)
			.min(self.grid.len());
		let up = Scroll { amount: -(used as i32), limit: -i32::MAX, margins: None };
		self.gfx.main.scroll(&up, self.cell_px);
		if let Some(last) = used.checked_sub(1) {
			// Its text does not go on in the other screen's.
			self.grid[last].wrapped = false;
		}
		for _ in 0..used {
			if let Some(line) = self.grid.pop_front() {
				self.push_history(line);
			}
		}
		self.grid = shown;
		self.gfx.main.absorb(std::mem::take(&mut self.gfx.alt));
		self.gfx.alt_active = false;
		self.gfx.rows.clear();
		self.tsp.surfaces.alt = false;
		for surface in &mut self.tsp.surfaces.list {
			surface.buffer = Buffer::Main;
		}
		self.vt.saved = [None, None];
		self.scroll.offset = 0;
		self.scroll.relined += 1;
		self.scroll.reached = 0;
		self.scroll.cleared = false;
		self.scroll.last_visited_prompt = None;
		self.selection = SelectionState::None;
		self.look.extra_cursors.clear();
		self.touch();
	}

	/// Puts the text of sized blocks into ordinary cells, on every line.
	fn keep_sized_text(&mut self) {
		if !self.scroll.blocks {
			return;
		}
		self.settle_reflow();
		for line in std::mem::take(&mut self.scroll.history).into_lines() {
			self.scroll.history.push_back(unsized_text(line));
		}
		for line in &mut self.grid {
			*line = unsized_text(std::mem::take(line));
		}
		// A block's text can take more cells than the block did.
		self.resize_inner(self.cols, self.rows);
		self.scroll.blocks = false;
	}
}

/// `line` with the text of its OSC 66 blocks in ordinary cells, reading as
/// it copies ([`Line::push_text`]).
fn unsized_text(line: Line) -> Line {
	if line.cells().iter().all(|cell| cell.multicell().is_none()) {
		return line;
	}
	let mut out = Line::from_cells(Vec::with_capacity(line.cells().len()));
	let mut text = String::new();
	for (col, &cell) in line.cells().iter().enumerate() {
		let Some(block) = cell.multicell() else {
			out.extend_cells(&[cell], &line);
			continue;
		};
		if !block.is_origin() {
			continue;
		}
		text.clear();
		line.push_text(col, &mut text);
		let mut bare = cell;
		bare.clear_text();
		let mut at = None;
		for ch in text.chars() {
			let width = char_width(ch);
			if width == 0 {
				if let Some(at) = at {
					out.push_extra(at, ch.encode_utf8(&mut [0; 4]));
				}
				continue;
			}
			at = Some(out.cells().len());
			let mut drawn = bare;
			drawn.set_ch(ch);
			if width == 2 {
				let mut spacer = bare;
				drawn.set_width(Width::Wide);
				spacer.set_width(Width::Spacer);
				out.extend_cells(&[drawn, spacer], &line);
			} else {
				out.extend_cells(&[drawn], &line);
			}
		}
	}
	out.wrapped = line.wrapped;
	out.prompt = line.prompt;
	out.surface = line.surface;
	out.bar.clone_from(&line.bar);
	out
}
