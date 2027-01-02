//! Draws a [`Plan`] as an SVG figure in the theme's palette.
//!
//! Categories draw as rows of horizontal bars, a panel per measure, each
//! with the cells' own figures beside its bars. A sequence draws as lines,
//! measures that compare ([`groups`]) on one plot and the others below on
//! their own. Nothing in it may hold a blank line or a code fence: it goes
//! into one.

use std::fmt::Write as _;

use xutf::Text as _;

use super::plan::{Measure, Number, Plan};

/// Text size.
const FONT: f64 = 12.0;
/// The width one terminal cell of text is taken to draw at most, for layout.
const CELL: f64 = 6.8;
/// Space around the drawing.
const PAD: f64 = 8.0;
/// Space between columns.
const GAP: f64 = 28.0;
/// A bar row's height, and its bar's.
const ROW: f64 = 24.0;
const BAR: f64 = 12.0;
/// The header line's height, and what a title's second line adds.
const HEAD: f64 = 24.0;
const LEAD: f64 = 15.0;
/// The widest a panel gets for its title.
const TITLE: f64 = 180.0;
/// The widest a figure beside a bar gets.
const FIGURE: f64 = 140.0;
/// The label column's width limit.
const LABELS: f64 = 200.0;
/// The room a panel's bars get: one panel, then one of several.
const WIDE: f64 = 300.0;
const NARROW: f64 = 72.0;
/// The width panels wrap at, and the one in a narrow view: a figure on a
/// screen 390 wide has 306 for its drawing.
const WRAP: f64 = 720.0;
const PHONE: f64 = 296.0;
/// The tallest a drawing gets in a narrow view: each is scaled down to the
/// screen's height as well.
const TALL: f64 = 560.0;
/// A line plot's size, its labels aside.
const PLOT: (f64, f64) = (460.0, 132.0);
/// The widest the numbers on its axis get, and the labels under it in a narrow
/// view.
const TICKS: f64 = 96.0;
const UNDER: f64 = 14.0 * CELL;
/// The palette series take in turn.
const COLORS: [&str; 6] = ["c1", "c2", "c3", "c4", "c5", "c6"];

/// The SVG document drawing `plan`, on one line. One that a phone would
/// shrink brings what to draw there along in its `<metadata>`
/// (`stencil_diagram_view::figure::narrow`): each window shows what fits it,
/// whatever the others that show the chat are like.
pub fn draw(plan: &Plan) -> String {
	let sheets = |narrow| {
		if plan.ordered {
			lines(plan, narrow)
		} else {
			bars(plan, narrow)
		}
	};
	let document = |Sheet { body, width, height }: &Sheet, rest: &str| {
		let height = height + PAD;
		let names: Vec<&str> = plan.measures.iter().map(|m| m.name.as_str()).collect();
		format!(
			"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width:.0}\" height=\"{height:.0}\" \
			 viewBox=\"0 0 {width:.0} {height:.0}\" role=\"img\" aria-label=\"{}\" \
			 font-size=\"{FONT}\">{body}{rest}</svg>",
			escape(&format!("{}: {}", plan.axis, names.join(", ")))
		)
	};
	let wide = &sheets(false)[0];
	if wide.width <= PHONE + PAD {
		return document(wide, "");
	}
	let narrow: String = sheets(true)
		.iter()
		.map(|sheet| document(sheet, ""))
		.collect();
	document(wide, &format!("<metadata>{narrow}</metadata>"))
}

/// One drawing, filled from the top.
#[derive(Default)]
struct Sheet {
	body:   String,
	width:  f64,
	/// Where its last part ends.
	height: f64,
}

/// The sheet for a part `height` tall, and where the part starts on it: `gap`
/// below the last one, or on a new sheet when the last would outgrow [`TALL`]
/// in a `narrow` view.
fn part(sheets: &mut Vec<Sheet>, height: f64, gap: f64, narrow: bool) -> (&mut Sheet, f64) {
	let below = sheets
		.last()
		.map(|last| last.height + gap)
		.filter(|y| !narrow || y + height + PAD <= TALL);
	if below.is_none() {
		sheets.push(Sheet::default());
	}
	let y = below.unwrap_or(PAD);
	let sheet = sheets.last_mut().expect("the one pushed or kept");
	sheet.height = y + height;
	(sheet, y)
}

