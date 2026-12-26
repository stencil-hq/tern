//! The viewer's copy of a shared screen ([`Mirror`]).

use std::fmt;

use parking_lot::Mutex;
use stencil_image::{Format, Limits};

use crate::{
	Rect,
	proto::{Event, Tile, TileData},
};

/// A changed region of the mirror, borrowed for [`Mirror::drain`].
#[derive(Clone, Copy, Debug)]
pub struct Region<'a> {
	/// Where, in frame px.
	pub rect:   Rect,
	/// Bytes from one row to the next.
	pub stride: usize,
	/// Premultiplied (opaque) RGBA rows starting at the region's top-left
	/// pixel: `rect.height` rows of `rect.width` pixels, `stride` apart.
	pub pixels: &'a [u8],
}

/// The viewer's copy of a shared screen.
///
/// [`Event::Frame`]s decode into it on whatever thread receives them (a
/// connection's reader), and the front end takes only the regions that
/// changed ([`Mirror::drain`]), as many frames merged as arrived between two
/// drains.
#[derive(Default)]
pub struct Mirror {
	inner: Mutex<Inner>,
}

/// The frame and what changed in it, behind the mirror's lock.
#[derive(Default)]
struct Inner {
	/// Frame width (0 before [`Event::Started`]).
	width:   u32,
	/// Frame height.
	height:  u32,
	/// Opaque RGBA rows, `width × 4` bytes apart.
	pixels:  Vec<u8>,
	/// What changed since the last drain, in frame px, inside the frame.
	damage:  Vec<Rect>,
	/// The newest frame decoded.
	seq:     u64,
	/// A decompressed LZ4 tile (BGRX), reused.
	scratch: Vec<u8>,
}

/// Damage kept as separate rectangles before the mirror gives up and keeps
/// their bounding box: the regions a drain hands over stay few.
const MAX_REGIONS: usize = 64;

/// The longest side a frame may have: a host claiming more gets an empty
/// mirror rather than the viewer's memory.
const MAX_SIDE: u32 = 16_384;

/// The most pixels a frame may have (256 MiB; two 8K displays side by side
/// fit), for the same reason.
const MAX_PIXELS: u64 = 1 << 26;

/// The most bytes one byte of an LZ4 block decodes to: a match length grows
/// by at most 255 with each byte that extends it.
const LZ4_EXPANSION: usize = 255;

impl Mirror {
	/// An empty mirror (no frame until [`Event::Started`]).
	pub fn new() -> Self {
		Self::default()
	}

	/// Takes one event from the host: [`Event::Started`] sizes the frame and
	/// [`Event::Frame`] decodes into it (`None` back for frames); every event
	/// but frames comes back for the front end, `Started` included. A start
	/// with a side over 16384 px or more than 2²⁶ px in all leaves the mirror
	/// empty ([`Mirror::size`] `None`).
	pub fn apply(&self, event: Event) -> Option<Event> {
		match event {
			Event::Started { width, height, .. } => {
				self.inner.lock().start(width, height);
				Some(event)
			},
			Event::Frame { seq, tiles } => {
				let _span = tracing::trace_span!("mirror_frame", tiles = tiles.len()).entered();
				self.inner.lock().frame(seq, &tiles);
				None
			},
			event => Some(event),
		}
	}

	/// The frame's size, once started.
	pub fn size(&self) -> Option<[u32; 2]> {
		let inner = self.inner.lock();
		(inner.width > 0 && inner.height > 0).then_some([inner.width, inner.height])
	}

