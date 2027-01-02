//! A provider's usage widget in the bar: how much of its limits omp says is
//! spent or left (`Settings::usage_remaining`), Fable and every other
//! headline window included.
//!
//! - `stack` (*Windows*, the default): the logo, then each headline window
//!   (`5h`, `7d`, `Fab`) as its label and share over a hairline meter, the
//!   fullest one with its time to reset. Every window shows at once, each with
//!   its own gauge, and the one that stops you first says when it lifts.
//! - `bar` (*Accounts*): the fullest window's pooled bar with a tick per
//!   account at that account's own share (red when spent), then its share,
//!   label and reset: the spread over the accounts at a glance.
//! - `ring` (*Rings*): concentric rings, one per headline window (the shortest
//!   outside), then the fullest share, its label and reset.
//! - `text` (*Text*): the generic face's text, `14% 1h05m · 81% 1h21m · Fab
//!   69%`.
//!
//! Before omp answered, after it failed or for a provider it doesn't report,
//! every style shows the generic face (`…`, `—`, nothing). The tooltip and
//! the level are the generic face's; the card tells the rest.

use stencil_ui::{
	InlineStyle, SvgElement, Tag,
	css::{Length, Property, Value},
};

use super::{
	super::{
		draw::{Glyph, Tree, logo},
		tree::El,
	},
	Cx, Face, StyleDef, reading,
};
use crate::{
	usage::{Provider, Side, Window, left},
	widgets::Style,
};

/// Its styles, the default first.
pub const STYLES: &[StyleDef] = &[
	StyleDef { word: "stack", label: "widgets.skins_usage.windows" },
	StyleDef { word: "bar", label: "widgets.skins_usage.accounts" },
	StyleDef { word: "ring", label: "widgets.skins_usage.rings" },
	Style::Text.def(),
];

/// The most headline windows a style draws.
const MOST: usize = 3;

/// What provider `provider`'s widget shows in style `style` (a word of
/// [`STYLES`]).
pub fn face(cx: &Cx<'_>, provider: &str, style: &str) -> Face {
	let generic = super::super::face::usage(cx, provider, Style::Text);
	let Some((p, _)) = cx.app.widgets.feeds.provider(provider) else {
		return generic;
	};
	let Face::Meter(meter, _) = &generic else {
		return generic;
	};
	let (title, level, tone) = (meter.title.clone(), meter.level, meter.tone.clone());
	let shown = shown(p);
	if style == "text" || shown.is_empty() {
		return generic;
	}
	let side = Side::of(cx.app.session.settings.usage_remaining);
	let mut els = vec![El::icon("wg-ico", Glyph::Icon(logo(provider)))];
	match style {
		"bar" => els.extend(accounts(p, &shown, cx, side)),
		"ring" => els.extend(rings(p, &shown, cx, side)),
		_ => els.push(stack(p, &shown, cx, side)),
	}
	Face::Tree(Tree { els, title, level, tone, click: None })
}

/// Windows `shown` (indices into `p.windows`) side by side: label, share and
/// a meter under them each, the fullest with its reset.
fn stack(p: &Provider, shown: &[usize], cx: &Cx<'_>, side: Side) -> El {
	let peak = fullest(p, shown);
	El::span("wg-usage-stack").kids(shown.iter().map(|&i| {
		let w = &p.windows[i];
		let reset = match (i == peak, w.resets) {
			(true, Some(at)) => left(at, cx.now),
			_ => String::new(),
		};
		let none = reset.is_empty();
		El::span("wg-usage-win")
			.attr("data-level", level(w.pressure()))
			.kid(El::span("wg-usage-k").text(p.window_name(w, true)))
			.kid(reading("wg-usage-v", w.widget_pct(side), "100%"))
			.kid(reading("wg-usage-r", reset, widest_reset(w)).class_if("none", none))
			.kid(El::span("wg-usage-m").kid(El::span("wg-usage-f").style(fill(w.share(side)))))
	}))
}

/// The fullest of windows `shown`: its pooled bar with a tick per account
/// (two or more), then its share, label and reset.
fn accounts(p: &Provider, shown: &[usize], cx: &Cx<'_>, side: Side) -> Vec<El> {
	let i = fullest(p, shown);
	let w = &p.windows[i];
	let cells: Vec<(f32, bool)> = p
		.accounts
		.iter()
		.filter_map(|a| a.cells.get(i)?.as_ref())
		.map(|c| (c.used, c.exhausted))
		.collect();
	let ticks = if cells.len() > 1 { cells } else { Vec::new() };
	let pool = El::span("wg-usage-pool")
		.attr("data-level", level(w.pressure()))
		.kid(El::span("wg-usage-pf").style(fill(w.share(side))))
		.kids(ticks.into_iter().map(|(used, spent)| {
			El::span("wg-usage-tick")
				.attr("data-level", if spent { "bad" } else { level(used) })
				.style(fill(side.share(used, spent)))
		}));
	vec![pool, figure(p, w, cx, side)]
}

