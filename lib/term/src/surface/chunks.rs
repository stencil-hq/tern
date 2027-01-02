//! Turn-aligned paging of a surface's `main` transcript.
//!
//! A long transcript is frozen into a [`FrozenSurfaceArchive`]: a header
//! (the surface's identity, stylesheets, live regions and one
//! [`ChunkMeta`] per chunk) and the chunks themselves, each the wire
//! subtrees of a run of `main`'s blocks, JSON compressed with LZ4. Chunks
//! end only where a prompt starts a turn, so a turn's blocks always page in
//! and out together. A host keeps the archive outside the screen, shows a
//! [`PagedMain`] surface holding only the chunks near the viewport
//! ([`Surface::from_frozen_tail`]), splices older chunks in as the user
//! scrolls ([`Surface::splice_chunk`]) and evicts those far away
//! ([`Surface::evict_chunk`]); [`FrozenSurfaceArchive::search_text`] finds
//! text from the frozen index without rebuilding the transcript.

use std::{
	cell::LazyCell,
	collections::{BTreeSet, HashMap},
	hash::BuildHasher,
	io::{self, Read, Seek, SeekFrom},
	mem,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
	Buffer, Node, ProgramSheet, Surface, SurfaceFont, SurfaceId, SurfaceMode,
	doc::{Document, InstanceUid},
	part::{self, Chat},
	search::searchable_text,
};

/// Blocks a chunk gathers before the next prompt may start another
/// ([`FrozenSurfaceArchive::from_surface`]'s usual target).
pub const DEFAULT_BLOCKS_PER_CHUNK: usize = 32;
/// The magic and format version an encoded archive starts with.
const MAGIC: &[u8; 8] = b"TSFA0002";
/// Largest decompressed payload a chunk or header may claim: a corrupt size
/// prefix never makes decoding allocate more.
const MAX_UNPACKED: usize = 256 << 20;
/// Least height estimated for a block without a measured one.
const MIN_BLOCK_HEIGHT: f32 = 40.0;
/// Height of one estimated line of text.
const LINE_HEIGHT: f32 = 20.0;
/// Padding an estimated block adds around its lines.
const BLOCK_PADDING: f32 = 16.0;
/// Characters an estimated line holds before it wraps.
const WRAP_CHARS: usize = 100;

/// One chunk of a frozen transcript: where its bytes are and what it holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChunkMeta {
	/// Its position among the archive's chunks, oldest first.
	pub index:               u32,
	/// Index in `main` of its first block.
	pub start_block:         u32,
	/// Blocks it holds.
	pub block_count:         u32,
	/// Where its compressed bytes start in [`FrozenSurfaceArchive::chunk_data`].
	pub byte_offset:         u64,
	/// Length of its compressed bytes.
	pub byte_len:            u32,
	/// Compressed search records immediately following the chunk's bytes.
	pub search_len:          u32,
	/// Height its blocks take drawn (measured, else estimated), so a host
	/// sizes the gap of a chunk not loaded.
	pub estimated_height_px: f32,
	/// Prompts (turn starts) among its blocks.
	pub prompt_count:        u32,
	/// Id of its first block.
	pub first_block_id:      String,
	/// Id of its last block.
	pub last_block_id:       String,
}

/// What a frozen surface is besides its transcript chunks: enough to show it
/// hibernated before any chunk loads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrozenSurfaceHeader {
	/// The program's surface id (the document root's id).
	pub surface_id:   String,
	/// `o`'s `role`.
	pub role:         Option<String>,
	/// `o`'s `title`.
	pub title:        Option<String>,
	/// `o` said `chat:true`.
	pub chat:         bool,
	/// `o`'s `font`.
	pub font:         SurfaceFont,
	/// The surface's stylesheets in cascade order.
	pub sheets:       Vec<ProgramSheet>,
	/// The root's regions in order, LZ4-compressed JSON wire subtrees:
	/// `main` without its blocks, and `dock` whole (`layer` is never kept).
	#[serde(with = "base64_bytes")]
	pub dock_nodes:   Vec<u8>,
	/// Every chunk, oldest first.
	pub chunks:       Vec<ChunkMeta>,
	/// Blocks across every chunk.
	pub total_blocks: u32,
	/// The search records omit welcome cards hidden by the conversation.
	/// Older archives indexed the whole document.
	#[serde(default)]
	pub visible_find: bool,
	/// The focused node when frozen.
	pub focus:        Option<String>,
	/// Settlement hints outside the paged blocks.
	pub settled:      Vec<String>,
}

