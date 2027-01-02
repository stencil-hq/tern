//! Document tree → Markdown text: prosemirror-markdown's
//! `MarkdownSerializerState` (`src/to_markdown.ts`), ported to this schema.
//!
//! Blocks are written one after another, each closed block separated from
//! the next when the next one starts (`closeBlock` / `flushClose`), every
//! line prefixed with the delimiters of the containers around it (`> `,
//! list indentation); inline content is written with marks opened and
//! closed in rank order (mixable marks reordered to match the open ones),
//! whitespace expelled from emphasis, and text escaped where it would
//! otherwise read as syntax. Nodes with a [`Node::source`] are written as
//! their source. Empty paragraphs are written as the empty lines the parser
//! reads back (see the module docs of [`super`]).

use std::{fmt::Write as _, ops::Range, sync::Arc};

use super::Style;
use crate::{
	Align, Math,
	edit::model::{
		Attrs, Fence, Fragment, Mark, MarkAttrs, MarkSet, MarkType, Node, NodeType, Slice,
	},
	tag::{self, HtmlBlock},
};

/// Writes `doc` as a Markdown document: its blocks, the line endings an
/// empty last paragraph needs, and a final line ending when `style` has one.
pub fn write(doc: &Node, style: &Style) -> String {
	let _span = tracing::trace_span!("markdown_edit_write").entered();
	let content = doc.content();
	if content.child_count() == 1 && content.first_child().is_some_and(is_empty) {
		return if style.final_eol {
			style.eol.to_owned()
		} else {
			String::new()
		};
	}
	let mut w = Writer::new(style);
	let last = content.child_count() - 1;
	for (i, node) in content.iter().enumerate() {
		w.ends_doc = i == last;
		w.block(node);
	}
	if w.pending {
		w.out.push_str(style.eol);
	}
	if style.final_eol && !w.out.is_empty() && !w.out.ends_with(['\n', '\r']) {
		w.out.push_str(style.eol);
	}
	w.out
}

/// Appends top-level blocks `nodes` to `out`, separated as a document.
///
/// Separators are a blank line, or the empty lines of empty paragraphs;
/// nothing comes before the first or after the last (an empty paragraph is
/// its empty line, without its line ending).
pub fn write_blocks(nodes: &[Node], style: &Style, out: &mut String) {
	write_run(None, nodes, style, out);
}

/// [`write_blocks`] as if right after top-level block `prev` (not written:
/// a list there makes a list like it take the other marker; pass the last
/// block that is not an empty paragraph). Returns each node's span in
/// `out` (an empty paragraph's is `at..at`, its line ending not written)
/// and the type and marker of a list the next block would join (what a
/// list written next would alternate from).
pub(super) fn write_run(
	prev: Option<&Node>,
	nodes: &[Node],
	style: &Style,
	out: &mut String,
) -> (Vec<Range<usize>>, Option<(NodeType, u8)>) {
	run(prev, nodes, style, out, false)
}

/// [`write_run`] of the document's last blocks: a fenced code block ending
/// it may keep a source its end closes (nothing follows to run into).
pub(super) fn write_run_ending(
	prev: Option<&Node>,
	nodes: &[Node],
	style: &Style,
	out: &mut String,
) -> (Vec<Range<usize>>, Option<(NodeType, u8)>) {
	run(prev, nodes, style, out, true)
}

/// [`write_run`]; `ends_doc`: the run ends the document.
fn run(
	prev: Option<&Node>,
	nodes: &[Node],
	style: &Style,
	out: &mut String,
	ends_doc: bool,
) -> (Vec<Range<usize>>, Option<(NodeType, u8)>) {
	let mut w = Writer::new(style);
	w.prev_list = prev.and_then(list_marker);
	let base = out.len();
	let mut spans = Vec::with_capacity(nodes.len());
	for (i, node) in nodes.iter().enumerate() {
		w.ends_doc = ends_doc && i + 1 == nodes.len();
		w.separate(node);
		let start = w.out.len();
		w.block(node);
		spans.push(base + start..base + w.out.len());
	}
	out.push_str(&w.out);
	(spans, w.prev_list)
}

/// A list's type and marker (bullet or delimiter).
fn list_marker(node: &Node) -> Option<(NodeType, u8)> {
	match node.attrs() {
		Attrs::BulletList { bullet, .. } => Some((node.kind(), *bullet)),
		Attrs::OrderedList { delim, .. } => Some((node.kind(), *delim)),
		_ => None,
	}
}

/// Writes a slice (a clipboard's Markdown flavor): its content as top-level
/// blocks; inline content as a paragraph, list items as a bulleted list,
/// table rows or cells as a table.
pub fn write_slice(slice: &Slice, style: &Style) -> String {
	let content = &slice.content;
	let Some(first) = content.first_child() else {
		return String::new();
	};
	let wrap = |kind: NodeType, content: Fragment| kind.create(None, content, MarkSet::none());
	let node = match first.kind() {
		k if k.is_inline() => wrap(NodeType::Paragraph, content.clone()),
		NodeType::ListItem => wrap(NodeType::BulletList, content.clone()),
		NodeType::TableRow => wrap(NodeType::Table, content.clone()),
		NodeType::TableHeader | NodeType::TableCell => {
			wrap(NodeType::Table, Fragment::from_node(wrap(NodeType::TableRow, content.clone())))
		},
		_ => {
			let nodes: Vec<Node> = content.iter().cloned().collect();
			let mut out = String::new();
			run(None, &nodes, style, &mut out, false);
			return out;
		},
	};
	let mut out = String::new();
	run(None, &[node], style, &mut out, false);
	out
}

/// Whether `node` is an empty paragraph (written as an empty line).
pub(super) fn is_empty(node: &Node) -> bool {
	node.kind() == NodeType::Paragraph
		&& node.child_count() == 0
		&& node.source().is_none_or(|s| s.is_empty())
}

