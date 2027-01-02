//! Inline citations on `text` spans: clicks open the source, copies keep the
//! markers.

use serde_json::{Value, json};
use stencil_ui::{Modifiers, NodeId};
use tern_surface::Output;

use crate::support::Pane;

fn spans() -> Value {
	json!([
		{"t": "The lockfile drifted", "cite": {"title": "pnpm install", "href": "https://pnpm.io/cli/install"}},
		" from package.json",
		{"t": " after the bump", "cite": [
			{"title": "Issue 7019", "href": "https://github.com/pnpm/pnpm/issues/7019"},
			{"title": "pnpm install", "href": "https://pnpm.io/cli/install"},
		]},
		".",
	])
}

fn pane(look: &str) -> Pane {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "text", "p": {"spans": spans(), "cite": look}},
	]}]]));
	pane.sync();
	pane
}

fn all(pane: &Pane, sel: &str) -> Vec<NodeId> {
	pane.app.ui.query_all(sel).expect("selector")
}

#[test]
fn a_chip_click_opens_its_own_source() {
	let mut pane = pane("chip");
	let chips = all(&pane, ".sf-cite .n");
	assert_eq!(chips.len(), 3, "a chip per cited source");
	pane.click(chips[1]);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Open {
		target: "https://github.com/pnpm/pnpm/issues/7019".into(),
		mods:   Modifiers::default(),
	}]);
}

#[test]
fn dragging_a_citation_carries_the_specific_sources_address() {
	for (look, selector, index, url) in [
		("chip", ".sf-cite .n", 2, "https://pnpm.io/cli/install"),
		("note", ".sf-cite-list .src", 1, "https://github.com/pnpm/pnpm/issues/7019"),
	] {
		let mut pane = pane(look);
		let source = all(&pane, selector)[index];
		let at = pane.app.ui.rect(source).raw().center();
		pane.press(at, 1);
		pane.move_to(at + stencil_math::Vec2::new(32.0, 0.0));
		assert_eq!(pane.app.ui.input().drag_out().unwrap().data.urls, [url]);
	}
}

#[test]
fn sources_number_by_first_appearance_of_their_href() {
	let pane = pane("chip");
	let text: Vec<String> = all(&pane, ".sf-cite .n")
		.into_iter()
		.map(|n| pane.app.ui.text_content(n))
		.collect();
	assert_eq!(text, ["1", "2", "1"]);
}

#[test]
fn a_pill_and_a_noted_run_open_on_click_and_shift_click_does_not() {
	for (look, sel) in [("pill", ".sf-cite .pill"), ("note", ".sf-cite .run")] {
		let mut pane = pane(look);
		let at = all(&pane, sel)[0];
		pane.click_with(at, Modifiers { shift: true, ..Modifiers::default() });
		pane.sync();
		assert!(
			!pane
				.view
				.take()
				.iter()
				.any(|o| matches!(o, Output::Open { .. })),
			"{look}: shift-click opens nothing"
		);
		pane.click(at);
		pane.sync();
		assert_eq!(
			pane.view.take(),
			[Output::Open {
				target: "https://pnpm.io/cli/install".into(),
				mods:   Modifiers::default(),
			}],
			"{look}"
		);
	}
}

#[test]
fn a_sources_row_opens_its_source() {
	let mut pane = pane("note");
	let rows = all(&pane, ".sf-cite-list .src");
	assert_eq!(rows.len(), 2, "one row per source");
	pane.click(rows[1]);
	pane.sync();
	assert_eq!(pane.view.take(), [Output::Open {
		target: "https://github.com/pnpm/pnpm/issues/7019".into(),
		mods:   Modifiers::default(),
	}]);
}

#[test]
fn copying_keeps_the_markers() {
	let mut pane = pane("chip");
	pane.view.menu_chosen("t", None, "copy");
	pane.sync();
	let out = pane.view.take();
	assert!(
		out.contains(&Output::Copy {
			text: "The lockfile drifted[1] from package.json after the bump[2][1].".into(),
			node: Some("t".into()),
		}),
		"{out:?}"
	);
}

#[test]
fn spans_without_cite_draw_no_marker() {
	let mut pane = Pane::new();
	pane.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "t", "k": "text", "p": {"spans": ["plain ", {"t": "words", "s": "accent"}]}},
	]}]]));
	pane.sync();
	assert!(all(&pane, ".sf-cite").is_empty());
	assert!(all(&pane, ".sf-cite-list").is_empty());
}