impl FrozenSurfaceHeader {
	/// The header alone as LZ4-compressed JSON (what
	/// [`FrozenSurfaceHeader::decode`] reads), for sending it ahead of the
	/// chunks.
	#[must_use]
	pub fn encode(&self) -> Vec<u8> {
		let json = serde_json::to_vec(self).expect("a frozen surface header serializes");
		lz4_flex::compress_prepend_size(&json)
	}

	/// A header [`FrozenSurfaceHeader::encode`] wrote; `None` for anything
	/// else.
	#[must_use]
	pub fn decode(bytes: &[u8]) -> Option<Self> {
		let header: Self = serde_json::from_slice(&unpack(bytes)?).ok()?;
		let indexed = header
			.chunks
			.iter()
			.enumerate()
			.all(|(at, chunk)| usize::try_from(chunk.index).is_ok_and(|index| index == at));
		indexed.then_some(header)
	}
}

/// A frozen surface: its header and every chunk's compressed bytes back to
/// back.
#[derive(Clone, Debug, PartialEq)]
pub struct FrozenSurfaceArchive {
	/// The surface, its regions and where each chunk is.
	pub header:     FrozenSurfaceHeader,
	/// The chunks' compressed bytes, at their [`ChunkMeta::byte_offset`].
	pub chunk_data: Vec<u8>,
}

/// One chunk decompressed: its blocks ready to splice into `main`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedChunk {
	/// Its position among the archive's chunks.
	#[serde(skip)]
	pub index:   u32,
	/// Its blocks' ids in `main` order.
	pub top_ids: Vec<String>,
	/// Each block's subtree in wire form (`{id, k, p?, c?}`), parallel to
	/// `top_ids`.
	pub nodes:   Vec<Value>,
	/// Nodes the program marked safe to trim after adoption.
	pub settled: Vec<String>,
}

/// A block whose text matches a search in the frozen index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ChunkSearchHit {
	/// The chunk holding the block.
	pub chunk:    u32,
	/// The block's id (a child of `main`).
	pub block_id: String,
	/// Matches in the block's subtree.
	pub count:    u32,
}

/// The paging state of a surface whose `main` holds only some chunks of its
/// archive.
#[derive(Clone, Debug, PartialEq)]
pub struct PagedMain {
	/// Changes only on a new index, splice or eviction, not a local edit.
	pub revision:     InstanceUid,
	/// Every chunk of the archive, oldest first; heights updated by
	/// evictions that measured them.
	pub chunks:       Vec<ChunkMeta>,
	/// The chunks whose blocks are in `main`.
	pub loaded:       BTreeSet<u32>,
	/// By chunk index, the ids of the blocks it put in `main` (empty while
	/// not loaded), keeping splices and evictions in `main`'s order.
	pub chunk_blocks: Vec<Vec<String>>,
}

impl PagedMain {
	/// Paging over `chunks`, none loaded.
	fn new(chunks: &[ChunkMeta]) -> Self {
		Self {
			revision:     InstanceUid::fresh(),
			chunks:       chunks.to_vec(),
			loaded:       BTreeSet::new(),
			chunk_blocks: vec![Vec::new(); chunks.len()],
		}
	}

	/// Whether chunk `index` is in `main`.
	#[must_use]
	pub fn is_loaded(&self, index: u32) -> bool {
		self.loaded.contains(&index)
	}

