//! Sheets: the blocks lying on a Workplane's plane.
//!
//! A Workplane's tab holds, besides the Workplane itself, the blocks on its
//! plane. Each is a [`Sheet`] at a place of its own, and what would float
//! over a pane elsewhere (a picture in picture) hangs off its sheet as a
//! [`Tile`]: a preview at [`TILE_SCALE`] of its size, in a column on either
//! side of the sheet (its wings), tied to it by a thread. Above and below
//! the sheet lies the room of its ring, where its agent's subagents turn
//! ([`RING_ROOM`]). The geometry here is pure and in plane px, which the
//! view's camera scales; windows (`Session`) and the daemon's script edits
//! place sheets by the same rules.
//!
//! # Example
//! ```ignore
//! let first = Sheet::new(1, spot(&[], Vec2::ZERO), 1);
//! // The next one asked for at the same place lands clear of the first.
//! let at = spot(std::slice::from_ref(&first), Vec2::ZERO);
//! assert!(!Sheet::new(2, at, 2).frame().intersects(&first.frame()));
//! ```

use serde::{Deserialize, Serialize};
use stencil_math::{Rect, Size, Vec2};

use super::{Corner, Pip, pip};

/// The outer size a sheet starts at on the plane, whatever the zoom it
/// shows at.
pub const SIZE: Size = Size::new(640.0, 580.0);
/// The smallest a sheet is sized to.
pub const MIN_SIZE: Size = Size::new(360.0, 240.0);
/// The largest a sheet or a tile is sized to.
pub const MAX_SIZE: Size = Size::new(1600.0, 1200.0);
/// The room automatic placement keeps around a sheet and what hangs off it.
pub const MARGIN: f32 = 56.0;
/// How far off its sheet's side a tile's column stands: the room its
/// thread crosses.
pub const REACH: f32 = 30.0;
/// The room between one tile and the next below it on the plane.
pub const TILE_GAP: f32 = 26.0;
/// How large a tile shows on the plane: a preview at this fraction of the
/// size it lays out at, used in full where it opens ("going into" it).
pub const TILE_SCALE: f32 = 0.5;
/// The room above and below a sheet its ring of subagents takes, as a
/// fraction of the sheet's height (the ±2 sheets peek out this far).
pub const RING_ROOM: f32 = 0.45;
/// The step automatic placement searches by (plane px), sideways and up
/// and down alike: a sheet's footprint holds its ring's room above and
/// below it, so the way down is as long as the way past its neighbor.
const STEP: f32 = 120.0;
/// How many steps out automatic placement searches before it gives up and
/// lands beside the asked place.
const RINGS: i16 = 60;

/// A block lying on its tab's Workplane, with the blocks hanging off it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
	/// The sheet this one branches from on the same plane.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub parent: Option<u64>,
	/// Optional heading kept with the sheet, independent of its program's title.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub title:  Option<String>,
	/// The plugin action offered in this sheet's context menu.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub action: Option<String>,
	/// The pane.
	pub pane:   u64,
	/// Its center on the plane.
	pub at:     Vec2,
	/// Stacking recency: bigger is in front (from the id counter).
	pub raised: u64,
	/// Its outer size on the plane: [`SIZE`] until it is resized.
	#[serde(default = "start_size", skip_serializing_if = "is_start_size")]
	pub size:   Size,
	/// The blocks hanging off it, top to bottom.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub tiles:  Vec<Tile>,
}

/// The size a sheet starts at (serde: what a sheet kept without one
/// measures).
const fn start_size() -> Size {
	SIZE
}

/// Whether `size` is the one sheets start at (serde: left out).
#[cfg_attr(
	not(target_pointer_width = "32"),
	expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference")
)]
fn is_start_size(size: &Size) -> bool {
	*size == SIZE
}

/// `size` kept between `least` and `most` on each side.
const fn within(size: Size, least: Size, most: Size) -> Size {
	Size::new(size.w.clamp(least.w, most.w), size.h.clamp(least.h, most.h))
}