/// A measure's column of bars.
struct Panel<'a> {
	measure: &'a Measure,
	/// The values its bars' room spans.
	domain:  (f64, f64),
	/// Its title's lines, the second one empty when one is enough.
	title:   (&'a str, &'a str),
	/// The width of the figures beside its bars.
	figures: f64,
	/// Its whole width.
	width:   f64,
}

/// Where a table row's name and its bars go.
struct Rows {
	/// The widest a name gets.
	label:  f64,
	/// Where the first panel starts.
	left:   f64,
	/// The room a panel's bars get.
	bar:    f64,
	/// A row's height, and from its top the middle of its name and its bars.
	height: f64,
	name:   f64,
	bars:   f64,
}

impl Rows {
	/// Names in a column beside the bars. In a `narrow` view where that leaves
	/// less than [`NARROW`] beside the widest of `figures`, above them.
	fn new(plan: &Plan, figures: &[f64], narrow: bool) -> Self {
		let longest = plan
			.labels
			.iter()
			.map(|l| text_width(l))
			.fold(0.0, f64::max);
		let label = longest.min(LABELS);
		let bar = if plan.measures.len() == 1 {
			WIDE
		} else {
			NARROW
		};
		let left = PAD + label + GAP;
		let middle = ROW / 2.0;
		let beside = Self { label, left, bar, height: ROW, name: middle, bars: middle };
		if !narrow {
			return beside;
		}
		let room = PHONE - 8.0 - figures.iter().copied().fold(0.0, f64::max);
		// Panels take the whole width where few would stand side by side; all
		// do, for bars of one kind compare across panels.
		let sized = |left: f64| {
			let pairs = figures.as_chunks::<2>().0;
			let beside = |[a, b]: &&[f64; 2]| left + a + b + 2.0 * (NARROW + 8.0) + GAP <= PHONE;
			let fit = pairs.iter().filter(beside).count();
			if fit > 0 && 2 * fit >= pairs.len() {
				NARROW
			} else {
				(room - left).min(WIDE)
			}
		};
		if room - left >= NARROW {
			return Self { bar: sized(left), ..beside };
		}
		Self {
			label:  longest.min(PHONE - PAD),
			left:   PAD,
			bar:    sized(PAD),
			height: ROW + LEAD,
			name:   LEAD / 2.0,
			bars:   LEAD + BAR * 0.75,
		}
	}
}

/// Draws bars, panels side by side and wrapped below the names again when
/// they outgrow [`WRAP`], or [`PHONE`] in a `narrow` view.
fn bars(plan: &Plan, narrow: bool) -> Vec<Sheet> {
	let figures: Vec<f64> = plan
		.measures
		.iter()
		.map(|m| {
			m.numbers()
				.map(|n| text_width(&n.text))
				.fold(0.0, f64::max)
				.min(FIGURE)
		})
		.collect();
	let rows = Rows::new(plan, &figures, narrow);
	let names = names(&plan.labels, rows.label);
	let bar = rows.bar;
	let (wrap, most) = if narrow {
		(PHONE, ((TALL - 2.0 * PAD - HEAD - LEAD) / rows.height) as usize)
	} else {
		(WRAP, plan.labels.len())
	};
	let widest = TITLE.min(wrap - rows.left);
	let panels: Vec<Panel<'_>> = plan
		.measures
		.iter()
		.zip(domains(&plan.measures))
		.zip(figures)
		.map(|((measure, domain), figures)| {
			let width = bar + 8.0 + figures;
			let title = title(&measure.name, width);
			let named = text_width(title.0).max(text_width(title.1)).min(widest);
			Panel { measure, domain, title, figures, width: width.max(named) }
		})
		.collect();
	let mut sheets = Vec::new();
	let mut rest = &panels[..];
	while !rest.is_empty() {
		let mut x = rows.left;
		let mut fits = 0;
		for panel in rest {
			if fits > 0 && x + panel.width > wrap {
				break;
			}
			x += panel.width + GAP;
			fits += 1;
		}
		let (row, later) = rest.split_at(fits);
		rest = later;
		let second = row.iter().any(|p| !p.title.1.is_empty());
		let head = if second { HEAD + LEAD } else { HEAD };
		for (i, names) in names.chunks(most).enumerate() {
			let above = i * most;
			let height = rows.height.mul_add(names.len() as f64, head);
			let (sheet, y) = part(&mut sheets, height, GAP, narrow);
			sheet.width = sheet.width.max(x - GAP + PAD).max(PAD + rows.label + PAD);
			let out = &mut sheet.body;
			let top = |i: usize| y + rows.height.mul_add(i as f64, head);
			for (i, name) in names.iter().enumerate() {
				text(out, PAD, top(i) + rows.name, "start", "fg", name);
			}
			let mut x = rows.left;
			for panel in row {
				let &Panel { measure, domain: (low, high), title: (first, second), figures, width } =
					panel;
				// One line stands right above the bars.
				let last = y + head - HEAD / 2.0;
				if second.is_empty() {
					text(out, x, last, "start", "muted", &fit(first, width));
				} else {
					text(out, x, last - LEAD, "start", "muted", &fit(first, width));
					text(out, x, last, "start", "muted", &fit(second, width));
				}
				let place = |v: f64| x + (v - low) / (high - low) * bar;
				let values = measure.values[above..].iter().take(names.len());
				for (i, value) in values.enumerate() {
					let at = top(i) + rows.bars;
					let end = x + bar + 8.0 + figures;
					let Some(n) = value else {
						text(out, end, at, "end", "muted", "–");
						continue;
					};
					let (from, to) = (place(n.value.min(0.0)), place(n.value.max(0.0)));
					let _ = write!(
						out,
						"<rect x=\"{from:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{BAR}\" rx=\"2\" \
						 fill=\"var(--c1)\"/>",
						at - BAR / 2.0,
						(to - from).max(1.0),
					);
					text(out, end, at, "end", "fg", &fit(&n.text, figures));
				}
				x += width + GAP;
			}
		}
	}
	sheets
}