	/// The loaded chunk that put block `id` in `main`.
	#[must_use]
	pub fn chunk_of_block(&self, id: &str) -> Option<u32> {
		self.loaded.iter().copied().find(|&index| {
			self
				.chunk_blocks
				.get(index as usize)
				.is_some_and(|ids| ids.iter().any(|block| block == id))
		})
	}

	/// The id of the first block `main` holds after every block of the chunks
	/// before `index`, which a splice of chunk `index` inserts before; `None`
	/// appends.
	fn splice_anchor(&self, doc: &Document, index: u32) -> Option<String> {
		let in_main = move |id: &&String| doc.get(id).is_some_and(|n| n.parent() == Some("main"));
		let chunk_blocks = &self.chunk_blocks;
		let blocks = move |at: u32| chunk_blocks.get(at as usize).into_iter().flatten();
		if let Some(next) = self
			.loaded
			.range(index.saturating_add(1)..)
			.find_map(|&at| blocks(at).find(in_main))
		{
			return Some(next.clone());
		}
		let children = doc.get("main")?.children();
		match self
			.loaded
			.range(..index)
			.rev()
			.find_map(|&at| blocks(at).rev().find(in_main))
		{
			Some(last) => {
				let at = children.iter().position(|c| **c == **last)?;
				children.get(at + 1).map(|c| c.to_string())
			},
			// The archive's chunks precede whatever `main` holds besides.
			None => children.first().map(|c| c.to_string()),
		}
	}
}

impl FrozenSurfaceArchive {
	/// Freezes `surface`'s `main` into chunks of at least
	/// `target_blocks_per_chunk` blocks (but the last), each ending only
	/// before a prompt, so no turn is split. Heights come from
	/// `block_heights` by block id, else from an estimate of the block's
	/// text. `None` without a `main` region.
	#[must_use]
	pub fn from_surface<S: BuildHasher>(
		surface: &Surface,
		block_heights: &HashMap<String, f32, S>,
		target_blocks_per_chunk: usize,
	) -> Option<Self> {
		Self::from_surface_at(surface, block_heights, target_blocks_per_chunk, 0)
	}