	/// Hands `upload` every region that changed since the last drain (all of
	/// the frame after a start), each with the size of the frame it belongs
	/// to (a front end recreates its texture when that differs), and returns
	/// the newest frame they include, for [`crate::proto::Request::Ack`];
	/// `None`, uploading nothing, when nothing changed.
	pub fn drain(&self, mut upload: impl FnMut([u32; 2], Region<'_>)) -> Option<u64> {
		let mut inner = self.inner.lock();
		if inner.damage.is_empty() {
			return None;
		}
		let mut damage = std::mem::take(&mut inner.damage);
		merge(&mut damage);
		let size = [inner.width, inner.height];
		let stride = inner.width as usize * 4;
		for &rect in &damage {
			let start = rect.y as usize * stride + rect.x as usize * 4;
			let end = start + (rect.height as usize - 1) * stride + rect.width as usize * 4;
			upload(size, Region { rect, stride, pixels: &inner.pixels[start..end] });
		}
		// The list's allocation goes back for the next frames.
		damage.clear();
		inner.damage = damage;
		Some(inner.seq)
	}
}

impl fmt::Debug for Mirror {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let inner = self.inner.lock();
		f.debug_struct("Mirror")
			.field("width", &inner.width)
			.field("height", &inner.height)
			.field("seq", &inner.seq)
			.field("damage", &inner.damage.len())
			.finish()
	}
}

impl Inner {
	/// A new frame of `width × height`, black until tiles arrive, all of it
	/// damaged; empty when it exceeds [`MAX_SIDE`] or [`MAX_PIXELS`].
	fn start(&mut self, width: u32, height: u32) {
		let (width, height) =
			if width.max(height) > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
				(0, 0)
			} else {
				(width, height)
			};
		self.width = width;
		self.height = height;
		self.pixels.clear();
		self
			.pixels
			.extend(std::iter::repeat_n([0, 0, 0, 0xff], width as usize * height as usize).flatten());
		self.damage.clear();
		if width > 0 && height > 0 {
			self.damage.push(Rect { x: 0, y: 0, width, height });
		}
	}

	/// Decodes frame `seq`'s tiles in place. Tiles outside the frame (or
	/// before any start) and tiles that do not decode to their size are
	/// skipped.
	fn frame(&mut self, seq: u64, tiles: &[Tile]) {
		if self.pixels.is_empty() {
			return;
		}
		self.seq = self.seq.max(seq);
		for tile in tiles {
			let r = tile.rect;
			let inside = r.width > 0
				&& r.height > 0
				&& u64::from(r.x) + u64::from(r.width) <= u64::from(self.width)
				&& u64::from(r.y) + u64::from(r.height) <= u64::from(self.height);
			if !inside {
				tracing::debug!(seq, "tile outside the frame skipped");
				continue;
			}
			if self.tile(tile) {
				self.damage(r);
			} else {
				tracing::debug!(seq, "tile that does not decode skipped");
			}
		}
	}

	/// Writes `tile` (inside the frame) into the pixels; whether it decoded.
	fn tile(&mut self, tile: &Tile) -> bool {
		let r = tile.rect;
		let (w, h) = (r.width as usize, r.height as usize);
		let stride = self.width as usize * 4;
		let rows = self.pixels[r.y as usize * stride..]
			.chunks_mut(stride)
			.take(h)
			.map(|row| &mut row[r.x as usize * 4..(r.x as usize + w) * 4]);
		match &tile.data {
			TileData::Solid(color) => {
				let [red, green, blue] = color.0;
				for row in rows {
					for px in row.as_chunks_mut::<4>().0 {
						*px = [red, green, blue, 0xff];
					}
				}
			},
			TileData::Lz4(bytes) => {
				let size = w * h * 4;
				// Too short to fill the tile: skipped before `scratch` grows to it.
				if size > bytes.len().saturating_mul(LZ4_EXPANSION) {
					return false;
				}
				self.scratch.resize(size, 0);
				let decoded = lz4_flex::block::decompress_into(bytes, &mut self.scratch);
				if !matches!(decoded, Ok(n) if n == size) {
					return false;
				}
				for (row, bgrx) in rows.zip(self.scratch.chunks_exact(w * 4)) {
					for (px, &[b, g, red, _]) in row
						.as_chunks_mut::<4>()
						.0
						.iter_mut()
						.zip(bgrx.as_chunks::<4>().0)
					{
						*px = [red, g, b, 0xff];
					}
				}
			},
			TileData::Jpeg(bytes) => {
				let limits = Limits { side: r.width.max(r.height), pixels: (w * h) as u64 };
				let Ok(bitmap) = stencil_image::decode(Format::Jpeg, bytes, limits) else {
					return false;
				};
				if (bitmap.width, bitmap.height) != (r.width, r.height) {
					return false;
				}
				for (row, src) in rows.zip(bitmap.pixels.chunks_exact(w)) {
					for (px, rgba) in row.as_chunks_mut::<4>().0.iter_mut().zip(src) {
						let [red, g, b, _] = rgba.0;
						*px = [red, g, b, 0xff];
					}
				}
			},
		}
		true
	}

	/// Records `rect` (inside the frame) as changed.
	fn damage(&mut self, rect: Rect) {
		self.damage.push(rect);
		if self.damage.len() > 4 * MAX_REGIONS {
			merge(&mut self.damage);
		}
	}
}

