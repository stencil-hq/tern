//! UAX #9 bidirectional text over grapheme clusters: the paragraph's
//! embedding levels (resolved by `unicode-bidi`, rules P to I), and the line
//! rules L1 (white space and separators back to the paragraph level) and L2
//! (reversing runs from the highest level down to the lowest odd one).
//!
//! A left-to-right paragraph without a right-to-left character never gets
//! here: [`base_level`] returns `None` and layout keeps its plain
//! left-to-right path.

use unicode_bidi::{BidiClass, Level};

/// Base direction of a paragraph (CSS `direction`, HTML `dir`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
	/// Left to right.
	#[default]
	Ltr,
	/// Right to left.
	Rtl,
	/// HTML `dir=auto`: the direction of the text's first strong character
	/// (left to right without one).
	Auto,
	/// CSS `unicode-bidi: bidi-override` left to right: logical order, every
	/// run shaped left to right (cell grids such as terminals).
	LtrOverride,
}

impl Direction {
	/// Whether a paragraph of `text` in this direction reads right to left
	/// (`Auto`: whether its first strong character is right to left), for
	/// mapping `text-align: start` / `end`.
	pub fn resolves_rtl(self, text: &str) -> bool {
		base_level(text, self).is_some_and(|level| level.is_rtl())
	}
}

/// Whether `text`'s first strong character reads right to left; `None`
/// when it has none.
pub fn first_strong_rtl(text: &str) -> Option<bool> {
	use unicode_bidi::BidiClass::{AL, L, R};
	text
		.chars()
		.find_map(|c| match unicode_bidi::bidi_class(c) {
			L => Some(false),
			R | AL => Some(true),
			_ => None,
		})
}

/// How rule L1 treats a cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reset {
	/// Keeps its resolved level.
	Keep,
	/// White space or isolate formatting: back to the paragraph level before
	/// a separator and at the line end.
	White,
	/// Segment or paragraph separator (tab, line break): always back to the
	/// paragraph level.
	Separator,
}

/// Whether original bidi class `class` is white space for rule L1 (white
/// space and isolate formatting characters).
pub const fn is_white(class: BidiClass) -> bool {
	matches!(
		class,
		BidiClass::WS | BidiClass::FSI | BidiClass::LRI | BidiClass::RLI | BidiClass::PDI
	)
}

/// Whether `text` holds a character that can open a right-to-left level in
/// a left-to-right paragraph: a right-to-left letter, an Arabic number, or a
/// right-to-left (or first-strong) embedding, override or isolate.
fn has_rtl(text: &str) -> bool {
	use BidiClass::{AL, AN, FSI, R, RLE, RLI, RLO};
	// Every such character is U+0590 or above, whose UTF-8 lead byte is 0xD6
	// or more (continuation bytes stay below): plain text skips the lookups.
	text.bytes().any(|b| b >= 0xd6)
		&& text.chars().any(|c| {
			c >= '\u{590}'
				&& matches!(unicode_bidi::bidi_class(c), R | AL | AN | RLE | RLO | RLI | FSI)
		})
}

/// The paragraph embedding level of `text` laid out in `direction`; `None`
/// when it lays out left to right as it is (no bidi work at all).
pub fn base_level(text: &str, direction: Direction) -> Option<Level> {
	match direction {
		Direction::Rtl => Some(Level::rtl()),
		Direction::LtrOverride => None,
		_ if !has_rtl(text) => None,
		Direction::Ltr => Some(Level::ltr()),
		Direction::Auto => {
			Some(if unicode_bidi::get_base_direction_full(text) == unicode_bidi::Direction::Rtl {
				Level::rtl()
			} else {
				Level::ltr()
			})
		},
	}
}

