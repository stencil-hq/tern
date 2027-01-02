//! Answers to the program's queries and the state they report: primary and
//! secondary device attributes, version and status reports, mode reports,
//! window sizes, the title stack, DECRQSS, the keyboard protocol's flag stack
//! and the multiple-cursors protocol.

use stencil_color::Rgb8;

use super::{ExtraCursorColor, Screen};
use crate::{
	cell::{Attrs, Color, Pen, Underline},
	parser::Params,
};

/// The kitty version reported by DA2 and XTVERSION so that programs detect
/// features by version, and by `XTGETTCAP`'s `kitty-query-version`
/// (`screen::dcs`).
pub(super) const KITTY_VERSION: (u32, u32, u32) = (0, 48, 2);
/// `version[0] + 4000`: vim turns SGR mouse mode on for high primary versions.
const PRIMARY_VERSION: u32 = KITTY_VERSION.0 + 4000;
/// `version[1]`.
const SECONDARY_VERSION: u32 = KITTY_VERSION.1;

/// Most title stack entries kept; pushing onto a full stack drops the oldest
/// entry.
const TITLE_STACK: usize = 10;

/// One extra cursor of the multiple-cursors protocol, as
/// [`Screen::extra_cursors`] reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtraCursor {
	/// The shape: `29` follows the main cursor's shape, otherwise `1` block,
	/// `2` beam or `3` underline.
	pub shape: u8,
	/// Grid row (0-based).
	pub row:   u16,
	/// Grid column (0-based).
	pub col:   u16,
}

/// Appends `val` as an SGR color parameter (`color_as_sgr`): nothing for the
/// default color, `30`/`90`-style codes for the first 16 palette entries and
/// the `38:5:n` / `38:2:r:g:b` forms otherwise. `simple` and `aix` are 0 for
/// colors that have no simple form (the underline color).
fn push_color_sgr(out: &mut String, val: Color, simple: u32, aix: u32, complex: u32) {
	use std::fmt::Write as _;
	match val {
		Color::Default => {},
		Color::Indexed(index) => {
			if index < 16 && simple != 0 {
				let code = if index < 8 {
					simple + u32::from(index)
				} else {
					aix + u32::from(index) - 8
				};
				let _ = write!(out, "{code};");
			} else {
				let _ = write!(out, "{complex}:5:{index};");
			}
		},
		Color::Rgb(Rgb8([r, g, b])) => {
			let _ = write!(out, "{complex}:2:{r}:{g}:{b};");
		},
	}
}

/// The SGR string of a pen against the default pen, for DECRQSS `m`.
fn pen_as_sgr(pen: &Pen) -> String {
	let mut out = String::new();
	let (bold, dim) = (pen.attrs.contains(Attrs::BOLD), pen.attrs.contains(Attrs::DIM));
	if bold || dim {
		if bold && dim {
			out.push_str("1;2;");
		} else {
			out.push_str("22;");
			out.push_str(if bold { "1;" } else { "2;" });
		}
	}
	if pen.attrs.contains(Attrs::ITALIC) {
		out.push_str("3;");
	}
	if pen.attrs.contains(Attrs::INVERSE) {
		out.push_str("7;");
	}
	if pen.attrs.contains(Attrs::STRIKE) {
		out.push_str("9;");
	}
	if pen.attrs.contains(Attrs::BLINK) {
		out.push_str("5;");
	}
	push_color_sgr(&mut out, pen.fg, 30, 90, 38);
	push_color_sgr(&mut out, pen.bg, 40, 100, 48);
	push_color_sgr(&mut out, pen.underline_color, 0, 0, 58);
	match pen.underline {
		Underline::None => {},
		Underline::Straight => out.push_str("4;"),
		Underline::Double => out.push_str("4:2;"),
		Underline::Curly => out.push_str("4:3;"),
		Underline::Dotted => out.push_str("4:4"),
		Underline::Dashed => out.push_str("4:5"),
	}
	if out.ends_with(';') {
		out.pop();
	}
	out
}