	/// Freezes `surface`'s `main` into chunks at surface clock `now`, freezing
	/// clocked ages as snapshots do. Returns `None` without a `main` region or
	/// if any serialized chunk or region exceeds [`MAX_UNPACKED`].
	#[must_use]
	pub fn from_surface_at<S: BuildHasher>(
		surface: &Surface,
		block_heights: &HashMap<String, f32, S>,
		target_blocks_per_chunk: usize,
		now: u64,
	) -> Option<Self> {
		let doc = surface.doc();
		let root = doc.root();
		let main = doc.get("main").filter(|n| n.parent() == Some(root.id()))?;
		let target = target_blocks_per_chunk.max(1);
		let mut runs: Vec<Vec<&Node>> = Vec::new();
		let mut run = Vec::new();
		for block in doc.children(main) {
			if part::chat(block) == Some(Chat::Prompt) && run.len() >= target {
				runs.push(mem::take(&mut run));
			}
			run.push(block);
		}
		if !run.is_empty() {
			runs.push(run);
		}
		let mut chunks = Vec::with_capacity(runs.len());
		let mut chunk_data = Vec::new();
		let mut start_block = 0u32;
		for (index, blocks) in runs.iter().enumerate() {
			let (top_ids, nodes): (Vec<String>, Vec<Value>) = blocks
				.iter()
				.filter_map(|block| {
					Some((block.id().to_owned(), doc.subtree_wire_at(block.id(), now)?))
				})
				.unzip();
			let height: f32 = blocks
				.iter()
				.map(|block| {
					block_heights
						.get(block.id())
						.copied()
						.filter(|h| h.is_finite())
						.map_or_else(|| estimate_height(doc, block), |h| h.max(0.0))
				})
				.sum();
			let prompt_count = blocks
				.iter()
				.filter(|block| part::chat(block) == Some(Chat::Prompt))
				.count();
			let index = u32::try_from(index).ok()?;
			let mut settled = Vec::new();
			let mut search = Vec::new();
			for block in blocks {
				put_text(&mut search, block.id());
				let hidden = surface.hides_welcome(block);
				doc.walk(block, &mut |node| {
					if node.settled() {
						settled.push(node.id().to_owned());
					}
					if hidden {
						return;
					}
					let text = searchable_text(node);
					if !text.is_empty() {
						put_text(&mut search, &text);
					}
				});
				put_text(&mut search, "");
			}
			if search.len() > MAX_UNPACKED {
				return None;
			}
			let search = lz4_flex::compress_prepend_size(&search);
			let chunk = DecodedChunk { index, top_ids, nodes, settled };
			let json = serde_json::to_vec(&chunk).ok()?;
			if json.len() > MAX_UNPACKED {
				return None;
			}
			let packed = lz4_flex::compress_prepend_size(&json);
			if packed.len() > MAX_UNPACKED {
				return None;
			}
			let block_count = u32::try_from(chunk.top_ids.len()).ok()?;
			chunks.push(ChunkMeta {
				index,
				start_block,
				block_count,
				byte_offset: u64::try_from(chunk_data.len()).ok()?,
				byte_len: u32::try_from(packed.len()).ok()?,
				search_len: u32::try_from(search.len()).ok()?,
				estimated_height_px: height,
				prompt_count: u32::try_from(prompt_count).ok()?,
				first_block_id: chunk.top_ids.first().cloned().unwrap_or_default(),
				last_block_id: chunk.top_ids.last().cloned().unwrap_or_default(),
			});
			chunk_data.extend_from_slice(&packed);
			chunk_data.extend_from_slice(&search);
			start_block = start_block.checked_add(block_count)?;
		}
		let mut regions =
			vec![json!({"id": main.id(), "k": main.kind().as_str(), "p": main.props()})];
		let mut settled = Vec::new();
		let mut remember = |node: &Node| {
			if node.settled() {
				settled.push(node.id().to_owned());
			}
		};
		remember(root);
		remember(main);
		if let Some(dock) = doc.get("dock").filter(|n| n.parent() == Some(root.id())) {
			regions.push(doc.subtree_wire_at(dock.id(), now)?);
			doc.walk(dock, &mut remember);
		}
		let regions = serde_json::to_vec(&regions).ok()?;
		if regions.len() > MAX_UNPACKED {
			return None;
		}
		let header = FrozenSurfaceHeader {
			surface_id: surface.id().to_owned(),
			role: surface.role.clone(),
			title: surface.title.clone(),
			chat: surface.chat,
			font: surface.font,
			sheets: surface.sheets.clone(),
			dock_nodes: lz4_flex::compress_prepend_size(&regions),
			chunks,
			total_blocks: start_block,
			visible_find: true,
			focus: doc.focus().map(str::to_owned),
			settled,
		};
		Some(Self { header, chunk_data })
	}

	/// The archive as bytes: [`MAGIC`], the encoded header's length (u64
	/// little-endian), the header ([`FrozenSurfaceHeader::encode`]) and the
	/// chunks' bytes as they are.
	#[must_use]
	pub fn encode(&self) -> Vec<u8> {
		let header = self.encode_header();
		let len = u64::try_from(header.len()).expect("a header length fits 64 bits");
		let mut out = Vec::with_capacity(MAGIC.len() + 8 + header.len() + self.chunk_data.len());
		out.extend_from_slice(MAGIC);
		out.extend_from_slice(&len.to_le_bytes());
		out.extend_from_slice(&header);
		out.extend_from_slice(&self.chunk_data);
		out
	}