/// What the block before the next one was (`closeBlock`'s node).
#[derive(Clone)]
enum Closed {
	/// A block.
	Block(Node),
	/// An empty paragraph.
	Empty,
	/// A list item's marker line, holding the item's empty first paragraph.
	Marker,
	/// A callout's `[!KIND]` line.
	Callout,
	/// A list item (the next item follows).
	Item,
}

/// Where inline content is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
	/// Lines of a paragraph or setext heading.
	Lines,
	/// One line of an ATX heading.
	Atx,
	/// One table cell (pipes escaped).
	Cell,
}

/// The serializer state (`MarkdownSerializerState`).
struct Writer<'a> {
	/// The conventions.
	style:      &'a Style,
	/// The output.
	out:        String,
	/// The prefix of every new line (`delim`).
	delim:      String,
	/// What an empty paragraph's line is here (the trimmed prefix; in a
	/// list item, the prefix padded to the item's content).
	empty_line: String,
	/// The closed block awaiting a separator.
	closed:     Option<Closed>,
	/// An empty line was written that must end before anything follows.
	pending:    bool,
	/// Nothing was written on the current line yet (line-start escapes).
	line_start: bool,
	/// Blocks of a tight list item are being written.
	tight:      bool,
	/// The next block is the first of a list item, quote or callout (a
	/// leading `[` there would read as a task box or callout marker).
	lead:       bool,
	/// The top-level block being written ends the document.
	ends_doc:   bool,
	/// The last block at this level was a list of this type and marker
	/// (with only empty paragraphs since): a list like it would join it.
	prev_list:  Option<(NodeType, u8)>,
	/// Where inline content goes.
	mode:       Line,
	/// Inside a link written as an autolink (`<…>`): text unescaped.
	autolink:   bool,
	/// Inside a link's text.
	in_link:    bool,
}

impl<'a> Writer<'a> {
	/// A writer for `style`.
	const fn new(style: &'a Style) -> Self {
		Self {
			style,
			out: String::new(),
			delim: String::new(),
			empty_line: String::new(),
			closed: None,
			pending: false,
			line_start: true,
			tight: false,
			lead: false,
			ends_doc: false,
			prev_list: None,
			mode: Line::Lines,
			autolink: false,
			in_link: false,
		}
	}

	/// Whether the output is at a line's start (`atBlank`).
	fn at_blank(&self) -> bool {
		self.out.is_empty() || self.out.ends_with('\n')
	}

	/// Ends the closed block's line and adds `size - 1` blank lines
	/// (`flushClose`).
	fn flush(&mut self, size: usize) {
		if self.closed.take().is_none() {
			return;
		}
		if !self.at_blank() || self.pending {
			self.out.push_str(self.style.eol);
		}
		self.pending = false;
		let min = self.delim.trim_end().len();
		for _ in 1..size {
			self.out.push_str(&self.delim[..min]);
			self.out.push_str(self.style.eol);
		}
	}

	/// Starts the line with the prefix when nothing is on it yet (`write`).
	fn line(&mut self) {
		if !self.delim.is_empty() && self.at_blank() {
			self.out.push_str(&self.delim);
		}
	}

	/// Writes `s` (no line ending) unescaped.
	fn put(&mut self, s: &str) {
		self.line();
		self.out.push_str(s);
	}

	/// Writes inline syntax `s` unescaped, its `\n`s as line endings (a
	/// space where content is one line).
	fn put_wrapped(&mut self, s: &str) {
		for (i, part) in s.split('\n').enumerate() {
			if i > 0 {
				if self.mode == Line::Lines {
					self.newline();
				} else {
					self.out.push(' ');
				}
			}
			self.put(part);
		}
	}

	/// Ends the line.
	fn newline(&mut self) {
		self.out.push_str(self.style.eol);
	}

	/// Writes a line of `s` (empty: the trimmed prefix only).
	fn put_line(&mut self, s: &str) {
		if s.is_empty() {
			let min = self.delim.trim_end().len();
			self.out.push_str(&self.delim[..min]);
		} else {
			self.put(s);
		}
	}

	/// Writes `lines` (separated by `\n`) one per line, from the current one.
	fn put_lines(&mut self, lines: &str) {
		for (i, line) in lines.split('\n').enumerate() {
			if i > 0 {
				self.newline();
			}
			self.put_line(line);
		}
	}

	/// Writes a source verbatim, prefixing its continuation lines.
	fn put_source(&mut self, src: &str) {
		let b = src.as_bytes();
		let mut start = 0;
		let mut i = 0;
		let mut first = true;
		while i <= b.len() {
			let end = i == b.len();
			if end || b[i] == b'\n' || b[i] == b'\r' {
				let line = &src[start..i];
				if first {
					if !line.is_empty() {
						self.put(line);
					}
					first = false;
				} else {
					self.put_line(line);
				}
				if end {
					break;
				}
				let nl = if b[i] == b'\r' && b.get(i + 1) == Some(&b'\n') {
					2
				} else {
					1
				};
				self.out.push_str(&src[i..i + nl]);
				i += nl;
				start = i;
			} else {
				i += 1;
			}
		}
	}

	/// The separator before block `next` (how many lines end the closed
	/// block's: 1 ends its line, 2 adds a blank line).
	fn separate(&mut self, next: &Node) {
		let empty = is_empty(next);
		let size = match &self.closed {
			None => return,
			Some(Closed::Marker) => 1,
			Some(Closed::Item) => 2,
			Some(Closed::Empty) => {
				if empty {
					1
				} else {
					2
				}
			},
			// The first paragraph continues the `[!KIND]` line's.
			Some(Closed::Callout) => {
				if !empty && (next.kind() == NodeType::Paragraph || interrupts(next)) {
					1
				} else {
					2
				}
			},
			Some(Closed::Block(prev)) => {
				if !empty && self.tight && follows(prev, next) {
					1
				} else {
					2
				}
			},
		};
		self.flush(size);
	}

