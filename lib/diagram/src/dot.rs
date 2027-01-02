//! Graphviz DOT (`.dot`, `.gv`) parser and translator to Mermaid flowcharts.
//!
//! Parses a practical subset of the Graphviz DOT language (`strict`,
//! `graph`/`digraph`, optional graph ID, `rankdir`, `label`, default
//! `node [...]` / `edge [...]` / `graph [...]` attributes, node declarations,
//! chained edges `a -> b -> c`, nested `subgraph` blocks, quoted strings with
//! escapes and `+` concatenation, HTML-like `<...>` labels, node `:port`
//! suffixes, and `//`, `/* */`, `#` comments) and translates it cleanly into
//! Mermaid `flowchart <DIR>` syntax so it renders through the same
//! [`crate::render`] pipeline with the host's theme tokens and fonts.

use std::{
	fmt::{self, Write as _},
	path::Path,
};

use stencil_filetype::FileType;
use stencil_hash::{HashMap, HashSet};

/// Maximum size of the DOT source and, independently, the translated Mermaid.
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Extra space for copied attributes, including the string headers in each map.
const MAX_ATTR_COPY_BYTES: usize = 4 * MAX_BYTES;
/// Maximum nested subgraph / brace depth.
const MAX_DEPTH: usize = 64;
/// Maximum unique nodes allowed in a single graph.
const MAX_NODES: usize = 4_096;
/// Maximum edges allowed in a single graph.
const MAX_EDGES: usize = 16_384;
/// Maximum subgraphs allowed in a single graph.
const MAX_SUBGRAPHS: usize = 1_024;
/// Maximum attributes in a single `[...]` list.
const MAX_ATTRS: usize = 256;
/// Maximum angle-bracket nesting depth inside an HTML-like `<...>` label.
const MAX_HTML_DEPTH: usize = 64;

/// Which diagram source language is being rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagramKind {
	/// Mermaid diagram syntax (`.mmd`, `.mermaid`).
	Mermaid,
	/// Graphviz DOT graph syntax (`.dot`, `.gv`).
	Dot,
}

impl DiagramKind {
	/// Returns the diagram kind for a catalog [`FileType`].
	pub const fn from_file_type(file_type: FileType) -> Option<Self> {
		match file_type {
			FileType::Mermaid => Some(Self::Mermaid),
			FileType::Graphviz => Some(Self::Dot),
			_ => None,
		}
	}

	/// Returns the diagram kind for an extension without a leading dot.
	pub fn from_extension(ext: &str) -> Option<Self> {
		FileType::from_extension(ext).and_then(Self::from_file_type)
	}

	/// Returns the diagram kind suggested by `path`.
	pub fn from_path(path: &Path) -> Option<Self> {
		FileType::from_path(path).and_then(Self::from_file_type)
	}
}

/// Parses Graphviz DOT `source` and translates it to a Mermaid `flowchart`
/// document.
///
/// # Errors
///
/// Returns a descriptive error message when `source` exceeds safety bounds,
/// contains malformed DOT syntax, mixes directed/undirected edge operators
/// with the wrong graph type, or defines no nodes or edges.
pub fn dot_to_mermaid(source: &str) -> Result<String, String> {
	if source.len() > MAX_BYTES {
		return Err(format!("DOT source exceeds maximum size of {MAX_BYTES} bytes"));
	}
	let trimmed = source.strip_prefix('\u{feff}').unwrap_or(source);
	let mut parser = Parser::new(trimmed)?;
	let graph = parser.parse_graph()?;
	emit_mermaid(&graph)
}

/// One lexical token from a DOT source.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
	kind: TokenKind,
	line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokenKind {
	/// Unquoted identifier or numeral (keywords match case-insensitively).
	Word(String),
	/// Double-quoted string (escapes decoded, `+` segments joined).
	Quoted(String),
	/// HTML-like `<...>` string (tags stripped to plain text with line breaks).
	Html(String),
	LBrace,
	RBrace,
	LBracket,
	RBracket,
	Equals,
	Semi,
	Comma,
	Colon,
	Arrow,
	DashDash,
	Eof,
}

impl TokenKind {
	fn is_keyword(&self, kw: &str) -> bool {
		matches!(self, Self::Word(word) if word.eq_ignore_ascii_case(kw))
	}

	fn into_id(self) -> Option<String> {
		match self {
			Self::Word(s) | Self::Quoted(s) | Self::Html(s) => Some(s),
			_ => None,
		}
	}
}

/// Byte/char scanner for Graphviz DOT.
struct Lexer<'a> {
	src:  &'a str,
	pos:  usize,
	line: usize,
}

impl<'a> Lexer<'a> {
	const fn new(src: &'a str) -> Self {
		Self { src, pos: 0, line: 1 }
	}

