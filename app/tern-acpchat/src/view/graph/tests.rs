use std::borrow::Cow;

use stencil_markdown::{Block, parse};

use super::{
	plan::{Plan, plan},
	with_charts,
};

/// The plan of Markdown table `source`.
fn planned(source: &str) -> Option<Plan> {
	let options = stencil_markdown::Options { math: super::Math::Off, ..Default::default() };
	let document = parse(source, &options);
	let Some(Block::Table { head, rows, .. }) = document.blocks.last() else {
		panic!("no table in {source}");
	};
	plan(head, rows)
}

/// Measure `name`'s values.
fn values(plan: &Plan, name: &str) -> Vec<Option<f64>> {
	let m = plan
		.measures
		.iter()
		.find(|m| m.name == name)
		.unwrap_or_else(|| panic!("no measure {name}"));
	m.values
		.iter()
		.map(|v| v.as_ref().map(|n| n.value))
		.collect()
}

/// The SVG sources in `text`.
fn drawings(text: &str) -> Vec<String> {
	let options = stencil_markdown::Options { recover_svg: true, ..Default::default() };
	parse(text, &options)
		.blocks
		.iter()
		.filter_map(|b| match b {
			Block::Svg { source, closed: true } => Some(source.to_string()),
			_ => None,
		})
		.collect()
}

const GIB: f64 = 1_073_741_824.0;
const TABLE: &str = "| Model | Cost |\n|---|---|\n| a | $3 |\n| b | $5 |\n| c | $9 |\n";

#[test]
fn cells_read_as_numbers_of_one_base_unit() {
	let p = planned(
		"| Build | Time | Size (MB) | Cost | Change | Hits |\n|-|-|-|-|-|-|\n| a | 900 ms | 1.5 | \
		 $1.2k | −3.5% | ~1,204 |\n| **b** | 1m 30s | 2 | $900 | +4% | 12k (peak) |\n| c | 0 | – | \
		 $1B | 0% | 3 |\n| d | 2 h | 500 KB | $0.50 | 1% | 4 |",
	)
	.expect("a plan");
	assert!(!p.ordered);
	assert_eq!(p.labels, ["a", "b", "c", "d"]);
	assert_eq!(values(&p, "Time"), [Some(0.9), Some(90.0), Some(0.0), Some(7_200.0)]);
	assert_eq!(values(&p, "Size (MB)"), [Some(1.5e6), Some(2e6), None, Some(5e5)]);
	assert_eq!(values(&p, "Cost"), [Some(1_200.0), Some(900.0), Some(1e9), Some(0.5)]);
	assert_eq!(values(&p, "Change"), [Some(-3.5), Some(4.0), Some(0.0), Some(1.0)]);
	assert_eq!(values(&p, "Hits"), [Some(1_204.0), Some(12_000.0), Some(3.0), Some(4.0)]);
}

#[test]
fn a_column_that_is_not_all_one_kind_of_number_is_no_measure() {
	for cells in [
		["1 ms", "2 MB", "3 ms"],
		["1", "two", "3"],
		["1.2.3", "1.2.4", "1.3.0"],
		["2026-01-02", "2026-01-03", "2026-01-04"],
		["10:30", "11:30", "12:30"],
		["10/12/2026", "11/12/2026", "12/12/2026"],
		["2026-10-11", "2026-11-12", "2026-12-13"],
		["3 kg", "500 g", "2 kg"],
		["$3/mo", "$30/yr", "$5/mo"],
		["5 → 3", "6 → 2", "7 → 1"],
		["1 234", "2 345", "3 456"],
		["10+", "20+", "30+"],
		["3-1", "2-0", "5-4"],
		["12a", "12b", "13a"],
		["1–2k", "900", "$5"],
		["007", "008", "009"],
		["3,5", "4,5", "5,5"],
		["<5", "6", "7"],
		["4", "4", "4"],
		["4", "-", "-"],
	] {
		let [a, b, c] = cells;
		let table = format!("| Name | X |\n|-|-|\n| a | {a} |\n| b | {b} |\n| c | {c} |");
		assert_eq!(planned(&table), None, "{cells:?}");
	}
}

