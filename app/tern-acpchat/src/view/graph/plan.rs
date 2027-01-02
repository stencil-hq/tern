//! Reads a table of numbers into a [`Plan`].
//!
//! A column counts as a measure when every cell in it is blank or leads with
//! a number of one unit ([`reading`]); identifiers, versions, dates and mixed
//! units are no numbers. A table that compares before and after in a unit per
//! row is read as the change of each row ([`changes`]), and one that would
//! lose most of its columns of numbers makes no chart.

use std::{borrow::Cow, iter};

use stencil_markdown::{Cell, Inline, plain};
use xutf::Text as _;

/// The fewest rows worth a chart.
const MIN_ROWS: usize = 3;
/// The most categories bars are drawn for.
const MAX_BARS: usize = 24;
/// The most points a line is drawn through.
const MAX_POINTS: usize = 200;
/// Maximum bytes examined for the leading quantity, not counting its remark.
const MAX_QUANTITY: usize = 128;
/// The widest cell shown with its note in parentheses.
const MAX_NOTED: usize = 20;

/// What a table's chart shows.
#[derive(Debug, PartialEq)]
pub struct Plan {
	/// The label column's header.
	pub axis:     String,
	/// Each row's label.
	pub labels:   Vec<String>,
	/// The labels run in a sequence (dates, steps, sizes): lines, not bars.
	pub ordered:  bool,
	/// The columns of numbers, a value per label.
	pub measures: Vec<Measure>,
}

/// A column of numbers.
#[derive(Debug, PartialEq)]
pub struct Measure {
	/// Its header.
	pub name:   String,
	/// What its values are of; values of one kind compare.
	pub kind:   String,
	/// Its values by row; `None` where the cell is blank.
	pub values: Vec<Option<Number>>,
}

impl Measure {
	/// Its numbers, blanks left out.
	pub fn numbers(&self) -> impl Iterator<Item = &Number> {
		self.values.iter().flatten()
	}

	/// The largest magnitude in it.
	pub fn peak(&self) -> f64 {
		self.numbers().map(|n| n.value.abs()).fold(0.0, f64::max)
	}
}

/// A number as a cell writes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Number {
	/// Its value in its kind's base unit (seconds, bytes).
	pub value: f64,
	/// The cell's own text, a long note in parentheses left out.
	pub text:  String,
	/// Its unit.
	pub unit:  Unit,
}

/// A unit of measure.
#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
	/// What it measures: `time`, `bytes`, `%`, a currency sign or the unit's
	/// own word; empty for a bare count.
	pub kind:  Cow<'static, str>,
	/// How many base units it is.
	pub scale: f64,
	/// It as written.
	pub text:  String,
}

impl Number {
	/// A change of `value` percent.
	fn percent(value: f64) -> Self {
		let decimals = usize::from(value.abs() < 10.0);
		let size = format!("{:.decimals$}", value.abs());
		let sign = match value {
			_ if size.trim_matches(['0', '.']).is_empty() => "",
			v if v < 0.0 => "−",
			_ => "+",
		};
		let unit = Unit { kind: Cow::Borrowed("%"), scale: 1.0, text: "%".to_owned() };
		Self { value, text: format!("{sign}{size}%"), unit }
	}

	/// It in the unit that `second`, written after it, gives for both:
	/// `93 / 250 GiB`, and in a `range` also `1–2k`.
	fn sharing(mut self, second: &Self, range: bool) -> Self {
		let unit = &second.unit;
		if !self.unit.text.is_empty() || unit.text.is_empty() || !range && unit.is_word() {
			return self;
		}
		let value = self.value * unit.scale;
		if unit.kind.is_empty() || unit.kind == self.unit.kind {
			// `900–1.2k` starts at 900.
			if range && value < second.value {
				self.value = value;
				self.unit.scale = unit.scale;
				self.unit.text.clone_from(&unit.text);
			}
		} else if self.unit.kind.is_empty() {
			self.value = value;
			self.unit = unit.clone();
		}
		self
	}
}

impl Unit {
	/// The unit of a bare count.
	const fn bare() -> Self {
		Self { kind: Cow::Borrowed(""), scale: 1.0, text: String::new() }
	}

	/// Whether it is no unit [`unit`] knows, only the word after the number.
	fn is_word(&self) -> bool {
		matches!(&self.kind, Cow::Owned(kind) if *kind == self.text)
	}
}