/// A block hanging off a sheet: what floats over a pane elsewhere (a
/// picture in picture) lies beside the sheet it belongs to on a Workplane.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tile {
	/// The pane.
	pub pane: u64,
	/// The size it lays out at: it shows at [`TILE_SCALE`] of it.
	pub size: Size,
}

/// Where a tile hangs: its wing and its preview's box on the plane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
	/// The tile's pane.
	pub pane:  u64,
	/// The wing: 1 off the sheet's right side, -1 off its left.
	pub side:  f32,
	/// Its preview's box on the plane ([`TILE_SCALE`] of its size).
	pub frame: Rect,
}

impl Tile {
	/// The tile a picture in picture becomes when its owner lies on a plane.
	pub const fn of(pip: &Pip) -> Self {
		Self { pane: pip.pane, size: pip.size }
	}

	/// `size` as a tile may measure: no smaller than a picture in picture
	/// ([`pip::MIN_SIZE`]), no larger than a sheet ([`MAX_SIZE`]).
	pub const fn fit(size: Size) -> Size {
		within(size, pip::MIN_SIZE, MAX_SIZE)
	}

	/// The picture in picture it becomes over `owner` once that leaves the
	/// plane for a split: bottom right, stacked by `raised`.
	pub const fn float(self, owner: u64, raised: u64) -> Pip {
		Pip {
			pane: self.pane,
			owner,
			corner: Corner::BottomRight,
			size: self.size,
			focus_size: None,
			stashed: None,
			raised,
			home: None,
			natural: None,
		}
	}
}

impl Sheet {
	/// Pane `pane` as a sheet centered on `at`, nothing hanging off it.
	pub const fn new(pane: u64, at: Vec2, raised: u64) -> Self {
		Self {
			pane,
			at,
			raised,
			parent: None,
			action: None,
			title: None,
			size: SIZE,
			tiles: Vec::new(),
		}
	}

	/// Its box on the plane.
	pub fn frame(&self) -> Rect {
		let Size { w, h } = self.size;
		Rect::new(self.at.x - w / 2.0, self.at.y - h / 2.0, w, h)
	}

	/// Sizes it to `size`, kept between [`MIN_SIZE`] and [`MAX_SIZE`], from
	/// its bottom right corner: its top left stays where it is, and what
	/// hangs off its side follows that side.
	pub fn resize(&mut self, size: Size) {
		let size = within(size, MIN_SIZE, MAX_SIZE);
		self.at += Vec2::new(size.w - self.size.w, size.h - self.size.h) * 0.5;
		self.size = size;
	}

	/// Where its tiles hang: the first off its right side, the next off its
	/// left, and so on, each wing a column centered on the sheet, top to
	/// bottom in the order they came.
	pub fn slots(&self) -> Vec<Slot> {
		let mut slots = Vec::with_capacity(self.tiles.len());
		for side in [1.0_f32, -1.0] {
			let wing: Vec<&Tile> = self
				.tiles
				.iter()
				.enumerate()
				.filter(|(i, _)| (i % 2 == 0) == (side > 0.0))
				.map(|(_, tile)| tile)
				.collect();
			let gaps = TILE_GAP * wing.len().saturating_sub(1) as f32;
			let tall: f32 = wing.iter().map(|t| t.size.h * TILE_SCALE).sum();
			let mut y = self.at.y - f32::midpoint(tall, gaps);
			for tile in wing {
				let size = tile.size * TILE_SCALE;
				let x = if side > 0.0 {
					self.at.x + self.size.w / 2.0 + REACH
				} else {
					self.at.x - self.size.w / 2.0 - REACH - size.w
				};
				slots.push(Slot { pane: tile.pane, side, frame: Rect::new(x, y, size.w, size.h) });
				y += size.h + TILE_GAP;
			}
		}
		// In the order the tiles came.
		slots.sort_by_key(|slot| self.tiles.iter().position(|t| t.pane == slot.pane));
		slots
	}

