//! The thinking-effort ring: `off` and `auto` stay distinct, and thinking
//! sliders keep `off` and `auto` still while preserving relative depth heat
//! and the producer's step order.

use serde_json::json;
use stencil_ui::NodeId;

use crate::support::Pane;

/// The effort glyph `id`, drawn.
fn glyph(pane: &Pane, id: &str) -> NodeId {
	pane.el(id).unwrap_or_else(|| panic!("effort glyph {id}"))
}

/// A descendant of `el` with class `class`.
fn part(pane: &Pane, el: NodeId, class: &str) -> NodeId {
	let ui = &pane.app.ui;
	let mut stack = ui.children(el).to_vec();
	while let Some(n) = stack.pop() {
		if ui.has_class(n, class) {
			return n;
		}
		stack.extend(ui.children(n).iter().copied());
	}
	panic!("no .{class} under the glyph");
}

fn shown(pane: &Pane, el: NodeId) -> bool {
	!pane.app.ui.has_class(el, "sf-hidden")
}

fn attr(pane: &Pane, el: NodeId, name: &str) -> Option<String> {
	pane
		.app
		.ui
		.attr(el, name)
		.and_then(|v| v.text())
		.map(|v| v.into_owned())
}

#[test]
fn off_and_auto_draw_distinct_unfilled_rings() {
	let mut pane = Pane::new();
	pane.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
			{"id": "off", "k": "effort", "p": {"level": "off"}},
			{"id": "auto", "k": "effort", "p": {"level": "auto"}},
			{"id": "min", "k": "effort", "p": {"level": "minimal"}}
		]}]
	]));
	pane.sync();

	let off = glyph(&pane, "off");
	assert_eq!(attr(&pane, off, "data-level").as_deref(), Some("off"));
	assert_eq!(attr(&pane, off, "aria-valuenow").as_deref(), Some("0"));
	assert!(!pane.app.ui.has_class(off, "unknown"));
	assert!(shown(&pane, part(&pane, off, "slash")), "off slashes the empty ring");
	assert!(!shown(&pane, part(&pane, off, "pip")));
	assert!(!shown(&pane, part(&pane, off, "arc")));

	let auto = glyph(&pane, "auto");
	assert_eq!(attr(&pane, auto, "data-level").as_deref(), Some("auto"));
	assert_eq!(attr(&pane, auto, "aria-valuenow").as_deref(), Some("0"));
	assert!(pane.app.ui.has_class(auto, "unknown"));
	assert!(!shown(&pane, part(&pane, auto, "slash")));
	assert!(shown(&pane, part(&pane, auto, "pip")), "auto marks the dashed ring");
	assert!(!shown(&pane, part(&pane, auto, "arc")));

	let min = glyph(&pane, "min");
	assert!(!shown(&pane, part(&pane, min, "slash")));
	assert!(!shown(&pane, part(&pane, min, "pip")));
	assert!(shown(&pane, part(&pane, min, "arc")));

	// Transitioning across off, auto, persistent and back keeps markers clean.
	pane.frame(json!([["set", "off", {"level": "auto"}]]));
	pane.sync();
	assert!(!shown(&pane, part(&pane, off, "slash")));
	assert!(shown(&pane, part(&pane, off, "pip")));

	pane.frame(json!([["set", "off", {"level": "persistent"}]]));
	pane.sync();
	pane.frame(json!([["set", "off", {"level": "off"}]]));
	pane.sync();
	assert!(shown(&pane, part(&pane, off, "slash")));
	assert!(!shown(&pane, part(&pane, off, "pip")));
}

#[test]
fn slider_keeps_off_and_auto_still_and_preserves_relative_depth_heat() {
	let mut pane = Pane::new();
	let steps = json!([
		{"id": "off", "label": "Off"},
		{"id": "auto", "label": "Auto"},
		{"id": "low", "label": "Low"},
		{"id": "high", "label": "High"}
	]);
	pane.frame(json!([
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
			"title": "Models",
			"items": [{"id": "demo/demo", "label": "demo"}],
			"level": {"label": "Thinking", "icon": "brain", "steps": steps, "value": "off"}
		}}]
	]));
	pane.sync();
	pane.sync();

	let level = pane.app.ui.query_all(".pk-level").expect("selector")[0];
	let track = part(&pane, level, "pk-lv-track");
	let ring = part(&pane, level, "sf-effort");
	assert_eq!(attr(&pane, level, "data-heat").as_deref(), Some("0"), "off stays heat 0");
	assert_eq!(attr(&pane, track, "aria-valuenow").as_deref(), Some("0"));
	assert!(shown(&pane, part(&pane, ring, "slash")));
	assert!(!shown(&pane, part(&pane, ring, "pip")));

	for (val, idx, heat, has_slash, has_pip) in [
		("auto", "1", "0", false, true),
		("low", "2", "3", false, false),
		("high", "3", "5", false, false),
	] {
		pane.frame(json!([["set", "pk", {"level": {
			"label": "Thinking",
			"icon": "brain",
			"steps": steps,
			"value": val
		}}]]));
		pane.sync();
		assert_eq!(attr(&pane, level, "data-heat").as_deref(), Some(heat), "{val} heat");
		assert_eq!(attr(&pane, track, "aria-valuenow").as_deref(), Some(idx), "{val} index");
		assert_eq!(shown(&pane, part(&pane, ring, "slash")), has_slash, "{val} slash");
		assert_eq!(shown(&pane, part(&pane, ring, "pip")), has_pip, "{val} pip");
	}
}

#[test]
fn slider_without_off_or_auto_keeps_full_positional_heat_even_with_brain_icon() {
	let mut pane = Pane::new();
	let steps = json!([
		{"id": "low", "label": "Low"},
		{"id": "high", "label": "High"}
	]);
	pane.frame(json!([
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
			"title": "Models",
			"items": [{"id": "demo/demo", "label": "demo"}],
			"level": {"label": "Thinking", "icon": "brain", "steps": steps, "value": "low"}
		}}]
	]));
	pane.sync();
	pane.sync();

	let level = pane.app.ui.query_all(".pk-level").expect("selector")[0];
	assert_eq!(attr(&pane, level, "data-heat").as_deref(), Some("0"), "low starts at heat 0");

	pane.frame(json!([["set", "pk", {"level": {
		"label": "Thinking",
		"icon": "brain",
		"steps": steps,
		"value": "high"
	}}]]));
	pane.sync();
	assert_eq!(attr(&pane, level, "data-heat").as_deref(), Some("5"), "high reaches fire heat 5");
}

#[test]
fn slider_preserves_producer_step_order() {
	let mut pane = Pane::new();
	let steps = json!([
		{"id": "auto", "label": "Auto"},
		{"id": "off", "label": "Off"},
		{"id": "high", "label": "High"}
	]);
	pane.frame(json!([
		["add", "layer", "s1", null, {"id": "layer", "k": "col"}],
		["add", "pk", "layer", null, {"id": "pk", "k": "picker", "p": {
			"title": "Models",
			"items": [{"id": "demo/demo", "label": "demo"}],
			"level": {"label": "Thinking", "icon": "brain", "steps": steps, "value": "off"}
		}}]
	]));
	pane.sync();
	pane.sync();

	let level = pane.app.ui.query_all(".pk-level").expect("selector")[0];
	let track = part(&pane, level, "pk-lv-track");
	assert_eq!(attr(&pane, track, "aria-valuenow").as_deref(), Some("1"), "keeps producer index");
	assert_eq!(attr(&pane, level, "data-heat").as_deref(), Some("0"), "off still stays heat 0");
}