	/// An archive [`FrozenSurfaceArchive::encode`] wrote; `None` for anything
	/// else, or when a chunk lies outside the chunk bytes.
	#[must_use]
	pub fn decode(bytes: &[u8]) -> Option<Self> {
		let rest = bytes.strip_prefix(MAGIC.as_slice())?;
		let (len, rest) = rest.split_first_chunk::<8>()?;
		let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
		let header = FrozenSurfaceHeader::decode(rest.get(..len)?)?;
		let chunk_data = rest.get(len..)?.to_vec();
		let archive = Self { header, chunk_data };
		archive
			.header
			.chunks
			.iter()
			.all(|chunk| archive.search_bytes(chunk).is_some())
			.then_some(archive)
	}

	/// Reads only the index and requested page from an archive at the current
	/// position.
	///
	/// # Errors
	/// Returns an I/O error on a short read or malformed archive.
	pub fn read_chunk(
		reader: &mut (impl Read + Seek),
		archive_len: u64,
		index: u32,
	) -> io::Result<Option<Vec<u8>>> {
		let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid frozen surface index");
		if archive_len == 0 {
			return Ok(None);
		}
		let mut prefix = [0; 16];
		if archive_len < 16 {
			return Err(invalid());
		}
		reader.read_exact(&mut prefix)?;
		let (magic, size) = prefix.split_at(8);
		let len = u64::from_le_bytes(size.try_into().expect("eight byte length"));
		if magic != MAGIC || len > archive_len - 16 || len > MAX_UNPACKED as u64 {
			return Err(invalid());
		}
		let mut header = vec![0; len as usize];
		reader.read_exact(&mut header)?;
		let header = FrozenSurfaceHeader::decode(&header).ok_or_else(invalid)?;
		let Some(meta) = header.chunks.get(index as usize) else {
			return Ok(None);
		};
		let end = meta
			.byte_offset
			.checked_add(u64::from(meta.byte_len))
			.ok_or_else(invalid)?;
		if end > archive_len - 16 - len || meta.byte_len as usize > MAX_UNPACKED {
			return Err(invalid());
		}
		reader.seek(SeekFrom::Current(i64::try_from(meta.byte_offset).map_err(|_| invalid())?))?;
		let mut bytes = vec![0; meta.byte_len as usize];
		reader.read_exact(&mut bytes)?;
		Ok(Some(bytes))
	}

	/// The header alone ([`FrozenSurfaceHeader::encode`]).
	#[must_use]
	pub fn encode_header(&self) -> Vec<u8> {
		self.header.encode()
	}

	/// Chunk `index`'s compressed bytes, as [`DecodedChunk::decode`] reads
	/// them: they travel as they are, never compressed again.
	#[must_use]
	pub fn raw_chunk(&self, index: u32) -> Option<&[u8]> {
		let chunk = self.header.chunks.get(usize::try_from(index).ok()?)?;
		let start = usize::try_from(chunk.byte_offset).ok()?;
		let end = start.checked_add(usize::try_from(chunk.byte_len).ok()?)?;
		self.chunk_data.get(start..end)
	}

	/// Chunk `index` decompressed.
	#[must_use]
	pub fn decode_chunk(&self, index: u32) -> Option<DecodedChunk> {
		DecodedChunk::decode(index, self.raw_chunk(index)?)
	}

	/// The index of node text beside the page, never sent to a window.
	fn search_bytes(&self, meta: &ChunkMeta) -> Option<&[u8]> {
		let offset = usize::try_from(meta.byte_offset).ok()?;
		let start = offset.checked_add(meta.byte_len as usize)?;
		self
			.chunk_data
			.get(start..start.checked_add(meta.search_len as usize)?)
	}

	/// Old indexes have block ids but no roles. Only inspect pages with hits,
	/// and only materialize one if its wire JSON can contain a welcome. Use
	/// the same visibility rules as the live page, including single-page
	/// chats with startup suggestions but no messages.
	fn legacy_find_page(&self, index: u32) -> Option<Surface> {
		let json = unpack(self.raw_chunk(index)?)?;
		memchr::memmem::find(&json, b"\"omp.welcome\"")?;
		let chunk = DecodedChunk::from_json(index, &json)?;
		drop(json);
		let mut page = Surface::from_frozen_tail(SurfaceId::new(1)?, &self.header, &[]);
		page.splice_chunk(chunk).then_some(page)
	}