	/// Its tiles' preview boxes on the plane ([`Self::slots`]).
	pub fn tile_frames(&self) -> Vec<(u64, Rect)> {
		self
			.slots()
			.into_iter()
			.map(|slot| (slot.pane, slot.frame))
			.collect()
	}

	/// The room its ring takes: its box grown by [`RING_ROOM`] of its height
	/// above and below.
	pub fn ring_frame(&self) -> Rect {
		let room = self.size.h * RING_ROOM;
		let frame = self.frame();
		Rect::new(frame.x, frame.y - room, frame.w, frame.h + 2.0 * room)
	}

	/// The box holding it, its ring's room and what hangs off it.
	pub fn footprint(&self) -> Rect {
		self
			.tile_frames()
			.iter()
			.fold(self.ring_frame(), |all, (_, tile)| all.union(tile))
	}

	/// Whether pane `pane` is the sheet or hangs off it.
	pub fn holds(&self, pane: u64) -> bool {
		self.pane == pane || self.tiles.iter().any(|t| t.pane == pane)
	}

	/// Its panes: the sheet, then its tiles.
	pub fn panes(&self) -> impl Iterator<Item = u64> + '_ {
		std::iter::once(self.pane).chain(self.tiles.iter().map(|t| t.pane))
	}

	/// Renames its pane ids through `f`, as [`super::Node::map_ids`] does
	/// for the tree.
	pub fn map_ids(&mut self, f: impl Fn(u64) -> u64 + Copy) {
		self.pane = f(self.pane);
		self.parent = self.parent.map(f);
		self.raised = f(self.raised);
		for tile in &mut self.tiles {
			tile.pane = f(tile.pane);
		}
	}
}

/// Disconnect children whose parent has left this plane.
pub fn prune_parents(sheets: &mut [Sheet]) {
	if !sheets.iter().any(|s| s.parent.is_some()) {
		return;
	}
	let panes: stencil_hash::HashSet<_> = sheets.iter().map(|s| s.pane).collect();
	for sheet in sheets {
		sheet.parent = sheet.parent.filter(|id| panes.contains(id));
	}
}

/// The place for a new sheet nearest `near`.
///
/// It keeps [`MARGIN`] to every one of `sheets`, its ring's room and what
/// hangs off it: `near` when that is free, else the nearest free step
/// around it, on its right before its left and below before above, so
/// sheets spread into rows.
pub fn spot(sheets: &[Sheet], near: Vec2) -> Vec2 {
	let taken: Vec<Rect> = sheets.iter().map(Sheet::footprint).collect();
	let (hw, hh) = (SIZE.w / 2.0 + MARGIN, SIZE.h * (0.5 + RING_ROOM) + MARGIN);
	let free = |at: Vec2| {
		taken.iter().all(|b| {
			at.x + hw <= b.x || at.x - hw >= b.right() || at.y + hh <= b.y || at.y - hh >= b.bottom()
		})
	};
	if free(near) {
		return near;
	}
	for ring in 1..=RINGS {
		let mut best: Option<(Vec2, f32)> = None;
		for i in -ring..=ring {
			// Of two places as near, the first here wins.
			for (a, b) in [(ring, i), (i, ring), (-ring, i), (i, -ring)] {
				let (a, b) = (f32::from(a), f32::from(b));
				let at = near + Vec2::new(a, b) * STEP;
				let far = a.hypot(b);
				if free(at) && best.is_none_or(|(_, nearest)| far < nearest) {
					best = Some((at, far));
				}
			}
		}
		if let Some((at, _)) = best {
			return at;
		}
	}
	near + Vec2::new(SIZE.w + MARGIN, 0.0)
}

/// Where a sheet opened from `sheet` starts looking for its place: on its
/// right, past what hangs off it.
pub fn beside(sheet: &Sheet) -> Vec2 {
	Vec2::new(sheet.footprint().right() + MARGIN + SIZE.w / 2.0, sheet.at.y)
}