#[test]
fn a_cell_counts_by_its_first_number_and_shows_its_own_text() {
	for (cells, read) in [
		(["9.3 / 10", "8 / 10", "7.5/10"], [9.3, 8.0, 7.5]),
		(["93 / 250 GiB", "1 / 2 TiB", "4 GiB"], [93.0 * GIB, 1_024.0 * GIB, 4.0 * GIB]),
		(["3 of 4", "1 of 4", "4 of 4"], [3.0, 1.0, 4.0]),
		(["0.54 / 0.61", "0.5 / 0.7", "0.4"], [0.54, 0.5, 0.4]),
		(["3.1 s + 0.2 s", "900 ms", "2m 14s warm"], [3.1, 0.9, 134.0]),
		(["7.5–8.0", "6-7", "9"], [7.5, 6.0, 9.0]),
		(["7–8 s", "900 ms – 1 s", "1 to 2 min"], [7.0, 0.9, 60.0]),
		(["1–2k", "900–1.2k", "5"], [1_000.0, 900.0, 5.0]),
		(["69 s cold", "12 s", "8 s, warm"], [69.0, 12.0, 8.0]),
		(["27B dense", "35B MoE", "8B"], [27.0, 35.0, 8.0]),
		(["9.4 (inverted)", "8 inverted", "7"], [9.4, 8.0, 7.0]),
		(["8.3 P", "6.6 F", "7 P"], [8.3, 6.6, 7.0]),
		(["12 ms -3%", "14 ms +2%", "9 ms ✓"], [0.012, 0.014, 0.009]),
		(["$1.2 million", "$900k", "$2M"], [1.2e6, 9e5, 2e6]),
	] {
		let [a, b, c] = cells;
		let p = planned(&format!("| Name | X |\n|-|-|\n| a | {a} |\n| b | {b} |\n| c | {c} |"));
		let p = p.unwrap_or_else(|| panic!("no plan of {cells:?}"));
		for ((n, cell), value) in p.measures[0].numbers().zip(cells).zip(read) {
			assert!((n.value - value).abs() <= value * 1e-9, "{cell}: {}", n.value);
			assert_eq!(n.text, cell);
		}
	}
}

#[test]
fn a_lone_nearly_flat_count_gets_no_bars() {
	for cells in [
		["3,179 passed, 14 skipped", "3,192 passed, 14 skipped", "3,184 passed, 8 skipped"],
		["6/6 PASS", "6/6 PASS", "5/6 PASS"],
	] {
		let [a, b, c] = cells;
		let table =
			format!("| Run | Tests |\n|-|-|\n| alpha | {a} |\n| beta | {b} |\n| gamma | {c} |");
		assert!(drawings(&with_charts(&table, false)).is_empty(), "{cells:?}");
		let trend = table
			.replace("alpha", "Mon")
			.replace("beta", "Tue")
			.replace("gamma", "Wed");
		assert!(planned(&trend).expect("a trend").ordered);
	}
	assert!(planned("| Run | Tests |\n|-|-|\n| a | 1/6 |\n| b | 6/6 |\n| c | 5/6 |").is_some());
}

#[test]
fn pr_columns_plot_measurements_but_not_pull_request_numbers() {
	let table = |[a, b, c]: [&str; 3]| {
		format!("| Model | All PR |\n|-|-|\n| a | {a} |\n| b | {b} |\n| c | {c} |")
	};
	let p = planned(&table(["0.38", "0.39", "0.41"])).expect("a PR score");
	assert_eq!(values(&p, "All PR"), [Some(0.38), Some(0.39), Some(0.41)]);
	for ids in [["12", "48", "57"], ["#12", "#48", "#57"], ["#12", "48", "57"]] {
		assert!(planned(&table(ids)).is_none(), "{ids:?}");
	}
	let labels = "| PR | Latency |\n|-|-|\n| 12 | 3 ms |\n| 48 | 1 ms |\n| 57 | 4 ms |";
	assert!(!planned(labels).expect("a chart by PR number").ordered);
}

