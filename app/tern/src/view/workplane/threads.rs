//! Solid threads connect related sheets. Dashed threads lead to tiles.
//!
//! They are drawn in plane px on the layer the camera transforms
//! (`.tn-wp-world`), so a camera move writes nothing here: only a sheet or
//! tile that came, went or moved does ([`Threads::sync`]).

use stencil_math::{Rect, Vec2};
use stencil_ui::{Document, NodeId, SvgElement, Tag};

use crate::layout::Sheet;

/// How far from a sheet's top and bottom its side takes a thread, so one
/// never leaves at a rounded corner or the header.
const INSET: f32 = 56.0;

/// A thread to a sheet or tile.
struct Link {
	/// The pane it reaches.
	pane: u64,
	/// `g.tn-wp-link`.
	root: NodeId,
	/// The line.
	path: NodeId,
	/// The dot on the sheet's side.
	from: NodeId,
	/// The dot on the tile's edge.
	to:   NodeId,
	/// The ends last written.
	ends: Option<[Vec2; 2]>,
	/// Whether it showed as its block's (`.hot`).
	hot:  bool,
}

/// The mounted threads of one Workplane.
pub(super) struct Threads {
	/// `svg.tn-wp-threads`.
	svg:   NodeId,
	/// One per connected sheet or tile.
	links: Vec<Link>,
}

impl Threads {
	/// Mounts the threads' layer in `world`, the element the camera
	/// transforms.
	pub(super) fn mount(ui: &mut Document, world: NodeId) -> Self {
		let svg = ui.create(Tag::Svg);
		ui.add_class(svg, "tn-wp-threads");
		ui.set_attr(svg, "aria-hidden", "true");
		ui.append(world, svg);
		Self { svg, links: Vec::new() }
	}

	/// Highlight every thread touching the focused pane.
	pub(super) fn sync(&mut self, ui: &mut Document, sheets: &[Sheet], focus: Option<u64>) {
		let mut wanted = Vec::new();
		for sheet in sheets {
			let frame = sheet.frame();
			if let Some(parent) = sheet
				.parent
				.and_then(|id| sheets.iter().find(|s| s.pane == id))
			{
				let [from, to] = branch_ends(parent.frame(), frame);
				let hot = focus == Some(parent.pane) || focus == Some(sheet.pane);
				wanted.push((sheet.pane, from, to, hot, true));
			}
			for (tile, at) in sheet.tile_frames() {
				let to = Vec2::new(at.x, at.center().y);
				let from = Vec2::new(
					frame.right(),
					to.y
						.clamp(frame.y + INSET, (frame.bottom() - INSET).max(frame.y + INSET)),
				);
				let hot = focus == Some(tile) || focus == Some(sheet.pane);
				wanted.push((tile, from, to, hot, false));
			}
		}
		self.links.retain(|link| {
			let keep = wanted.iter().any(|(tile, ..)| *tile == link.pane);
			if !keep {
				ui.remove(link.root);
			}
			keep
		});
		for (tile, from, to, hot, branch) in wanted {
			let at = self
				.links
				.iter()
				.position(|link| link.pane == tile)
				.unwrap_or_else(|| {
					self.links.push(Link::mount(ui, self.svg, tile));
					self.links.len() - 1
				});
			ui.toggle_class(self.links[at].root, "branch", branch);
			self.links[at].draw(ui, from, to, hot);
		}
	}
}

/// Meet the facing edges, including when a sheet was dragged above its parent.
fn branch_ends(source: Rect, child: Rect) -> [Vec2; 2] {
	if child.x >= source.right() {
		[Vec2::new(source.right(), source.y + INSET), Vec2::new(child.x, child.y + INSET)]
	} else if source.x >= child.right() {
		[Vec2::new(source.x, source.y + INSET), Vec2::new(child.right(), child.y + INSET)]
	} else if child.y >= source.y {
		[Vec2::new(source.center().x, source.bottom()), Vec2::new(child.center().x, child.y)]
	} else {
		[Vec2::new(source.center().x, source.y), Vec2::new(child.center().x, child.bottom())]
	}
}

impl Link {
	/// Mounts pane `pane`'s thread in `svg`, undrawn.
	fn mount(ui: &mut Document, svg: NodeId, pane: u64) -> Self {
		let root = ui.create(Tag::SvgElement(SvgElement::G));
		ui.add_class(root, "tn-wp-link");
		let path = ui.create(Tag::SvgElement(SvgElement::Path));
		ui.append(root, path);
		let dot = |ui: &mut Document| {
			let dot = ui.create(Tag::SvgElement(SvgElement::Circle));
			ui.set_attr(dot, "r", "3");
			ui.append(root, dot);
			dot
		};
		let (from, to) = (dot(ui), dot(ui));
		ui.append(svg, root);
		Self { pane, root, path, from, to, ends: None, hot: false }
	}

	/// Draws it from `from` to `to` (plane px): a curve leaving and
	/// arriving level, as a wire between two terminals.
	fn draw(&mut self, ui: &mut Document, from: Vec2, to: Vec2, hot: bool) {
		if self.hot != hot {
			self.hot = hot;
			ui.toggle_class(self.root, "hot", hot);
		}
		if self.ends == Some([from, to]) {
			return;
		}
		self.ends = Some([from, to]);
		let bend = (to.x - from.x) * 0.5;
		let d = format!(
			"M{:.1},{:.1} C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
			from.x,
			from.y,
			from.x + bend,
			from.y,
			to.x - bend,
			to.y,
			to.x,
			to.y,
		);
		ui.set_attr(self.path, "d", d);
		for (dot, at) in [(self.from, from), (self.to, to)] {
			ui.set_attr(dot, "cx", format!("{:.1}", at.x));
			ui.set_attr(dot, "cy", format!("{:.1}", at.y));
		}
	}
}