/// Stack children to the right of their parent. Keep the whole footprint,
/// including tiles and room for subagents, clear of the other sheets.
pub fn branch_spot(sheets: &[Sheet], parent: &Sheet, child: &Sheet) -> Vec2 {
	let bounds = child.footprint();
	let x = parent.footprint().right() + 2.0 * MARGIN;
	let mut y = parent.at.y + bounds.y - child.at.y;
	let mut occupied: Vec<_> = sheets
		.iter()
		.filter(|s| s.pane != child.pane)
		.map(Sheet::footprint)
		.filter(|r| x + bounds.w + MARGIN > r.x && x - MARGIN < r.right())
		.collect();
	occupied.sort_by(|a, b| a.y.total_cmp(&b.y));
	for r in occupied {
		if y + bounds.h + MARGIN <= r.y {
			break;
		}
		y = y.max(r.bottom() + MARGIN);
	}
	Vec2::new(x + (child.at.x - bounds.x), y + (child.at.y - bounds.y))
}

/// The box holding every one of `sheets` and what hangs off them; `None`
/// for an empty plane.
pub fn bounds(sheets: &[Sheet]) -> Option<Rect> {
	sheets
		.iter()
		.map(Sheet::footprint)
		.reduce(|all, sheet| all.union(&sheet))
}

#[cfg(test)]
mod tests {
	use std::cmp::Ordering;

	use super::*;

	fn sheet(pane: u64, x: f32, y: f32) -> Sheet {
		Sheet::new(pane, Vec2::new(x, y), pane)
	}

	/// Whether `a` and `b` keep [`MARGIN`] between them.
	fn clear(a: Rect, b: Rect) -> bool {
		a.x - b.right() >= MARGIN
			|| b.x - a.right() >= MARGIN
			|| a.y - b.bottom() >= MARGIN
			|| b.y - a.bottom() >= MARGIN
	}

	#[test]
	fn a_free_place_is_taken_as_asked_and_a_taken_one_moves_clear() {
		assert_eq!(spot(&[], Vec2::new(12.0, -7.0)), Vec2::new(12.0, -7.0));
		let mut sheets = vec![sheet(1, 0.0, 0.0)];
		// Asked on top of the first, on its edge and just inside its margin.
		for near in [Vec2::ZERO, Vec2::new(600.0, 40.0), Vec2::new(0.0, SIZE.h + MARGIN - 1.0)] {
			let at = spot(&sheets, near);
			let new = sheet(9, at.x, at.y);
			assert!(
				sheets.iter().all(|s| clear(new.frame(), s.footprint())),
				"{near:?} landed on a sheet at {at:?}"
			);
			sheets.push(Sheet { pane: sheets.len() as u64 + 1, ..new });
		}
	}

	#[test]
	fn a_taken_place_gives_way_to_its_right_then_its_left_then_below() {
		let way = |v: f32| v.partial_cmp(&0.0).expect("a number");
		let mut sheets = vec![sheet(1, 0.0, 0.0)];
		let mut landed = Vec::new();
		for pane in 2..=4 {
			let at = spot(&sheets, Vec2::ZERO);
			landed.push((way(at.x), way(at.y)));
			sheets.push(sheet(pane, at.x, at.y));
		}
		let (left, here, right) = (Ordering::Less, Ordering::Equal, Ordering::Greater);
		assert_eq!(landed, [(right, here), (left, here), (here, right)]);
	}