#[test]
fn a_second_range_or_long_remark_does_not_hide_the_first_number() {
	let remark = "要確認 ".repeat(48);
	let p = planned(&format!(
		"| Run | Time | Score |\n|-|-|-|\n| a | 3.1 s + 4.5–5.6 s | 9.3 / 10 PASS — best of all in \
		 this set |\n| b | 900 ms | 7.3 / 10 PASS — took more attempts than expected |\n| c | 4 s + \
		 5.2–5.8 s | 6.1 / 10 PASS — {remark} |",
	))
	.expect("a chart with both columns");
	assert_eq!(values(&p, "Time"), [Some(3.1), Some(0.9), Some(4.0)]);
	assert_eq!(values(&p, "Score"), [Some(9.3), Some(7.3), Some(6.1)]);
}

#[test]
fn power_limit_lines_keep_ranges_with_shared_units() {
	let p = planned(
		"| Limit | Power | Clock | Temp |\n|-|-|-|-|\n| 80 W | 72 W | 2240–2450 MHz | 62–64 °C |\n| \
		 120 W | 113 W | 2570–2610 MHz | 71–74 °C |\n| 160 W | 156 W | 2745–2835 MHz | 77–79 °C |",
	)
	.expect("power over three limits");
	assert!(p.ordered);
	assert_eq!(values(&p, "Power"), [Some(72.0), Some(113.0), Some(156.0)]);
	assert_eq!(values(&p, "Clock"), [Some(2240.0), Some(2570.0), Some(2745.0)]);
	assert_eq!(values(&p, "Temp"), [Some(62.0), Some(71.0), Some(77.0)]);
}

#[test]
fn repeated_categories_use_the_second_label_when_it_disambiguates() {
	let table = "| Kind | Variant | Count |\n|-|-|-|\n| image | a | 2 |\n| image | b | 8 |\n| \
	             video | a | 4 |";
	let p = planned(table).expect("one category per pair");
	assert_eq!(p.labels, ["image / a", "image / b", "video / a"]);
	assert_eq!(values(&p, "Count"), [Some(2.0), Some(8.0), Some(4.0)]);
	assert!(planned(&table.replace("image | b", "image | a")).is_none());
	assert!(planned(&table.replace("| a |", "| 1 |").replace("| b |", "| 2 |")).is_none());
}

#[test]
fn a_table_losing_most_of_its_numbers_gets_no_chart() {
	let table = |b: &str| {
		format!(
			"| Name | Left | A | B |\n|-|-|-|-|\n| a | 2 | 1 ms | {b} |\n| b | 0 | 2 MB | 5 |\n| c | \
			 0 | 3 | 6 |"
		)
	};
	assert_eq!(planned(&table("crashed")), None);
	assert_eq!(planned(&table("4")).map(|p| p.measures.len()), Some(2));
	// Versions and dates were never numbers to lose.
	let other = "| Crate | Version | Released | Lines |\n|-|-|-|-|\n| a | 1.2.3 | 2026-01-02 | 5 \
	             |\n| b | 1.3.0 | 2026-02-02 | 7 |\n| c | 2.0.1 | 2026-03-02 | 9 |";
	assert_eq!(planned(other).map(|p| p.measures.len()), Some(1));
}

#[test]
fn before_and_after_in_a_unit_per_row_plot_the_change() {
	let shown = |p: &Plan| {
		assert_eq!(p.measures.len(), 1);
		p.measures[0]
			.numbers()
			.map(|n| n.text.clone())
			.collect::<Vec<_>>()
	};
	let rows = [
		"| Startup | 1.2 s | 900 ms |",
		"| Memory | 200 MB | 210 MB |",
		"| Crashes | 4 | 0 |",
		"| Errors | 0 | 3 |",
		"| Files | 12 | 12 |",
	]
	.join("\n");
	let p = planned(&format!("| Metric | Before | After |\n|-|-|-|\n{rows}")).expect("a plan");
	assert_eq!(p.measures[0].name, "Before → After");
	// From nothing there is no percentage, so that row goes.
	assert_eq!(p.labels, ["Startup", "Memory", "Crashes", "Files"]);
	assert_eq!(shown(&p), ["−25%", "+5.0%", "−100%", "0.0%"]);

	// The agent's own percentages are kept.
	let p = planned(
		"| Metric | Before | After | Change |\n|-|-|-|-|\n| Startup | 1.2 s | 0.9 s | −25% |\n| \
		 Memory | 200 MB | 210 MB | +5% |\n| Crashes | 4 | 1 | -75% ✓ |",
	)
	.expect("a plan");
	assert_eq!(p.measures[0].name, "Change");
	assert_eq!(shown(&p), ["−25%", "+5%", "-75% ✓"]);

	// In one unit, the values themselves compare.
	let p = planned(
		"| Test | Before | After |\n|-|-|-|\n| a | 3 s | 2 s |\n| b | 5 s | 4 s |\n| c | 9 s | 1 s |",
	)
	.expect("a plan");
	assert_eq!(p.measures.len(), 2);
}

