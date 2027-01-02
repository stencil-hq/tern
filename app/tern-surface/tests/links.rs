//! Dragging web links and activating an `md` node's claimed links (`links`).

use serde_json::{Value, json};
use stencil_math::Vec2;
use stencil_ui::{
	DragOps, DropOp, InputEvent, Modifiers, NodeId, Pointer, PointerButton, input::selection_text,
};
use tern_surface::Output;

use crate::support::Pane;

/// A pane showing one `md` node `say` with `props`, links opening on a
/// plain click as Tern's Click setting has them.
fn pane(props: Value) -> Pane {
	let mut p = Pane::new();
	p.plain = true;
	p.frame(json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [
		{"id": "say", "k": "md", "p": props},
	]}]]));
	p.sync();
	p
}

#[test]
fn a_file_location_leaves_the_list_and_its_line_to_the_prose() {
	let p = pane(json!({"text": "1. src/a.rs:4 שלום."}));
	let ui = &p.app.ui;
	let item = ui.query_all(".sf-md ol .li-t").expect("selector")[0];
	let link = ui.query_all(".sf-md .sf-t-path.sf-link").expect("selector")[0];
	let line = ui.rect_now(item).raw();
	let marker = ui.children(ui.parent(item).unwrap())[0];
	assert!(ui.rect_now(marker).raw().x >= line.right() - 1.0, "number on the right");
	assert!(ui.rect_now(link).raw().x > line.x + line.w / 2.0);
}

/// The pane's `md` links: the claimed ones, then all of them.
fn links(p: &Pane) -> (Vec<NodeId>, Vec<NodeId>) {
	let ui = &p.app.ui;
	(
		ui.query_all(".sf-md a[data-claimed]").expect("selector"),
		ui.query_all(".sf-md a").expect("selector"),
	)
}

/// What clicking `el` with `mods` asked: the `(act, value)` of each action
/// event, and whether the host was asked to open anything.
fn click(p: &mut Pane, el: NodeId, mods: Modifiers) -> (Vec<(String, String)>, bool) {
	p.click_with(el, mods);
	p.sync();
	let out = p.view.take();
	let opened = out.iter().any(|o| matches!(o, Output::Open { .. }));
	let acts = out
		.into_iter()
		.filter_map(|o| match o {
			Output::Event(ev) if ev["ev"] == "action" => {
				let s = |k: &str| ev[k].as_str().unwrap_or_default().to_owned();
				Some((s("act"), s("value")))
			},
			_ => None,
		})
		.collect();
	(acts, opened)
}

#[test]
fn dragging_an_assistant_link_carries_its_address_without_selecting_or_opening_it() {
	let url = "https://example.test/trellis?version=3#compatibility";
	let mut p = Pane::new();
	p.plain = true;
	p.main(&[json!({"id": "reply", "k": "col", "p": {"role": "omp.assistant"}, "c": [
		{"id": "say", "k": "md", "p": {
			"text": format!("See [TRELLIS.3 compatibility page]({url}) for details."),
		}},
	]})]);
	let link = links(&p).1[0];
	let at = p.app.ui.rect(link).raw().center();
	p.view.take();
	p.press(at, 1);
	p.move_to(at + Vec2::new(1.0, 0.0));
	p.release(at);
	p.sync();
	assert_eq!(p.view.take(), [Output::Open { target: url.into(), mods: Modifiers::default() }]);

	p.press(at, 1);
	p.move_to(at + Vec2::new(32.0, 0.0));
	let drag = p
		.app
		.ui
		.input()
		.drag_out()
		.expect("drag the link, not its label");
	assert_eq!(drag.data.urls, [url]);
	assert_eq!(drag.data.text.as_deref(), Some(url));
	assert_eq!(drag.allowed, DragOps::COPY.with(DropOp::Link));
	assert_eq!(selection_text(&p.app.ui), "");
	p.app.ui.handle_input(InputEvent::DragEnd(None));
	p.release(at);
	p.sync();
	assert!(p.view.take().is_empty(), "canceling over the link must not open it");
}

#[test]
fn a_drag_from_outside_a_web_link_still_selects_across_it() {
	let mut p = pane(json!({
		"text": "[Contact us](mailto:team@example.test) or [visit the site](https://example.test) today.",
	}));
	let all = links(&p).1;
	let start = p.app.ui.rect(all[0]).raw().center();
	let end = p.app.ui.rect(all[1]).raw();
	let to = Vec2::new(end.right() + 8.0, end.center().y);
	p.press(start, 1);
	p.move_to(to);
	p.release(to);
	assert!(selection_text(&p.app.ui).contains("or visit the site"));
	assert!(p.app.ui.input().drag_out().is_none());
}