	/// Counts non-overlapping literal matches per unloaded block in document
	/// order.
	#[must_use]
	pub fn search_text(
		&self,
		query: &str,
		case_sensitive: bool,
		loaded: &[u32],
	) -> Vec<ChunkSearchHit> {
		if query.is_empty() {
			return Vec::new();
		}
		let Ok(pattern) = regex::RegexBuilder::new(&regex::escape(query))
			.case_insensitive(!case_sensitive)
			.build()
		else {
			return Vec::new();
		};
		let legacy_chat = !self.header.visible_find
			&& (self.header.chat || self.header.role.as_deref() == Some("omp.session"));
		let mut hits = Vec::new();
		for meta in &self.header.chunks {
			if loaded.contains(&meta.index) {
				continue;
			}
			let Some(bytes) = self.search_bytes(meta).and_then(unpack) else {
				continue;
			};
			let page = LazyCell::new(|| self.legacy_find_page(meta.index));
			let mut records = bytes.as_slice();
			while let Some(id) = take_text(&mut records) {
				let mut count = 0u32;
				while let Some(text) = take_text(&mut records).filter(|s| !s.is_empty()) {
					count = count.saturating_add(pattern.find_iter(text).count() as u32);
				}
				if count == 0 {
					continue;
				}
				if legacy_chat
					&& let Some(surface) = &*page
					&& let Some(node) = surface.doc().get(id)
					&& surface.hides_welcome(node)
				{
					continue;
				}
				hits.push(ChunkSearchHit { chunk: meta.index, block_id: id.to_owned(), count });
			}
		}
		hits
	}
}

impl DecodedChunk {
	/// Chunk `index` from its compressed bytes
	/// ([`FrozenSurfaceArchive::raw_chunk`]); `None` when they are not one.
	#[must_use]
	pub fn decode(index: u32, compressed: &[u8]) -> Option<Self> {
		Self::from_json(index, &unpack(compressed)?)
	}

	fn from_json(index: u32, json: &[u8]) -> Option<Self> {
		let mut chunk: Self = serde_json::from_slice(json).ok()?;
		if chunk.top_ids.len() != chunk.nodes.len() {
			return None;
		}
		chunk.index = index;
		Some(chunk)
	}
}

impl Surface {
	/// Restores paging for an already materialized screen without applying the
	/// blocks twice.
	pub(crate) fn index_tail(&mut self, header: &FrozenSurfaceHeader, loaded: &[u32]) -> Option<()> {
		if self.id() != header.surface_id || loaded.windows(2).any(|w| w[0] >= w[1]) {
			return None;
		}
		let mut paged = PagedMain::new(&header.chunks);
		let mut ids = self.doc.get("main")?.children();
		for &chunk in loaded {
			let meta = header.chunks.get(chunk as usize)?;
			let (blocks, rest) = ids.split_at_checked(meta.block_count as usize)?;
			if blocks.first()?.as_ref() != meta.first_block_id
				|| blocks.last()?.as_ref() != meta.last_block_id
			{
				return None;
			}
			paged.chunk_blocks[chunk as usize] = blocks.iter().map(ToString::to_string).collect();
			paged.loaded.insert(chunk);
			ids = rest;
		}
		if !ids.is_empty() {
			return None;
		}
		self.paged = Some(paged);
		self.doc.bump_doc();
		Some(())
	}

	/// A hibernated inline surface showing the frozen `header`: its
	/// stylesheets, `main` (holding only `initial_chunks`' blocks, oldest
	/// first), `dock` and focus, paged over the header's chunks. Clocked ages
	/// count from surface clock 0 ([`crate::Screen::load_hibernated_surface`]
	/// counts from the screen's clock).
	#[must_use]
	pub fn from_frozen_tail(
		key: SurfaceId,
		header: &FrozenSurfaceHeader,
		initial_chunks: &[DecodedChunk],
	) -> Self {
		Self::from_frozen_tail_at(key, header, initial_chunks, 0)
	}