	fn rest(&self) -> &'a str {
		&self.src[self.pos..]
	}

	fn peek_char(&self) -> Option<char> {
		self.rest().chars().next()
	}

	fn bump_char(&mut self) -> Option<char> {
		let ch = self.peek_char()?;
		self.pos += ch.len_utf8();
		if ch == '\n' {
			self.line += 1;
		}
		Some(ch)
	}

	/// Skips whitespace, `//`, `/* */`, and `#` comments.
	fn skip_ws_and_comments(&mut self) -> Result<(), String> {
		loop {
			while let Some(ch) = self.peek_char() {
				if ch.is_whitespace() {
					self.bump_char();
				} else {
					break;
				}
			}
			let rest = self.rest();
			if rest.starts_with("//") {
				self.pos += 2;
				while let Some(ch) = self.bump_char() {
					if ch == '\n' {
						break;
					}
				}
			} else if rest.starts_with("/*") {
				let start_line = self.line;
				self.pos += 2;
				let mut closed = false;
				while let Some(ch) = self.bump_char() {
					if ch == '*' && self.peek_char() == Some('/') {
						self.bump_char();
						closed = true;
						break;
					}
				}
				if !closed {
					return Err(format!("line {start_line}: unterminated block comment"));
				}
			} else if rest.starts_with('#') {
				self.pos += 1;
				while let Some(ch) = self.bump_char() {
					if ch == '\n' {
						break;
					}
				}
			} else {
				return Ok(());
			}
		}
	}

	fn next_token(&mut self) -> Result<Token, String> {
		self.skip_ws_and_comments()?;
		let line = self.line;
		let Some(ch) = self.peek_char() else {
			return Ok(Token { kind: TokenKind::Eof, line });
		};
		match ch {
			'{' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::LBrace, line })
			},
			'}' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::RBrace, line })
			},
			'[' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::LBracket, line })
			},
			']' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::RBracket, line })
			},
			'=' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::Equals, line })
			},
			';' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::Semi, line })
			},
			',' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::Comma, line })
			},
			':' => {
				self.bump_char();
				Ok(Token { kind: TokenKind::Colon, line })
			},
			'-' => {
				if self.rest().starts_with("->") {
					self.pos += 2;
					Ok(Token { kind: TokenKind::Arrow, line })
				} else if self.rest().starts_with("--") {
					self.pos += 2;
					Ok(Token { kind: TokenKind::DashDash, line })
				} else if self
					.rest()
					.as_bytes()
					.get(1)
					.is_some_and(|&b| b.is_ascii_digit() || b == b'.')
				{
					Ok(Token { kind: TokenKind::Word(self.scan_numeral()), line })
				} else {
					Err(format!("line {line}: unexpected '-'"))
				}
			},
			'"' => {
				let mut text = self.scan_quoted()?;
				// DOT allows concatenating adjacent quoted strings with `+`.
				loop {
					let saved_pos = self.pos;
					let saved_line = self.line;
					self.skip_ws_and_comments()?;
					if self.peek_char() == Some('+') {
						self.bump_char();
						self.skip_ws_and_comments()?;
						if self.peek_char() == Some('"') {
							text.push_str(&self.scan_quoted()?);
							continue;
						}
						return Err(format!("line {}: expected quoted string after '+'", self.line));
					}
					self.pos = saved_pos;
					self.line = saved_line;
					break;
				}
				Ok(Token { kind: TokenKind::Quoted(text), line })
			},
			'<' => {
				let text = self.scan_html()?;
				Ok(Token { kind: TokenKind::Html(text), line })
			},
			'.' if self
				.rest()
				.as_bytes()
				.get(1)
				.is_some_and(u8::is_ascii_digit) =>
			{
				Ok(Token { kind: TokenKind::Word(self.scan_numeral()), line })
			},
			c if c.is_ascii_digit() => Ok(Token { kind: TokenKind::Word(self.scan_numeral()), line }),
			c if is_id_start(c) => Ok(Token { kind: TokenKind::Word(self.scan_word()), line }),
			other => Err(format!("line {line}: unexpected character '{other}'")),
		}
	}

	fn scan_word(&mut self) -> String {
		let start = self.pos;
		while let Some(ch) = self.peek_char() {
			if is_id_continue(ch) {
				self.bump_char();
			} else {
				break;
			}
		}
		self.src[start..self.pos].to_owned()
	}

	fn scan_numeral(&mut self) -> String {
		let start = self.pos;
		if self.peek_char() == Some('-') {
			self.bump_char();
		}
		let mut seen_dot = false;
		while let Some(ch) = self.peek_char() {
			if ch.is_ascii_digit() {
				self.bump_char();
			} else if ch == '.' && !seen_dot {
				seen_dot = true;
				self.bump_char();
			} else {
				break;
			}
		}
		// Allow units or alphanumeric suffix attached to numerals in DOT
		// (e.g., `12pt` or `2d`).
		while let Some(ch) = self.peek_char() {
			if is_id_continue(ch) {
				self.bump_char();
			} else {
				break;
			}
		}
		self.src[start..self.pos].to_owned()
	}

	fn scan_quoted(&mut self) -> Result<String, String> {
		let start_line = self.line;
		self.bump_char(); // opening `"`
		let mut out = String::new();
		while let Some(ch) = self.bump_char() {
			match ch {
				'"' => return Ok(out),
				'\\' => {
					let Some(esc) = self.bump_char() else {
						return Err(format!("line {start_line}: unterminated quoted string"));
					};
					match esc {
						'"' => out.push('"'),
						'\\' => out.push('\\'),
						// DOT uses `\n`, `\l`, and `\r` for centered/left/right line
						// breaks.
						'n' | 'l' | 'r' => out.push('\n'),
						't' => out.push(' '),
						// Backslash-newline is a line continuation in DOT.
						'\n' => {},
						'\r' => {
							if self.peek_char() == Some('\n') {
								self.bump_char();
							}
						},
						// Preserve `\N` so node labels can expand it to the node ID.
						'N' => out.push_str("\\N"),
						other => out.push(other),
					}
				},
				other => out.push(other),
			}
		}
		Err(format!("line {start_line}: unterminated quoted string"))
	}

	fn scan_html(&mut self) -> Result<String, String> {
		let start_line = self.line;
		self.bump_char(); // outer `<`
		let content_start = self.pos;
		let mut depth = 1usize;
		while let Some(ch) = self.bump_char() {
			match ch {
				'<' => {
					depth += 1;
					if depth > MAX_HTML_DEPTH {
						return Err(format!(
							"line {}: HTML label exceeds maximum nesting depth of {MAX_HTML_DEPTH}",
							self.line
						));
					}
				},
				'>' => {
					depth -= 1;
					if depth == 0 {
						let raw = &self.src[content_start..self.pos - 1];
						return Ok(strip_html_label(raw));
					}
				},
				_ => {},
			}
		}
		Err(format!("line {start_line}: unterminated HTML label"))
	}
}

fn is_id_start(c: char) -> bool {
	c == '_' || c.is_alphabetic() || (c as u32) >= 0x80
}

fn is_id_continue(c: char) -> bool {
	is_id_start(c) || c.is_ascii_digit()
}