/// Concentric rings, one per window of `shown` (the first outside), then
/// the fullest share, its label and reset.
fn rings(p: &Provider, shown: &[usize], cx: &Cx<'_>, side: Side) -> Vec<El> {
	/// Each ring's radius in the 16-unit box, outside in: past the sheet's
	/// 1.4 stroke a unit apart, so the rings don't blur into one disc.
	const RADII: [f64; MOST] = [7.3, 4.8, 2.3];
	let svg =
		El::svg("wg-usage-rings", 16.0, 16.0).kids(shown.iter().zip(RADII).flat_map(|(&i, r)| {
			let w = &p.windows[i];
			let share = w.share(side);
			let circle = |class: &str| {
				El::new(Tag::SvgElement(SvgElement::Circle), class)
					.attr("cx", "8")
					.attr("cy", "8")
					.attr("r", format!("{r}"))
			};
			[
				circle("wg-usage-rt"),
				circle("wg-usage-ra")
					.class_if("empty", share <= 0.0)
					.attr("data-level", level(w.pressure()))
					.attr("pathLength", "1")
					.attr("transform", "rotate(-90 8 8)")
					.style(InlineStyle::new().with(
						Property::StrokeDasharray,
						Value::Dashes([Length::Px(super::gauge(share)), Length::Px(1.0)].into()),
					)),
			]
		}));
	vec![svg, figure(p, &p.windows[fullest(p, shown)], cx, side)]
}

/// Window `w`'s share (tinted by its level), label and time to reset, on
/// one baseline (their fonts differ: centring each apart lifts the label),
/// over an unseen room of the widest share and reset: the figure holds its
/// width as they change, its slack after the reset instead of a hole
/// between the gauge and the share.
fn figure(p: &Provider, w: &Window, cx: &Cx<'_>, side: Side) -> El {
	let reset = w.resets.map_or_default(|at| left(at, cx.now));
	let none = reset.is_empty();
	let name = p.window_name(w, true);
	let row = |class: &str, share: String, reset: String| {
		El::span(class)
			.kid(
				El::span("wg-usage-v")
					.text(share)
					.attr("data-level", level(w.pressure())),
			)
			.kid(El::span("wg-usage-k").text(name.clone()))
			.kid(El::span("wg-usage-r").text(reset).class_if("none", none))
	};
	El::span("wg-usage-fig")
		.kid(
			row("wg-usage-room", String::from("100%"), widest_reset(w).into())
				.attr("aria-hidden", "true"),
		)
		.kid(row("wg-usage-row", w.widget_pct(side), reset))
}

/// The widest time to reset window `w` reads (`left`): `0h00m` within 10
/// hours, else `00h00m` (as wide as `29d23h`).
const fn widest_reset(w: &Window) -> &'static str {
	match w.duration {
		Some(d) if d.as_secs() <= 10 * 3_600 => "0h00m",
		_ => "00h00m",
	}
}

/// The windows a style draws (indices into `p.windows`): the headline
/// ones, the fullest [`MOST`] of them in their order when there are more
/// (four models' allowances), so a spent one always shows.
fn shown(p: &Provider) -> Vec<usize> {
	let mut shown = p.columns();
	if shown.len() > MOST {
		let mut fullest = shown.clone();
		// Stable: of equals, the earlier stays.
		fullest.sort_by(|&a, &b| p.windows[b].pressure().total_cmp(&p.windows[a].pressure()));
		fullest.truncate(MOST);
		shown.retain(|i| fullest.contains(i));
	}
	shown
}

/// The fullest of windows `shown` (indices into `p.windows`; the first of
/// equals, the first one when there are none).
fn fullest(p: &Provider, shown: &[usize]) -> usize {
	shown
		.iter()
		.copied()
		.reduce(|best, next| {
			if p.windows[next].pressure() > p.windows[best].pressure() {
				next
			} else {
				best
			}
		})
		.unwrap_or(0)
}

/// `data-level` for a share: `bad` when spent, `warn` from three quarters,
/// else `ok`.
fn level(used: f32) -> &'static str {
	if used >= 1.0 {
		"bad"
	} else if used >= 0.75 {
		"warn"
	} else {
		"ok"
	}
}

fn fill(used: f32) -> InlineStyle {
	InlineStyle::new().with_var("--v", super::gauge(used))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_fullest_window_is_the_first_of_equals_and_never_full_early() {
		let w = |used| Window {
			label: String::from("7d"),
			duration: None,
			meter: None,
			model: None,
			used,
			remaining: 1.0 - used,
			resets: None,
			accounts: 1,
		};
		let p = Provider {
			id:       String::from("anthropic"),
			name:     String::from("Claude"),
			windows:  vec![w(0.2), w(0.8), w(0.8)],
			accounts: Vec::new(),
			quiet:    Vec::new(),
			held:     None,
		};
		assert_eq!(fullest(&p, &[0, 1, 2]), 1);
		assert_eq!(fullest(&p, &[]), 0);
		assert_eq!(w(0.996).widget_pct(Side::Used), "99%");
		assert_eq!(w(1.0).widget_pct(Side::Used), "100%");
		assert_eq!(w(0.0).widget_pct(Side::Left), "100%");
		assert_eq!(w(0.996).widget_pct(Side::Left), "1%");
		// Past three, the emptiest go, ties to the later; the rest keep order.
		let p = Provider { windows: vec![w(0.0), w(0.5), w(0.0), w(1.0)], ..p };
		assert_eq!(shown(&p), [0, 1, 3]);
		// A provider can stop a window before another, fuller one.
		let spent = Window { remaining: 0.0, ..w(0.97) };
		let p = Provider { windows: vec![w(0.98), w(0.99), w(0.98), spent], ..p };
		assert_eq!(shown(&p), [0, 1, 3]);
		assert_eq!(fullest(&p, &shown(&p)), 3);
		assert_eq!(p.peak(), Some(&p.windows[3]));
	}
}