/// The value range of each measure's bars, from zero; measures that compare
/// share theirs.
fn domains(measures: &[Measure]) -> Vec<(f64, f64)> {
	let mut domains = vec![(0.0, 0.0); measures.len()];
	for group in groups(measures) {
		let domain = group
			.iter()
			.flat_map(|&i| measures[i].numbers())
			.fold((0.0_f64, 0.0_f64), |(low, high), n| (low.min(n.value), high.max(n.value)));
		for i in group {
			domains[i] = domain;
		}
	}
	domains
}

/// The measures by what they compare with: those of one kind whose sizes are
/// near enough that none flattens another.
fn groups(measures: &[Measure]) -> Vec<Vec<usize>> {
	let mut groups: Vec<Vec<usize>> = Vec::new();
	for (i, m) in measures.iter().enumerate() {
		// Bare counts may count different things.
		let near = if m.kind.is_empty() { 4.0 } else { 10.0 };
		let joins = groups.iter_mut().find(|group| {
			let first = &measures[group[0]];
			let ratio = first.peak() / m.peak();
			group.len() < COLORS.len() && first.kind == m.kind && (1.0 / near..=near).contains(&ratio)
		});
		match joins {
			Some(group) => group.push(i),
			None => groups.push(vec![i]),
		}
	}
	groups
}