/// Strips HTML tags from a DOT `<...>` label, turning `<br/>`/`</tr>`/`</p>`
/// into line breaks and decoding common HTML entities.
fn strip_html_label(raw: &str) -> String {
	let mut out = String::with_capacity(raw.len());
	let bytes = raw.as_bytes();
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'<'
			&& let Some(rel_end) = raw[i + 1..].find('>')
		{
			let tag_inner = raw[i + 1..i + 1 + rel_end].trim();
			let tag_name = tag_inner
				.trim_start_matches('/')
				.split(|c: char| c.is_ascii_whitespace() || c == '/')
				.next()
				.unwrap_or("")
				.to_ascii_lowercase();
			let closing = tag_inner.starts_with('/');
			if tag_name == "br" || (closing && matches!(tag_name.as_str(), "tr" | "p" | "div" | "li"))
			{
				push_line_break(&mut out);
			} else if !closing
				&& matches!(tag_name.as_str(), "td" | "th")
				&& !out.is_empty()
				&& !out.ends_with('\n')
				&& !out.ends_with(' ')
			{
				out.push(' ');
			}
			i += rel_end + 2;
			continue;
		}
		if bytes[i] == b'&'
			&& let Some(rel_semi) = raw[i + 1..].find(';')
			&& rel_semi <= 12
		{
			let entity = &raw[i + 1..i + 1 + rel_semi];
			if let Some(decoded) = decode_html_entity(entity) {
				out.push(decoded);
				i += rel_semi + 2;
				continue;
			}
		}
		let ch = raw[i..].chars().next().unwrap_or(' ');
		if ch.is_whitespace() {
			if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
				out.push(' ');
			}
		} else {
			out.push(ch);
		}
		i += ch.len_utf8();
	}
	// Trim trailing spaces on each line and surrounding blank lines.
	let lines: Vec<&str> = out
		.split('\n')
		.map(str::trim)
		.filter(|l| !l.is_empty())
		.collect();
	lines.join("\n")
}

fn push_line_break(out: &mut String) {
	while out.ends_with(' ') {
		out.pop();
	}
	if !out.is_empty() && !out.ends_with('\n') {
		out.push('\n');
	}
}

fn decode_html_entity(entity: &str) -> Option<char> {
	if let Some(hex) = entity
		.strip_prefix("#x")
		.or_else(|| entity.strip_prefix("#X"))
	{
		return u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
	}
	if let Some(dec) = entity.strip_prefix('#') {
		return dec.parse::<u32>().ok().and_then(char::from_u32);
	}
	match entity {
		"amp" => Some('&'),
		"lt" => Some('<'),
		"gt" => Some('>'),
		"quot" => Some('"'),
		"apos" => Some('\''),
		"nbsp" => Some(' '),
		_ => None,
	}
}

/// Attribute bag (lowercased keys).
type Attrs = HashMap<String, String>;

/// Graph direction derived from `rankdir`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RankDir {
	#[default]
	Td,
	Bt,
	Lr,
	Rl,
}

impl RankDir {
	fn parse(value: &str) -> Option<Self> {
		match value.trim().to_ascii_uppercase().as_str() {
			"TB" | "TD" => Some(Self::Td),
			"BT" => Some(Self::Bt),
			"LR" => Some(Self::Lr),
			"RL" => Some(Self::Rl),
			_ => None,
		}
	}

	const fn mermaid(self) -> &'static str {
		match self {
			Self::Td => "TD",
			Self::Bt => "BT",
			Self::Lr => "LR",
			Self::Rl => "RL",
		}
	}
}

#[derive(Debug)]
struct DotNode {
	raw_id: String,
	attrs:  Attrs,
}

#[derive(Debug)]
struct DotEdge {
	from:  usize,
	to:    usize,
	attrs: Attrs,
}

#[derive(Debug)]
struct DotSubgraph {
	raw_id:     Option<String>,
	label:      Option<String>,
	is_cluster: bool,
	nodes:      Vec<usize>,
	children:   Vec<usize>,
}

#[derive(Debug)]
struct DotGraph {
	directed:        bool,
	attr_bytes_left: usize,
	rankdir:         RankDir,
	nodes:           Vec<DotNode>,
	node_index:      HashMap<String, usize>,
	edges:           Vec<DotEdge>,
	subgraphs:       Vec<DotSubgraph>,
	top_subgraphs:   Vec<usize>,
	top_level_nodes: Vec<usize>,
}

impl DotGraph {
	fn new(directed: bool) -> Self {
		Self {
			directed,
			attr_bytes_left: MAX_ATTR_COPY_BYTES,
			rankdir: RankDir::default(),
			nodes: Vec::new(),
			node_index: HashMap::default(),
			edges: Vec::new(),
			subgraphs: Vec::new(),
			top_subgraphs: Vec::new(),
			top_level_nodes: Vec::new(),
		}
	}

	// The source bounds explicit attributes, but not copies inherited by nested
	// scopes, individual nodes, or each edge of a Cartesian product.
	fn copy_attrs(&mut self, attrs: &Attrs, line: usize) -> Result<Attrs, String> {
		for (key, value) in attrs {
			let bytes = size_of::<(String, String)>() + key.len() + value.len();
			self.attr_bytes_left = self.attr_bytes_left.checked_sub(bytes).ok_or_else(|| {
				format!("line {line}: copied DOT attributes exceed {MAX_ATTR_COPY_BYTES} bytes")
			})?;
		}
		Ok(attrs.clone())
	}

	fn ensure_node(
		&mut self,
		raw_id: String,
		defaults: &Attrs,
		explicit: Attrs,
		scope: Option<usize>,
		line: usize,
	) -> Result<usize, String> {
		if let Some(&idx) = self.node_index.get(&raw_id) {
			self.nodes[idx].attrs.extend(explicit);
			return Ok(idx);
		}
		if self.nodes.len() >= MAX_NODES {
			return Err(format!("line {line}: DOT graph exceeds maximum of {MAX_NODES} nodes"));
		}
		let mut attrs = self.copy_attrs(defaults, line)?;
		attrs.extend(explicit);
		let idx = self.nodes.len();
		self.node_index.insert(raw_id.clone(), idx);
		self.nodes.push(DotNode { raw_id, attrs });
		match scope {
			Some(sg) => self.subgraphs[sg].nodes.push(idx),
			None => self.top_level_nodes.push(idx),
		}
		Ok(idx)
	}
}

/// Scoped default node/edge attributes inherited by nested subgraphs.
#[derive(Default)]
struct ScopeDefaults {
	node: Attrs,
	edge: Attrs,
}

struct Parser<'a> {
	lexer: Lexer<'a>,
	cur:   Token,
	peek:  Option<Token>,
}

impl<'a> Parser<'a> {
	fn new(src: &'a str) -> Result<Self, String> {
		let mut lexer = Lexer::new(src);
		let cur = lexer.next_token()?;
		Ok(Self { lexer, cur, peek: None })
	}

	fn peek_next(&mut self) -> Result<&Token, String> {
		if self.peek.is_none() {
			self.peek = Some(self.lexer.next_token()?);
		}
		Ok(self.peek.as_ref().expect("peek populated"))
	}