	/// [`Surface::from_frozen_tail`] at surface clock `now`.
	pub(crate) fn from_frozen_tail_at(
		key: SurfaceId,
		header: &FrozenSurfaceHeader,
		initial_chunks: &[DecodedChunk],
		now: u64,
	) -> Self {
		let root = header.surface_id.as_str();
		let mut surface = Self::new(key, root, SurfaceMode::Inline, Buffer::Main);
		surface.role.clone_from(&header.role);
		surface.title.clone_from(&header.title);
		surface.chat = header.chat;
		surface.font = header.font;
		surface.sheets.clone_from(&header.sheets);
		surface.hibernated = true;
		surface.quiet = true;
		let regions: Vec<Value> = unpack(&header.dock_nodes)
			.and_then(|json| serde_json::from_slice(&json).ok())
			.unwrap_or_default();
		let mut ops: Vec<Value> = regions
			.into_iter()
			.filter_map(|region| {
				let id = region.get("id")?.clone();
				Some(json!(["add", id, root, null, region]))
			})
			.collect();
		if !ops.iter().any(|op| op[1] == "main") {
			ops.insert(0, json!(["add", "main", root, null, {"id": "main", "k": "col"}]));
		}
		surface.doc.apply_frame(&ops, now);
		surface.paged = Some(PagedMain::new(&header.chunks));
		let mut order: Vec<&DecodedChunk> = initial_chunks.iter().collect();
		order.sort_by_key(|chunk| chunk.index);
		for chunk in order {
			surface.splice_chunk_at(chunk.clone(), now);
		}
		if !header.settled.is_empty() {
			let hints: Vec<_> = header
				.settled
				.iter()
				.map(|id| json!(["settle", id]))
				.collect();
			surface.doc.apply_frame(&hints, now);
		}
		if let Some(focus) = header
			.focus
			.as_deref()
			.filter(|f| surface.doc.get(f).is_some())
		{
			surface.doc.apply_frame(&[json!(["focus", focus])], now);
		}
		surface
	}

	/// Puts `chunk`'s blocks in `main` where its index orders them among the
	/// chunks loaded, marking it loaded. False, changing nothing, when the
	/// surface is not paged, the chunk is out of range or already loaded,
	/// or malformed. A block whose id the document already holds is left
	/// out. Clocked ages count from surface clock 0
	/// ([`crate::Screen::splice_surface_chunk`] counts from the screen's).
	pub fn splice_chunk(&mut self, chunk: DecodedChunk) -> bool {
		self.splice_chunk_at(chunk, 0)
	}

	/// [`Surface::splice_chunk`] at surface clock `now`.
	pub(crate) fn splice_chunk_at(&mut self, chunk: DecodedChunk, now: u64) -> bool {
		let Some(paged) = self.paged.as_mut() else {
			return false;
		};
		let at = chunk.index as usize;
		if at >= paged.chunks.len()
			|| paged.loaded.contains(&chunk.index)
			|| chunk.top_ids.len() != chunk.nodes.len()
			|| self.doc.get("main").is_none()
		{
			return false;
		}
		let before = paged
			.splice_anchor(&self.doc, chunk.index)
			.map_or(Value::Null, Value::String);
		let ops: Vec<Value> = chunk
			.top_ids
			.iter()
			.zip(chunk.nodes)
			.map(|(id, node)| json!(["add", id, "main", before, node]))
			.chain(chunk.settled.iter().map(|id| json!(["settle", id])))
			.collect();
		let failed: BTreeSet<usize> = self
			.doc
			.apply_frame(&ops, now)
			.into_iter()
			.map(|(op, _)| op)
			.collect();
		paged.chunk_blocks[at] = chunk
			.top_ids
			.into_iter()
			.enumerate()
			.filter(|(i, _)| !failed.contains(i))
			.map(|(_, id)| id)
			.collect();
		paged.loaded.insert(chunk.index);
		paged.revision = InstanceUid::fresh();
		self.doc.bump_doc();
		true
	}