	/// Writes block `node` (`render`).
	fn block(&mut self, node: &Node) {
		self.separate(node);
		let lead = std::mem::take(&mut self.lead);
		if is_empty(node) {
			if self.at_blank() {
				self.out.push_str(&self.empty_line);
				// An empty line without a prefix still needs its line ending.
				self.pending = self.empty_line.is_empty();
			}
			self.closed = Some(Closed::Empty);
			return;
		}
		let list = list_marker(node);
		let joins = list.is_some() && list == self.prev_list;
		let after_list = self.prev_list.is_some();
		let ends_doc = self.ends_doc && self.delim.is_empty();
		let reuse = node.source().filter(|s| {
			!(joins || lead && s.starts_with('[') || node.kind() == NodeType::Heading)
				&& (node.kind() != NodeType::CodeBlock
					|| ends_doc
					|| code_source_stands(node, s, after_list))
		});
		if let Some(src) = reuse {
			self.put_source(src);
		} else {
			match node.kind() {
				NodeType::Paragraph => {
					self.line();
					self.inline(node, Line::Lines);
				},
				NodeType::Heading => self.heading(node),
				NodeType::Blockquote => self.quote(node, None),
				NodeType::Callout => self.quote(node, Some(node)),
				NodeType::CodeBlock => self.code(node),
				NodeType::FrontMatter => {
					self.put("---");
					if node.child_count() > 0 {
						self.newline();
						self.put_lines(&node.text_content());
					}
					self.newline();
					self.put("---");
				},
				NodeType::MathBlock => {
					self.put("$$");
					// Empty (or blank) TeX is a `$$` line under the `$$` line.
					if let Attrs::Tex(tex) = node.attrs()
						&& !tex.trim().is_empty()
					{
						self.newline();
						self.put_lines(tex);
					}
					self.newline();
					self.put("$$");
				},
				NodeType::HtmlBlock => self.put_lines(&node.text_content()),
				NodeType::HorizontalRule => {
					let ch = match node.attrs() {
						Attrs::Rule(c @ (b'*' | b'_')) => *c,
						_ => b'-',
					};
					let rule = [ch; 3];
					self.put(std::str::from_utf8(&rule).unwrap_or("---"));
				},
				NodeType::BulletList | NodeType::OrderedList => self.list(node, joins),
				NodeType::Table => self.table(node),
				_ => {
					// Not a block (a fragment's inline or row content is
					// wrapped before it gets here): its text.
					self.line();
					self.inline(node, Line::Lines);
				},
			}
		}
		self.prev_list = if joins {
			list.map(|(k, m)| (k, alternate(k, m)))
		} else {
			list
		};
		self.closed = Some(Closed::Block(node.clone()));
	}

	/// A heading: setext when it says so or needs more than one line
	/// (levels 1 and 2), else ATX.
	fn heading(&mut self, node: &Node) {
		let level = node.attrs().level().unwrap_or(1).clamp(1, 6);
		let setext = writes_setext(node);
		let hashes = &"######"[..usize::from(level)];
		if let Some(src) = node.source() {
			// Setext: the content and underline; ATX: what follows the `#`s.
			if !setext {
				self.put(hashes);
			}
			self.put_source(src);
			return;
		}
		if setext {
			self.line();
			self.inline(node, Line::Lines);
		} else {
			self.put(hashes);
			self.out.push(' ');
			let start = self.out.len();
			self.inline(node, Line::Atx);
			escape_closing_hashes(&mut self.out, start);
		}
		if setext {
			let line = self.out.rsplit(['\n', '\r']).next().unwrap_or("");
			let width = line
				.chars()
				.count()
				.saturating_sub(self.delim.chars().count())
				.max(3);
			let ch = if level == 1 { "=" } else { "-" };
			self.newline();
			self.put(&ch.repeat(width));
		}
	}

	/// A quote, or a callout (`callout` is it) with its `[!KIND]` line.
	fn quote(&mut self, node: &Node, callout: Option<&Node>) {
		let kids = node.content();
		let hollow = kids.child_count() == 1 && kids.first_child().is_some_and(is_empty);
		let old = self.enter("> ");
		self.empty_line = self.delim.trim_end().to_owned();
		self.tight = false;
		if let Some(Attrs::Callout(kind)) = callout.map(Node::attrs) {
			self.out.push_str("[!");
			self.out.push_str(&kind.class().to_ascii_uppercase());
			self.out.push(']');
			self.closed = Some(Closed::Callout);
			if !hollow {
				self.blocks(kids);
			}
		} else {
			self.lead = true;
			self.blocks(kids);
		}
		self.leave(old);
	}

	/// Writes `kids` as blocks.
	fn blocks(&mut self, kids: &Fragment) {
		for kid in kids.iter() {
			self.block(kid);
		}
	}

	/// Opens a container: writes its first line's prefix `first` and adds
	/// `delim` to the prefix (`wrapBlock`); the state to restore.
	fn enter(&mut self, first: &str) -> Saved {
		self.put(first);
		let saved = Saved {
			delim:      self.delim.len(),
			empty_line: std::mem::take(&mut self.empty_line),
			tight:      self.tight,
			prev_list:  self.prev_list.take(),
		};
		let indent = if first.starts_with('>') {
			first.to_owned()
		} else {
			" ".repeat(first.len())
		};
		self.delim.push_str(&indent);
		self.closed = None;
		saved
	}

	/// Closes a container opened by [`Self::enter`].
	fn leave(&mut self, saved: Saved) {
		self.delim.truncate(saved.delim);
		self.empty_line = saved.empty_line;
		self.tight = saved.tight;
		self.prev_list = saved.prev_list;
		self.lead = false;
	}

