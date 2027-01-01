//! `effort`: the thinking-effort glyph of omp's composer chip.
//!
//! A ring fills
//! clockwise one rung per level (`off` empty … `xhigh` five sixths), in the
//! level's `thinking<Level>` color; at `max` it closes and catches fire, a
//! crown of flames rising off the ring with an ember inside, both flickering
//! a few times as it catches, then burning still.
//! `off` keeps the empty ring and draws a slash through it. `persistent` has
//! no depth: an infinity loop replaces the ring. Any other level (`auto`
//! before it resolves) is a dashed empty ring with a center pip.
//!
//! Level changes sweep the arc and cross-fade the fire (CSS transitions);
//! the first show sweeps from empty unless motion is reduced. `.sf-still`
//! (Reduce Motion) and `.sf-paused` hold the fire still.
//!
//! DOM: `span.sf-effort[data-level](role=meter) > svg.sf-eff >
//! [defs > linearGradient, path.crown, circle.track, circle.arc,
//! circle.blaze, path.ember, path.slash, circle.pip]`, or `svg.sf-eff >
//! path.arc` for infinity.
//!
//! On a phone the composer's effort chip (its `effort` part, or the glyph
//! folded into its `model` part) no longer cycles the level: a tap, or a
//! press dragged across, opens a pull-down of the [`LEVELS`] growing from
//! the chip (`div.sf-eff-pull > [div.sf-eff-scrim, div.sf-eff-menu >
//! div.sf-eff-opt[data-v]…]` in the glyph), the selection haptic on each
//! level crossed; a pick (or the release over one) sets it with the chip's
//! `thinking.set` action (the level as `value`). Styles:
//! `omp-phone-pickers.css`.

use std::sync::atomic::{AtomicU64, Ordering};

use stencil_i18n::tr;
use stencil_term::{Document as TermDoc, Kind, Node, surface::part};
use stencil_ui::{
	Document, Event, EventKind, NodeId, PointerButton, SvgElement, Tag,
	css::{Length, Property, Value},
	top_layer::{InputTrap, LayerTier},
};

use crate::{
	Haptic,
	kinds::{chips, meter},
	props::Props,
	tokens,
	view::{self, Cx, FitWhen, Mounted, Output, Pass, State},
};

/// The levels a phone picks from: omp's name and the short label. `off` is
/// the empty start of the ladder; `auto` sits beside it as a mode.
pub(crate) const LEVELS: [(&str, &str); 9] = [
	("off", "off"),
	("auto", "auto"),
	("minimal", "min"),
	("low", "low"),
	("medium", "med"),
	("high", "high"),
	("xhigh", "xhigh"),
	("max", "max"),
	("persistent", "∞"),
];

/// The phone controls share the choices offered by the live composer.
/// Without a list, retain the original stops and the current selection.
fn available(p: Props<'_>) -> [bool; LEVELS.len()] {
	let choices = p.get("levels").and_then(serde_json::Value::as_array);
	LEVELS.map(|(level, _)| match choices {
		Some(levels) => levels.iter().any(|v| v == level),
		None => !matches!(level, "max" | "persistent") || p.str("level") == Some(level),
	})
}

/// The composer's action target, active level and selectable phone stops.
#[derive(PartialEq, Eq)]
pub(crate) struct Session {
	pub node:      String,
	pub level:     String,
	pub available: [bool; LEVELS.len()],
}

/// The action on the effort chip that sets the session's thinking `level`
/// (`act=value`: omp hears `thinking.set` with the level as `value`).
pub(crate) fn set_act(level: &str) -> String {
	format!("thinking.set={level}")
}

/// The composer's effort chip and the session's thinking level: the node
/// whose actions run it (the composer's `effort` part, or the `effort` glyph
/// folded into its `model` part) and its `level`; `None` without one.
pub(crate) fn session(st: &State, doc: &TermDoc) -> Option<Session> {
	let bar = view::composer_bar(st, doc)?;
	for chip in doc.children(bar) {
		let Some(part @ ("effort" | "model")) = part::composer(chip) else {
			continue;
		};
		let Some(glyph) = doc.children(chip).find(|n| n.kind() == Kind::Effort) else {
			continue;
		};
		let p = Props(glyph.props());
		let target = if part == "model" { glyph } else { chip };
		return Some(Session {
			node:      target.id().to_owned(),
			level:     p.str("level")?.to_owned(),
			available: available(p),
		});
	}
	None
}