/// Merges `damage` (rectangles inside one frame) into fewer that cover the
/// same pixels: runs of rectangles side by side on the same rows, then
/// stacks of equal columns; their bounding box when that wastes little or
/// too many remain.
fn merge(damage: &mut Vec<Rect>) {
	let right = |r: &Rect| r.x + r.width;
	let bottom = |r: &Rect| r.y + r.height;
	// Side by side (or overlapping) on the same rows.
	damage.sort_unstable_by_key(|r| (r.y, r.height, r.x));
	damage.dedup_by(|next, run| {
		let joins = next.y == run.y && next.height == run.height && next.x <= right(run);
		if joins {
			run.width = right(run).max(right(next)) - run.x;
		}
		joins
	});
	// Stacked (or overlapping) over the same columns.
	damage.sort_unstable_by_key(|r| (r.x, r.width, r.y));
	damage.dedup_by(|next, run| {
		let joins = next.x == run.x && next.width == run.width && next.y <= bottom(run);
		if joins {
			run.height = bottom(run).max(bottom(next)) - run.y;
		}
		joins
	});
	if damage.len() <= 1 {
		return;
	}
	let x = damage.iter().map(|r| r.x).min().unwrap_or(0);
	let y = damage.iter().map(|r| r.y).min().unwrap_or(0);
	let bounds = Rect {
		x,
		y,
		width: damage.iter().map(right).max().unwrap_or(0) - x,
		height: damage.iter().map(bottom).max().unwrap_or(0) - y,
	};
	let area = |r: &Rect| u64::from(r.width) * u64::from(r.height);
	let covered: u64 = damage.iter().map(area).sum();
	// Uploading a quarter more than changed beats many small uploads.
	if damage.len() > MAX_REGIONS || area(&bounds) * 4 <= covered * 5 {
		damage.clear();
		damage.push(bounds);
	}
}

#[cfg(test)]
mod tests {
	use stencil_color::{Rgb8, Rgba8};

	use super::*;
	use crate::Display;

	fn started(width: u32, height: u32) -> Event {
		Event::Started { display: Display::default(), width, height }
	}

	fn solid(x: u32, y: u32, width: u32, height: u32, rgb: [u8; 3]) -> Tile {
		Tile { rect: Rect { x, y, width, height }, data: TileData::Solid(Rgb8(rgb)) }
	}