	/// A list (`renderList`); `joins`: a list like it was just written, so
	/// this one takes the other bullet or delimiter.
	fn list(&mut self, node: &Node, joins: bool) {
		let (tight, mut marker, start) = match node.attrs() {
			Attrs::BulletList { bullet, tight } => (*tight, *bullet, None),
			Attrs::OrderedList { start, delim, tight } => (*tight, *delim, Some(u64::from(*start))),
			_ => (true, b'-', None),
		};
		if joins {
			marker = alternate(node.kind(), marker);
		}
		let marker = char::from(marker);
		for (i, item) in node.content().iter().enumerate() {
			if i > 0 {
				self.flush(if tight { 1 } else { 2 });
			}
			let mark = match start {
				Some(n) => format!("{}{marker} ", n + i as u64),
				None => format!("{marker} "),
			};
			let task = match item.attrs().checked() {
				Some(true) => "[x] ",
				Some(false) => "[ ] ",
				None => "",
			};
			let old = self.enter(&mark);
			self.out.push_str(task);
			self.empty_line = format!("{}{}", self.delim, " ".repeat(task.len()));
			self.tight = tight;
			let mut kids = item.content().iter().peekable();
			if kids.next_if(|k| is_empty(k)).is_some() {
				self.closed = Some(Closed::Marker);
			} else {
				self.lead = true;
			}
			for kid in kids {
				self.block(kid);
			}
			self.leave(old);
			self.closed = Some(Closed::Item);
		}
	}

	/// A code block: fenced (a fence longer than any fence line inside), or
	/// indented when written so and not empty.
	fn code(&mut self, node: &Node) {
		let text = node.text_content();
		let (info, fence) = match node.attrs() {
			Attrs::Code { info, fence } => (&**info, *fence),
			_ => ("", Fence::Backtick(3)),
		};
		// Indented code right after a list would continue its last item.
		let after_list = self.prev_list.is_some();
		let (mut ch, len) = match fence {
			Fence::Indented if !text.is_empty() && !after_list => {
				for (i, line) in text.split('\n').enumerate() {
					if i > 0 {
						self.newline();
					}
					if line.is_empty() {
						self.put_line("");
					} else {
						self.put("    ");
						self.out.push_str(line);
					}
				}
				return;
			},
			Fence::Tilde(n) => (b'~', n),
			Fence::Backtick(n) => (b'`', n),
			Fence::Indented => (b'`', 3),
		};
		if ch == b'`' && info.contains('`') {
			ch = b'~';
		}
		// The longest run of fence characters on a line that could close it.
		let inside = text
			.split('\n')
			.filter_map(|l| {
				let rest = l.trim_start_matches(' ');
				let run = rest.bytes().take_while(|&b| b == ch).count();
				(l.len() - rest.len() < 4 && rest[run..].trim().is_empty()).then_some(run)
			})
			.max()
			.unwrap_or(0);
		let len = usize::from(len).max(3).max(inside + 1);
		let fence = char::from(ch).to_string().repeat(len);
		self.put(&fence);
		self.out.push_str(info);
		if !text.is_empty() {
			self.newline();
			self.put_lines(&text);
		}
		self.newline();
		self.put(&fence);
	}

	/// A GFM table: the header row, the alignment row, the body rows.
	fn table(&mut self, node: &Node) {
		let align: Arc<[Align]> = match node.attrs() {
			Attrs::Table(a) => a.clone(),
			_ => Arc::from([]),
		};
		let cols = node.first_child().map_or_default(Node::child_count).max(1);
		for (r, row) in node.content().iter().enumerate() {
			if r > 0 {
				self.newline();
			}
			self.put("|");
			for c in 0..cols.max(row.child_count()) {
				self.out.push(' ');
				if let Some(cell) = row.maybe_child(c) {
					if let Some(src) = cell.source() {
						self.out.push_str(src);
					} else {
						let start = self.out.len();
						self.inline(cell, Line::Cell);
						if self.out.len() > start {
							// A cell's text is trimmed: keep its last space.
							trailing_entity(&mut self.out);
						}
					}
				}
				self.out.push_str(" |");
			}
			if r == 0 {
				self.newline();
				self.put("|");
				for c in 0..cols {
					self.out.push_str(match align.get(c) {
						Some(Align::Center) => " :---: |",
						Some(Align::Right) => " ---: |",
						_ => " --- |",
					});
				}
			}
		}
	}

	/// Writes `parent`'s inline content (`renderInline`).
	fn inline(&mut self, parent: &Node, mode: Line) {
		let old = std::mem::replace(&mut self.mode, mode);
		self.line_start = true;
		let mut active: Vec<(Mark, String)> = Vec::new();
		let mut trailing = String::new();
		for index in 0..=parent.child_count() {
			self.progress(parent, index, &mut active, &mut trailing);
		}
		self.line_start = false;
		self.mode = old;
	}