/// The effort ladder, emptiest first: a level's index is how many sixths of
/// the ring it fills, beside the palette token that colors it.
const LADDER: [(&str, &str); 7] = [
	("off", "thinkingOff"),
	("minimal", "thinkingMinimal"),
	("low", "thinkingLow"),
	("medium", "thinkingMedium"),
	("high", "thinkingHigh"),
	("xhigh", "thinkingXhigh"),
	("max", "thinkingMax"),
];
/// Ring radius in the 16-unit view box.
const R: f64 = 5.25;
/// The flames over the ring's upper half; their base runs along the ring's
/// center line, under its stroke.
const CROWN: &str = "M2.8 7.27C1.4 5.4 2 3 3.3 1.3C4.1 .3 4.4-.9 4.1-2.4C6.2-1.2 7.3.4 7.3 \
                     1.8C8.2 1.1 8.8.1 8.9-1C10.8.3 11.7 1.9 11.6 3.2C12.2 2.9 12.7 2.4 13.1 \
                     1.8C14.2 3.4 14.3 5.4 13.2 7.27A5.25 5.25 0 0 0 2.8 7.27Z";
/// The flame inside the ring.
const EMBER: &str = "M8 11.2C6.6 11.2 5.9 10.1 6.2 8.9C6.4 9.4 6.8 9.6 7.2 9.6C7 8.3 7.6 7.1 8.9 \
                     6.5C8.7 7.7 10.1 8.4 9.9 9.8C9.8 10.6 9 11.2 8 11.2Z";
/// A single closed stroke with a smooth crossing at the center.
const INFINITY: &str = "M4.4 4.8C7.2 4.8 8.8 11.2 11.6 11.2A3.2 3.2 0 0 0 11.6 4.8C8.8 4.8 7.2 \
                        11.2 4.4 11.2A3.2 3.2 0 0 1 4.4 4.8Z";
/// Slash through the empty ring at `off`.
const SLASH: &str = "M4.6 11.4L11.4 4.6";
/// Center pip of an unresolved `auto` ring.
const PIP_R: f64 = 1.35;

/// A drawn glyph: the kind's mounted state, or the view's for a glyph it
/// draws itself (the composer bar's merged level, [`crate::bar`]).
#[derive(Default)]
pub(crate) struct Glyph {
	/// Ring SVG and its level arc. Each shape is built only when first shown.
	ring:     Option<(NodeId, NodeId)>,
	/// Slash drawn through the ring at `off`.
	slash:    Option<NodeId>,
	/// Center pip drawn for `auto` and other unresolved levels.
	pip:      Option<NodeId>,
	infinity: Option<NodeId>,
	/// The level last drawn.
	level:    Option<String>,
	/// The phone's pull-down, once hooked to the chip.
	pull:     Option<Pull>,
}

/// The phone's level pull-down on the composer's effort chip.
#[derive(Clone, Debug)]
struct Pull {
	/// The node whose `thinking.set` action sets the level.
	node:  String,
	/// The chip's element.
	chip:  NodeId,
	root:  NodeId,
	opts:  Vec<NodeId>,
	open:  bool,
	/// The press under way opened it (its click keeps it open).
	fresh: bool,
	held:  bool,
	/// The level under a press dragged across the menu.
	hover: Option<usize>,
}

/// Whether a picker step has its own effort glyph rather than a heat-derived
/// rung.
pub(crate) fn known(level: &str) -> bool {
	LEVELS.iter().any(|(name, _)| *name == level)
}

/// The rung (0–6) and color token of `level`, `None` off the ladder.
fn rung(level: &str) -> Option<(usize, &'static str)> {
	LADDER
		.iter()
		.position(|(l, _)| *l == level)
		.map(|i| (i, LADDER[i].1))
}

/// Builds or patches an `effort` glyph.
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, _pass: Pass) {
	let p = Props(node.props());
	let level = p.str("level").unwrap_or_default();
	if p.str("aria").is_none() {
		let label = tr!("effort.thinking_effort");
		if level == "persistent" {
			cx.ui
				.set_attr(m.el, "aria-label", format!("{label}: {level}"));
		} else {
			cx.ui.set_attr(m.el, "aria-label", label);
		}
	}
	paint(cx.ui, m.el, m.state::<Glyph>(), level, cx.env.reduce_motion);
	if cx.env.phone {
		// After layout the glyph sits in its chip: [`fit`] hooks the pull-down.
		m.fit = Some(FitWhen::default());
		let glyph = m.state::<Glyph>();
		if let Some(pull) = &mut glyph.pull {
			update_menu(cx.ui, pull, p);
		}
	}
}