	fn bump(&mut self) -> Result<Token, String> {
		let next = match self.peek.take() {
			Some(tok) => tok,
			None => self.lexer.next_token()?,
		};
		Ok(std::mem::replace(&mut self.cur, next))
	}

	fn expect(&mut self, expected: &TokenKind, label: &str) -> Result<(), String> {
		if &self.cur.kind == expected {
			self.bump()?;
			Ok(())
		} else {
			Err(format!("line {}: expected {label}", self.cur.line))
		}
	}

	fn parse_graph(&mut self) -> Result<DotGraph, String> {
		if self.cur.kind.is_keyword("strict") {
			self.bump()?;
		}
		let directed = if self.cur.kind.is_keyword("digraph") {
			self.bump()?;
			true
		} else if self.cur.kind.is_keyword("graph") {
			self.bump()?;
			false
		} else {
			return Err(format!("line {}: expected 'graph' or 'digraph'", self.cur.line));
		};
		// Optional graph ID.
		if matches!(self.cur.kind, TokenKind::Word(_) | TokenKind::Quoted(_) | TokenKind::Html(_)) {
			self.bump()?;
		}
		self.expect(&TokenKind::LBrace, "'{'")?;
		let mut graph = DotGraph::new(directed);
		let mut defaults = ScopeDefaults::default();
		self.parse_stmt_list(&mut graph, &mut defaults, None, 0)?;
		self.expect(&TokenKind::RBrace, "'}'")?;
		if self.cur.kind != TokenKind::Eof {
			return Err(format!("line {}: unexpected trailing input after graph", self.cur.line));
		}
		Ok(graph)
	}

	fn parse_stmt_list(
		&mut self,
		graph: &mut DotGraph,
		defaults: &mut ScopeDefaults,
		scope: Option<usize>,
		depth: usize,
	) -> Result<Vec<usize>, String> {
		let mut mentioned = Vec::new();
		while !matches!(self.cur.kind, TokenKind::RBrace | TokenKind::Eof) {
			if matches!(self.cur.kind, TokenKind::Semi | TokenKind::Comma) {
				self.bump()?;
				continue;
			}
			// `node [...]`
			if self.cur.kind.is_keyword("node") && self.peek_next()?.kind == TokenKind::LBracket {
				self.bump()?;
				let attrs = self.parse_attr_lists()?;
				defaults.node.extend(attrs);
				self.eat_sep()?;
				continue;
			}
			// `edge [...]`
			if self.cur.kind.is_keyword("edge") && self.peek_next()?.kind == TokenKind::LBracket {
				self.bump()?;
				let attrs = self.parse_attr_lists()?;
				defaults.edge.extend(attrs);
				self.eat_sep()?;
				continue;
			}
			// `graph [...]`
			if self.cur.kind.is_keyword("graph") && self.peek_next()?.kind == TokenKind::LBracket {
				self.bump()?;
				let attrs = self.parse_attr_lists()?;
				apply_graph_attrs(graph, scope, &attrs);
				self.eat_sep()?;
				continue;
			}
			// `subgraph [id] { ... }` or bare `{ ... }`
			if self.cur.kind.is_keyword("subgraph") || self.cur.kind == TokenKind::LBrace {
				let line = self.cur.line;
				let group = self.parse_subgraph(graph, defaults, scope, depth)?;
				if matches!(self.cur.kind, TokenKind::Arrow | TokenKind::DashDash) {
					self.parse_edge_rhs(graph, defaults, scope, depth, group, line)?;
				} else {
					mentioned.extend(group);
				}
				self.eat_sep()?;
				continue;
			}
			// Must start with an ID: either `key = value` or node/edge statement.
			let line = self.cur.line;
			if matches!(self.cur.kind, TokenKind::Word(_) | TokenKind::Quoted(_) | TokenKind::Html(_))
			{
				if self.peek_next()?.kind == TokenKind::Equals {
					let key = self.bump()?.kind.into_id().unwrap_or_default();
					self.bump()?; // `=`
					let value = self.expect_id("attribute value")?;
					let mut single = Attrs::default();
					single.insert(key.to_ascii_lowercase(), value);
					apply_graph_attrs(graph, scope, &single);
					self.eat_sep()?;
					continue;
				}
				let node_id = self.parse_node_id()?;
				if matches!(self.cur.kind, TokenKind::Arrow | TokenKind::DashDash) {
					let first =
						graph.ensure_node(node_id, &defaults.node, Attrs::default(), scope, line)?;
					mentioned.push(first);
					self.parse_edge_rhs(graph, defaults, scope, depth, vec![first], line)?;
				} else {
					let attrs = if self.cur.kind == TokenKind::LBracket {
						self.parse_attr_lists()?
					} else {
						Attrs::default()
					};
					let idx = graph.ensure_node(node_id, &defaults.node, attrs, scope, line)?;
					mentioned.push(idx);
				}
				self.eat_sep()?;
				continue;
			}
			return Err(format!("line {line}: unexpected token in statement"));
		}
		Ok(mentioned)
	}

	fn parse_subgraph(
		&mut self,
		graph: &mut DotGraph,
		parent_defaults: &ScopeDefaults,
		parent_scope: Option<usize>,
		depth: usize,
	) -> Result<Vec<usize>, String> {
		let line = self.cur.line;
		if depth >= MAX_DEPTH {
			return Err(format!("line {line}: subgraph nesting exceeds maximum depth of {MAX_DEPTH}"));
		}
		if graph.subgraphs.len() >= MAX_SUBGRAPHS {
			return Err(format!(
				"line {line}: DOT graph exceeds maximum of {MAX_SUBGRAPHS} subgraphs"
			));
		}
		let explicit_keyword = self.cur.kind.is_keyword("subgraph");
		if explicit_keyword {
			self.bump()?;
		}
		let raw_id =
			if matches!(self.cur.kind, TokenKind::Word(_) | TokenKind::Quoted(_) | TokenKind::Html(_))
			{
				self.bump()?.kind.into_id()
			} else {
				None
			};
		// Subgraph reference without a body (e.g. `subgraph foo -> bar`) is rare
		// in DOT; require `{` for a block.
		self.expect(&TokenKind::LBrace, "'{'")?;
		let is_cluster = raw_id.as_deref().is_some_and(|id| {
			explicit_keyword
				|| id
					.get(..7)
					.is_some_and(|p| p.eq_ignore_ascii_case("cluster"))
		});
		let sg_idx = graph.subgraphs.len();
		graph.subgraphs.push(DotSubgraph {
			raw_id,
			label: None,
			is_cluster,
			nodes: Vec::new(),
			children: Vec::new(),
		});
		match parent_scope {
			Some(parent) => graph.subgraphs[parent].children.push(sg_idx),
			None => graph.top_subgraphs.push(sg_idx),
		}
		let mut sub_defaults = ScopeDefaults {
			node: graph.copy_attrs(&parent_defaults.node, line)?,
			edge: graph.copy_attrs(&parent_defaults.edge, line)?,
		};
		let mentioned = self.parse_stmt_list(graph, &mut sub_defaults, Some(sg_idx), depth + 1)?;
		self.expect(&TokenKind::RBrace, "'}'")?;
		Ok(mentioned)
	}