/// The plan of the table `head` over `rows`; `None` when its numbers make no
/// chart.
pub fn plan(head: &[Vec<Inline<'_>>], rows: &[Vec<Cell<'_>>]) -> Option<Plan> {
	let headers: Vec<String> = head.iter().map(|h| plain(h).trim().to_owned()).collect();
	let mut grid: Vec<Vec<Cow<'_, str>>> = rows
		.iter()
		.map(|row| {
			row.iter()
				.map(|cell| match cell {
					Cell::Inline(content) => plain(content),
					Cell::Severity { text, .. } => Cow::Borrowed(*text),
				})
				.collect()
		})
		.collect();
	// A leading row number labels nothing.
	let at = usize::from(headers.first().is_some_and(|h| is_ordinal(h)));
	let mut axis = Cow::Borrowed(headers.get(at)?.as_str());
	while grid
		.pop_if(|row| row.get(at).is_some_and(|l| is_total(l)))
		.is_some()
	{}
	if grid.len() < MIN_ROWS {
		return None;
	}
	let mut labels: Vec<String> = grid.iter().map(|row| cell(row, at).to_owned()).collect();
	if labels.iter().any(|l| is_blank(l)) {
		return None;
	}
	let mut start = at + 1;
	if !unique(&labels) {
		for (label, row) in labels.iter_mut().zip(&grid) {
			let detail = cell(row, start);
			if is_blank(detail) || reading(detail).is_some() {
				return None;
			}
			label.push_str(" / ");
			label.push_str(detail);
		}
		if !unique(&labels) {
			return None;
		}
		axis = Cow::Owned(format!("{axis} / {}", headers.get(start)?));
		start += 1;
	}
	let identifies = names_ids(&axis) || is_pr(&axis) && labels.iter().all(|l| pr_number(l));
	let sequence = if identifies || start > at + 1 {
		None
	} else {
		sequence(&labels)
	};
	// Loose numbers in front are a measure without a label.
	if sequence.is_none() && !identifies && labels.iter().all(|l| number(l).is_some()) {
		return None;
	}
	if labels.len()
		> if sequence.is_some() {
			MAX_POINTS
		} else {
			MAX_BARS
		} {
		return None;
	}
	// Rows of different things (`Metric | Value`) compare only by a unit.
	let mixed = is_any(&axis, &[
		"metric",
		"measure",
		"stat",
		"statistic",
		"property",
		"parameter",
		"setting",
		"config",
		"field",
		"key",
		"",
	]);
	let mut lost = 0;
	let mut found: Vec<(usize, Measure)> = Vec::new();
	for (column, name) in headers.iter().enumerate().skip(start) {
		match read(name, &grid, column) {
			Column::Measure(m) if mixed && sequence.is_none() && m.kind.is_empty() => {},
			Column::Measure(m) => found.push((column, m)),
			Column::Lost => lost += 1,
			Column::Other => {},
		}
	}
	let drawn = |found: &[(usize, Measure)], column| found.iter().any(|(c, _)| *c == column);
	if sequence.is_none()
		&& let Some((before, after)) = compared(&headers, start)
		&& !(drawn(&found, before) && drawn(&found, after))
	{
		let written = found
			.iter()
			.any(|(c, m)| m.kind == "%" && is_any(first_word(&headers[*c]), CHANGE));
		let change = if written {
			None
		} else {
			changes(&headers, &grid, before, after)
		};
		if written || change.is_some() {
			lost = 0;
			found.retain(|(c, _)| *c != before && *c != after);
			found.splice(0..0, change.map(|m| (before, m)));
		}
	}
	// What is left of a table that loses most of its numbers misleads.
	if found.is_empty()
		|| lost > found.len()
		|| sequence.is_none() && matches!(found.as_slice(), [(_, m)] if nearly_flat_count(m))
	{
		return None;
	}
	let mut measures: Vec<Measure> = found.into_iter().map(|(_, m)| m).collect();
	// A category without a number has no bar; a date keeps its place.
	if sequence.is_none() {
		let filled: Vec<bool> = (0..labels.len())
			.map(|row| measures.iter().any(|m| m.values[row].is_some()))
			.collect();
		keep(&mut labels, &filled);
		for m in &mut measures {
			keep(&mut m.values, &filled);
		}
	}
	// Newest first in the table reads left to right in the chart.
	if sequence == Some(Direction::Down) {
		labels.reverse();
		for m in &mut measures {
			m.values.reverse();
		}
	}
	Some(Plan { axis: axis.into_owned(), labels, ordered: sequence.is_some(), measures })
}