/// Draws a plot per group of measures, one under another, as wide as
/// [`PHONE`] in a `narrow` view.
fn lines(plan: &Plan, narrow: bool) -> Vec<Sheet> {
	let plots: Vec<(Vec<usize>, Axis)> = groups(&plan.measures)
		.into_iter()
		.map(|group| {
			let axis = Axis::new(group.iter().flat_map(|&i| plan.measures[i].numbers()));
			(group, axis)
		})
		.collect();
	let left = PAD
		+ 8.0
		+ plots
			.iter()
			.flat_map(|(_, axis)| axis.ticks())
			.map(|(_, label)| text_width(&label))
			.fold(0.0, f64::max)
			.min(TICKS);
	let n = plan.labels.len();
	let label = plan
		.labels
		.iter()
		.map(|l| text_width(l))
		.fold(0.0, f64::max)
		.min(if narrow { UNDER } else { LABELS });
	// Half of the outer labels hangs over the plot's ends.
	let first = text_width(&plan.labels[0]).min(label);
	let (left, right) = (left.max(first / 2.0), PAD.max(label / 2.0));
	let h = PLOT.1;
	let w = if narrow {
		PHONE + PAD - left - right
	} else {
		PLOT.0
	};
	let at = |i: usize| left + w * i as f64 / (n - 1) as f64;
	let gap = if narrow { GAP / 2.0 } else { GAP };
	let step = (((label + gap) * (n - 1) as f64 / w).ceil() as usize).max(1);
	// The names above a plot have its width, on a phone the whole one.
	let (start, end) = if narrow {
		(PAD, PHONE)
	} else {
		(left, left + w)
	};
	let mut sheets = Vec::new();
	for (group, axis) in plots {
		let (mut x, mut row) = (start, 0.0);
		let names: Vec<(f64, f64, String)> = group
			.iter()
			.map(|&i| {
				let name = fit(&plan.measures[i].name, end - start - 14.0);
				let wide = 14.0 + text_width(&name);
				if x > start && x + wide > end {
					x = start;
					row += HEAD;
				}
				let here = x;
				x += wide + GAP;
				(here, row + HEAD / 2.0, name)
			})
			.collect();
		let head = row + HEAD + 8.0;
		let (sheet, top) = part(&mut sheets, head + h + HEAD, ROW, narrow);
		sheet.width = left + w + right;
		let out = &mut sheet.body;
		for (color, (x, y, name)) in COLORS.iter().zip(&names) {
			let _ = write!(
				out,
				"<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"4\" fill=\"var(--{color})\"/>",
				x + 4.0,
				top + y,
			);
			text(out, x + 14.0, top + y, "start", "muted", name);
		}
		let y = top + head;
		let place = |v: f64| y + h - (v - axis.low) / (axis.high - axis.low) * h;
		for (value, label) in axis.ticks() {
			let _ = write!(
				out,
				"<path d=\"M{left:.1} {0:.1}H{1:.1}\" stroke=\"var(--border)\"/>",
				place(value),
				left + w,
			);
			text(out, left - 8.0, place(value), "end", "muted", &fit(&label, TICKS));
		}
		for (color, &i) in COLORS.iter().zip(&group) {
			line(
				out,
				color,
				plan.measures[i]
					.values
					.iter()
					.enumerate()
					.map(|(i, v)| v.as_ref().map(|n| (at(i), place(n.value)))),
			);
		}
		for (i, name) in plan.labels.iter().enumerate().step_by(step) {
			text(out, at(i), y + h + HEAD * 0.75, "middle", "muted", &fit(name, label));
		}
	}
	sheets
}

/// A line through `points`, broken where one is missing; a dot where few
/// enough points stand apart.
fn line(out: &mut String, color: &str, points: impl ExactSizeIterator<Item = Option<(f64, f64)>>) {
	let dots = points.len() <= 24;
	let (mut path, mut marks) = (String::new(), String::new());
	let mut drawing = false;
	for point in points {
		if let Some((x, y)) = point {
			let _ = write!(path, "{}{x:.1} {y:.1}", if drawing { 'L' } else { 'M' });
			if dots {
				let _ = write!(
					marks,
					"<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"2.5\" fill=\"var(--{color})\"/>"
				);
			}
		}
		drawing = point.is_some();
	}
	let _ = write!(
		out,
		"<path d=\"{path}\" fill=\"none\" stroke=\"var(--{color})\" stroke-width=\"2\" \
		 stroke-linecap=\"round\" stroke-linejoin=\"round\"/>{marks}"
	);
}

/// A plot's value axis, its ends on ticks.
struct Axis {
	low:  f64,
	high: f64,
	step: f64,
	/// The unit its ticks are written in: the largest value's.
	peak: Number,
}

impl Axis {
	/// The axis `numbers` (at least two that differ) fit on. It starts at
	/// zero unless they all lie far above it.
	fn new<'a>(numbers: impl Iterator<Item = &'a Number>) -> Self {
		let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
		let mut peak: Option<&Number> = None;
		for n in numbers {
			low = low.min(n.value);
			high = high.max(n.value);
			if peak.is_none_or(|p| n.value.abs() > p.value.abs()) {
				peak = Some(n);
			}
		}
		let peak = peak.expect("a measure has numbers").clone();
		if low > 0.0 && low < high * 0.5 {
			low = 0.0;
		}
		let scale = peak.unit.scale;
		let rough = (high - low) / scale / 4.0;
		let power = 10f64.powf(rough.log10().floor());
		let step = [1.0, 2.0, 5.0, 10.0]
			.into_iter()
			.map(|s| s * power)
			.find(|s| *s >= rough * 0.999)
			.unwrap_or(rough)
			* scale;
		Self { low: (low / step).floor() * step, high: (high / step).ceil() * step, step, peak }
	}

	/// Each tick's value and label.
	fn ticks(&self) -> impl Iterator<Item = (f64, String)> {
		let unit = &self.peak.unit;
		let step = self.step / unit.scale;
		let decimals = (-step.log10().floor()).max(0.0) as usize;
		let (sign, space) = match &*unit.kind {
			sign @ ("$" | "€" | "£" | "¥") => (sign, ""),
			"%" | "×" | "" => ("", ""),
			_ => ("", " "),
		};
		let count = ((self.high - self.low) / self.step).round() as usize;
		// Too many digits to read: their power of ten.
		let powers = decimals > 6 || self.low.abs().max(self.high.abs()) / unit.scale >= 1e12;
		(0..=count).map(move |i| {
			let value = self.step.mul_add(i as f64, self.low);
			let shown = value / unit.scale;
			let minus = if shown < -step / 2.0 { "−" } else { "" };
			let space = if unit.text.is_empty() { "" } else { space };
			let number = match shown.abs() {
				zero if powers && zero < step / 2.0 => "0".to_owned(),
				shown if powers => format!("{shown:.1e}"),
				shown => format!("{shown:.decimals$}"),
			};
			(value, format!("{minus}{sign}{number}{space}{}", unit.text))
		})
	}
}

