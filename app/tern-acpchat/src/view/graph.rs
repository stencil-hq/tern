//! Charts under the tables of numbers in a reply.
//!
//! [`with_charts`] follows each such table with an `svg` fence, the form omp
//! hands its own charts over in, so the surface draws both the same way. Only
//! what is drawn carries it: the transcript, and the reply's Copy, keep the
//! agent's text.
//!
//! - [`plan`] decides whether a table's numbers compare and how: bars per
//!   category, lines along a sequence. A table it would lose most of the
//!   numbers of gets no chart.
//! - [`svg`] draws the plan in the figure palette (`var(--c1)`, …).

use std::borrow::Cow;

use stencil_markdown::{Block, Definitions, Math, Options, parse_with};

mod plan;
mod svg;

/// The reply `text` with a chart under each top-level table that has one.
/// The last block of a `live` text may still grow, so it gets none yet; nor
/// does a table the agent drew a picture under itself.
pub fn with_charts(text: &str, live: bool) -> Cow<'_, str> {
	if !text.contains('|') {
		return Cow::Borrowed(text);
	}
	// The fence boundaries of the reply's `md` node; a price is never math.
	let options = Options { recover_svg: true, math: Math::Off, ..Options::default() };
	let mut out = String::new();
	let mut copied = 0;
	let chunks = options.chunk_iter(text);
	// A finished reply's last line is complete even without a newline.
	let mut chunks = if live { chunks } else { chunks.eager() }.peekable();
	while let Some(chunk) = chunks.next() {
		let next = chunks.peek().map(|next| &text[next.clone()]);
		if next.map_or(live, draws) {
			continue;
		}
		let Some(chart) = chart(&text[chunk.clone()], &options) else {
			continue;
		};
		out.push_str(&text[copied..chunk.end]);
		copied = chunk.end;
		// The table's last line ends, and a blank line ends the table.
		for _ in out.len() - out.trim_end_matches('\n').len()..2 {
			out.push('\n');
		}
		out.push_str("```svg\n");
		out.push_str(&chart);
		out.push_str("\n```\n\n");
	}
	if copied == 0 {
		return Cow::Borrowed(text);
	}
	out.push_str(&text[copied..]);
	Cow::Owned(out)
}

/// Whether the block `source` starts with is a picture.
fn draws(source: &str) -> bool {
	let info = source.trim_start_matches(['`', '~']);
	info.len() + 3 <= source.len()
		&& info.split_whitespace().next().is_some_and(|lang| {
			lang.eq_ignore_ascii_case("svg") || lang.eq_ignore_ascii_case("mermaid")
		})
}

/// The chart of the table the block chunk `source` ends with.
fn chart(source: &str, options: &Options) -> Option<String> {
	if !source.contains('|') {
		return None;
	}
	let document = parse_with(source, options, &Definitions::default());
	let Some(Block::Table { head, rows, .. }) = document.blocks.last() else {
		return None;
	};
	plan::plan(head, rows).map(|plan| svg::draw(&plan))
}

#[cfg(test)]
mod tests;