impl Screen {
	/// The extra cursors set with `CSI > … q`, sorted by cell.
	#[must_use]
	pub fn extra_cursors(&self) -> Vec<ExtraCursor> {
		self
			.look
			.extra_cursors
			.iter()
			.map(|&(shape, cell)| ExtraCursor {
				shape: if shape == 4 { 29 } else { shape },
				row:   (cell / self.cols as u32) as u16,
				col:   (cell % self.cols as u32) as u16,
			})
			.collect()
	}

	/// The extra cursors' colors: `[0]` the text under one (`CSI > 30 … q`),
	/// `[1]` the cursor itself (`CSI > 40 … q`).
	#[must_use]
	pub const fn extra_cursor_colors(&self) -> [ExtraCursorColor; 2] {
		self.look.extra_cursor_color
	}

	/// DA1/DA2 (`CSI c` / `CSI > c`), answered through the embedder for DA1.
	pub(super) fn report_device_attributes(&mut self, mode: u32, leader: Option<u8>) {
		if mode != 0 {
			return;
		}
		match leader {
			None => {
				let mut reply = b"\x1b[?62;".to_vec();
				if self.config.clipboard.write_clipboard {
					reply.extend_from_slice(b"52;");
				}
				reply.push(b'c');
				self.replies.extend_from_slice(&reply);
			},
			Some(b'>') => {
				let reply = format!("\x1b[>1;{PRIMARY_VERSION};{SECONDARY_VERSION}c");
				self.replies.extend_from_slice(reply.as_bytes());
			},
			_ => {},
		}
	}

	/// XTVERSION (`CSI > q`): `screen_xtversion`.
	pub(super) fn report_version(&mut self, mode: u32) {
		if mode == 0 {
			let reply = format!(
				"\x1bP>|kitty({}.{}.{})\x1b\\",
				KITTY_VERSION.0, KITTY_VERSION.1, KITTY_VERSION.2
			);
			self.replies.extend_from_slice(reply.as_bytes());
		}
	}

	/// DSR (`CSI n`, `CSI ? n`): `report_device_status`.
	pub(super) fn report_device_status(&mut self, which: u32, private: bool) {
		match which {
			5 => self.replies.extend_from_slice(b"\x1b[0n"),
			6 => {
				let (mut row, mut col) = (self.cursor.row, self.cursor_x());
				if col >= self.cols {
					if row + 1 < self.rows {
						col = 0;
						row += 1;
					} else {
						col -= 1;
					}
				}
				if self.modes.origin {
					row = row.saturating_sub(self.vt.top);
				}
				let reply = format!("\x1b[{}{};{}R", if private { "?" } else { "" }, row + 1, col + 1);
				self.replies.extend_from_slice(reply.as_bytes());
			},
			996 if private => self.report_color_scheme(),
			998 if private => self.report_visibility(),
			_ => {},
		}
	}