/// Whether every row label is distinct.
fn unique(labels: &[String]) -> bool {
	let mut sorted: Vec<&str> = labels.iter().map(String::as_str).collect();
	sorted.sort_unstable();
	!sorted.array_windows().any(|[a, b]| a == b)
}

/// The trimmed cell at `column`, or empty when the row ends before it.
fn cell<'a>(row: &'a [Cow<'_, str>], column: usize) -> &'a str {
	row.get(column).map_or("", |cell| cell.trim())
}

/// Whether a bare count's bars differ by at most one sixth of their scale.
fn nearly_flat_count(measure: &Measure) -> bool {
	if !measure.kind.is_empty() {
		return false;
	}
	let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
	for n in measure.numbers() {
		if n.value.fract() != 0.0 {
			return false;
		}
		low = low.min(n.value);
		high = high.max(n.value);
	}
	high - low <= low.abs().max(high.abs()) / 6.0
}

/// Keeps the items of `rows` whose flag in `kept` is set.
fn keep<T>(rows: &mut Vec<T>, kept: &[bool]) {
	let mut flags = kept.iter();
	rows.retain(|_| flags.next().is_some_and(|k| *k));
}

/// What a column of a table holds.
enum Column {
	/// Numbers that compare.
	Measure(Measure),
	/// Mostly numbers, but not all of them or not of one kind.
	Lost,
	/// Something else, or numbers with nothing to show.
	Other,
}

/// Reads column `column` of `grid`, headed `name`.
fn read(name: &str, grid: &[Vec<Cow<'_, str>>], column: usize) -> Column {
	if names_ids(name)
		|| is_any(name, &["year", "step", "version"])
		|| is_pr(name) && {
			let cells = || {
				grid
					.iter()
					.map(|row| cell(row, column))
					.filter(|c| !is_blank(c))
			};
			cells().all(pr_number) || cells().any(|c| c.starts_with('#') && pr_number(c))
		} {
		return Column::Other;
	}
	let (mut values, unread) = readings(name, grid, column);
	let found = values.iter().flatten().count();
	if unread > 0 {
		return if found >= unread {
			Column::Lost
		} else {
			Column::Other
		};
	}
	let Some(kind) = common_kind(&values) else {
		return Column::Lost;
	};
	if kind.is_empty() {
		for n in values.iter_mut().flatten().filter(|n| n.unit.is_word()) {
			n.unit = Unit::bare();
		}
	}
	measure(name.to_owned(), kind, values).map_or(Column::Other, Column::Measure)
}

/// The numbers in column `column` of `grid`, in the unit its header `name`
/// gives when they have none, and how many filled cells hold no number.
fn readings(name: &str, grid: &[Vec<Cow<'_, str>>], column: usize) -> (Vec<Option<Number>>, usize) {
	let mut unread = 0;
	let mut values: Vec<Option<Number>> = grid
		.iter()
		.map(|row| {
			let cell = cell(row, column);
			if is_blank(cell) {
				return None;
			}
			let n = reading(cell);
			unread += usize::from(n.is_none());
			n
		})
		.collect();
	// `Latency (ms)` over bare numbers.
	if let Some(unit) = header_unit(name) {
		for n in values
			.iter_mut()
			.flatten()
			.filter(|n| n.unit.text.is_empty())
		{
			n.value *= unit.scale;
			n.unit = unit.clone();
		}
	}
	(values, unread)
}

/// The kind all of `values` are of; `None` when they don't compare. A bare
/// zero is zero of any unit, and a word only some of them carry (`9.4
/// inverted` among bare numbers) is a remark.
fn common_kind(values: &[Option<Number>]) -> Option<String> {
	let units = || {
		values
			.iter()
			.flatten()
			.filter(|n| n.value != 0.0 || !n.unit.kind.is_empty())
			.map(|n| &n.unit)
	};
	let Some(unit) = units().find(|u| !u.kind.is_empty()) else {
		return Some(String::new());
	};
	if units().all(|u| u.kind == unit.kind) {
		return Some(unit.kind.clone().into_owned());
	}
	(unit.is_word() && units().all(|u| u.kind.is_empty() || u.kind == unit.kind)).then(String::new)
}

/// `values` of `kind` as a measure; `None` when too few rows have one or all
/// are the same.
fn measure(name: String, kind: String, values: Vec<Option<Number>>) -> Option<Measure> {
	let found = values.iter().flatten().count();
	let first = values.iter().flatten().next()?.value;
	let differs = values.iter().flatten().any(|n| n.value != first);
	(found >= MIN_ROWS && (values.len() - found) * 3 <= values.len() && differs).then_some(Measure {
		name,
		kind,
		values,
	})
}

/// First words of headers over a change.
const CHANGE: &[&str] = &["change", "delta", "Δ", "diff", "difference"];

/// The columns from `start` on that hold each row's value before and after,
/// when there is one of each.
fn compared(headers: &[String], start: usize) -> Option<(usize, usize)> {
	let only = |words: &[&str]| {
		let mut columns = (start..headers.len()).filter(|&c| is_any(first_word(&headers[c]), words));
		columns.next().filter(|_| columns.next().is_none())
	};
	Some((
		only(&["before", "baseline", "base", "old", "previous", "prev", "main"])?,
		only(&["after", "new", "now", "current", "branch"])?,
	))
}

/// How much each row changes from column `before` to column `after`, in
/// percent of the first.
fn changes(
	headers: &[String],
	grid: &[Vec<Cow<'_, str>>],
	before: usize,
	after: usize,
) -> Option<Measure> {
	let (from, _) = readings(&headers[before], grid, before);
	let (to, _) = readings(&headers[after], grid, after);
	let values = iter::zip(from, to)
		.map(|(from, to)| {
			let (from, to) = (from?, to?);
			let compare = from.unit.kind == to.unit.kind || to.value == 0.0 && to.unit.kind.is_empty();
			(compare && from.value != 0.0)
				.then(|| Number::percent((to.value - from.value) / from.value.abs() * 100.0))
		})
		.collect();
	measure(format!("{} → {}", headers[before], headers[after]), "%".to_owned(), values)
}

/// The number `cell` leads with, shown as the cell writes it: `69 s cold`,
/// `9.3 / 10`, `7.5–8.0`, `9.4 (inverted)`.
fn reading(cell: &str) -> Option<Number> {
	let figure = without_note(cell);
	let mut n = if figure.len() <= MAX_QUANTITY {
		number(figure).or_else(|| remarked(figure))?
	} else {
		remarked(figure)?
	};
	let text = if cell.visible_width() <= MAX_NOTED {
		cell
	} else {
		figure
	};
	text.clone_into(&mut n.text);
	Some(n)
}

/// The first number of `text`, which goes on after it with a second number or
/// a remark. `None` where the first number isn't the cell's value: in a date,
/// a rate (`$3/mo`), `10+`, `5 → 3`, or thousands grouped by spaces.
fn remarked(text: &str) -> Option<Number> {
	let (first, tail) = lead(text)?;
	let after = tail.trim_start();
	let spaced = after.len() < tail.len();
	let mark = after.chars().next()?;
	let rest = &after[mark.len_utf8()..];
	let (range, rest) = match mark {
		// `12 ms -3%`: a signed number remarks on the first.
		'+' | '-' | '−' if spaced && rest.starts_with(|c: char| c.is_ascii_digit()) => {
			return Some(first);
		},
		'-' if rest.starts_with('>') => return None,
		'-' | '−' | '–' | '—' => (true, rest),
		'/' | '+' | '±' => (false, rest),
		'→' | '=' | '0'..='9' => return None,
		',' | ';' => return rest.starts_with(char::is_whitespace).then_some(first),
		_ if !spaced && mark != '(' => return None,
		_ => match after.split_once(char::is_whitespace) {
			Some(("of", rest)) => (false, rest),
			Some(("to", rest)) => (true, rest),
			Some(("per", _)) => return None,
			_ => return Some(first),
		},
	};
	let Some((mut second, tail)) = lead(rest.trim_start()) else {
		// `5 – cold`.
		return (range && spaced).then_some(first);
	};
	if matches!(mark, '+' | '±')
		&& let Some(end) = tail.trim_start().strip_prefix(['-', '−', '–', '—'])
		&& let Some((last, rest)) = lead(end.trim_start())
		&& ends_quantity(rest)
	{
		// The second operand can itself be a range: `3.1 s + 4.5–5.6 s`.
		second = range_start(second, &last)?;
	} else if !ends_quantity(tail) {
		return None;
	}
	if range {
		range_start(first, &second)
	} else {
		Some(first.sharing(&second, false))
	}
}

/// The normalized start of an ascending range in one unit.
fn range_start(first: Number, second: &Number) -> Option<Number> {
	let first = first.sharing(second, true);
	(first.unit.kind == second.unit.kind && first.value < second.value).then_some(first)
}

/// Whether `tail` can be a remark rather than a continuation of a figure.
fn ends_quantity(tail: &str) -> bool {
	tail.is_empty() || tail.starts_with(char::is_whitespace)
}

/// The longest number `text` starts with that ends where a word or a figure
/// can, and what follows it.
fn lead(text: &str) -> Option<(Number, &str)> {
	let prefix = &text[..text.floor_char_boundary(MAX_QUANTITY + char::MAX_LEN_UTF8)];
	let ends = prefix
		.char_indices()
		.filter(|&(at, c)| {
			at > 0
				&& at <= MAX_QUANTITY
				&& (c.is_whitespace()
					|| matches!(c, '/' | '+' | '±' | '-' | '−' | '–' | '—' | ',' | ';' | '('))
		})
		.map(|(at, _)| at);
	(text.len() <= MAX_QUANTITY)
		.then_some(text.len())
		.into_iter()
		.chain(ends.rev())
		.find_map(|end| {
			let figure = text[..end].trim_end();
			Some((number(figure)?, &text[figure.len()..]))
		})
}

/// `cell` without a note in parentheses at its end.
fn without_note(cell: &str) -> &str {
	match cell.split_once('(') {
		Some((figure, note)) if note.ends_with(')') => figure.trim_end(),
		_ => cell.trim(),
	}
}

/// The number the whole of `cell` writes, a note in parentheses after it aside.
fn number(cell: &str) -> Option<Number> {
	let text = without_note(cell);
	if let Some((value, unit)) = quantity(text) {
		return Some(Number { value, text: text.to_owned(), unit });
	}
	// `2m 14s`: parts of one time.
	let mut total = 0.0;
	let mut last: Option<Unit> = None;
	for part in text.split_whitespace() {
		let (value, unit) = quantity(part)?;
		if unit.kind != "time" || last.as_ref().is_some_and(|l| l.scale <= unit.scale) {
			return None;
		}
		total += value;
		last = Some(unit);
	}
	Some(Number { value: total, text: text.to_owned(), unit: last? })
}

/// One figure and its unit: `~1,204`, `−3.5%`, `$1.2M`, `12 ms`.
fn quantity(text: &str) -> Option<(f64, Unit)> {
	let text = text.trim_start_matches(['~', '≈']).trim_start();
	let (negative, text) = signed(text);
	let currency = text
		.chars()
		.next()
		.filter(|c| matches!(c, '$' | '€' | '£' | '¥'));
	let text = currency.map_or(text, |c| text[c.len_utf8()..].trim_start());
	let (magnitude, rest) = digits(text)?;
	let word = rest.trim();
	let mut unit = if word.is_empty() {
		Unit::bare()
	} else {
		unit(word)?
	};
	if let Some(sign) = currency {
		unit.scale = match word {
			"" => 1.0,
			"B" => 1e9,
			_ if unit.kind.is_empty() => unit.scale,
			_ => return None,
		};
		unit.kind = Cow::Owned(sign.to_string());
	}
	let value = magnitude * unit.scale;
	Some((if negative { -value } else { value }, unit))
}

/// Whether `text` leads with a minus, and what follows its sign.
fn signed(text: &str) -> (bool, &str) {
	match text.strip_prefix(['-', '−']) {
		Some(rest) => (true, rest),
		None => (false, text.strip_prefix('+').unwrap_or(text)),
	}
}

/// The plain decimal `text` starts with, thousands grouped by commas or not,
/// and what follows it. `None` for a leading zero (`007`) and a comma that
/// groups no thousands (`3,5`).
fn digits(text: &str) -> Option<(f64, &str)> {
	let run = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
	let whole = run(text);
	if whole == 0 || whole > 1 && text.starts_with('0') {
		return None;
	}
	let mut plain = text[..whole].to_owned();
	let mut rest = &text[whole..];
	while let Some(group) = rest.strip_prefix(',') {
		if run(group) != 3 || plain.len() > 15 {
			return None;
		}
		plain.push_str(&group[..3]);
		rest = &group[3..];
	}
	if let Some(fraction) = rest.strip_prefix('.') {
		let len = run(fraction);
		if len == 0 {
			return None;
		}
		plain.push('.');
		plain.push_str(&fraction[..len]);
		rest = &fraction[len..];
	}
	plain.parse().ok().map(|n| (n, rest))
}

/// The unit `word` names; any other single word is a unit of its own, but for
/// a verdict (`8.3 P`), which is none, and a word that joins two numbers.
fn unit(word: &str) -> Option<Unit> {
	if is_any(word, &["of", "to", "per", "vs", "and", "or", "/"]) {
		return None;
	}
	if matches!(word, "P" | "F") || is_any(word, &["pass", "passed", "fail", "failed", "ok"]) {
		return Some(Unit::bare());
	}
	let (kind, scale) = match word {
		"%" => ("%", 1.0),
		"x" | "X" | "×" => ("×", 1.0),
		"ns" => ("time", 1e-9),
		"us" | "µs" | "μs" => ("time", 1e-6),
		"ms" => ("time", 1e-3),
		"s" | "sec" | "secs" | "second" | "seconds" => ("time", 1.0),
		"m" | "min" | "mins" | "minute" | "minutes" => ("time", 60.0),
		"h" | "hr" | "hrs" | "hour" | "hours" => ("time", 3_600.0),
		"d" | "day" | "days" => ("time", 86_400.0),
		"B" | "bytes" => ("bytes", 1.0),
		"KB" | "kB" => ("bytes", 1e3),
		"MB" => ("bytes", 1e6),
		"GB" => ("bytes", 1e9),
		"TB" => ("bytes", 1e12),
		"KiB" => ("bytes", 1_024.0),
		"MiB" => ("bytes", 1_048_576.0),
		"GiB" => ("bytes", 1_073_741_824.0),
		"TiB" => ("bytes", 1_099_511_627_776.0),
		"k" | "K" | "thousand" => ("", 1e3),
		"M" | "million" => ("", 1e6),
		"bn" | "billion" => ("", 1e9),
		_ => {
			let names = word.chars().count() <= 12
				&& word.starts_with(|c: char| c.is_alphabetic() || matches!(c, '/' | '°'))
				&& word
					.chars()
					.all(|c| c.is_alphabetic() || matches!(c, '/' | '°'));
			return names.then(|| Unit {
				kind:  Cow::Owned(word.to_owned()),
				scale: 1.0,
				text:  word.to_owned(),
			});
		},
	};
	Some(Unit { kind: Cow::Borrowed(kind), scale, text: word.to_owned() })
}

/// The known unit a header names in brackets: `Latency (ms)`, `Size [MB]`.
fn header_unit(name: &str) -> Option<Unit> {
	let inner = name
		.strip_suffix(')')
		.and_then(|n| n.rsplit_once('('))
		.or_else(|| name.strip_suffix(']').and_then(|n| n.rsplit_once('[')))?
		.1
		.trim();
	if matches!(inner, "$" | "€" | "£" | "¥") {
		return Some(Unit { kind: Cow::Owned(inner.to_owned()), scale: 1.0, text: String::new() });
	}
	unit(inner).filter(|u| matches!(u.kind, Cow::Borrowed(_)))
}

/// Which way a sequence runs down the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
	Up,
	Down,
}

/// The direction `labels` run in when they are one sequence.
fn sequence(labels: &[String]) -> Option<Direction> {
	let places: Vec<(Cow<'_, str>, f64)> = labels.iter().map(|l| place(l)).collect::<Option<_>>()?;
	if places.array_windows().any(|[a, b]| a.0 != b.0) {
		return None;
	}
	if places.array_windows().all(|[a, b]| a.1 < b.1) {
		return Some(Direction::Up);
	}
	places
		.array_windows()
		.all(|[a, b]| a.1 > b.1)
		.then_some(Direction::Down)
}

/// Where `label` stands in the sequence it names: a date, a month, a weekday,
/// a quarter, `Week 3`, or a size (`64`, `1k`, `4 KB`).
fn place(label: &str) -> Option<(Cow<'_, str>, f64)> {
	const MONTHS: [&str; 12] = [
		"january",
		"february",
		"march",
		"april",
		"may",
		"june",
		"july",
		"august",
		"september",
		"october",
		"november",
		"december",
	];
	const DAYS: [&str; 7] =
		["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
	const STEPS: [&str; 10] =
		["day", "week", "month", "quarter", "year", "step", "epoch", "iteration", "round", "sprint"];
	if let Some(date) = iso_date(label) {
		return Some((Cow::Borrowed("date"), date));
	}
	if let Some(n) = number(label) {
		return Some((n.unit.kind, n.value));
	}
	let lower = label.to_lowercase();
	let (word, rest) = lower.split_once(' ').unwrap_or((&lower, ""));
	let named = |names: &[&str]| {
		let word = word.trim_end_matches('.');
		names
			.iter()
			.position(|n| word.len() >= 3 && n.starts_with(word))
			.map(|i| i as f64)
	};
	let year = || match rest {
		"" => Some(0.0),
		year => (year.len() == 4).then(|| year.parse().ok()).flatten(),
	};
	if let Some(month) = named(&MONTHS) {
		return year().map(|y: f64| (Cow::Borrowed("month"), y.mul_add(12.0, month)));
	}
	if rest.is_empty()
		&& let Some(day) = named(&DAYS)
	{
		return Some((Cow::Borrowed("weekday"), day));
	}
	if let Some(quarter) = word.strip_prefix('q').and_then(|q| q.parse::<u8>().ok())
		&& (1..=4).contains(&quarter)
	{
		return year().map(|y| (Cow::Borrowed("quarter"), y.mul_add(4.0, f64::from(quarter))));
	}
	let step = STEPS.into_iter().find(|s| *s == word)?;
	rest
		.parse::<u32>()
		.ok()
		.map(|n| (Cow::Borrowed(step), f64::from(n)))
}

/// `2026-12` or `2026-12-31` as a number that grows with the date.
fn iso_date(label: &str) -> Option<f64> {
	let mut parts = label.split('-');
	let mut part = |len: usize| {
		parts.next().map(|p| {
			if p.len() == len {
				p.parse::<u16>().ok()
			} else {
				None
			}
		})
	};
	let (year, month, day) = (part(4)??, part(2)??, part(2));
	let day = match day {
		Some(day) => day?,
		None => 0,
	};
	(parts.next().is_none() && (1..=12).contains(&month) && day <= 31)
		.then(|| f64::from(year).mul_add(372.0, f64::from(month).mul_add(31.0, f64::from(day))))
}

/// Whether `cell` holds no value.
fn is_blank(cell: &str) -> bool {
	is_any(cell, &["", "-", "–", "—", "n/a", "na", "none", "null", "?", "…", "...", "tbd", "·"])
}

/// Whether `label` names a row that sums the others up.
fn is_total(label: &str) -> bool {
	let label = label.trim().trim_end_matches(':');
	let first = label.split_whitespace().next().unwrap_or_default();
	is_any(first, &["total", "totals", "subtotal", "sum"])
		|| is_any(label, &[
			"grand total",
			"average",
			"avg",
			"mean",
			"median",
			"geomean",
			"overall",
			"all",
		])
}

/// Whether header `name` counts the rows.
fn is_ordinal(name: &str) -> bool {
	is_any(name, &["#", "no", "no.", "nr", "nr.", "rank", "index", "idx"])
}

/// Whether the numbers under header `name` identify things, not measure them.
fn names_ids(name: &str) -> bool {
	let last = name.split_whitespace().next_back().unwrap_or_default();
	is_ordinal(last)
		|| is_any(last, &[
			"id", "ids", "port", "pid", "line", "issue", "commit", "row", "priority", "status",
			"code", "seed", "page", "phone",
		])
}

/// Whether `name` ends in the ambiguous abbreviation `PR`.
fn is_pr(name: &str) -> bool {
	name
		.split_whitespace()
		.next_back()
		.is_some_and(|word| word.eq_ignore_ascii_case("pr"))
}

/// A whole pull request number, optionally prefixed by `#`.
fn pr_number(text: &str) -> bool {
	let digits = text.strip_prefix('#').unwrap_or(text);
	!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// The first word of header `name`.
fn first_word(name: &str) -> &str {
	name.split_whitespace().next().unwrap_or_default()
}

/// Whether `text` is one of `words`, whatever its case.
fn is_any(text: &str, words: &[&str]) -> bool {
	let text = text.trim();
	words.iter().any(|w| w.eq_ignore_ascii_case(text))
}