#[test]
fn rows_without_a_number_take_no_line_of_bars() {
	let table = |labels: [&str; 4]| {
		let [a, b, c, d] = labels;
		format!("| X | N |\n|-|-|\n| {a} | 1 |\n| {b} | – |\n| {c} | 2 |\n| {d} | 3 |")
	};
	assert_eq!(
		planned(&table(["a", "b", "c", "d"]))
			.expect("a plan")
			.labels,
		["a", "c", "d"]
	);
	let days = ["Mon", "Tue", "Wed", "Thu"];
	assert_eq!(planned(&table(days)).expect("a plan").labels, days);
}

#[test]
fn long_titles_break_into_two_lines() {
	let out = with_charts(
		"| Run | Distinct items @0.45 | Distinct items @0.52 | Hits |\n|-|-|-|-|\n| a | 1 | 4 | 7 \
		 |\n| b | 2 | 5 | 8 |\n| c | 3 | 6 | 9 |\n",
		false,
	);
	let svg = drawings(&out).remove(0);
	for part in [">Distinct<", ">items @0.45<", ">items @0.52<", ">Hits<"] {
		assert!(svg.contains(part), "{part} in {svg}");
	}
	assert!(!svg.contains('…'), "{svg}");
}

#[test]
fn identifiers_and_mixed_metrics_are_not_plotted() {
	for table in [
		"| File | Line |\n|-|-|\n| a | 10 |\n| b | 20 |\n| c | 35 |",
		"| Host | Exit code |\n|-|-|\n| a | 0 |\n| b | 1 |\n| c | 127 |",
		"| Metric | Value |\n|-|-|\n| Files | 12 |\n| Lines | 3400 |\n| Tests | 88 |",
		"| A | B |\n|-|-|\n| 5 | 1 |\n| 2 | 2 |\n| 9 | 3 |",
		"| Name | N |\n|-|-|\n| a | 1 |\n| b | 2 |",
		"| Name | N |\n|-|-|\n| a | 1 |\n| a | 2 |\n| b | 3 |",
	] {
		assert_eq!(planned(table), None, "{table}");
	}
	let timed = "| Metric | Value |\n|-|-|\n| p50 | 12 ms |\n| p95 | 40 ms |\n| p99 | 1.2 s |";
	assert_eq!(planned(timed).map(|p| p.measures.len()), Some(1));
}

#[test]
fn sums_are_left_out_and_row_numbers_skipped() {
	let p = planned(
		"| # | Crate | Lines |\n|-|-|-|\n| 1 | ui | 10 |\n| 2 | gfx | 30 |\n| 3 | vt | 20 |\n| | \
		 **Total** | 60 |",
	)
	.expect("a plan");
	assert_eq!(p.axis, "Crate");
	assert_eq!(p.labels, ["ui", "gfx", "vt"]);
	assert_eq!(values(&p, "Lines"), [Some(10.0), Some(30.0), Some(20.0)]);
}

#[test]
fn sequences_plot_in_reading_order() {
	for (labels, ordered) in [
		(["2026-12-01", "2027-01-01", "2027-02-01"], true),
		(["Jan", "Feb", "Mar"], true),
		(["Dec 2026", "Jan 2027", "Feb 2027"], true),
		(["Q3 2026", "Q4 2026", "Q1 2027"], true),
		(["Week 9", "Week 10", "Week 11"], true),
		(["512 B", "4 KB", "1 MB"], true),
		(["Nov", "Dec", "Jan"], false),
		(["Model 1", "Model 2", "Model 3"], false),
	] {
		let [a, b, c] = labels;
		let up = format!("| When | N |\n|-|-|\n| {a} | 1 |\n| {b} | 2 |\n| {c} | 3 |");
		assert_eq!(planned(&up).expect("a plan").ordered, ordered, "{labels:?}");
	}
	let down = "| Day | N |\n|-|-|\n| 2026-01-03 | 3 |\n| 2026-01-02 | 2 |\n| 2026-01-01 | 1 |";
	let p = planned(down).expect("a plan");
	assert_eq!(p.labels, ["2026-01-01", "2026-01-02", "2026-01-03"]);
	assert_eq!(values(&p, "N"), [Some(1.0), Some(2.0), Some(3.0)]);
}