	/// One step of `renderInline`: closes and opens marks for child
	/// `index` (or closes all past the last) and writes it.
	fn progress(
		&mut self,
		parent: &Node,
		index: usize,
		active: &mut Vec<(Mark, String)>,
		trailing: &mut String,
	) {
		let node = parent.maybe_child(index);
		let mut marks: Vec<Mark> = node.map_or_default(|n| n.marks().iter().cloned().collect());
		if node.is_some_and(|n| n.kind() == NodeType::HardBreak) {
			// A break last in a mark closes it before the line ends.
			marks.retain(|m| {
				parent.maybe_child(index + 1).is_some_and(|next| {
					m.is_in_set(next.marks())
						&& (!next.is_text() || next.text_str().contains(|c: char| !c.is_whitespace()))
				})
			});
		}
		let mut leading = std::mem::take(trailing);
		let mut text = node.and_then(Node::text);
		let mut node = node;
		let expels = |m: &Mark| matches!(m.kind, MarkType::Strong | MarkType::Em | MarkType::Strike);
		let code = marks.iter().any(|m| m.kind.spec().code);
		if let Some(t) = text
			&& !code
			&& marks
				.iter()
				.any(|m| expels(m) && !active.iter().any(|(a, _)| a == m))
		{
			let rest = t.trim_start();
			if rest.len() < t.len() {
				leading.push_str(&t[..t.len() - rest.len()]);
				text = Some(rest);
				if rest.is_empty() {
					node = None;
					marks = active.iter().map(|(m, _)| m.clone()).collect();
				}
			}
		}
		if let Some(t) = text.filter(|_| node.is_some())
			&& !code
			&& marks
				.iter()
				.any(|m| expels(m) && !mark_ahead(parent, index + 1, m))
		{
			let rest = t.trim_end();
			if rest.len() < t.len() {
				trailing.push_str(&t[rest.len()..]);
				text = Some(rest);
				if rest.is_empty() {
					node = None;
					marks = active.iter().map(|(m, _)| m.clone()).collect();
				}
			}
		}
		// Code and raw HTML rank last: the text inside every other mark.
		let inner = node
			.is_some()
			.then(|| marks.last().map(|m| m.kind))
			.flatten()
			.filter(|k| k.spec().code);
		let len = marks.len() - usize::from(inner.is_some());
		// Reorder mixable marks to match the open ones.
		let mixable = |m: &Mark| !m.kind.spec().code;
		let mut i = 0;
		'outer: while i < len {
			if !mixable(&marks[i]) {
				break;
			}
			for (j, (other, _)) in active.iter().enumerate() {
				if !mixable(other) {
					break;
				}
				if marks[i] == *other {
					if i > j {
						let m = marks.remove(i);
						marks.insert(j, m);
					} else if j > i {
						// After the marks it shares with the open ones up to
						// `j` (prosemirror-markdown's slices clamp to `len`).
						let m = marks.remove(i);
						marks.insert(j.min(len) - 1, m);
					}
					i += 1;
					continue 'outer;
				}
			}
			i += 1;
		}
		let mut keep = 0;
		while keep < active.len().min(len) && marks[keep] == active[keep].0 {
			keep += 1;
		}
		// Of the marks opening here, the ones reaching further go outside
		// (`***a** b*`, not `***a**** b*`).
		// A link goes inside the others it ends with (an autolink can then
		// be `*<url>*`).
		if node.is_some() {
			marks[keep..len].sort_by_key(|m| {
				(std::cmp::Reverse(mark_extent(parent, index, m)), m.kind == MarkType::Link)
			});
		}
		while active.len() > keep {
			if let Some((m, close)) = active.pop() {
				self.put_wrapped(&close);
				if m.kind == MarkType::Link {
					self.autolink = false;
				}
			}
		}
		self.in_link = active.iter().any(|(m, _)| m.kind == MarkType::Link);
		if !leading.is_empty() {
			self.text(&leading, true);
		}
		let Some(node) = node else {
			return;
		};
		while active.len() < len {
			let mark = marks[active.len()].clone();
			let innermost = active.len() + 1 == len && inner.is_none();
			let (open, close) = self.mark_strings(&mark, parent, index, innermost);
			self.put(&open);
			self.line_start = false;
			self.in_link |= mark.kind == MarkType::Link;
			active.push((mark, close));
		}
		match (text, inner) {
			(Some(t), Some(MarkType::Code)) => self.code_span(t),
			(Some(t), Some(_)) => self.text(t, false),
			(Some(t), None) => self.text(t, !self.autolink),
			(None, _) => self.inline_node(node, parent, index),
		}
	}

	/// The opening and closing syntax of `mark` on child `index` of
	/// `parent` (`markString`); `innermost`: no mark opens inside it there.
	fn mark_strings(
		&mut self,
		mark: &Mark,
		parent: &Node,
		index: usize,
		innermost: bool,
	) -> (String, String) {
		match (&mark.kind, &mark.attrs) {
			(MarkType::Link, MarkAttrs::Link { href, title }) => {
				if title.is_none() && innermost && is_plain_url(mark, href, parent, index) {
					self.autolink = true;
					return ("<".into(), ">".into());
				}
				if self.out.ends_with('!') && !self.out.ends_with("\\!") {
					self.out.pop();
					self.out.push_str("\\!");
				}
				let pipes = self.mode == Line::Cell;
				let mut close = String::from("](");
				push_destination(&mut close, href, pipes);
				if let Some(title) = title {
					push_title(&mut close, title, pipes);
				}
				close.push(')');
				("[".into(), close)
			},
			(MarkType::Strong | MarkType::Em, _) => {
				let mut delim = if mark.kind == MarkType::Strong {
					self.style.strong
				} else {
					self.style.em
				};
				if delim.starts_with('_') && self.underscore_intraword(mark, parent, index) {
					delim = if mark.kind == MarkType::Strong {
						"**"
					} else {
						"*"
					};
				}
				(delim.into(), delim.into())
			},
			(MarkType::Strike, _) => ("~~".into(), "~~".into()),
			_ => (String::new(), String::new()),
		}
	}

	/// Whether `_` delimiters for `mark` (opening at child `index`) would
	/// touch a word character (where `_` cannot open or close).
	fn underscore_intraword(&self, mark: &Mark, parent: &Node, index: usize) -> bool {
		let word = |c: char| c.is_alphanumeric();
		if self.out.chars().next_back().is_some_and(word) {
			return true;
		}
		let mut end = index;
		while parent
			.maybe_child(end + 1)
			.is_some_and(|n| mark.is_in_set(n.marks()))
		{
			end += 1;
		}
		parent
			.maybe_child(end + 1)
			.and_then(Node::text)
			.and_then(|t| t.chars().next())
			.is_some_and(word)
	}

	/// An inline leaf.
	fn inline_node(&mut self, node: &Node, parent: &Node, index: usize) {
		match (node.kind(), node.attrs()) {
			(NodeType::HardBreak, _) => {
				let later = (index + 1..parent.child_count())
					.any(|i| parent.child(i).kind() != NodeType::HardBreak);
				if !later {
					return;
				}
				if self.mode != Line::Lines {
					self.put("<br>");
					self.line_start = false;
					return;
				}
				let brk = if self.line_start || self.at_blank() {
					"\\"
				} else {
					self.style.hard_break
				};
				self.put(brk);
				self.newline();
				self.line_start = true;
			},
			// An `<img>` tag's image is its tag, as written.
			(NodeType::Image, Attrs::Image(img)) if img.tag.is_some() => {
				self.put(img.tag.as_deref().unwrap_or_default());
				self.line_start = false;
			},
			(NodeType::Image, Attrs::Image(img)) => {
				let pipes = self.mode == Line::Cell;
				let mut s = String::from("![");
				for (i, part) in img.alt.split('\n').enumerate() {
					if i > 0 {
						s.push('\n');
					}
					escape(&mut s, part, pipes, true, None);
				}
				s.push_str("](");
				push_destination(&mut s, &img.src, pipes);
				if let Some(title) = &img.title {
					push_title(&mut s, title, pipes);
				}
				s.push(')');
				self.put_wrapped(&s);
				self.line_start = false;
			},
			(NodeType::InlineMath, Attrs::Tex(tex)) => {
				let next = parent
					.maybe_child(index + 1)
					.and_then(Node::text)
					.and_then(|t| t.bytes().next());
				let dollar = format!("${tex}$");
				let fits = Math::On.closes_before(next)
					&& Math::On
						.span(&dollar, 0)
						.is_some_and(|s| s.end == dollar.len());
				if fits {
					self.put_wrapped(&dollar);
				} else {
					self.put_wrapped(&format!("\\({tex}\\)"));
				}
				self.line_start = false;
			},
			_ => {},
		}
	}

	/// A code span of `text` (backtick-run aware delimiters, padded when
	/// the text would lose a space or touch a delimiter).
	fn code_span(&mut self, text: &str) {
		let mut run = 0;
		let mut longest = 0;
		for b in text.bytes() {
			if b == b'`' {
				run += 1;
				longest = longest.max(run);
			} else {
				run = 0;
			}
		}
		let ticks = "`".repeat(longest + 1);
		let pad = text.starts_with('`')
			|| text.ends_with('`')
			|| (text.starts_with(' ') && text.ends_with(' ') && !text.trim().is_empty());
		self.put(&ticks);
		if pad {
			self.out.push(' ');
		}
		for c in text.chars() {
			match c {
				'\n' => self.out.push(' '),
				'|' if self.mode == Line::Cell => self.out.push_str("\\|"),
				c => self.out.push(c),
			}
		}
		if pad {
			self.out.push(' ');
		}
		self.out.push_str(&ticks);
		self.line_start = false;
	}

	/// Writes text (`escape`: as text, else verbatim), its `\n`s as line
	/// endings.
	fn text(&mut self, text: &str, escape_it: bool) {
		let lines = xutf::UnitSet::new(b"\n").count::<xutf::Utf8>(text.as_bytes()) + 1;
		for (i, line) in text.split('\n').enumerate() {
			if i > 0 {
				if self.mode == Line::Lines && self.line_start {
					// A line ending on an empty line would end the paragraph.
					self.put("&#10;");
					self.line_start = false;
				} else if self.mode == Line::Lines {
					self.newline();
					self.line_start = true;
				} else {
					self.put(" ");
					self.line_start = false;
				}
			}
			if line.is_empty() {
				continue;
			}
			self.line();
			if escape_it {
				// Two spaces ending a line would make a hard break.
				let breaks = self.mode == Line::Lines && i + 1 < lines && line.ends_with("  ");
				let body = if breaks {
					&line[..line.len() - 1]
				} else {
					line
				};
				let start = self.line_start.then_some(self.mode);
				escape(&mut self.out, body, self.mode == Line::Cell, self.in_link, start);
				if breaks {
					self.out.push_str("&#32;");
				}
			} else {
				self.out.push_str(line);
			}
			self.line_start = false;
		}
	}
}