	#[test]
	fn tiles_hang_as_previews_on_both_wings_and_new_sheets_keep_clear_of_them() {
		let mut owner = sheet(1, 0.0, 0.0);
		let size = |w: f32, h: f32| Size::new(w, h);
		owner.tiles = [(2, size(420.0, 260.0)), (3, size(480.0, 280.0)), (4, size(400.0, 300.0))]
			.map(|(pane, size)| Tile { pane, size })
			.to_vec();
		let slots = owner.slots();
		assert_eq!(slots.iter().map(|s| (s.pane, s.side)).collect::<Vec<_>>(), [
			(2, 1.0),
			(3, -1.0),
			(4, 1.0)
		]);
		let (right_top, left, right_bottom) = (slots[0].frame, slots[1].frame, slots[2].frame);
		assert_eq!(right_top.size(), size(210.0, 130.0), "a preview at half its size");
		assert_eq!(right_top.x, owner.frame().right() + REACH);
		assert_eq!(left.right(), owner.frame().x - REACH);
		assert_eq!(right_bottom.y - right_top.bottom(), TILE_GAP);
		assert!((right_top.y + right_bottom.bottom()).abs() < 1e-3, "a wing centers on the sheet");
		assert!((left.center().y).abs() < 1e-3);
		let all = owner.footprint();
		assert_eq!((all.x, all.right()), (left.x, right_top.x + 210.0));
		assert_eq!(left.w, 240.0);
		assert_eq!(all.y, owner.frame().y - SIZE.h * RING_ROOM, "the ring's room above");
		// A sheet asked for where the tiles hang lands clear of them.
		let at = spot(std::slice::from_ref(&owner), right_top.center());
		assert!(clear(sheet(5, at.x, at.y).frame(), owner.footprint()));
		// One opened from the owner starts past them.
		assert!(beside(&owner).x - SIZE.w / 2.0 >= all.right() + MARGIN);
	}

	#[test]
	fn a_sheet_resizes_from_its_corner_within_its_limits_and_its_tiles_follow() {
		let mut owner = sheet(1, 0.0, 0.0);
		owner.tiles = vec![Tile { pane: 2, size: Size::new(420.0, 260.0) }];
		let corner = owner.frame().origin();
		owner.resize(Size::new(800.0, 400.0));
		assert_eq!((owner.frame().origin(), owner.frame().size()), (corner, Size::new(800.0, 400.0)));
		let tile = owner.tile_frames()[0].1;
		assert_eq!(tile.x, owner.frame().right() + REACH);
		assert_eq!(tile.center().y, owner.at.y, "its wing centers on the sheet as it is now");
		// Past either limit it stops there, the corner still in place.
		owner.resize(Size::new(10.0, 9000.0));
		assert_eq!(owner.frame().size(), Size::new(MIN_SIZE.w, MAX_SIZE.h));
		assert_eq!(owner.frame().origin(), corner);
		// A tile is held to a picture in picture's least and a sheet's most.
		assert_eq!(Tile::fit(Size::new(1.0, 5000.0)), Size::new(pip::MIN_SIZE.w, MAX_SIZE.h));
	}

	#[test]
	fn a_sheet_kept_without_a_size_measures_what_sheets_start_at() {
		// The start size is left out, which is how older sheets were kept.
		let json = serde_json::to_value(sheet(1, 10.0, 20.0)).expect("json");
		assert_eq!(json.get("size"), None, "{json}");
		let mut kept: Sheet = serde_json::from_value(json).expect("an older sheet");
		assert_eq!(kept.size, SIZE);
		kept.resize(Size::new(700.0, 500.0));
		let back: Sheet =
			serde_json::from_value(serde_json::to_value(&kept).expect("json")).expect("read back");
		assert_eq!(back, kept);
	}

	#[test]
	fn the_bounds_hold_every_sheet_and_tile() {
		assert_eq!(bounds(&[]), None);
		let mut far = sheet(2, 2000.0, 900.0);
		far.tiles = vec![Tile { pane: 3, size: Size::new(400.0, 300.0) }];
		let all = bounds(&[sheet(1, 0.0, 0.0), far.clone()]).expect("bounds");
		let first = sheet(1, 0.0, 0.0).ring_frame();
		assert_eq!((all.x, all.y), (first.x, first.y));
		assert_eq!((all.right(), all.bottom()), (far.footprint().right(), far.ring_frame().bottom()));
	}

	#[test]
	fn a_tile_keeps_its_size_as_a_picture_in_picture_and_back() {
		let tile = Tile { pane: 7, size: Size::new(420.0, 260.0) };
		let pip = tile.float(4, 11);
		assert_eq!((pip.pane, pip.owner, pip.size, pip.raised), (7, 4, tile.size, 11));
		assert_eq!(Tile::of(&pip), tile);
	}
}