#[test]
fn a_chart_follows_its_table_and_keeps_the_rest() {
	let text = format!("Costs:\n\n{TABLE}\nThen [more][m].\n\n[m]: https://example.com\n");
	let out = with_charts(&text, false);
	assert_eq!(drawings(&out).len(), 1);
	let (before, after) = out.split_once("```svg\n").expect("a fence");
	let (_, after) = after.split_once("\n```\n\n").expect("a closed fence");
	assert_eq!(format!("{before}{after}"), text);
	assert!(before.ends_with("| c | $9 |\n\n"));
	// A table ending the text without a line end still ends before the fence.
	assert_eq!(drawings(&with_charts(TABLE.trim_end(), false)).len(), 1);
}

#[test]
fn a_finished_reply_charts_the_table_before_its_unterminated_closing_line() {
	let closing = "The cheapest model is a.";
	let text = format!("{TABLE}\n{closing}");
	assert_eq!(with_charts(&text, true), text);
	let out = with_charts(&text, false);
	assert_eq!(drawings(&out).len(), 1);
	assert!(out.starts_with(&format!("{TABLE}\n```svg\n")));
	assert!(out.ends_with(&format!("\n```\n\n{closing}")));
}

#[test]
fn a_table_still_being_written_waits_for_its_end() {
	assert!(matches!(with_charts(TABLE, true), Cow::Borrowed(_)));
	let mut drawn = false;
	let text = format!("{TABLE}\nAnd so on.\n\nDone.");
	for end in 0..=text.len() {
		let out = with_charts(&text[..end], true);
		let now = !drawings(&out).is_empty();
		assert!(now || !drawn, "the chart went away at {end}");
		drawn = now;
	}
	assert!(drawn);
}

#[test]
fn tables_in_code_and_ones_the_agent_drew_get_no_chart() {
	for text in [
		format!("```\n{TABLE}```\n"),
		format!("{TABLE}\n```mermaid\npie\n\"a\": 1\n```\n"),
		format!("{TABLE}\n```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n```\n"),
		"a | b, and no table".to_owned(),
	] {
		assert!(matches!(with_charts(&text, false), Cow::Borrowed(_)), "{text}");
	}
}

#[test]
fn labels_cannot_break_out_of_the_drawing() {
	let text = "| Flag | Uses |\n|-|-|\n| `<b> & \"q\"` | 1 |\n| ``a ``` b`` | 2 |\n| \
	            日本語の長いラベル日本語の長いラベル日本語 | 3 |\n";
	let out = with_charts(text, false);
	let [svg] = &drawings(&out)[..] else {
		panic!("not one drawing in {out}");
	};
	assert!(svg.contains("&lt;b&gt; &amp; &quot;q&quot;"), "{svg}");
	assert!(svg.ends_with("</svg>"));
	assert!(svg.contains('…'));
}

#[test]
fn an_axis_spans_its_values_on_round_ticks() {
	let svg = |cells: [&str; 3]| {
		let [a, b, c] = cells;
		let table = format!("| Day | V |\n|-|-|\n| Mon | {a} |\n| Tue | {b} |\n| Wed | {c} |\n");
		drawings(&with_charts(&table, false)).remove(0)
	};
	let far = svg(["97%", "98%", "99%"]);
	assert!(far.contains(">97.0%<") && far.contains(">99.0%<") && !far.contains(">0.0%<"), "{far}");
	let money = svg(["-$1k", "$0", "$3k"]);
	assert!(money.contains(">−$1k<") && money.contains(">$3k<"), "{money}");
	let times = svg(["800 ms", "1.2 s", "2 s"]);
	assert!(times.contains(">0.0 s<") && times.contains(">2.0 s<"), "{times}");
}

/// What `svg` draws on a phone.
fn phone(svg: &str) -> Vec<&str> {
	let Some((_, rest)) = svg.split_once("<metadata>") else {
		return Vec::new();
	};
	let (drawings, _) = rest.split_once("</metadata>").expect("its end");
	drawings.split_inclusive("</svg>").collect()
}