	/// The mirror's pixels, by draining all of it into a canvas.
	fn canvas(mirror: &Mirror, canvas: &mut Vec<u8>) -> (Vec<Rect>, Option<u64>) {
		let mut regions = vec![];
		let seq = mirror.drain(|[w, h], region| {
			canvas.resize(w as usize * h as usize * 4, 0);
			let r = region.rect;
			assert!(r.x + r.width <= w && r.y + r.height <= h, "{r:?} leaves the frame");
			for row in 0..r.height as usize {
				let src = &region.pixels[row * region.stride..][..r.width as usize * 4];
				let at = ((r.y as usize + row) * w as usize + r.x as usize) * 4;
				canvas[at..at + src.len()].copy_from_slice(src);
			}
			regions.push(r);
		});
		(regions, seq)
	}

	#[test]
	fn frames_before_a_start_are_ignored() {
		let mirror = Mirror::new();
		assert_eq!(
			mirror.apply(Event::Frame { seq: 1, tiles: vec![solid(0, 0, 4, 4, [9; 3])] }),
			None
		);
		assert_eq!(mirror.size(), None);
		assert_eq!(mirror.drain(|_, _| panic!("nothing to upload")), None);
	}

	#[test]
	fn a_start_uploads_the_whole_black_frame() {
		let mirror = Mirror::new();
		let event = started(100, 50);
		assert_eq!(mirror.apply(event.clone()), Some(event));
		assert_eq!(mirror.size(), Some([100, 50]));
		let mut pixels = vec![];
		let (regions, seq) = canvas(&mirror, &mut pixels);
		assert_eq!(regions, [Rect { x: 0, y: 0, width: 100, height: 50 }]);
		assert_eq!(seq, Some(0));
		assert!(
			pixels
				.as_chunks::<4>()
				.0
				.iter()
				.all(|px| px == &[0, 0, 0, 0xff])
		);
		assert_eq!(mirror.drain(|_, _| panic!("nothing changed")), None);
	}

	#[test]
	fn tiles_decode_in_place() {
		let mirror = Mirror::new();
		mirror.apply(started(128, 64));
		// LZ4: BGRX in, RGBA out; the X byte is ignored.
		let bgrx: Vec<u8> = (0..64 * 64).flat_map(|i| [i as u8, 7, 200, 0]).collect();
		let lz4 = Tile {
			rect: Rect { x: 64, y: 0, width: 64, height: 64 },
			data: TileData::Lz4(lz4_flex::block::compress(&bgrx)),
		};
		// JPEG: a flat gray survives exactly.
		let gray = vec![Rgba8([128, 128, 128, 255]); 16 * 8];
		let mut jpeg = vec![];
		stencil_image::encode_jpeg(16, 8, &gray, 90, &mut jpeg).expect("encode");
		let jpeg =
			Tile { rect: Rect { x: 0, y: 8, width: 16, height: 8 }, data: TileData::Jpeg(jpeg) };
		mirror.apply(Event::Frame {
			seq:   3,
			tiles: vec![solid(0, 0, 64, 8, [10, 20, 30]), lz4, jpeg],
		});
		let mut pixels = vec![];
		let (_, seq) = canvas(&mirror, &mut pixels);
		assert_eq!(seq, Some(3));
		let px = |x: usize, y: usize| &pixels[(y * 128 + x) * 4..][..4];
		assert_eq!(px(5, 5), [10, 20, 30, 0xff]);
		assert_eq!(px(64 + 3, 1), [200, 7, (64 + 3) as u8, 0xff]);
		for y in 8..16 {
			for x in 0..16 {
				let p = px(x, y);
				assert!(p[..3].iter().all(|&c| c.abs_diff(128) <= 2), "{p:?}");
				assert_eq!(p[3], 0xff);
			}
		}
	}

	#[test]
	fn bad_tiles_are_skipped() {
		let mirror = Mirror::new();
		mirror.apply(started(64, 64));
		mirror.drain(|_, _| {});
		mirror.apply(Event::Frame {
			seq:   2,
			tiles: vec![
				solid(60, 0, 8, 8, [1; 3]),
				solid(0, 0, 0, 8, [1; 3]),
				Tile {
					rect: Rect { x: 0, y: 0, width: 8, height: 8 },
					data: TileData::Lz4(lz4_flex::block::compress(&[0; 16])),
				},
				Tile {
					rect: Rect { x: 0, y: 0, width: 8, height: 8 },
					data: TileData::Jpeg(vec![1, 2]),
				},
			],
		});
		assert_eq!(mirror.drain(|_, _| panic!("nothing decoded")), None);
	}