#[test]
fn a_code_url_drags_without_the_open_modifier_but_shift_still_selects() {
	let mut p = Pane::new();
	let url = "http://localhost:4301/guide";
	p.main(&[json!({"id": "m", "k": "md", "p": {"text": format!("Visit `{url}`.")}})]);
	let link = p.app.ui.query_all(".sf-md .sf-link").expect("selector")[0];
	let r = p.app.ui.rect(link).raw();
	let from = Vec2::new(r.x + 2.0, r.center().y);
	let to = Vec2::new(r.right() - 2.0, from.y);
	p.app.ui.handle_input(InputEvent::PointerDown {
		x:       from.x,
		y:       from.y,
		button:  PointerButton::Primary,
		clicks:  1,
		pointer: Pointer::MOUSE,
		mods:    Modifiers { shift: true, ..Modifiers::default() },
	});
	p.move_to(to);
	p.release(to);
	assert!(selection_text(&p.app.ui).contains("localhost"));
	assert!(p.app.ui.input().drag_out().is_none());

	p.press(from, 1);
	p.move_to(to);
	assert_eq!(p.app.ui.input().drag_out().expect("a plain drag").data.urls, [url]);
	assert_eq!(selection_text(&p.app.ui), "");
}

#[test]
fn neither_a_canceled_press_nor_a_touch_pan_lifts_a_web_link() {
	let mut p = pane(json!({"text": "[A wide link to the guide](https://example.test)"}));
	let link = links(&p).1[0];
	let at = p.app.ui.rect(link).raw().center();
	let to = at + Vec2::new(24.0, 0.0);
	p.press(at, 1);
	p.app
		.ui
		.handle_input(InputEvent::PointerCancel { id: Pointer::MOUSE.id });
	p.move_to(to);
	assert!(p.app.ui.input().drag_out().is_none());
	p.touch_down(at);
	p.drag_to(to);
	assert!(p.app.ui.input().drag_out().is_none());
	p.lift(to);
}

#[test]
fn a_claimed_link_stays_a_link_whose_click_is_the_programs() {
	let mut p = pane(json!({
		"text": "[grow this](cc-stretch:open/1/0/2), [other](zz-app:x) and [web](https://example.test)",
		"links": ["CC-Stretch", "https"],
	}));
	let (claimed, all) = links(&p);
	assert_eq!(all.len(), 2, "the claimed link and the web one; an unclaimed scheme stays text");
	assert_eq!(claimed.len(), 1, "a node claims no web links");
	let link = claimed[0];
	let ui = &p.app.ui;
	assert_eq!(ui.text_content(link), "grow this");
	assert!(ui.attr(link, "title").is_none(), "its target is the program's, not a tooltip");
	assert!(stencil_termview::link_at(ui, link).is_none(), "the context menu offers no link");
	let want = vec![("link".to_owned(), "cc-stretch:open/1/0/2".to_owned())];
	assert_eq!(click(&mut p, link, Modifiers::default()), (want.clone(), false));
	let primary = Modifiers { primary: true, ..Modifiers::default() };
	assert_eq!(click(&mut p, link, primary), (want, false), "⌘ opens it no more");
	// A program that stops claiming the scheme gets its links drawn as text.
	p.frame(json!([["set", "say", {"links": []}]]));
	p.sync();
	let (claimed, all) = links(&p);
	assert!(claimed.is_empty());
	assert_eq!(all.len(), 1);
}

#[test]
fn a_claimed_scheme_with_a_dot_stays_as_written_under_a_cwd() {
	let mut p = pane(json!({
		"text": "[grow](com.example:open/1) and [notes](docs/a.md)",
		"cwd": "/work",
		"links": ["com.example"],
	}));
	let (claimed, _) = links(&p);
	assert_eq!(claimed.len(), 1);
	let href = p
		.app
		.ui
		.attr(claimed[0], "href")
		.and_then(|v| v.text())
		.map(|v| v.into_owned());
	assert_eq!(href.as_deref(), Some("com.example:open/1"), "not a path under the cwd");
	assert_eq!(
		click(&mut p, claimed[0], Modifiers::default()),
		(vec![("link".to_owned(), "com.example:open/1".to_owned())], false)
	);
}

#[test]
fn a_claimed_link_in_a_node_with_a_click_action_sends_only_the_link() {
	let mut p = pane(json!({
		"text": "Read [more](cc-stretch:open/1/0/0) here",
		"links": ["cc-stretch"],
		"actions": {"click": "select-reply"},
	}));
	let (claimed, _) = links(&p);
	assert_eq!(
		click(&mut p, claimed[0], Modifiers::default()),
		(vec![("link".to_owned(), "cc-stretch:open/1/0/0".to_owned())], false)
	);
}