/// The writer state a container restores when it ends.
struct Saved {
	/// The prefix length.
	delim:      usize,
	/// The empty line.
	empty_line: String,
	/// Tightness.
	tight:      bool,
	/// The last list.
	prev_list:  Option<(NodeType, u8)>,
}

/// The other bullet (`-` ↔ `*`) or ordered delimiter (`.` ↔ `)`), for a
/// list that would otherwise join the one before it.
const fn alternate(kind: NodeType, marker: u8) -> u8 {
	match (kind, marker) {
		(NodeType::OrderedList, b')') => b'.',
		(NodeType::OrderedList, _) => b')',
		(_, b'-') => b'*',
		_ => b'-',
	}
}

/// Whether the writer may reuse `node`'s source (if any) with blocks after
/// it and, when `after_list`, a list right before it. Only code blocks'
/// sources can fail: a fence must close itself (one closed by its
/// container's or the document's end would run on into what follows), and
/// indented code must not follow a list (it would continue the list's last
/// item). The document's last top-level block ([`write_run_ending`]) may
/// keep a fence its end closes.
pub(super) fn source_stands(node: &Node, after_list: bool) -> bool {
	node.kind() != NodeType::CodeBlock
		|| node
			.source()
			.is_none_or(|s| code_source_stands(node, s, after_list))
}

/// [`source_stands`] for code block `node` with source `src`.
pub(super) fn code_source_stands(node: &Node, src: &str, after_list: bool) -> bool {
	let (ch, len) = match node.attrs() {
		Attrs::Code { fence: Fence::Backtick(n), .. } => (b'`', usize::from(*n)),
		Attrs::Code { fence: Fence::Tilde(n), .. } => (b'~', usize::from(*n)),
		_ => return !after_list,
	};
	let mut lines = src.lines();
	if lines.next().is_none() {
		return false;
	}
	let Some(last) = lines.next_back() else {
		return false;
	};
	let rest = last.trim_start_matches(' ');
	let run = rest.bytes().take_while(|&b| b == ch).count();
	last.len() - rest.len() < 4 && run >= len && rest[run..].trim().is_empty()
}

