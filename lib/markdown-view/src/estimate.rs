//! Extents the read-only view's lazy boxes stand in by before they are laid
//! out (`contain-intrinsic-height: auto <estimate>`): once laid out, a box
//! keeps the height it had, so these only place what was never shown.

use stencil_markdown::{Block, ListItem, StepsPart};

use super::{Drawing, EmbedFence, Leaf, ViewBlock, detail_columns, drawing::picture, embed::embed};

/// A code line's height (px).
pub const CODE_LINE: f32 = 21.25;
/// A code block's or figure's header (px).
const CODE_HEAD: f32 = 48.0;
/// A table's header row (px).
const TABLE_HEAD: f32 = 38.0;
/// A tight list item's line (px).
const LIST_LINE: f32 = 31.66;
/// A table row (px).
const TABLE_LINE: f32 = 39.25;
/// A display formula, or any other block of one line (px).
const BLOCK: f32 = 42.0;
/// A callout's title or a fold's summary line (px).
const TITLE: f32 = 30.0;
/// A tab group's strip (px).
const TAB_STRIP: f32 = 40.0;
/// A stat tile (px).
const TILE: f32 = 96.0;
/// A list item's estimated extent (embed fences sized by their renderers).
pub fn item_height(item: &ListItem<'_>, tight: bool, streaming: bool) -> f32 {
	item
		.blocks
		.iter()
		.enumerate()
		.map(|(i, b)| {
			if tight && i == 0 && matches!(b, Block::Paragraph(_)) {
				LIST_LINE - 5.0
			} else {
				height(b, streaming)
			}
		})
		.sum::<f32>()
		+ 5.0
}

/// A block's estimated extent before it is laid out; `streaming` while the
/// source is still arriving (an open embed fence is a figure then). An
/// embed fence takes its figure's extent from its renderer
/// ([`super::Embed::height`]).
pub(super) fn block_height(block: &ViewBlock<'_>, streaming: bool) -> f32 {
	match block {
		ViewBlock::Whole(b) => height(b, streaming),
		ViewBlock::Flat(leaves) => leaves
			.iter()
			.map(|leaf| match leaf {
				Leaf::Block(b) => height(b, streaming),
				Leaf::Task => 0.0,
				Leaf::Title(_) | Leaf::Text(_) | Leaf::Delta(_) => BLOCK,
			})
			.sum(),
	}
}

/// Only called on blocks within the view's nesting limit.
fn height(block: &Block<'_>, streaming: bool) -> f32 {
	match block {
		Block::List { items, tight, .. } => {
			items
				.iter()
				.map(|i| item_height(i, *tight, streaming))
				.sum::<f32>()
				+ 16.0
		},
		Block::Table { head, rows, .. } => {
			// A record's details: a line per column under its row.
			let under = detail_columns(head, rows).map_or(0, |d| d.iter().filter(|&&p| p).count());
			TABLE_HEAD + (rows.len() * (1 + under)) as f32 * TABLE_LINE + 26.0
		},
		Block::Code { lang, text, closed }
			if (!streaming || *closed)
				&& let Some(drawing) = Drawing::of(lang, text) =>
		{
			match drawing {
				Drawing::Math => BLOCK,
				Drawing::Tikz => picture(text)
					.and_then(|svg| stencil_diagram_view::figure::root_size(&svg))
					.map_or_else(|| code_height(text), |size| CODE_HEAD + size.h + 24.0),
			}
		},
		Block::Code { lang, text, closed } => {
			let fence = EmbedFence { index: None, lang, source: text, partial: streaming && !closed };
			embed(lang)
				.and_then(|e| (e.height)(&fence))
				.map_or_else(|| code_height(text), |h| CODE_HEAD + h + 24.0)
		},
		Block::Mermaid { source, .. } => code_height(source),
		Block::Svg { source, .. } => {
			CODE_HEAD
				+ stencil_diagram_view::figure::root_size(source).map_or_default(|size| size.h)
				+ 24.0
		},
		Block::Quote(blocks) => blocks_height(blocks, streaming) + 20.0,
		// The title runs into a leading paragraph, else takes a line over the
		// body.
		Block::Callout { blocks, .. } => {
			let title = if matches!(blocks.first(), Some(Block::Paragraph(_))) {
				0.0
			} else {
				TITLE
			};
			blocks_height(blocks, streaming) + title
		},
		// Folds draw closed: their summary line.
		Block::Details { .. } => TITLE + 14.0,
		// The strip over the first panel (the one shown until a pick).
		Block::Tabs(panes) => {
			TAB_STRIP
				+ panes
					.first()
					.map_or(0.0, |p| blocks_height(&p.blocks, streaming))
				+ 14.0
		},
		// Side by side: the tallest column (a title heads it).
		Block::Columns(panes) => {
			panes
				.iter()
				.map(|p| {
					blocks_height(&p.blocks, streaming) + if p.title.is_empty() { 0.0 } else { TITLE }
				})
				.fold(0.0, f32::max)
				+ 14.0
		},
		// A wrapping grid: a row of cards each, two to a row.
		Block::Cards(panes) => {
			panes
				.chunks(2)
				.map(|row| {
					row.iter()
						.map(|p| blocks_height(&p.blocks, streaming) + TITLE)
						.fold(0.0, f32::max)
				})
				.sum::<f32>()
				+ 14.0
		},
		Block::Steps(parts) => {
			parts
				.iter()
				.map(|part| match part {
					StepsPart::Block(b) => height(b, streaming),
					StepsPart::Steps(steps) => steps
						.iter()
						.map(|s| blocks_height(&s.blocks, streaming).max(LIST_LINE))
						.sum(),
				})
				.sum::<f32>()
				+ 14.0
		},
		// Tiles wrap three to a row.
		Block::Stats { before, tiles, after } => {
			blocks_height(before, streaming)
				+ tiles.len().div_ceil(3) as f32 * TILE
				+ blocks_height(after, streaming)
		},
		Block::Tree { before, nodes, after } => {
			fn rows(nodes: &[stencil_markdown::TreeNode<'_>], streaming: bool) -> f32 {
				nodes
					.iter()
					.map(|n| {
						LIST_LINE + blocks_height(&n.blocks, streaming) + rows(&n.children, streaming)
					})
					.sum()
			}
			blocks_height(before, streaming) + rows(nodes, streaming) + blocks_height(after, streaming)
		},
		Block::Diff { text, .. } => code_height(text),
		Block::Heading { .. } => 56.0,
		Block::Rule => 20.0,
		_ => BLOCK,
	}
}

/// The summed extents of `blocks`.
fn blocks_height(blocks: &[Block<'_>], streaming: bool) -> f32 {
	blocks.iter().map(|b| height(b, streaming)).sum()
}

/// A code block's estimated extent: its header and `text`'s lines.
fn code_height(text: &str) -> f32 {
	CODE_HEAD
		+ (xutf::UnitSet::new(b"\n").count::<xutf::Utf8>(text.as_bytes()) + 1) as f32 * CODE_LINE
		+ 38.0
}
