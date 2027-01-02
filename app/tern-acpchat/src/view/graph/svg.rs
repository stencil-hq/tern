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
/// The width panels wrap at.
const WRAP: f64 = 720.0;
/// A line plot's size, its labels aside.
const PLOT: (f64, f64) = (460.0, 132.0);
/// The palette series take in turn.
const COLORS: [&str; 6] = ["c1", "c2", "c3", "c4", "c5", "c6"];

/// The SVG document drawing `plan`, on one line.
pub fn draw(plan: &Plan) -> String {
	let mut body = String::new();
	let (width, height) = if plan.ordered {
		lines(&mut body, plan)
	} else {
		bars(&mut body, plan)
	};
	let names: Vec<&str> = plan.measures.iter().map(|m| m.name.as_str()).collect();
	format!(
		"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width:.0}\" height=\"{height:.0}\" \
		 viewBox=\"0 0 {width:.0} {height:.0}\" role=\"img\" aria-label=\"{}\" \
		 font-size=\"{FONT}\">{body}</svg>",
		escape(&format!("{}: {}", plan.axis, names.join(", ")))
	)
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

/// Draws bars, panels side by side and wrapped below the labels again when
/// they outgrow [`WRAP`]; returns the drawing's size.
fn bars(out: &mut String, plan: &Plan) -> (f64, f64) {
	let domains = domains(&plan.measures);
	let bar = if plan.measures.len() == 1 {
		WIDE
	} else {
		NARROW
	};
	let label = plan
		.labels
		.iter()
		.map(|l| text_width(l))
		.fold(0.0, f64::max)
		.min(LABELS);
	let panels: Vec<Panel<'_>> = plan
		.measures
		.iter()
		.zip(domains)
		.map(|(measure, domain)| {
			let figures = measure
				.numbers()
				.map(|n| text_width(&n.text))
				.fold(0.0, f64::max)
				.min(FIGURE);
			let width = bar + 8.0 + figures;
			let title = title(&measure.name, width);
			let named = text_width(title.0).max(text_width(title.1)).min(TITLE);
			Panel { measure, domain, title, figures, width: width.max(named) }
		})
		.collect();
	let (mut width, mut y) = (0.0_f64, PAD);
	let mut rest = &panels[..];
	while !rest.is_empty() {
		let mut x = PAD + label;
		let mut fits = 0;
		for panel in rest {
			if fits > 0 && x + GAP + panel.width > WRAP {
				break;
			}
			x += GAP + panel.width;
			fits += 1;
		}
		width = width.max(x + PAD);
		let (row, later) = rest.split_at(fits);
		rest = later;
		let second = row.iter().any(|p| !p.title.1.is_empty());
		let head = if second { HEAD + LEAD } else { HEAD };
		for (i, name) in plan.labels.iter().enumerate() {
			let at = y + ROW.mul_add(i as f64, head) + ROW / 2.0;
			text(out, PAD, at, "start", "fg", &fit(name, label));
		}
		let mut x = PAD + label;
		for &Panel { measure, domain: (low, high), title: (first, second), figures, width } in row {
			x += GAP;
			// One line stands right above the bars.
			let last = y + head - HEAD / 2.0;
			if second.is_empty() {
				text(out, x, last, "start", "muted", &fit(first, width));
			} else {
				text(out, x, last - LEAD, "start", "muted", &fit(first, width));
				text(out, x, last, "start", "muted", &fit(second, width));
			}
			let place = |v: f64| x + (v - low) / (high - low) * bar;
			for (i, value) in measure.values.iter().enumerate() {
				let at = y + ROW.mul_add(i as f64, head) + ROW / 2.0;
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
			x += width;
		}
		y += ROW.mul_add(plan.labels.len() as f64, head) + if rest.is_empty() { PAD } else { GAP };
	}
	(width, y)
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

/// Draws a plot per group of measures, one under another; returns the
/// drawing's size.
fn lines(out: &mut String, plan: &Plan) -> (f64, f64) {
	let (w, h) = PLOT;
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
			.fold(0.0, f64::max);
	let n = plan.labels.len();
	let at = |i: usize| left + w * i as f64 / (n - 1) as f64;
	let label = plan
		.labels
		.iter()
		.map(|l| text_width(l))
		.fold(0.0, f64::max)
		.min(LABELS);
	let step = (((label + GAP) * (n - 1) as f64 / w).ceil() as usize).max(1);
	// Half of the outer labels hangs over the plot's ends.
	let width = left + w + PAD.max(label / 2.0);
	let mut y = PAD;
	for (group, axis) in plots {
		let mut x = left;
		for (color, &i) in COLORS.iter().zip(&group) {
			let name = fit(&plan.measures[i].name, w - 14.0);
			let wide = 14.0 + text_width(&name);
			if x > left && x + wide > left + w {
				x = left;
				y += HEAD;
			}
			let _ = write!(
				out,
				"<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"4\" fill=\"var(--{color})\"/>",
				x + 4.0,
				y + HEAD / 2.0,
			);
			text(out, x + 14.0, y + HEAD / 2.0, "start", "muted", &name);
			x += wide + GAP;
		}
		y += HEAD + 8.0;
		let place = |v: f64| y + h - (v - axis.low) / (axis.high - axis.low) * h;
		for (value, label) in axis.ticks() {
			let _ = write!(
				out,
				"<path d=\"M{left:.1} {0:.1}H{1:.1}\" stroke=\"var(--border)\"/>",
				place(value),
				left + w,
			);
			text(out, left - 8.0, place(value), "end", "muted", &label);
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
		y += h + HEAD + ROW;
	}
	(width, y - ROW + PAD)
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
		(0..=count).map(move |i| {
			let value = self.step.mul_add(i as f64, self.low);
			let shown = value / unit.scale;
			let minus = if shown < -step / 2.0 { "−" } else { "" };
			let space = if unit.text.is_empty() { "" } else { space };
			(value, format!("{minus}{sign}{:.decimals$}{space}{}", shown.abs(), unit.text))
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