/// Whether a heading is written setext: levels 1–2 that say so or hold
/// more than one line.
fn writes_setext(node: &Node) -> bool {
	let level = node.attrs().level().unwrap_or(1);
	if level > 2 || node.child_count() == 0 {
		return false;
	}
	matches!(node.attrs(), Attrs::Heading { setext: true, .. })
		|| node
			.content()
			.iter()
			.any(|c| c.kind() == NodeType::HardBreak || c.text_str().contains('\n'))
}

/// Whether block `next` can start right after a paragraph's last line
/// (interrupt it) as written.
fn interrupts(next: &Node) -> bool {
	let item_holds = |list: &Node| {
		list
			.first_child()
			.and_then(Node::first_child)
			.is_some_and(|p| !is_empty(p))
	};
	match (next.kind(), next.attrs()) {
		(NodeType::Heading, _) => !writes_setext(next),
		(NodeType::CodeBlock, Attrs::Code { fence, .. }) => {
			*fence != Fence::Indented || next.child_count() == 0
		},
		(NodeType::Blockquote | NodeType::Callout, _) => true,
		(NodeType::HorizontalRule, Attrs::Rule(c)) => *c != b'-',
		(NodeType::BulletList, _) => item_holds(next),
		(NodeType::OrderedList, Attrs::OrderedList { start, .. }) => *start == 1 && item_holds(next),
		(NodeType::HtmlBlock, _) => {
			let text = next.text_content();
			let first = text.lines().next().unwrap_or("").trim_start_matches(' ');
			HtmlBlock::start(first)
				.is_some_and(|kind| kind != HtmlBlock::Tag || !tag::reread_inline(tag::tag_name(first)))
		},
		_ => false,
	}
}

/// Whether block `next` starts with what continues an HTML block of lone
/// tags: markup, or indented code.
fn continues_html(next: &Node) -> bool {
	match (next.kind(), next.attrs()) {
		(NodeType::HtmlBlock, _) => true,
		(NodeType::CodeBlock, Attrs::Code { fence, .. }) => *fence == Fence::Indented,
		_ => {
			next.is_textblock()
				&& next
					.first_child()
					.is_some_and(|c| c.marks().has(MarkType::Html))
		},
	}
}

/// Whether block `next` can start on the line after block `prev` without
/// a blank line between (in a tight list item).
pub(super) fn follows(prev: &Node, next: &Node) -> bool {
	match (prev.kind(), prev.attrs()) {
		(NodeType::Paragraph, _) => interrupts(next),
		(NodeType::Heading | NodeType::HorizontalRule | NodeType::MathBlock, _) => true,
		(NodeType::CodeBlock, Attrs::Code { fence, .. }) => {
			*fence != Fence::Indented || prev.child_count() == 0
		},
		// What interrupts a paragraph is no lazy continuation line of one.
		// A quote right under a quote would join it.
		(NodeType::Blockquote | NodeType::Callout, _) => {
			interrupts(next) && !matches!(next.kind(), NodeType::Blockquote | NodeType::Callout)
		},
		(NodeType::Table, _) => interrupts(next),
		(NodeType::BulletList | NodeType::OrderedList, _) => {
			interrupts(next) && !matches!(next.kind(), NodeType::BulletList | NodeType::OrderedList)
		},
		// An HTML block closed on its last line (a comment, `<pre>`), or a
		// lone tag's ended by what is not markup (`HtmlBlock::ends_before`).
		(NodeType::HtmlBlock, _) => {
			let text = prev.text_content();
			let first = text.lines().next().unwrap_or("").trim_start_matches(' ');
			let last = text.lines().last().unwrap_or("");
			match HtmlBlock::start(first) {
				Some(HtmlBlock::Tag) => last.trim_end().ends_with('>') && !continues_html(next),
				Some(kind) => !kind.ends_at_blank() && HtmlBlock::is_closed(&text),
				None => false,
			}
		},
		_ => false,
	}
}

/// How many children of `parent` from `index` on carry `mark`.
fn mark_extent(parent: &Node, index: usize, mark: &Mark) -> usize {
	(index..parent.child_count())
		.take_while(|&i| mark.is_in_set(parent.child(i).marks()))
		.count()
}

/// Whether `mark` continues after child `index` of `parent` (past hard
/// breaks) (`isMarkAhead`).
fn mark_ahead(parent: &Node, mut index: usize, mark: &Mark) -> bool {
	while let Some(next) = parent.maybe_child(index) {
		if next.kind() != NodeType::HardBreak {
			return mark.is_in_set(next.marks());
		}
		index += 1;
	}
	false
}

/// Whether a link is written as an autolink: its text is its URL (with a
/// scheme), alone in the link, no mark inside it (`isPlainURL`).
fn is_plain_url(link: &Mark, href: &str, parent: &Node, index: usize) -> bool {
	let scheme = href.find(':').is_some_and(|i| {
		i > 0
			&& href[..i]
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b == b'_')
	});
	if !scheme || href.contains(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '|')) {
		return false;
	}
	let Some(content) = parent.maybe_child(index) else {
		return false;
	};
	if content.text() != Some(href) {
		return false;
	}
	parent
		.maybe_child(index + 1)
		.is_none_or(|next| !link.is_in_set(next.marks()))
}

/// Appends a link destination: `<…>` when it has spaces; parentheses,
/// quotes, backslashes before punctuation and entity-like `&` escaped.
fn push_destination(out: &mut String, href: &str, pipes: bool) {
	let angle = href.contains([' ', '\t', '\n']);
	if angle {
		out.push('<');
	}
	for (i, c) in href.char_indices() {
		let escape = match c {
			'(' | ')' | '"' => !angle,
			'<' | '>' => angle,
			'\\' => href[i + 1..].starts_with(|n: char| n.is_ascii_punctuation()),
			'&' => crate::entity::decode(&href[i..]).is_some(),
			'|' => pipes,
			_ => false,
		};
		if escape {
			out.push('\\');
		}
		out.push(c);
	}
	if angle {
		out.push('>');
	}
}