	fn parse_edge_rhs(
		&mut self,
		graph: &mut DotGraph,
		defaults: &ScopeDefaults,
		scope: Option<usize>,
		depth: usize,
		first_group: Vec<usize>,
		line: usize,
	) -> Result<(), String> {
		let mut chain = vec![first_group];
		while matches!(self.cur.kind, TokenKind::Arrow | TokenKind::DashDash) {
			let op_line = self.cur.line;
			let is_arrow = self.cur.kind == TokenKind::Arrow;
			if graph.directed && !is_arrow {
				return Err(format!(
					"line {op_line}: undirected edge '--' is not allowed in a digraph"
				));
			}
			if !graph.directed && is_arrow {
				return Err(format!(
					"line {op_line}: directed edge '->' is not allowed in an undirected graph"
				));
			}
			self.bump()?;
			let group = if self.cur.kind.is_keyword("subgraph") || self.cur.kind == TokenKind::LBrace {
				self.parse_subgraph(graph, defaults, scope, depth)?
			} else {
				let id_line = self.cur.line;
				let node_id = self.parse_node_id()?;
				let idx =
					graph.ensure_node(node_id, &defaults.node, Attrs::default(), scope, id_line)?;
				vec![idx]
			};
			chain.push(group);
		}
		let mut merged;
		let attrs = if self.cur.kind == TokenKind::LBracket {
			merged = defaults.edge.clone();
			merged.extend(self.parse_attr_lists()?);
			&merged
		} else {
			&defaults.edge
		};
		for pair in chain.windows(2) {
			for &from in &pair[0] {
				for &to in &pair[1] {
					if graph.edges.len() >= MAX_EDGES {
						return Err(format!(
							"line {line}: DOT graph exceeds maximum of {MAX_EDGES} edges"
						));
					}
					let attrs = graph.copy_attrs(attrs, line)?;
					graph.edges.push(DotEdge { from, to, attrs });
				}
			}
		}
		Ok(())
	}

	/// Parses a node ID and consumes optional `:port[:compass]` suffixes.
	fn parse_node_id(&mut self) -> Result<String, String> {
		let id = self.expect_id("node identifier")?;
		if self.cur.kind == TokenKind::Colon {
			self.bump()?;
			let _port = self.expect_id("port name")?;
			if self.cur.kind == TokenKind::Colon {
				self.bump()?;
				let _compass = self.expect_id("compass point")?;
			}
		}
		Ok(id)
	}

	fn expect_id(&mut self, what: &str) -> Result<String, String> {
		let line = self.cur.line;
		if matches!(self.cur.kind, TokenKind::Word(_) | TokenKind::Quoted(_) | TokenKind::Html(_)) {
			Ok(self.bump()?.kind.into_id().unwrap_or_default())
		} else {
			Err(format!("line {line}: expected {what}"))
		}
	}

	/// Parses one or more adjacent `[key=val, ...]` attribute lists.
	fn parse_attr_lists(&mut self) -> Result<Attrs, String> {
		let mut attrs = Attrs::default();
		while self.cur.kind == TokenKind::LBracket {
			self.bump()?;
			let mut count = 0usize;
			while !matches!(self.cur.kind, TokenKind::RBracket | TokenKind::Eof) {
				if matches!(self.cur.kind, TokenKind::Comma | TokenKind::Semi) {
					self.bump()?;
					continue;
				}
				count += 1;
				if count > MAX_ATTRS {
					return Err(format!(
						"line {}: attribute list exceeds maximum of {MAX_ATTRS} entries",
						self.cur.line
					));
				}
				let key = self.expect_id("attribute name")?.to_ascii_lowercase();
				let value = if self.cur.kind == TokenKind::Equals {
					self.bump()?;
					self.expect_id("attribute value")?
				} else {
					String::from("true")
				};
				attrs.insert(key, value);
				if matches!(self.cur.kind, TokenKind::Comma | TokenKind::Semi) {
					self.bump()?;
				}
			}
			self.expect(&TokenKind::RBracket, "']'")?;
		}
		Ok(attrs)
	}

	fn eat_sep(&mut self) -> Result<(), String> {
		while matches!(self.cur.kind, TokenKind::Semi | TokenKind::Comma) {
			self.bump()?;
		}
		Ok(())
	}
}

fn apply_graph_attrs(graph: &mut DotGraph, scope: Option<usize>, attrs: &Attrs) {
	if let Some(dir) = attrs.get("rankdir").and_then(|v| RankDir::parse(v))
		&& scope.is_none()
	{
		graph.rankdir = dir;
	}
	if let Some(sg) = scope
		&& let Some(label) = attrs.get("label")
	{
		graph.subgraphs[sg].label = Some(label.clone());
		graph.subgraphs[sg].is_cluster = true;
	}
}

/// Bound every write, including repeated endpoint IDs, escaping and style
/// lines.
struct Mermaid(String);

impl fmt::Write for Mermaid {
	fn write_str(&mut self, text: &str) -> fmt::Result {
		if text.len() > MAX_BYTES - self.0.len() {
			return Err(fmt::Error);
		}
		self.0.push_str(text);
		Ok(())
	}
}