/// A text in a drawing: what it says and the box it takes at most.
#[derive(Debug)]
struct Said<'a> {
	text:   &'a str,
	left:   f64,
	right:  f64,
	middle: f64,
}

/// Attribute `name` of the element `tag` starts with.
fn attribute<'a>(tag: &'a str, name: &str) -> &'a str {
	tag.split_once(&format!("{name}=\""))
		.and_then(|(_, rest)| rest.split('"').next())
		.unwrap_or_else(|| panic!("no {name} in {tag}"))
}

fn said(svg: &str) -> Vec<Said<'_>> {
	let number = |tag, name| -> f64 { attribute(tag, name).parse().expect("a number") };
	svg.split("<text ")
		.skip(1)
		.map(|element| {
			let (tag, rest) = element.split_once('>').expect("a tag");
			let text = rest.split('<').next().unwrap_or_default();
			let (x, wide) = (number(tag, "x"), text.chars().count() as f64 * 6.8);
			let left = match attribute(tag, "text-anchor") {
				"start" => x,
				"middle" => x - wide / 2.0,
				_ => x - wide,
			};
			Said { text, left, right: left + wide, middle: number(tag, "y") }
		})
		.collect()
}

/// Every text and point of `svg` lies inside it, and no text on another.
fn readable(svg: &str) {
	let size = |name| attribute(svg, name).parse::<f64>().expect("a size");
	let (width, height) = (size("width"), size("height"));
	let texts = said(svg);
	for (i, a) in texts.iter().enumerate() {
		// A drawing's size is in whole pixels.
		let inside = a.left >= 0.0 && a.right <= width + 0.5 && a.middle < height;
		assert!(inside, "{a:?} in {width} × {height}");
		for b in &texts[i + 1..] {
			let apart = (a.middle - b.middle).abs() >= 12.0;
			assert!(apart || a.right <= b.left || b.right <= a.left, "{a:?} covers {b:?}");
		}
	}
	let mut last = 0.0;
	for dot in svg.split("<circle ").skip(1) {
		let x: f64 = attribute(dot, "cx").parse().expect("a number");
		assert!((0.0..=width).contains(&x), "{x} in {width}");
		// A new plot, or its name's mark, starts over at the left.
		assert!(x > last || x < width / 2.0, "the line runs back from {last} to {x}");
		last = x;
	}
}

#[test]
fn a_phone_gets_every_name_and_figure_in_drawings_its_screen_holds() {
	let table = |head: &str, rows: usize, row: &dyn Fn(usize) -> String| {
		let rule = "|-".repeat(head.matches('|').count() - 1);
		format!("{head}\n{rule}|\n{}", (0..rows).map(row).collect::<String>())
	};
	let wide = "| Build | Startup | Recall | Requests | Peak memory | Cost per day |";
	for (table, drawings_of, cells) in [
		(
			table(wide, 7, &|i| {
				format!(
					"| Reader large, batch of {i}, offline | 1{i}.5 s | 0.{}1 | {} | {i}.25 GiB | \
					 $4{i} |\n",
					i + 2,
					1_200 + i * 40,
				)
			}),
			3,
			true,
		),
		// More rows than a screen holds.
		(
			table("| Crate | Build |", 24, &|i| format!("| crate {i} with its docs | {i}.5 s |\n")),
			2,
			true,
		),
		(
			table("| Host | CPU | Free | Disk |", 4, &|i| {
				format!("| h{i} | 1{i}% | {i}.5 GiB | 2{i} GB (fast) |\n")
			}),
			1,
			true,
		),
		(
			"| What is measured | Before | After |\n|-|-|-|\n| Cold start of the service | 12.4 s | \
			 3.1 s |\n| Memory of an idle worker | 2.5 GiB | 310 MiB |\n| Lines in the lock file | \
			 12,000 | 7,000 |"
				.to_owned(),
			1,
			false,
		),
		(
			"| Power limit | Clock | Draw at the wall |\n|-|-|-|\n| 500 W (before) | 1,987 MHz | \
			 ~730 W |\n| 575 W (stock) | 2,602 MHz | ~805 W |\n| 600 W (most) | 2,745–2,835 MHz | \
			 ~830 W |"
				.to_owned(),
			1,
			false,
		),
	] {
		let svg = drawings(&with_charts(&table, false)).remove(0);
		let phone = phone(&svg);
		assert_eq!(phone.len(), drawings_of, "drawings for {table}");
		for svg in &phone {
			readable(svg);
			assert!(!svg.contains('…'), "{svg}");
			let size = |name| attribute(svg, name).parse::<f64>().expect("a size");
			assert!(size("width") <= 304.0 && size("height") <= 560.0, "{svg}");
		}
		let texts: Vec<&str> = phone
			.iter()
			.flat_map(|svg| said(svg))
			.map(|t| t.text)
			.collect();
		for cell in table
			.lines()
			.skip(2)
			.filter(|_| cells)
			.flat_map(|l| l.split('|'))
		{
			let cell = cell.trim();
			assert!(cell.is_empty() || texts.contains(&cell), "{cell} is missing in {texts:?}");
		}
	}
	// One that a phone shows whole needs no second drawing.
	let small = drawings(&with_charts("| N | A |\n|-|-|\n| a | 1 |\n| b | 2 |\n| c | 4 |", false));
	assert_eq!(small.len(), 1);
}