	/// DECRQM (`CSI Ps $ p`, `CSI ? Ps $ p`): `report_mode_status`. Answers
	/// `0` for every mode kitty does not know about.
	pub(super) fn report_mode_status(&mut self, which: u32, private: bool) {
		let status = self.mode_status(which, private);
		let reply = format!("\x1b[{}{which};{status}$y", if private { "?" } else { "" });
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// The DECRQM status of a mode: 1 set, 2 reset, 0 unknown.
	fn mode_status(&self, which: u32, private: bool) -> u8 {
		use crate::mouse::{MouseEncoding, MouseTracking};
		let set = |on: bool| if on { 1 } else { 2 };
		if private {
			match which {
				1 => set(self.modes.app_cursor),
				5 => set(self.modes.reverse_video),
				6 => set(self.modes.origin),
				7 => set(self.modes.autowrap),
				8 => set(self.modes.auto_repeat),
				25 => set(self.modes.show_cursor),
				1000 => set(self.modes.mouse_tracking == MouseTracking::Normal),
				1002 => set(self.modes.mouse_tracking == MouseTracking::Button),
				1003 => set(self.modes.mouse_tracking == MouseTracking::Any),
				1004 => set(self.modes.focus_events),
				1005 => set(self.modes.mouse_encoding == MouseEncoding::Utf8),
				1006 => set(self.modes.mouse_encoding == MouseEncoding::Sgr),
				1016 => set(self.modes.mouse_encoding == MouseEncoding::SgrPixel),
				1049 => set(self.alt_screen()),
				2004 => set(self.modes.bracketed_paste),
				2026 => set(self.modes.synchronized),
				2031 => set(self.modes.color_scheme),
				2033 => set(self.modes.visibility),
				2048 => set(self.modes.inband_resize),
				5522 => set(self.modes.paste_events),
				7502 => set(self.modes.pointer_capture),
				_ => 0,
			}
		} else {
			match which {
				4 => set(self.modes.insert),
				20 => set(self.modes.newline),
				_ => 0,
			}
		}
	}

	/// `CSI 14/16/18 t`: the text area, cell or window size in pixels
	/// (`screen_report_size`).
	pub(super) fn report_size(&mut self, which: u32, modifier: u32) {
		let (code, width, height) = match which {
			14 => {
				let (width, height) = self.text_area_px();
				(4, width, height)
			},
			16 => (6, self.cell_px.width, self.cell_px.height),
			18 => (8, self.cols as u32, self.rows as u32),
			_ => return,
		};
		let _ = modifier;
		let reply = format!("\x1b[{code};{height};{width}t");
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// `CSI 22/23 t`: pushes or pops the title stack (with the icon extension
	/// xterm documents).
	pub(super) fn manipulate_title_stack(&mut self, op: u32, which: u32) {
		let (title, icon) = match which {
			0 => (true, true),
			1 => (false, true),
			2 => (true, false),
			_ => return,
		};
		if op == 22
			&& ((title && !self.titles.title.is_empty())
				|| (icon && !self.titles.icon_title.is_empty()))
		{
			if self.titles.title_stack.len() == TITLE_STACK {
				self.titles.title_stack.remove(0);
			}
			self
				.titles
				.title_stack
				.push((self.titles.icon_title.clone(), self.titles.title.clone()));
		} else if op == 23
			&& let Some((pushed_icon, pushed_title)) = self.titles.title_stack.pop()
		{
			if title {
				self.titles.title = pushed_title;
			}
			if icon {
				self.titles.icon_title = pushed_icon;
			}
		}
	}

	/// `CSI ? u`: the keyboard protocol flags in force.
	pub(super) fn report_key_flags(&mut self) {
		let reply = self.vt.key_flags[usize::from(self.alt_screen())].report();
		self.replies.extend_from_slice(&reply);
	}

	/// `CSI = flags ; mode u`: sets the keyboard flags of the active screen.
	pub(super) fn set_key_flags(&mut self, flags: u32, mode: u32) {
		let flags = u8::try_from(flags & 0x7f).unwrap_or(0);
		let mode = u8::try_from(mode.min(u32::from(u8::MAX))).unwrap_or(1);
		self.vt.key_flags[usize::from(self.alt_screen())].set(flags, mode);
	}

	/// `CSI > flags u`: pushes flags onto the active screen's stack.
	pub(super) fn push_key_flags(&mut self, flags: u32) {
		let flags = u8::try_from(flags & 0x7f).unwrap_or(0);
		self.vt.key_flags[usize::from(self.alt_screen())].push(flags);
	}

	/// `CSI < count u`: pops entries off the active screen's stack.
	pub(super) fn pop_key_flags(&mut self, count: u32) {
		self.vt.key_flags[usize::from(self.alt_screen())].pop(count);
	}

	/// DECRQSS (`DCS $ q …`): the reply for one query
	/// (`screen_request_capabilities` with `$`).
	pub(super) fn decrqss(&mut self, query: &[u8]) {
		let body = match query {
			b" q" => {
				let shape = if self.look.cursor_shape_set {
					match (self.look.cursor_shape, self.modes.cursor_blink) {
						(super::CursorShape::Block, true) => 0,
						(super::CursorShape::Block, false) => 2,
						(super::CursorShape::Underline, true) => 3,
						(super::CursorShape::Underline, false) => 4,
						(super::CursorShape::Beam, true) => 5,
						(super::CursorShape::Beam, false) => 6,
					}
				} else {
					1
				};
				format!("1$r{shape} q")
			},
			b"m" => {
				let sgr = pen_as_sgr(&self.cursor.style.pen());
				if sgr.is_empty() {
					"1$rm".to_owned()
				} else {
					format!("1$r0;{sgr}m")
				}
			},
			b"r" => format!("1$r{};{}r", self.vt.top + 1, self.vt.bottom + 1),
			b"*x" => format!("1$r{}*x", u8::from(self.modes.decsace)),
			_ => "0$r".to_owned(),
		};
		self.replies.extend_from_slice(b"\x1bP");
		self.replies.extend_from_slice(body.as_bytes());
		self.replies.extend_from_slice(b"\x1b\\");
	}

	/// `CSI > … SP q`: the multiple-cursors protocol.
	pub(super) fn multi_cursor(&mut self, params: &Params) {
		if params.is_empty() {
			self
				.replies
				.extend_from_slice(b"\x1b[>1;2;3;29;30;40;100;101 q");
			return;
		}
		let op = params.get(0);
		if params.len() == 1 {
			match op {
				100 => self.report_extra_cursors(),
				101 => self.report_extra_cursor_colors(),
				_ => {},
			}
			return;
		}
		for group in params.iter().skip(1) {
			self.multi_cursor_group(op, group);
		}
	}

	/// One `SHAPE;CO-ORD TYPE:CO-ORDINATES` group of the multiple-cursors
	/// protocol.
	fn multi_cursor_group(&mut self, op: u32, group: &[u32]) {
		if op == 30 || op == 40 {
			let slot = usize::from(op == 40);
			self.look.extra_cursor_color[slot] = match group.first().copied().unwrap_or(0) {
				0 => ExtraCursorColor::None,
				1 => ExtraCursorColor::Special,
				2 if group.len() > 3 => {
					ExtraCursorColor::Rgb(Rgb8::new(group[1] as u8, group[2] as u8, group[3] as u8))
				},
				5 if group.len() > 1 => ExtraCursorColor::Indexed(group[1] as u8),
				_ => return,
			};
			return;
		}
		let shape = match op {
			29 => 4,
			0..=3 => op as u8,
			_ => return,
		};
		let Some(&kind) = group.first() else {
			return;
		};
		let coords = &group[1..];
		match kind {
			0 => self.set_extra_cursors(shape, Some((self.cursor.row, self.cursor.col))),
			2 => {
				for pair in coords.as_chunks::<2>().0 {
					let (row, col) = (pair[0].max(1) as usize - 1, pair[1].max(1) as usize - 1);
					if shape != 0 && (row >= self.rows || col >= self.cols) {
						continue;
					}
					self.set_extra_cursors(shape, Some((row, col)));
				}
			},
			4 => self.multi_cursor_rectangles(shape, coords),
			_ => {},
		}
	}

	/// Adds, replaces or removes one extra cursor.
	fn set_extra_cursors(&mut self, shape: u8, cell: Option<(usize, usize)>) {
		let Some((row, col)) = cell else {
			return;
		};
		let cell = row as u32 * self.cols as u32 + col as u32;
		let existing = self.look.extra_cursors.iter().position(|&(_, c)| c == cell);
		match (shape, existing) {
			(0, Some(index)) => {
				self.look.extra_cursors.remove(index);
			},
			(0, None) => {},
			(_, Some(index)) => self.look.extra_cursors[index].0 = shape,
			(_, None) => {
				let index = self.look.extra_cursors.partition_point(|&(_, c)| c < cell);
				self.look.extra_cursors.insert(index, (shape, cell));
			},
		}
	}

	/// The `CO-ORD TYPE 4` rectangles of the multiple-cursors protocol.
	fn multi_cursor_rectangles(&mut self, shape: u8, coords: &[u32]) {
		if coords.len() < 4 {
			// The whole screen.
			for row in 0..self.rows {
				for col in 0..self.cols {
					self.set_extra_cursors(shape, Some((row, col)));
				}
			}
			return;
		}
		self.look.extra_cursors.retain(|&(_, cell)| {
			let (row, col) = (cell / self.cols as u32, cell % self.cols as u32);
			!coords.as_chunks::<4>().0.iter().any(|r| {
				let (top, left) = (r[0].max(1) - 1, r[1].max(1) - 1);
				let bottom = r[2].saturating_sub(1).min(self.rows as u32 - 1);
				let right = r[3].saturating_sub(1).min(self.cols as u32 - 1);
				top <= row && row <= bottom && left <= col && col <= right
			})
		});
		if shape == 0 {
			return;
		}
		let mut additions = Vec::new();
		for r in coords.as_chunks::<4>().0 {
			let (top, left) = (r[0].max(1) as usize - 1, r[1].max(1) as usize - 1);
			let bottom = (r[2] as usize).saturating_sub(1).min(self.rows - 1);
			let right = (r[3] as usize).saturating_sub(1).min(self.cols - 1);
			if right < left || bottom < top {
				continue;
			}
			for row in top..=bottom {
				for col in left..=right {
					additions.push((shape, row as u32 * self.cols as u32 + col as u32));
				}
			}
		}
		for (shape, cell) in additions {
			let existing = self.look.extra_cursors.iter().position(|&(_, c)| c == cell);
			if let Some(index) = existing {
				self.look.extra_cursors[index].0 = shape;
			} else {
				let index = self.look.extra_cursors.partition_point(|&(_, c)| c < cell);
				self.look.extra_cursors.insert(index, (shape, cell));
			}
		}
	}

	/// `CSI > 100 q`: the extra cursors as one escape code.
	fn report_extra_cursors(&mut self) {
		use std::fmt::Write as _;
		let mut reply = String::from("\x1b[>100;");
		for entry in self.extra_cursors() {
			let _ =
				write!(reply, "{}:2:{}:{};", entry.shape, entry.row as u32 + 1, entry.col as u32 + 1);
		}
		if reply.ends_with(';') {
			reply.pop();
		}
		reply.push_str(" q");
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// `CSI > 101 q`: the extra cursors' colors as one escape code.
	fn report_extra_cursor_colors(&mut self) {
		fn spec(out: &mut String, color: ExtraCursorColor) {
			use std::fmt::Write as _;
			match color {
				ExtraCursorColor::None => out.push('0'),
				ExtraCursorColor::Special => out.push('1'),
				ExtraCursorColor::Rgb(Rgb8([r, g, b])) => {
					let _ = write!(out, "2:{r}:{g}:{b}");
				},
				ExtraCursorColor::Indexed(index) => {
					let _ = write!(out, "5:{index}");
				},
			}
		}
		let mut reply = String::from("\x1b[>101;30:");
		spec(&mut reply, self.look.extra_cursor_color[0]);
		reply.push_str(";40:");
		spec(&mut reply, self.look.extra_cursor_color[1]);
		reply.push_str(" q");
		self.replies.extend_from_slice(reply.as_bytes());
	}

	/// The report DSR `? 998 n` and mode ?2033 answer with
	/// (`send_visibility_report`): only a hidden window reports `2`.
	pub(super) fn report_visibility(&mut self) {
		let reply = if self.visibility() {
			b"\x1b[?999;1n".as_slice()
		} else {
			b"\x1b[?999;2n".as_slice()
		};
		self.replies.extend_from_slice(reply);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::Screen;

	fn replies(screen: &mut Screen, input: &str) -> Vec<u8> {
		screen.feed(input.as_bytes());
		screen.take_replies()
	}

	#[test]
	fn device_attributes() {
		let mut s = Screen::new(80, 24);
		assert_eq!(replies(&mut s, "\x1b[c\x1b[0c"), b"\x1b[?62;52;c\x1b[?62;52;c");
		assert_eq!(replies(&mut s, "\x1b[>c"), b"\x1b[>1;4000;48c");
		assert_eq!(replies(&mut s, "\x1b[>0q"), b"\x1bP>|kitty(0.48.2)\x1b\\");
		assert_eq!(replies(&mut s, "\x1b[1c"), b"");
	}

	#[test]
	fn cursor_position_report() {
		let mut s = Screen::new(10, 5);
		assert_eq!(replies(&mut s, "\x1b[3;4H\x1b[6n"), b"\x1b[3;4R");
		assert_eq!(replies(&mut s, "\x1b[?6n"), b"\x1b[?3;4R");
		s.feed(b"\x1b[2;4r\x1b[2;1H");
		assert_eq!(replies(&mut s, "\x1b[6n"), b"\x1b[2;1R");
		s.feed(b"\x1b[?6h");
		assert_eq!(replies(&mut s, "\x1b[6n"), b"\x1b[1;1R");
	}

	#[test]
	fn cursor_position_with_pending_wrap() {
		// At the right margin kitty reports the first column of the next row.
		let mut s = Screen::new(5, 3);
		s.feed(b"abcde");
		assert_eq!(replies(&mut s, "\x1b[6n"), b"\x1b[2;1R");
		// On the last row there is no next row, so it reports the last
		// column instead.
		let mut s = Screen::new(5, 3);
		s.feed(b"\x1b[3;1Habcde");
		assert_eq!(replies(&mut s, "\x1b[6n"), b"\x1b[3;5R");
	}

	#[test]
	fn pointer_capture_is_reported_and_needs_every_motion_in_pixels() {
		let mut s = Screen::new(10, 2);
		assert_eq!(replies(&mut s, "\x1b[?7502$p"), b"\x1b[?7502;2$y");
		assert_eq!(replies(&mut s, "\x1b[?7502h\x1b[?7502$p"), b"\x1b[?7502;1$y");
		assert!(!s.pointer_capture());
		let _ = replies(&mut s, "\x1b[?1002h\x1b[?1016h");
		assert!(!s.pointer_capture(), "only motion with a button down");
		let _ = replies(&mut s, "\x1b[?1003h\x1b[?1006h");
		assert!(!s.pointer_capture(), "in cells");
		let _ = replies(&mut s, "\x1b[?1016h");
		assert!(s.pointer_capture());

		// The mode off and on again keeps what the user allowed; mouse
		// reporting off ends it, however it goes.
		s.allow_pointer(true);
		let _ = replies(&mut s, "\x1b[?7502l\x1b[?7502h");
		assert!(s.wants_pointer());
		let _ = replies(&mut s, "\x1b[?1003l\x1b[?1003h");
		assert!(!s.wants_pointer());
		let _ = replies(&mut s, "\x1b[?1003l\x1b[?s\x1b[?1003h");
		s.allow_pointer(true);
		let _ = replies(&mut s, "\x1b[?r\x1b[?1003h\x1b[?1016h");
		assert!(!s.wants_pointer(), "restored to none");
	}

	#[test]
	fn mode_reports() {
		let mut s = Screen::new(80, 24);
		assert_eq!(replies(&mut s, "\x1b[?1$p"), b"\x1b[?1;2$y");
		assert_eq!(replies(&mut s, "\x1b[?1h\x1b[?1$p"), b"\x1b[?1;1$y");
		assert_eq!(replies(&mut s, "\x1b[4$p\x1b[20$p"), b"\x1b[4;2$y\x1b[20;2$y");
		assert_eq!(replies(&mut s, "\x1b[4h\x1b[4$p"), b"\x1b[4;1$y");
		assert_eq!(replies(&mut s, "\x1b[?12$p\x1b[?4$p"), b"\x1b[?12;0$y\x1b[?4;0$y");
		assert_eq!(replies(&mut s, "\x1b[?1049h\x1b[?1049$p"), b"\x1b[?1049;1$y");
		assert_eq!(replies(&mut s, "\x1b[?1049l\x1b[?1049$p"), b"\x1b[?1049;2$y");
		assert_eq!(
			replies(&mut s, "\x1b[?1002h\x1b[?1002$p\x1b[?1000$p"),
			b"\x1b[?1002;1$y\x1b[?1000;2$y"
		);
		assert_eq!(replies(&mut s, "\x1b[?1006h\x1b[?1006$p"), b"\x1b[?1006;1$y");
	}

	#[test]
	fn size_reports() {
		let mut s = Screen::new(20, 10);
		s.set_cell_size(crate::graphics::CellSize { width: 8, height: 16 });
		assert_eq!(replies(&mut s, "\x1b[14t"), b"\x1b[4;160;160t");
		assert_eq!(replies(&mut s, "\x1b[16t"), b"\x1b[6;16;8t");
		assert_eq!(replies(&mut s, "\x1b[18t"), b"\x1b[8;10;20t");
		assert_eq!(replies(&mut s, "\x1b[4t\x1b[8t"), b"");
	}

	#[test]
	fn inband_resize_reports_the_text_area() {
		let mut s = Screen::new(111, 33);
		s.set_cell_size(crate::graphics::CellSize { width: 8, height: 16 });
		// Rows, columns, then the text area's height and width in pixels (the
		// pty's window size), not one cell's: SGR-pixel mouse reports divide
		// by them.
		assert_eq!(replies(&mut s, "\x1b[?2048h"), b"\x1b[48;33;111;528;888t");
		s.resize(80, 24);
		s.send_inband_resize();
		assert_eq!(s.take_replies(), b"\x1b[48;24;80;384;640t");
	}

	#[test]
	fn title_stack() {
		let mut s = Screen::new(10, 3);
		s.feed(b"\x1b]2;one\x07\x1b[22;0t\x1b]2;two\x07");
		assert_eq!(s.title(), "two");
		s.feed(b"\x1b[23;0t");
		assert_eq!(s.title(), "one");
		// Popping an empty stack does nothing.
		s.feed(b"\x1b[23;0t");
		assert_eq!(s.title(), "one");
		// Pushing without a title does nothing.
		let mut s = Screen::new(10, 3);
		s.feed(b"\x1b[22;2t\x1b]2;later\x07\x1b[23;2t");
		assert_eq!(s.title(), "later");
		// The stack keeps at most ten entries, dropping the oldest.
		let mut s = Screen::new(10, 3);
		for i in 0..12 {
			s.feed(format!("\x1b]2;t{i}\x07\x1b[22;2t").as_bytes());
		}
		for _ in 0..10 {
			s.feed(b"\x1b[23;2t");
		}
		assert_eq!(s.title(), "t2", "the two oldest entries were dropped");
	}

	#[test]
	fn key_flag_stack() {
		let mut s = Screen::new(80, 24);
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?0u");
		s.feed(b"\x1b[=9u");
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?9u");
		s.feed(b"\x1b[=3;2u");
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?11u");
		s.feed(b"\x1b[=6;3u");
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?9u");
		s.feed(b"\x1b[>3u\x1b[=15u\x1b[>2u\x1b[<u");
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?15u");
		for _ in 0..10 {
			s.feed(b"\x1b[<u");
		}
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?0u");
		// The alternate screen has its own stack.
		s.feed(b"\x1b[=5u\x1b[?1049h");
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?0u");
		s.feed(b"\x1b[?1049l");
		assert_eq!(replies(&mut s, "\x1b[?u"), b"\x1b[?5u");
	}

	#[test]
	fn decrqss() {
		let mut s = Screen::new(80, 24);
		assert_eq!(replies(&mut s, "\x1bP$q q\x1b\\"), b"\x1bP1$r1 q\x1b\\");
		assert_eq!(replies(&mut s, "\x1bP$qm\x1b\\"), b"\x1bP1$rm\x1b\\");
		assert_eq!(replies(&mut s, "\x1bP$qr\x1b\\"), b"\x1bP1$r1;24r\x1b\\");
		assert_eq!(replies(&mut s, "\x1bP$q*x\x1b\\"), b"\x1bP1$r0*x\x1b\\");
		assert_eq!(replies(&mut s, "\x1bP$q\x1b\\"), b"\x1bP0$r\x1b\\");
		s.feed(b"\x1b[3;7r\x1b[2 q");
		assert_eq!(replies(&mut s, "\x1bP$qr\x1b\\"), b"\x1bP1$r3;7r\x1b\\");
		assert_eq!(replies(&mut s, "\x1bP$q q\x1b\\"), b"\x1bP1$r2 q\x1b\\");
		s.feed(b"\x1b[1;31;4:3;58:5:20m");
		assert_eq!(replies(&mut s, "\x1bP$qm\x1b\\"), b"\x1bP1$r0;22;1;31;58:5:20;4:3m\x1b\\");
		s.feed(b"\x1b[2*x");
		assert_eq!(replies(&mut s, "\x1bP$q*x\x1b\\"), b"\x1bP1$r1*x\x1b\\");
	}

	#[test]
	fn extra_cursors() {
		let mut s = Screen::new(10, 5);
		assert_eq!(replies(&mut s, "\x1b[> q"), b"\x1b[>1;2;3;29;30;40;100;101 q");
		assert_eq!(replies(&mut s, "\x1b[>100 q"), b"\x1b[>100 q");
		s.feed(b"\x1b[>1;4 q");
		assert_eq!(
			s.extra_cursors(),
			(0..5)
				.flat_map(|row| (0..10).map(move |col| (row, col)))
				.map(|(row, col)| ExtraCursor { shape: 1, row, col })
				.collect::<Vec<_>>()
		);
		use std::fmt::Write as _;
		let mut expected = String::from("\x1b[>100;");
		for row in 1..=5 {
			for col in 1..=10 {
				let _ = write!(expected, "1:2:{row}:{col};");
			}
		}
		expected.pop();
		expected.push_str(" q");
		assert_eq!(replies(&mut s, "\x1b[>100 q"), expected.as_bytes());
		s.feed(b"\x1b[>0;4 q");
		assert!(s.extra_cursors().is_empty());
		s.feed(b"\x1b[>2;2:3:4 q");
		assert_eq!(s.extra_cursors(), [ExtraCursor { shape: 2, row: 2, col: 3 }]);
		assert_eq!(replies(&mut s, "\x1b[>100 q"), b"\x1b[>100;2:2:3:4 q");
		s.feed(b"\x1b[>0;2:3:4 q");
		assert!(s.extra_cursors().is_empty());
		// Colors.
		assert_eq!(replies(&mut s, "\x1b[>101 q"), b"\x1b[>101;30:0;40:0 q");
		s.feed(b"\x1b[>40;2:1:2:3 q\x1b[>30;5:13 q");
		assert_eq!(replies(&mut s, "\x1b[>101 q"), b"\x1b[>101;30:5:13;40:2:1:2:3 q");
		s.feed(b"\x1b[>40;0 q\x1b[>30;1 q");
		assert_eq!(replies(&mut s, "\x1b[>101 q"), b"\x1b[>101;30:1;40:0 q");
	}

	#[test]
	fn visibility_reports() {
		let mut s = Screen::new(80, 24);
		assert_eq!(replies(&mut s, "\x1b[?2033$p"), b"\x1b[?2033;2$y");
		assert_eq!(replies(&mut s, "\x1b[?998n"), b"\x1b[?999;1n");
		assert_eq!(replies(&mut s, "\x1b[?2033h\x1b[?2033$p"), b"\x1b[?999;1n\x1b[?2033;1$y");
		s.set_visibility(false);
		assert_eq!(s.take_replies(), b"\x1b[?999;2n");
		assert_eq!(replies(&mut s, "\x1b[?998n"), b"\x1b[?999;2n");
		s.set_visibility(true);
		assert_eq!(s.take_replies(), b"\x1b[?999;1n");
		assert_eq!(replies(&mut s, "\x1b[?2033l\x1b[?2033$p"), b"\x1b[?2033;2$y");
	}
}