/// Translates a parsed [`DotGraph`] into Mermaid `flowchart <DIR>` source.
fn emit_mermaid(graph: &DotGraph) -> Result<String, String> {
	if graph.nodes.is_empty() && graph.edges.is_empty() {
		return Err(String::from("DOT graph contains no nodes or edges"));
	}
	let mut out =
		Mermaid(String::with_capacity(graph.nodes.len() * 24 + graph.edges.len() * 24 + 32));
	write_mermaid(&mut out, graph)
		.map_err(|_| format!("Translated DOT graph exceeds maximum size of {MAX_BYTES} bytes"))?;
	Ok(out.0)
}

fn write_mermaid(out: &mut Mermaid, graph: &DotGraph) -> fmt::Result {
	let mut used_ids = HashSet::default();
	let node_ids: Vec<String> = graph
		.nodes
		.iter()
		.map(|node| alloc_id(&node.raw_id, "n", &mut used_ids))
		.collect();
	let sg_ids: Vec<String> = graph
		.subgraphs
		.iter()
		.enumerate()
		.map(|(i, sg)| {
			let base = sg.raw_id.as_deref().unwrap_or("cluster");
			let fallback = format!("sg_{i}");
			alloc_id(base, &fallback, &mut used_ids)
		})
		.collect();

	writeln!(out, "flowchart {}", graph.rankdir.mermaid())?;

	let mut plain_nodes = Vec::new();
	for &idx in &graph.top_level_nodes {
		write_node(out, 2, &node_ids[idx], &graph.nodes[idx], &mut plain_nodes)?;
	}
	for &sg_idx in &graph.top_subgraphs {
		write_subgraph(out, 2, sg_idx, graph, &node_ids, &sg_ids, &mut plain_nodes)?;
	}
	for edge in &graph.edges {
		write_edge(out, graph.directed, edge, &node_ids)?;
	}
	for id in plain_nodes {
		writeln!(out, "  style {id} fill:none,stroke:none")?;
	}
	Ok(())
}

fn subgraph_has_nodes(graph: &DotGraph, sg_idx: usize) -> bool {
	let sg = &graph.subgraphs[sg_idx];
	!sg.nodes.is_empty()
		|| sg
			.children
			.iter()
			.any(|&child| subgraph_has_nodes(graph, child))
}

fn write_subgraph(
	out: &mut Mermaid,
	indent: usize,
	sg_idx: usize,
	graph: &DotGraph,
	node_ids: &[String],
	sg_ids: &[String],
	plain_nodes: &mut Vec<String>,
) -> fmt::Result {
	if !subgraph_has_nodes(graph, sg_idx) {
		return Ok(());
	}
	let sg = &graph.subgraphs[sg_idx];
	let inner_indent = if sg.is_cluster {
		let label = sg
			.label
			.as_deref()
			.or_else(|| {
				sg.raw_id.as_deref().map(|raw| {
					raw.strip_prefix("cluster_")
						.or_else(|| raw.strip_prefix("CLUSTER_"))
						.unwrap_or(raw)
				})
			})
			.unwrap_or("");
		write!(out, "{:indent$}subgraph {}[\"", "", sg_ids[sg_idx])?;
		write_label(out, label.chars())?;
		writeln!(out, "\"]")?;
		indent + 2
	} else {
		indent
	};
	for &idx in &sg.nodes {
		write_node(out, inner_indent, &node_ids[idx], &graph.nodes[idx], plain_nodes)?;
	}
	for &child in &sg.children {
		write_subgraph(out, inner_indent, child, graph, node_ids, sg_ids, plain_nodes)?;
	}
	if sg.is_cluster {
		writeln!(out, "{:indent$}end", "")?;
	}
	Ok(())
}

fn write_node(
	out: &mut Mermaid,
	indent: usize,
	id: &str,
	node: &DotNode,
	plain_nodes: &mut Vec<String>,
) -> fmt::Result {
	let shape = node
		.attrs
		.get("shape")
		.map_or_else(String::new, |s| s.trim().to_ascii_lowercase());
	let style = node
		.attrs
		.get("style")
		.map_or_else(String::new, |s| s.to_ascii_lowercase());
	let rounded = has_style_token(&style, "rounded");
	let (open, close) = match shape.as_str() {
		"box" | "rect" | "rectangle" | "square" | "msquare" => {
			if rounded {
				("(", ")")
			} else {
				("[", "]")
			}
		},
		"stadium" | "pill" | "ellipse" | "oval" | "egg" => ("([", "])"),
		"circle" | "point" | "mcircle" => ("((", "))"),
		"doublecircle" => ("(((", ")))"),
		"diamond" | "mdiamond" => ("{", "}"),
		"cylinder" | "database" => ("[(", ")]"),
		"hexagon" | "octagon" | "doubleoctagon" | "tripleoctagon" => ("{{", "}}"),
		"parallelogram" | "trapezium" | "invtrapezium" | "house" | "invhouse" => ("[/", "/]"),
		"plaintext" | "plain" | "none" => {
			plain_nodes.push(id.to_owned());
			("[", "]")
		},
		_ => {
			if rounded {
				("(", ")")
			} else {
				("[", "]")
			}
		},
	};
	write!(out, "{:indent$}{id}{open}\"", "")?;
	if let Some(label) = node.attrs.get("label") {
		// Expand each \N into the escaping writer, never into a temporary string.
		let mut parts = label.split("\\N");
		let first = parts.next().unwrap_or_default();
		let rest = parts.flat_map(|part| node.raw_id.chars().chain(part.chars()));
		write_label(out, first.chars().chain(rest))?;
	} else {
		write_label(out, node.raw_id.chars())?;
	}
	writeln!(out, "\"{close}")
}