/// Writes `content` centered on `y`, anchored at `x`.
fn text(out: &mut String, x: f64, y: f64, anchor: &str, fill: &str, content: &str) {
	let _ = write!(
		out,
		"<text x=\"{x:.1}\" y=\"{y:.1}\" dy=\"0.35em\" text-anchor=\"{anchor}\" \
		 fill=\"var(--{fill})\">{}</text>",
		escape(content)
	);
}

/// `name` as the title over a panel `width` wide: whole when it fits, else in
/// two lines broken where the longer one is shortest.
fn title(name: &str, width: f64) -> (&str, &str) {
	if text_width(name) <= width {
		return (name, "");
	}
	name
		.match_indices(' ')
		.map(|(at, _)| (name[..at].trim_end(), name[at..].trim_start()))
		.min_by_key(|(a, b)| a.visible_width().max(b.visible_width()))
		.unwrap_or((name, ""))
}

/// The width `s` is laid out at.
fn text_width(s: &str) -> f64 {
	s.visible_width() as f64 * CELL
}

/// The rows' names cut to `width`. Ones that would then read the same keep a
/// piece of their start and go on where they begin to differ.
fn names(labels: &[String], width: f64) -> Vec<String> {
	let cells = (width / CELL).round() as usize;
	let mut names: Vec<String> = labels.iter().map(|l| fit(l, width)).collect();
	// A round parts each group that reads the same by its first difference.
	for _ in labels {
		let name = |(i, label): (usize, &String)| {
			(0..labels.len())
				.filter(|&j| j != i && names[j] == names[i])
				.map(|j| shared(label, &labels[j]))
				.min()
				.map_or_else(|| names[i].clone(), |at| around(label, at, cells))
		};
		let next: Vec<String> = labels.iter().enumerate().map(name).collect();
		if next == names {
			break;
		}
		names = next;
	}
	names
}

/// `label` in `cells`: a piece of its start, then what stands around byte
/// `at`, from the start of the word there unless `at` would be out of sight.
fn around(label: &str, at: usize, cells: usize) -> String {
	let start = cells / 5;
	let room = cells.saturating_sub(start + 1);
	let word = label[..at].rfind(' ').map_or(at, |space| space + 1);
	let from = label[..word]
		.visible_width()
		.max((label[..at].visible_width() + 6).saturating_sub(room))
		// A short rest brings more of what is before it along.
		.min(label.visible_width().saturating_sub(room));
	let rest = fit(label.skip_columns(from).0, room as f64 * CELL);
	format!("{}…{rest}", label.truncate_width(start).trim_end())
}

/// How many bytes `a` and `b` start with in common.
fn shared(a: &str, b: &str) -> usize {
	let same = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b);
	a.floor_char_boundary(same.count())
}

/// `s`, cut with an ellipsis when it is wider than `width`.
fn fit(s: &str, width: f64) -> String {
	let cells = (width / CELL).round() as usize;
	if s.width_within(cells).is_some() {
		return s.to_owned();
	}
	format!("{}…", s.truncate_width(cells.saturating_sub(1)).trim_end())
}

/// `s` as XML text on one line.
fn escape(s: &str) -> String {
	let mut out = String::with_capacity(s.len());
	for c in s.chars() {
		match c {
			'&' => out.push_str("&amp;"),
			'<' => out.push_str("&lt;"),
			'>' => out.push_str("&gt;"),
			'"' => out.push_str("&quot;"),
			c if c.is_control() => out.push(' '),
			c => out.push(c),
		}
	}
	out
}