/// Rule L1 over one line's `levels` (logical order): separators, and the
/// white space before them or at the line's end, go back to paragraph level
/// `para`. `class(i)` classifies the line's `i`-th cluster.
pub fn reset(levels: &mut [u8], class: impl Fn(usize) -> Reset, para: u8) {
	let mut trailing = true;
	for (index, level) in levels.iter_mut().enumerate().rev() {
		match class(index) {
			Reset::Separator => {
				*level = para;
				trailing = true;
			},
			Reset::White if trailing => *level = para,
			Reset::White => {},
			Reset::Keep => trailing = false,
		}
	}
}

/// Rule L2: the visual order (left to right) of clusters at `levels`
/// (logical order) into `order`, as indices into `levels`.
pub fn visual_order(levels: &[u8], order: &mut Vec<u32>) {
	order.clear();
	order.extend(0..levels.len() as u32);
	let Some(lowest_odd) = levels.iter().copied().filter(|level| level % 2 == 1).min() else {
		// Even levels only: every reversal is undone by the next one down.
		return;
	};
	let highest = levels.iter().copied().max().unwrap_or(0);
	for level in (lowest_odd..=highest).rev() {
		let mut index = 0;
		while index < order.len() {
			if levels[order[index] as usize] < level {
				index += 1;
				continue;
			}
			let start = index;
			while index < order.len() && levels[order[index] as usize] >= level {
				index += 1;
			}
			order[start..index].reverse();
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn order(levels: &[u8]) -> Vec<u32> {
		let mut out = Vec::new();
		visual_order(levels, &mut out);
		out
	}

	#[test]
	fn reorders_right_to_left_runs_and_nested_left_to_right_ones() {
		// "ab CDE f" with CDE right to left in a left-to-right paragraph.
		assert_eq!(order(&[0, 0, 1, 1, 1, 0]), [0, 1, 4, 3, 2, 5]);
		// A right-to-left paragraph "ab CD e" holding a left-to-right "CD":
		// the paragraph reads right to left, "CD" stays in reading order.
		assert_eq!(order(&[1, 1, 2, 2, 1]), [4, 2, 3, 1, 0]);
		// Even levels only (a left-to-right embedding) change nothing.
		assert_eq!(order(&[0, 2, 2, 0]), [0, 1, 2, 3]);
		assert_eq!(order(&[]), [] as [u32; 0]);
	}

	#[test]
	fn line_end_white_space_and_separators_take_the_paragraph_level() {
		use Reset::{Keep, Separator, White};
		let classes = [Keep, White, Separator, Keep, White, White];
		let mut levels = [2, 2, 2, 2, 2, 2];
		reset(&mut levels, |i| classes[i], 1);
		// The space before the tab, the tab and the trailing spaces reset; the
		// letters and nothing else keep their level.
		assert_eq!(levels, [2, 1, 1, 2, 1, 1]);
		let mut inner = [1, 1, 1];
		reset(&mut inner, |i| [Keep, White, Keep][i], 0);
		assert_eq!(inner, [1, 1, 1], "white space between letters keeps its level");
	}

	#[test]
	fn plain_left_to_right_text_skips_bidi() {
		assert_eq!(base_level("Canvas 日本語 🙂", Direction::Ltr), None);
		assert_eq!(base_level("Canvas", Direction::Auto), None);
		assert_eq!(base_level("Canvas", Direction::Rtl), Some(Level::rtl()));
		assert_eq!(base_level("abc שלום", Direction::Ltr), Some(Level::ltr()));
		assert_eq!(base_level("مرحبا abc", Direction::Ltr), Some(Level::ltr()));
		assert_eq!(base_level("abc \u{202b}x", Direction::Ltr), Some(Level::ltr()));
		assert_eq!(base_level("abc שלום", Direction::LtrOverride), None);
	}

	#[test]
	fn auto_takes_the_first_strong_character() {
		assert_eq!(base_level("12 שלום abc", Direction::Auto), Some(Level::rtl()));
		assert_eq!(base_level("abc שלום", Direction::Auto), Some(Level::ltr()));
		assert_eq!(base_level("مرحبا", Direction::Auto), Some(Level::rtl()));
	}
}