fn write_edge(
	out: &mut Mermaid,
	directed: bool,
	edge: &DotEdge,
	node_ids: &[String],
) -> fmt::Result {
	let style = edge
		.attrs
		.get("style")
		.map_or_else(String::new, |s| s.to_ascii_lowercase());
	let dir = edge
		.attrs
		.get("dir")
		.map_or_else(String::new, |s| s.trim().to_ascii_lowercase());
	let arrowhead = edge
		.attrs
		.get("arrowhead")
		.map_or_else(String::new, |s| s.trim().to_ascii_lowercase());
	let penwidth = edge
		.attrs
		.get("penwidth")
		.and_then(|s| s.trim().parse::<f32>().ok())
		.unwrap_or(1.0);

	let (lhs, rhs) = if dir == "back" {
		(&node_ids[edge.to], &node_ids[edge.from])
	} else {
		(&node_ids[edge.from], &node_ids[edge.to])
	};

	if has_style_token(&style, "invis") || has_style_token(&style, "invisible") {
		return writeln!(out, "  {lhs} ~~~ {rhs}");
	}

	let undirected = !directed || dir == "none" || arrowhead == "none";
	let both = directed && dir == "both";
	let dashed = has_style_token(&style, "dashed") || has_style_token(&style, "dotted");
	let bold = has_style_token(&style, "bold") || penwidth >= 2.0;

	let arrow = if dashed {
		if undirected {
			"-.-"
		} else if both {
			"<-.->"
		} else {
			"-.->"
		}
	} else if bold {
		if undirected {
			"==="
		} else if both {
			"<==>"
		} else {
			"==>"
		}
	} else if undirected {
		"---"
	} else if both {
		"<-->"
	} else {
		"-->"
	};

	let label = edge.attrs.get("label").map_or("", String::as_str);
	if label.is_empty() {
		writeln!(out, "  {lhs} {arrow} {rhs}")
	} else {
		write!(out, "  {lhs} {arrow}|\"")?;
		write_label(out, label.chars())?;
		writeln!(out, "\"| {rhs}")
	}
}

fn has_style_token(style: &str, needle: &str) -> bool {
	style
		.split(|c: char| c == ',' || c.is_ascii_whitespace())
		.any(|part| part == needle)
}

/// Escapes the expanded label inside a Mermaid double-quoted string `"..."`.
fn write_label(out: &mut Mermaid, chars: impl Iterator<Item = char>) -> fmt::Result {
	let mut chars = chars.peekable();
	if chars.peek().is_none() {
		return out.write_char(' ');
	}
	while let Some(ch) = chars.next() {
		match ch {
			'"' => out.write_str("#quot;")?,
			'\r' => {
				if chars.peek() == Some(&'\n') {
					chars.next();
				}
				out.write_str("<br/>")?;
			},
			'\n' => out.write_str("<br/>")?,
			other => out.write_char(other)?,
		}
	}
	Ok(())
}

/// Allocates a deterministic, Mermaid-safe, unique identifier for `raw`.
fn alloc_id(raw: &str, prefix: &str, used: &mut HashSet<String>) -> String {
	let mut base = String::with_capacity(raw.len() + 2);
	for ch in raw.chars() {
		if ch.is_ascii_alphanumeric() || ch == '_' {
			base.push(ch);
		} else if !base.ends_with('_') {
			base.push('_');
		}
	}
	let base = base.trim_matches('_');
	let candidate =
		if base.is_empty() || base.as_bytes()[0].is_ascii_digit() || is_mermaid_reserved(base) {
			if base.is_empty() {
				prefix.to_owned()
			} else {
				format!("{prefix}_{base}")
			}
		} else {
			base.to_owned()
		};
	if used.insert(candidate.clone()) {
		return candidate;
	}
	let mut suffix = 2usize;
	loop {
		let next = format!("{candidate}_{suffix}");
		if used.insert(next.clone()) {
			return next;
		}
		suffix += 1;
	}
}

fn is_mermaid_reserved(id: &str) -> bool {
	matches!(
		id.to_ascii_lowercase().as_str(),
		"end"
			| "subgraph"
			| "graph"
			| "flowchart"
			| "direction"
			| "style"
			| "class"
			| "classdef"
			| "click"
			| "linkstyle"
			| "default"
			| "acctitle"
			| "accdescr"
			| "call"
			| "href"
			| "o"
			| "x"
	)
}

#[cfg(test)]
mod tests {
	use stencil_text::FontRegistrations;

	use super::*;
	use crate::{Fonts, Theme, render, render_dot};

	fn test_fonts() -> Fonts {
		Fonts::from_registrations(&FontRegistrations::default())
	}

	#[test]
	fn directed_and_undirected_graphs_and_chained_edges() {
		let dir = dot_to_mermaid("digraph G { a -> b -> c; }").expect("valid digraph");
		assert!(dir.starts_with("flowchart TD\n"), "{dir}");
		assert!(dir.contains("a --> b\n"), "{dir}");
		assert!(dir.contains("b --> c\n"), "{dir}");

		let undir =
			dot_to_mermaid("strict graph U { x -- y -- z [label=\"link\"]; }").expect("valid graph");
		assert!(undir.contains("x ---|\"link\"| y\n"), "{undir}");
		assert!(undir.contains("y ---|\"link\"| z\n"), "{undir}");
	}

	#[test]
	fn rankdir_and_defaults_and_quoted_ids() {
		let src = r#"
			digraph Flow {
				rankdir = LR;
				node [shape = box];
				edge [style = dashed];
				"Start Node" -> "end" [label = "go \"now\""];
				"end" [shape = doublecircle, label = "Done"];
			}
		"#;
		let mmd = dot_to_mermaid(src).expect("translates");
		assert!(mmd.starts_with("flowchart LR\n"), "{mmd}");
		assert!(mmd.contains("Start_Node[\"Start Node\"]\n"), "{mmd}");
		assert!(mmd.contains("n_end(((\"Done\")))\n"), "{mmd}");
		assert!(mmd.contains("Start_Node -.->|\"go #quot;now#quot;\"| n_end\n"), "{mmd}");

		for (rd, expected) in [
			("TB", "flowchart TD"),
			("TD", "flowchart TD"),
			("BT", "flowchart BT"),
			("LR", "flowchart LR"),
			("RL", "flowchart RL"),
		] {
			let out = dot_to_mermaid(&format!("digraph {{ rankdir={rd}; a -> b; }}"))
				.expect("rankdir parses");
			assert!(out.starts_with(expected), "{rd} -> {out}");
		}
	}