/// On a phone, hooks the level pull-down to the composer's effort chip this
/// glyph sits in (once).
pub fn fit(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted) {
	if !cx.env.phone || m.get::<Glyph>().is_some_and(|g| g.pull.is_some()) {
		return;
	}
	let doc = cx.doc();
	let Some(parent) = node.parent().and_then(|p| doc.get(p)) else {
		return;
	};
	let (chip_node, chip) = match part::composer(parent) {
		Some("effort") => {
			let Some(el) = cx.st.nodes.get(parent.id()).map(|pm| pm.el) else {
				return;
			};
			(parent.id().to_owned(), el)
		},
		Some("model") => (node.id().to_owned(), m.el),
		_ => return,
	};
	let ui = &mut *cx.ui;
	let root = ui.create(Tag::Div);
	ui.add_class(root, "sf-eff-pull");
	ui.add_class(root, "sf-hidden");
	let scrim = ui.create(Tag::Div);
	ui.add_class(scrim, "sf-eff-scrim");
	ui.append(root, scrim);
	let menu = ui.create(Tag::Div);
	ui.add_class(menu, "sf-eff-menu");
	ui.set_attr(menu, "role", "menu");
	ui.set_attr(menu, "aria-label", tr!("effort.thinking_level"));
	ui.append(root, menu);
	let opts = LEVELS
		.iter()
		.rev()
		.map(|(level, short)| {
			let o = ui.create(Tag::Div);
			ui.add_class(o, "sf-eff-opt");
			ui.set_attr(o, "role", "menuitemradio");
			ui.set_attr(o, "data-v", *level);
			let dot = ui.create(Tag::I);
			let token = match *level {
				"persistent" => "thinkingPersistent",
				_ => rung(level).map_or("thinkingOff", |(_, t)| t),
			};
			ui.style(dot)
				.text(Property::Background, tokens::fill_color(token).unwrap_or_default());
			ui.append(o, dot);
			let l = ui.create(Tag::Span);
			ui.add_class(l, "l");
			ui.append_text(l, if *level == "persistent" { level } else { short });
			ui.append(o, l);
			let ck = ui.create(Tag::Span);
			ui.add_class(ck, "ck");
			chips::append_icon(ui, ck, tern_icons::Icon::Check);
			ui.append(o, ck);
			ui.append(menu, o);
			o
		})
		.collect();
	ui.append(m.el, root);
	let glyph = m.state::<Glyph>();
	let mut pull = Pull {
		node: chip_node,
		chip,
		root,
		opts,
		open: false,
		fresh: false,
		held: false,
		hover: None,
	};
	update_menu(ui, &mut pull, Props(node.props()));
	glyph.pull = Some(pull);
	for kind in [
		EventKind::PointerDown,
		EventKind::PointerMove,
		EventKind::PointerUp,
		EventKind::PointerCancel,
		EventKind::Click,
	] {
		let id = node.id().to_owned();
		cx.on_capture(chip, kind, move |st, ui, ev| press(st, ui, ev, &id));
	}
}

/// The pull-down stays mounted as the session switches models.
fn update_menu(ui: &mut Document, pull: &mut Pull, p: Props<'_>) {
	for (i, (&o, show)) in pull
		.opts
		.iter()
		.zip(available(p).into_iter().rev())
		.enumerate()
	{
		ui.toggle_class(o, "sf-hidden", !show);
		if !show && pull.hover == Some(i) {
			ui.remove_class(o, "hover");
			pull.hover = None;
		}
	}
	mark(ui, pull, p.str("level").unwrap_or_default());
}

/// Checks `level`'s option.
fn mark(ui: &mut Document, pull: &Pull, level: &str) {
	for &o in &pull.opts {
		let on = ui
			.attr(o, "data-v")
			.and_then(|v| v.text())
			.is_some_and(|v| v == level);
		ui.toggle_class(o, "on", on);
		ui.set_attr(o, "aria-checked", if on { "true" } else { "false" });
	}
}