	#[test]
	fn oversized_starts_leave_the_mirror_empty() {
		let mirror = Mirror::new();
		for (width, height) in
			[(MAX_SIDE, MAX_SIDE), (8192, 8193), (MAX_SIDE + 1, 1), (u32::MAX, u32::MAX)]
		{
			mirror.apply(started(64, 64));
			mirror.apply(started(width, height));
			assert_eq!(mirror.size(), None, "{width} × {height}");
			assert_eq!(mirror.drain(|_, _| panic!("nothing to upload")), None);
		}
		mirror.apply(started(MAX_SIDE, 1));
		assert_eq!(mirror.size(), Some([MAX_SIDE, 1]), "a long side alone is fine");
	}

	#[test]
	fn lz4_tiles_too_short_for_their_size_allocate_nothing() {
		let mirror = Mirror::new();
		mirror.apply(started(1024, 1024));
		mirror.drain(|_, _| {});
		let rect = Rect { x: 0, y: 0, width: 1024, height: 1024 };
		let lz4 =
			|bytes| Event::Frame { seq: 1, tiles: vec![Tile { rect, data: TileData::Lz4(bytes) }] };
		mirror.apply(lz4(vec![]));
		mirror.apply(lz4(vec![0xff; 1024]));
		assert_eq!(mirror.drain(|_, _| panic!("nothing decoded")), None);
		assert_eq!(mirror.inner.lock().scratch.capacity(), 0);
		// The best LZ4 can do, one color, is not too short.
		mirror.apply(lz4(lz4_flex::block::compress(&vec![9; 1024 * 1024 * 4])));
		let mut regions = vec![];
		mirror.drain(|_, region| regions.push(region.rect));
		assert_eq!(regions, [rect]);
	}

	#[test]
	fn drained_regions_merge_and_stay_inside() {
		let mirror = Mirror::new();
		mirror.apply(started(300, 200));
		mirror.drain(|_, _| {});
		// A 2 × 2 block of tiles (the edge ones clipped), twice, plus one far
		// away.
		let block = vec![
			solid(256, 128, 44, 64, [1; 3]),
			solid(192, 128, 64, 64, [2; 3]),
			solid(192, 192, 64, 8, [3; 3]),
			solid(256, 192, 44, 8, [4; 3]),
		];
		mirror.apply(Event::Frame { seq: 4, tiles: block.clone() });
		mirror.apply(Event::Frame { seq: 5, tiles: block });
		mirror.apply(Event::Frame { seq: 6, tiles: vec![solid(0, 0, 8, 8, [5; 3])] });
		let mut pixels = vec![];
		let (mut regions, seq) = canvas(&mirror, &mut pixels);
		regions.sort_unstable_by_key(|r| (r.y, r.x));
		assert_eq!(seq, Some(6));
		assert_eq!(regions, [Rect { x: 0, y: 0, width: 8, height: 8 }, Rect {
			x:      192,
			y:      128,
			width:  108,
			height: 72,
		}]);
	}

	#[test]
	fn a_new_start_replaces_the_frame() {
		let mirror = Mirror::new();
		mirror.apply(started(64, 64));
		mirror.apply(Event::Frame { seq: 1, tiles: vec![solid(0, 0, 64, 64, [9; 3])] });
		mirror.apply(started(32, 16));
		let mut sizes = vec![];
		mirror.drain(|size, region| sizes.push((size, region.rect)));
		assert_eq!(sizes, [([32, 16], Rect { x: 0, y: 0, width: 32, height: 16 })]);
	}
}