	#[test]
	fn subgraphs_and_common_shapes_and_comments() {
		let src = r#"
			// line comment
			# preprocessor comment
			/* block
			   comment */
			digraph Arch {
				rankdir=LR
				subgraph cluster_api {
					label = "API Layer";
					gw [shape=stadium, label="Gateway"];
					auth [shape=diamond, label="Auth?"];
					gw -> auth;
				}
				db [shape=cylinder, label="Postgres"];
				cache [shape=hexagon, label="Cache"];
				io [shape=parallelogram, label="Input"];
				note [shape=plaintext, label="Note"];
				oval [shape=ellipse, label="Oval"];
				ring [shape=circle, label="Ring"];
				rect [shape=rectangle, label="Box"];
				auth -> db [label="ok", style=bold];
				auth -> cache [style=dotted];
				db -> io -> note -> oval -> ring -> rect;
			}
		"#;
		let mmd = dot_to_mermaid(src).expect("translates");
		assert!(mmd.contains("subgraph cluster_api[\"API Layer\"]"), "{mmd}");
		assert!(mmd.contains("gw([\"Gateway\"])"), "{mmd}");
		assert!(mmd.contains("auth{\"Auth?\"}"), "{mmd}");
		assert!(mmd.contains("db[(\"Postgres\")]"), "{mmd}");
		assert!(mmd.contains("cache{{\"Cache\"}}"), "{mmd}");
		assert!(mmd.contains("io[/\"Input\"/]"), "{mmd}");
		assert!(mmd.contains("oval([\"Oval\"])"), "{mmd}");
		assert!(mmd.contains("ring((\"Ring\"))"), "{mmd}");
		assert!(mmd.contains("rect[\"Box\"]"), "{mmd}");
		assert!(mmd.contains("style note fill:none,stroke:none"), "{mmd}");
		assert!(mmd.contains("auth ==>|\"ok\"| db"), "{mmd}");
		assert!(mmd.contains("auth -.-> cache"), "{mmd}");

		// Verify rendered SVG through stencil_diagram::render!
		let fonts = test_fonts();
		let diagram = render(&mmd, &Theme::LIGHT, &fonts).expect("mermaid renders DOT output");
		assert!(diagram.svg.contains("<svg"));
		assert!(diagram.width > 0.0 && diagram.height > 0.0);

		let direct = render_dot(src, &Theme::DARK, &fonts).expect("render_dot succeeds");
		assert!(direct.svg.contains("<svg"));
		assert!(direct.width > 0.0 && direct.height > 0.0);
	}

	#[test]
	fn html_labels_and_string_concatenation_and_ports() {
		let src = r#"
			digraph G {
				a [label=<<b>Header</b><br/>Line &amp; 2>];
				b [label="Hello " + "World"];
				a:out:e -> b:in:w;
			}
		"#;
		let mmd = dot_to_mermaid(src).expect("translates");
		assert!(mmd.contains("a[\"Header<br/>Line & 2\"]"), "{mmd}");
		assert!(mmd.contains("b[\"Hello World\"]"), "{mmd}");
		assert!(mmd.contains("a --> b"), "{mmd}");
	}

	#[test]
	fn node_name_expansion_escapes_once_and_respects_the_output_limit() {
		let src = r#"digraph { "a\"b" [label="\N/\N\n"]; b [label=""]; }"#;
		let mmd = dot_to_mermaid(src).unwrap();
		assert!(mmd.contains("a_b[\"a#quot;b/a#quot;b<br/>\"]"));
		assert!(mmd.contains("b[\" \"]"));

		let id = "a".repeat(4096);
		let label = "\\N".repeat(MAX_BYTES / id.len());
		let src = format!(r#"digraph {{ "{id}" [label="{label}"]; }}"#);
		assert!(dot_to_mermaid(&src).is_err());
	}

	#[test]
	fn output_limit_includes_repeated_edge_endpoints() {
		let id = "a".repeat(MAX_BYTES / 16);
		let src = format!("digraph {{ {id} -> {{ a b c d e f g h i j k l m n o p }} }}");
		assert!(dot_to_mermaid(&src).is_err());
	}

	#[test]
	fn inherited_attributes_are_bounded_even_when_not_rendered() {
		let value = "a".repeat(MAX_ATTR_COPY_BYTES / 64);
		let group = "a b c d e f g h i";
		for body in [
			format!("edge [tooltip={value}]; {{ {group} }} -> {{ {group} }}"),
			format!("{{ {group} }} -> {{ {group} }} [tooltip={value}]"),
			format!(
				"node [tooltip={value}]; {}",
				(0..65).map(|i| format!("n{i};")).collect::<String>()
			),
		] {
			let src = format!("digraph {{ {body} }}");
			assert!(dot_to_mermaid(&src).is_err());
		}
	}

	#[test]
	fn large_graph_with_edge_defaults_and_per_edge_labels_translates() {
		let mut src = String::from(
			"digraph { edge [color=\"#334455\",fontname=\"Helvetica\",fontsize=10,penwidth=1]; ",
		);
		for _ in 0..16_000 {
			src.push_str("a -> b [label=x];\n");
		}
		src.push('}');
		let mmd = dot_to_mermaid(&src).expect("16k edges with small defaults and labels fit");
		assert!(mmd.contains("a -->|\"x\"| b"));
	}

	#[test]
	fn malformed_and_bounded_inputs_return_errors_without_panicking() {
		for bad in [
			"",
			"   // only comment",
			"not a graph",
			"digraph G {}",
			"digraph G { a -> b",
			"digraph G { a -- b; }",
			"graph G { a -> b; }",
			"digraph G { a [label=\"unterminated]; }",
			"digraph G { /* unterminated comment",
			"digraph G { a [label=<unterminated]; }",
			"digraph G { @@@ }",
		] {
			assert!(dot_to_mermaid(bad).is_err(), "expected error for {bad:?}");
		}

		// Deeply nested subgraphs exceed MAX_DEPTH without overflowing the stack.
		let mut deep = String::from("digraph D { ");
		for _ in 0..=MAX_DEPTH + 4 {
			deep.push_str("subgraph { ");
		}
		deep.push_str("a -> b; ");
		for _ in 0..=MAX_DEPTH + 4 {
			deep.push_str("} ");
		}
		deep.push('}');
		assert!(dot_to_mermaid(&deep).is_err());
	}

	#[test]
	fn diagram_kind_from_path_matches_extensions() {
		assert_eq!(DiagramKind::from_path(Path::new("flow.mmd")), Some(DiagramKind::Mermaid));
		assert_eq!(DiagramKind::from_path(Path::new("flow.MERMAID")), Some(DiagramKind::Mermaid));
		assert_eq!(DiagramKind::from_path(Path::new("graph.dot")), Some(DiagramKind::Dot));
		assert_eq!(DiagramKind::from_path(Path::new("graph.GV")), Some(DiagramKind::Dot));
		assert_eq!(DiagramKind::from_path(Path::new("readme.md")), None);
	}
}