/// The pointer on the effort chip (phone): a press opens the pull-down, a
/// drag across it lights each level (a selection haptic each), a release or
/// tap over one sets it; a tap outside closes it.
fn press(st: &mut State, ui: &mut Document, ev: &mut Event, id: &str) {
	let Some(m) = st.nodes.get_mut(id) else {
		return;
	};
	let glyph = m.state::<Glyph>();
	let Some(pull) = &mut glyph.pull else {
		return;
	};
	let at = |ui: &mut Document, pull: &Pull, ev: &Event| {
		pull.opts.iter().position(|&o| {
			if ui.has_class(o, "sf-hidden") {
				return false;
			}
			let r = ui.rect(o).raw();
			ev.x >= r.x && ev.x < r.x + r.w && ev.y >= r.y && ev.y < r.y + r.h
		})
	};
	let inside = ui.inclusive_ancestors(ev.target).any(|n| n == pull.root);
	let mut pick = None;
	let mut haptic = false;
	match ev.kind {
		EventKind::PointerDown if ev.button == PointerButton::Primary => {
			ev.prevent();
			pull.held = true;
			if !pull.open {
				pull.open = true;
				pull.fresh = true;
				let r = ui.rect(pull.chip).raw();
				let vh = ui.viewport.h;
				let mut s = ui.style(pull.root);
				s.var("--eff-x", Length::Px(r.x));
				s.var("--eff-b", Length::Px(vh - r.y + 8.0));
				ui.remove_class(pull.root, "sf-hidden");
				// The composer and its dock clip their content: the menu rises
				// over the transcript from the top layer, keeping its DOM parent
				// so the chip's capture handlers still see its presses.
				ui.show_top_layer(pull.root, LayerTier::Popover, InputTrap::None);
			}
		},
		EventKind::PointerMove if pull.held && pull.open => {
			let hover = at(ui, pull, ev);
			if hover.is_some() && hover != pull.hover {
				haptic = true;
			}
			if hover != pull.hover {
				for (i, &o) in pull.opts.iter().enumerate() {
					ui.toggle_class(o, "hover", Some(i) == hover);
				}
				pull.hover = hover;
			}
		},
		EventKind::PointerUp | EventKind::PointerCancel => {
			pull.held = false;
			if ev.kind == EventKind::PointerUp && pull.open {
				pick = at(ui, pull, ev).or(pull.hover);
			}
			for &o in &pull.opts {
				ui.remove_class(o, "hover");
			}
			pull.hover = None;
		},
		EventKind::Click => {
			ev.stop();
			if pull.fresh {
				pull.fresh = false;
			} else if (pull.open && !inside) || (inside && at(ui, pull, ev).is_none()) {
				pull.open = false;
				ui.add_class(pull.root, "sf-hidden");
				ui.hide_top_layer(pull.root);
			}
			return;
		},
		_ => return,
	}
	let set = pick.and_then(|i| {
		let level = ui.attr(pull.opts[i], "data-v")?.text()?.into_owned();
		pull.open = false;
		pull.fresh = false;
		ui.add_class(pull.root, "sf-hidden");
		ui.hide_top_layer(pull.root);
		mark(ui, pull, &level);
		Some((pull.node.clone(), level))
	});
	if haptic || set.is_some() {
		st.out.push(Output::Haptic(Haptic::Selection));
	}
	if let Some((node, level)) = set {
		view::run_action(st, ui, &node, &set_act(&level), ev);
	}
}

/// Draws glyph `el` at `level` (built on the first call, `st` keeping what
/// it drew): the arc sweeps in from empty on its first show unless `still`.
pub(crate) fn paint(ui: &mut Document, el: NodeId, st: &mut Glyph, level: &str, still: bool) {
	if st.level.as_deref() == Some(level) {
		return;
	}
	let first = st.level.is_none();
	st.level = Some(level.to_owned());
	let step = rung(level);
	let persistent = level == "persistent";
	ui.set_attr(el, "data-level", level.to_owned());
	ui.toggle_class(el, "unknown", !persistent && step.is_none());
	if let Some((ring, _)) = st.ring {
		ui.toggle_class(ring, "sf-hidden", persistent);
	}
	if let Some(infinity) = st.infinity {
		ui.toggle_class(infinity, "sf-hidden", !persistent);
	}
	if persistent {
		st.infinity.get_or_insert_with(|| {
			let svg = glyph_svg(ui);
			let path = ui.create(Tag::SvgElement(SvgElement::Path));
			ui.add_class(path, "arc");
			ui.set_attr(path, "d", INFINITY);
			ui.style(path)
				.text(Property::Stroke, tokens::fill_color("thinkingPersistent").unwrap_or_default());
			ui.append(svg, path);
			ui.append(el, svg);
			svg
		});
		ui.set_attr(el, "role", "img");
		for attr in ["aria-valuemin", "aria-valuemax", "aria-valuenow", "aria-valuetext"] {
			ui.remove_attr(el, attr);
		}
		return;
	}
	let arc = ensure_ring(ui, el, st);
	ui.set_attr(el, "role", "meter");
	ui.set_attr(el, "aria-valuemin", "0");
	ui.set_attr(el, "aria-valuemax", (LADDER.len() - 1).to_string());
	ui.set_attr(el, "aria-valuetext", level.to_owned());
	let (n, token) = step.unwrap_or((0, "thinkingOff"));
	ui.set_attr(el, "aria-valuenow", n.to_string());
	let frac = n as f32 / (LADDER.len() - 1) as f32;
	ui.style(arc)
		.text(Property::Stroke, tokens::fill_color(token).unwrap_or_default());
	ui.toggle_class(arc, "sf-hidden", n == 0);
	if let Some(slash) = st.slash {
		ui.toggle_class(slash, "sf-hidden", level != "off");
	}
	if let Some(pip) = st.pip {
		ui.toggle_class(pip, "sf-hidden", step.is_some());
	}
	meter::set_arc(ui, arc, frac, first && !still && n > 0);
}

