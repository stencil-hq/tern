use std::{borrow::Cow, fmt};

/// The XML context whose whitespace and quoting rules apply to a value.
#[derive(Clone, Copy)]
pub enum Escape {
	/// An attribute value, preserving all whitespace through XML normalization.
	Attribute,
	/// Element text, preserving carriage returns through XML normalization.
	Text,
}

/// Appends escaped XML without allocating a temporary string.
pub fn escape(out: &mut String, value: &str, mode: Escape) {
	let mut start = 0;
	for (i, byte) in value.bytes().enumerate() {
		let Some(entity) = replacement(byte, mode) else {
			continue;
		};
		out.push_str(&value[start..i]);
		out.push_str(entity);
		start = i + 1;
	}
	out.push_str(&value[start..]);
}

fn replacement(byte: u8, mode: Escape) -> Option<&'static str> {
	Some(match byte {
		b'&' => "&amp;",
		b'<' => "&lt;",
		b'>' => "&gt;",
		b'"' => "&quot;",
		b'\'' if matches!(mode, Escape::Attribute) => "&apos;",
		b'\t' if matches!(mode, Escape::Attribute) => "&#x9;",
		b'\n' if matches!(mode, Escape::Attribute) => "&#xA;",
		b'\r' => "&#xD;",
		_ => return None,
	})
}

/// Returns an escaped value, borrowing strings that need no escaping.
pub fn value(text: &str, mode: Escape) -> Cow<'_, str> {
	let Some((i, entity)) = text
		.bytes()
		.enumerate()
		.find_map(|(i, byte)| Some((i, replacement(byte, mode)?)))
	else {
		return Cow::Borrowed(text);
	};
	let mut out = String::with_capacity(text.len() + entity.len() - 1);
	out.push_str(&text[..i]);
	out.push_str(entity);
	escape(&mut out, &text[i + 1..], mode);
	Cow::Owned(out)
}

/// A formatting sink for escaped XML values.
pub struct Escaped<'a>(pub &'a mut String, pub Escape);

impl fmt::Write for Escaped<'_> {
	fn write_str(&mut self, value: &str) -> fmt::Result {
		escape(self.0, value, self.1);
		Ok(())
	}
}

/// Whitespace used for one level of indentation.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Indent {
	/// Compact serialization.
	#[default]
	None,
	/// A fixed number of spaces per level.
	Spaces(u8),
	/// One tab per level.
	Tabs,
}

impl Indent {
	fn append(self, out: &mut String, depth: usize) {
		match self {
			Self::None => {},
			Self::Spaces(width) => out.extend(std::iter::repeat_n(' ', usize::from(width) * depth)),
			Self::Tabs => out.extend(std::iter::repeat_n('\t', depth)),
		}
	}
}

/// Writes trusted XML names and escaped values into one string. Start tags
/// remain open for attributes until [`Self::enter`] or [`Self::empty`].
#[derive(Default)]
pub struct Writer {
	out:               String,
	indent:            Indent,
	attributes_indent: Indent,
	depth:             usize,
}

impl Writer {
	/// Creates an empty writer with independent element and attribute
	/// indentation.
	pub const fn new(indent: Indent, attributes_indent: Indent) -> Self {
		Self { out: String::new(), indent, attributes_indent, depth: 0 }
	}

	/// Returns the serialized XML.
	pub fn finish(self) -> String {
		self.out
	}

	/// Writes the opening part of a start tag.
	pub fn start(&mut self, name: &str) {
		if self.indent != Indent::None && !self.out.is_empty() {
			self.out.push('\n');
			self.indent.append(&mut self.out, self.depth);
		}
		self.out.push('<');
		self.out.push_str(name);
	}

	/// Closes a start tag and enters the element's content.
	pub fn enter(&mut self) {
		self.out.push('>');
		self.depth += 1;
	}

	/// Closes an element previously entered by the writer. If no element is
	/// open, leaves the output unchanged rather than writing a stray end tag.
	pub fn end(&mut self, name: &str) {
		if self.depth == 0 {
			return;
		}
		self.depth -= 1;
		if self.indent != Indent::None {
			self.out.push('\n');
			self.indent.append(&mut self.out, self.depth);
		}
		self.out.push_str("</");
		self.out.push_str(name);
		self.out.push('>');
	}

	/// Closes a start tag as an empty element.
	pub fn empty(&mut self) {
		self.out.push_str("/>");
	}

	/// Starts a double-quoted attribute for direct serialization of its value.
	pub fn attribute(&mut self, name: &str) {
		if self.indent == Indent::None || self.attributes_indent == Indent::None {
			self.out.push(' ');
		} else {
			self.out.push('\n');
			self.indent.append(&mut self.out, self.depth);
			self.attributes_indent.append(&mut self.out, 1);
		}
		self.out.push_str(name);
		self.out.push_str("=\"");
	}

	/// Writes an escaped double-quoted attribute.
	pub fn attr(&mut self, name: &str, value: &str) {
		self.attribute(name);
		escape(&mut self.out, value, Escape::Attribute);
		self.out.push('"');
	}

	/// Writes escaped element text. Use compact mode for mixed content.
	pub fn text(&mut self, value: &str) {
		escape(&mut self.out, value, Escape::Text);
	}

	/// Accesses the buffer for declarations and already XML-safe fragments.
	pub fn raw_mut(&mut self) -> &mut String {
		&mut self.out
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::Document;

	#[test]
	fn attribute_and_text_round_trip_through_xml_normalization() {
		let input = "é\t\n\r<&>\"'&amp;]]>";
		let mut writer = Writer::default();
		writer.start("data");
		writer.attr("value", input);
		writer.enter();
		writer.text(input);
		writer.end("data");
		let output = writer.finish();
		let doc = Document::parse(&output).unwrap();
		assert_eq!(doc.root_element().attribute("value"), Some(input));
		assert_eq!(doc.root_element().text(), Some(input));
	}

	#[test]
	fn unmatched_ends_leave_a_balanced_document() {
		for indent in [Indent::None, Indent::Tabs, Indent::Spaces(2)] {
			let mut writer = Writer::new(indent, Indent::None);
			writer.end("stray");
			writer.start("root");
			writer.enter();
			writer.start("child");
			writer.empty();
			writer.end("root");
			writer.end("root");

			let output = writer.finish();
			let doc = Document::parse(&output).unwrap();
			let root = doc.root_element();
			assert!(root.has_tag_name("root"));
			assert!(root.children().any(|node| node.has_tag_name("child")));
		}
	}

	#[test]
	fn child_text_preserves_order_across_non_text_nodes() {
		let doc =
			Document::parse("<value>a<!-- skip --><![CDATA[b&]]><nested>x</nested>c</value>").unwrap();
		assert_eq!(doc.root_element().child_text(), "ab&c");
	}
}