/// Appends a link or image title (` "…"`), quotes and backslashes escaped.
fn push_title(out: &mut String, title: &str, pipes: bool) {
	out.push_str(" \"");
	for c in title.chars() {
		if matches!(c, '"' | '\\') || (pipes && c == '|') {
			out.push('\\');
		}
		out.push(c);
	}
	out.push('"');
}

/// Replaces a trailing space or tab of `out` with its character reference
/// (a cell's or line's edge whitespace would be trimmed).
fn trailing_entity(out: &mut String) {
	match out.chars().next_back() {
		Some(' ') => {
			out.pop();
			out.push_str("&#32;");
		},
		Some('\t') => {
			out.pop();
			out.push_str("&#9;");
		},
		_ => {},
	}
}

/// Escapes a closing sequence an ATX heading's text ends with (`# a #`
/// would lose its `#`), written from `start` of `out`.
fn escape_closing_hashes(out: &mut String, start: usize) {
	let content = &out[start..];
	let trimmed = content.trim_end_matches([' ', '\t']);
	let before = trimmed.trim_end_matches('#');
	if before.len() == trimmed.len() {
		return;
	}
	if before.is_empty() || (before.ends_with([' ', '\t']) && !before.ends_with('\\')) {
		out.insert(start + before.len(), '\\');
	}
}

/// Whether `c` is a word character for `_` flanking.
fn wordish(c: char) -> bool {
	c.is_alphanumeric() || c == '_'
}

/// Appends `text` (one line) escaped (`esc`): every character that would
/// otherwise read as syntax gets a backslash (or, for whitespace the
/// parser trims, a character reference). `line`: the line starts here, in
/// this mode (line-start syntax: headings, quotes, list markers, rules,
/// fences). `brackets`: inside link text, where a `[` would open a nested
/// bracket (written as a character reference: `\[` opens display math).
fn escape(out: &mut String, text: &str, pipes: bool, brackets: bool, line: Option<Line>) {
	let b = text.as_bytes();
	let mut i = 0;
	let mut dash = None;
	if let Some(mode) = line {
		match b.first() {
			Some(b' ') => {
				out.push_str("&#32;");
				i = 1;
			},
			Some(b'\t') => {
				out.push_str("&#9;");
				i = 1;
			},
			// One-line content: only its edges are trimmed.
			_ if mode != Line::Lines => {},
			Some(&c) => {
				let next = |k: usize| b.get(k).is_none_or(|n| matches!(n, b' ' | b'\t'));
				let only = |set: &[u8]| {
					text
						.bytes()
						.all(|x| set.contains(&x) || x == b' ' || x == b'\t')
				};
				let hashes = text.bytes().take_while(|&x| x == b'#').count();
				let digits = text.bytes().take_while(u8::is_ascii_digit).count();
				match c {
					b'#' if hashes <= 6 && next(hashes) => out.push('\\'),
					b'>' => out.push('\\'),
					b'-' | b'+' if next(1) => out.push('\\'),
					b'-' if only(b"-|:") => out.push('\\'),
					b'=' if only(b"=") => out.push('\\'),
					b'0'..=b'9'
						if (1..=9).contains(&digits)
							&& matches!(b.get(digits), Some(b'.' | b')'))
							&& next(digits + 1) =>
					{
						out.push_str(&text[..digits]);
						out.push('\\');
						i = digits;
					},
					_ => {
						let first = text.chars().next().unwrap_or(' ');
						if matches!(first, '─' | '━' | '═' | '–' | '—')
							&& text.chars().filter(|&x| x == first).count() >= 3
							&& text.chars().all(|x| x == first || x == ' ' || x == '\t')
						{
							let _ = write!(out, "&#{};", u32::from(first));
							i = first.len_utf8();
						}
					},
				}
				if c == b'|' && only(b"-|:") && text.contains('-') {
					dash = text.find('-');
				}
			},
			None => {},
		}
	}
	let prev_word = out.chars().next_back().is_some_and(wordish);
	let mut prev = None::<char>;
	for (k, c) in text[i..].char_indices() {
		let at = i + k;
		let rest = &text[at..];
		let escape = match c {
			// `]` rather than `[`: `\[` opens display math.
			'\\' | '*' | '`' | '~' | ']' => true,
			'_' => {
				let before = prev.map_or(prev_word, wordish);
				let after = rest[1..].chars().next().is_some_and(wordish);
				!(before && after)
			},
			'<' => rest[1..]
				.chars()
				.next()
				.is_some_and(|n| n.is_ascii_alphabetic() || matches!(n, '/' | '!' | '?')),
			'&' => crate::entity::decode(rest).is_some(),
			// Unless it cannot open a span (closers need an opener).
			'$' => !rest[1..].starts_with(char::is_whitespace),
			'|' => pipes,
			'-' => dash == Some(at),
			':' => {
				rest.starts_with("://")
					&& ["http", "https", "ftp"]
						.iter()
						.any(|s| ends_with_ci(&text[..at], s))
			},
			'.' => {
				ends_with_ci(&text[..at], "www")
					&& text[..at - 3]
						.chars()
						.next_back()
						.is_none_or(|x| x.is_whitespace() || matches!(x, '*' | '_' | '~' | '('))
			},
			'@' => {
				prev.is_some_and(|p| p.is_ascii_alphanumeric() || matches!(p, '.' | '-' | '_' | '+'))
					&& rest[1..].starts_with(|n: char| n.is_ascii_alphanumeric())
			},
			_ => false,
		};
		if c == '[' && brackets {
			out.push_str("&#91;");
		} else {
			if escape {
				out.push('\\');
			}
			out.push(c);
		}
		prev = Some(c);
	}
}

/// Whether `s` ends with ASCII `suffix`, ignoring ASCII case.
fn ends_with_ci(s: &str, suffix: &str) -> bool {
	s.len() >= suffix.len()
		&& s.is_char_boundary(s.len() - suffix.len())
		&& s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}