/// Builds the ring on first show and returns its arc.
fn ensure_ring(ui: &mut Document, el: NodeId, st: &mut Glyph) -> NodeId {
	if let Some((_, arc)) = st.ring {
		return arc;
	}
	let (svg, arc, slash, pip) = build(ui, el);
	st.ring = Some((svg, arc));
	st.slash = Some(slash);
	st.pip = Some(pip);
	arc
}

fn glyph_svg(ui: &mut Document) -> NodeId {
	let svg = ui.create(Tag::Svg);
	ui.add_class(svg, "sf-eff");
	ui.set_attr(svg, "viewBox", "0 0 16 16");
	ui.set_attr(svg, "aria-hidden", "true");
	svg
}

/// Builds the ring into `el`; returns its SVG, level arc, off slash and auto
/// pip.
fn build(ui: &mut Document, el: NodeId) -> (NodeId, NodeId, NodeId, NodeId) {
	let svg = glyph_svg(ui);
	let defs = ui.create(Tag::SvgElement(SvgElement::Defs));
	let grad = ui.create(Tag::SvgElement(SvgElement::LinearGradient));
	// Fragment IDs are document-wide: sharing one makes other glyphs
	// repaint when a ring mounts, unmounts or changes its gradient.
	static NEXT_FIRE: AtomicU64 = AtomicU64::new(0);
	let fragment = format!("#sf-eff-fire-{}", NEXT_FIRE.fetch_add(1, Ordering::Relaxed));
	ui.set_attr(grad, "id", fragment[1..].to_owned());
	let fire = Value::Url(fragment.into());
	ui.set_attr(grad, "gradientUnits", "userSpaceOnUse");
	for (attr, v) in [("x1", 0.0), ("y1", 14.0), ("x2", 0.0), ("y2", -3.0)] {
		ui.set_attr(grad, attr, v);
	}
	for (class, offset) in [("lo", 0.0), ("hi", 1.0)] {
		let stop = ui.create(Tag::SvgElement(SvgElement::Stop));
		ui.add_class(stop, class);
		ui.set_attr(stop, "offset", offset);
		ui.append(grad, stop);
	}
	ui.append(defs, grad);
	ui.append(svg, defs);
	let crown = path(ui, "crown", CROWN);
	ui.style(crown).set(Property::Fill, fire.clone());
	ui.append(svg, crown);
	let track = circle(ui, "track");
	ui.append(svg, track);
	let arc = circle(ui, "arc");
	ui.set_attr(arc, "pathLength", 1.0);
	ui.set_attr(arc, "transform", "rotate(-90 8 8)");
	ui.append(svg, arc);
	let blaze = circle(ui, "blaze");
	ui.style(blaze).set(Property::Stroke, fire);
	ui.append(svg, blaze);
	let ember = path(ui, "ember", EMBER);
	ui.append(svg, ember);
	let slash = path(ui, "slash", SLASH);
	ui.add_class(slash, "sf-hidden");
	ui.append(svg, slash);
	let pip = ui.create(Tag::SvgElement(SvgElement::Circle));
	ui.add_class(pip, "pip");
	ui.add_class(pip, "sf-hidden");
	ui.set_attr(pip, "cx", 8.0);
	ui.set_attr(pip, "cy", 8.0);
	ui.set_attr(pip, "r", PIP_R);
	ui.append(svg, pip);
	ui.append(el, svg);
	(svg, arc, slash, pip)
}

/// A ring circle of class `class`.
fn circle(ui: &mut Document, class: &str) -> NodeId {
	let c = ui.create(Tag::SvgElement(SvgElement::Circle));
	ui.add_class(c, class);
	ui.set_attr(c, "cx", 8.0);
	ui.set_attr(c, "cy", 8.0);
	ui.set_attr(c, "r", R);
	c
}

/// A path of class `class` drawing `d`.
fn path(ui: &mut Document, class: &str, d: &'static str) -> NodeId {
	let p = ui.create(Tag::SvgElement(SvgElement::Path));
	ui.add_class(p, class);
	ui.set_attr(p, "d", d);
	p
}