	/// Takes chunk `index`'s blocks (subtrees and all) out of `main`, marking
	/// it not loaded, and records `measured_height_px` as its height when
	/// given. False, changing nothing, unless it is loaded.
	pub fn evict_chunk(&mut self, index: u32, measured_height_px: Option<f32>) -> bool {
		let Some(paged) = self.paged.as_mut() else {
			return false;
		};
		if !paged.loaded.remove(&index) {
			return false;
		}
		let at = index as usize;
		let ids = mem::take(&mut paged.chunk_blocks[at]);
		paged.revision = InstanceUid::fresh();
		if let Some(height) = measured_height_px.filter(|h| h.is_finite()) {
			paged.chunks[at].estimated_height_px = height.max(0.0);
		}
		let ops: Vec<Value> = ids
			.iter()
			.filter(|id| self.doc.get(id).is_some_and(|n| n.parent() == Some("main")))
			.map(|id| json!(["del", id]))
			.collect();
		self.doc.apply_frame(&ops, 0);
		self.doc.bump_doc();
		true
	}

	/// The ids of the blocks loaded chunk `index` put in `main`, in order;
	/// `None` unless it is loaded.
	#[must_use]
	pub fn loaded_chunk_ids(&self, index: u32) -> Option<&[String]> {
		let paged = self.paged.as_ref().filter(|p| p.is_loaded(index))?;
		paged.chunk_blocks.get(index as usize).map(Vec::as_slice)
	}
}

/// LZ4 bytes with their size prepended, decompressed; `None` when corrupt or
/// claiming more than [`MAX_UNPACKED`].
fn unpack(bytes: &[u8]) -> Option<Vec<u8>> {
	let (size, _) = bytes.split_first_chunk::<4>()?;
	if usize::try_from(u32::from_le_bytes(*size)).ok()? > MAX_UNPACKED {
		return None;
	}
	lz4_flex::decompress_size_prepended(bytes).ok()
}

/// A drawn height for `block` from its text: its lines, wrapped at
/// [`WRAP_CHARS`], at [`LINE_HEIGHT`] each, never under [`MIN_BLOCK_HEIGHT`].
fn estimate_height(doc: &Document, block: &Node) -> f32 {
	let mut lines = 0usize;
	doc.walk(block, &mut |node| {
		let text = node.text();
		if !text.is_empty() {
			lines += text
				.split('\n')
				.map(|line| 1 + line.chars().count() / WRAP_CHARS)
				.sum::<usize>();
		}
	});
	#[expect(clippy::cast_precision_loss, reason = "an estimate")]
	let lines = lines as f32;
	(lines * LINE_HEIGHT + BLOCK_PADDING).max(MIN_BLOCK_HEIGHT)
}

/// A block id, its nonempty node texts, then an empty record. Lengths keep even
/// embedded NULs unambiguous and prevent matches across adjacent nodes.
fn put_text(bytes: &mut Vec<u8>, text: &str) {
	let len = u32::try_from(text.len()).expect("a surface node fits a chunk");
	bytes.extend_from_slice(&len.to_le_bytes());
	bytes.extend_from_slice(text.as_bytes());
}

fn take_text<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
	let (len, rest) = bytes.split_first_chunk::<4>()?;
	let (text, rest) = rest.split_at_checked(u32::from_le_bytes(*len) as usize)?;
	*bytes = rest;
	std::str::from_utf8(text).ok()
}

/// Bytes as a base64 string in the header's JSON.
mod base64_bytes {
	use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};
	use stencil_encoding::base64::{Engine as _, STANDARD};

	/// Writes `bytes` as base64.
	pub(super) fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
		s.serialize_str(&STANDARD.encode(bytes))
	}

	/// Reads bytes [`serialize`] wrote.
	pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
		let text = std::borrow::Cow::<'de, str>::deserialize(d)?;
		STANDARD.decode(text.as_bytes()).map_err(D::Error::custom)
	}
}