#[test]
fn an_axis_of_tiny_or_huge_numbers_leaves_room_for_its_line() {
	let tiny = |last| format!("0.{}{last} s", "0".repeat(47));
	let huge = |first| format!("{first}{}", "0".repeat(30));
	let long = |n| format!("{n} answersfromeveryhostofthefleet");
	for cells in [[1, 2, 3].map(tiny), [1, 2, 3].map(huge), [10, 20, 30].map(long)] {
		let [a, b, c] = &cells;
		let table = format!("| Day | V |\n|-|-|\n| Mon | {a} |\n| Tue | {b} |\n| Wed | {c} |\n");
		let charts = drawings(&with_charts(&table, false));
		let [svg] = &charts[..] else {
			panic!("no chart for {table}");
		};
		let (wide, _) = svg.split_once("<metadata>").expect("a phone's too");
		for svg in phone(svg).into_iter().chain([wide]) {
			readable(svg);
		}
	}
}

#[test]
fn names_that_start_alike_still_differ_once_cut() {
	for names in [
		// At their end, without and with a word before.
		[
			"reader-large-offline-int8-cosine-step-1000",
			"reader-large-offline-int8-cosine-step-2000",
			"Model reader-large-offline-int8-cosine-step-1000",
			"Model reader-large-offline-int8-cosine-step-2000",
		],
		// In the middle, and two of them again at the end.
		[
			"Encoder (1280 wide, 124 frames) / int8 and the default attention, step 1",
			"Encoder (1280 wide, 124 frames) / int8 and the default attention, step 2",
			"Encoder (1280 wide, 124 frames) / bf16 and the default attention, step 1",
			"Encoder",
		],
		// One is the start of another; one ends in an ellipsis itself.
		[
			"The very long name of a thing that is measured",
			"The very long name of a thing that is measured twice",
			"The very long name of a thing t…",
			"The very long name of a…",
		],
	] {
		let rows = [1, 2, 3, 4]
			.map(|n| format!("| {} | {n} |\n", names[n - 1]))
			.concat();
		let svg = drawings(&with_charts(&format!("| Run | Score |\n|-|-|\n{rows}"), false)).remove(0);
		let (wide, _) = svg.split_once("<metadata>").expect("a phone's too");
		for svg in phone(&svg).into_iter().chain([wide]) {
			readable(svg);
			let mut drawn: Vec<&str> = said(svg)
				.iter()
				.filter(|t| t.left == 8.0 && t.text != "Score")
				.map(|t| t.text)
				.collect();
			drawn.sort_unstable();
			drawn.dedup();
			assert_eq!(drawn.len(), 4, "{names:?} read {drawn:?}");
		}
	}
	// Names that differ anyway keep their start.
	let apart = "| Task | Time |\n|-|-|\n| Build of the chat and all it needs | 31 s |\n| Tests | \
	             12 s |\n| Lint | 4 s |";
	let svg = drawings(&with_charts(apart, false)).remove(0);
	assert!(svg.contains(">Build of the chat and all it…<"), "{svg}");
}
