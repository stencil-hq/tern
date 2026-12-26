//! The field typed in on a phone stays in sight, in omp's docked form, an
//! inline ask and a page over the pane: as the keyboard opens (the window gets
//! shorter), the phone turns, the field grows or the focus moves on; and the
//! user's own scrolling is left alone. What an ask's buttons measure, too.

use serde_json::{Value, json};
use stencil_math::{Rect, Vec2};
use stencil_ui::{
	NodeId, ScrollBehavior,
	css::{Property, Transform},
};
use tern_surface::{Chat, Output};

use crate::support::{Pane, apc};

/// A phone's window, and what its keyboard leaves of it.
const OPEN: (f32, f32) = (390.0, 844.0);
const KEYS: (f32, f32) = (390.0, 460.0);

fn field(id: &str, lines: usize) -> Value {
	let text = vec!["typed"; lines].join("\n");
	json!({"id": id, "k": "editor", "p": {"text": text, "cursor": text.len(), "maxLines": 40}})
}

/// The docked form: `over` lines of context, then `fields`.
fn form(over: usize, fields: &[Value]) -> Value {
	let mut kids: Vec<Value> = (0..over)
		.map(|n| json!({"id": format!("c{n}"), "k": "text", "p": {"role": "omp.ask.text", "text": "Context"}}))
		.collect();
	kids.extend(fields.iter().cloned());
	json!({"id": "ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
		{"id": "form", "k": "list", "p": {"role": "omp.ask.options"}, "c": [
			{"id": "rows", "k": "col", "p": {"role": "omp.ask.form"}, "c": kids},
		]},
		{"id": "actions", "k": "row", "p": {"role": "omp.actions"}, "c": [
			{"id": "submit", "k": "button", "p": {"role": "omp.btn", "text": "Submit"}},
		]},
	]})
}

fn phone(size: (f32, f32), region: &str, node: Value, focus: &str) -> Pane {
	let mut pane = Pane::new();
	pane.phone = true;
	let root = pane.app.ui.root();
	pane.app.ui.add_class(root, "tn-phone");
	// As the shell marks its look: Console's dock styles hang on it.
	pane.app.ui.set_attr(root, "data-theme", "light");
	// What the shell's own sheets set on a phone (tern phone-layout.css).
	pane
		.app
		.ui
		.set_style(root, "--ph-sheet-inset: 8px; --ph-sheet-r: 20px; --tn-home: 0px");
	pane.app.ui.set_viewport(size.0, size.1, 1.0);
	pane.frame(json!([
		["add", region, "s1", null, {"id": region, "k": "col", "c": [node]}],
		["focus", focus],
	]));
	pane.sync();
	pane.view.take();
	pane
}

fn resize(pane: &mut Pane, size: (f32, f32)) {
	pane.app.ui.set_viewport(size.0, size.1, 1.0);
	pane.sync();
}

fn rect(pane: &mut Pane, el: NodeId) -> Rect {
	pane.app.ui.rect(el).raw()
}

fn list(pane: &Pane) -> NodeId {
	pane.el("form").expect("the form's list")
}

fn scrolled(pane: &Pane) -> f32 {
	pane.app.ui.node(list(pane)).scroll.y
}

fn overflows(pane: &Pane) -> bool {
	pane.app.ui.user_scrollable(list(pane))[1]
}

/// Whether the whole of node `id` shows in the form's list.
fn shows(pane: &mut Pane, id: &str) -> bool {
	let el = pane.el(id).expect("drawn");
	let view = list(pane);
	let (field, view) = (rect(pane, el), rect(pane, view));
	field.y >= view.y - 0.5 && field.bottom() <= view.bottom() + 0.5
}

#[test]
fn a_form_that_fit_keeps_its_last_field_in_sight_as_the_keyboard_opens() {
	let mut pane = phone(OPEN, "dock", form(10, &[field("f", 1)]), "f");
	assert!(!overflows(&pane), "the form fits the open window");
	resize(&mut pane, KEYS);
	assert!(overflows(&pane), "the keyboard makes it scroll");
	assert!(shows(&mut pane, "f"), "the field is hidden under the fold");
	// Closing it moves nothing more than the end of the form asks for.
	resize(&mut pane, OPEN);
	assert!(shows(&mut pane, "f"));
}

#[test]
fn a_form_that_fits_over_the_keyboard_does_not_move() {
	let mut pane = phone(OPEN, "dock", form(2, &[field("f", 1)]), "f");
	resize(&mut pane, KEYS);
	assert!(!overflows(&pane) && shows(&mut pane, "f"));
	assert_eq!(scrolled(&pane), 0.0);
}

#[test]
fn a_form_that_appears_or_moves_on_with_the_keyboard_up_shows_its_field() {
	let fields = [field("a", 1), field("b", 1)];
	let mut pane = phone(KEYS, "dock", form(24, &fields), "a");
	assert!(shows(&mut pane, "a"), "the form appeared over an open keyboard");
	let mut far = vec![field("a", 1)];
	far.extend((0..20).map(|n| json!({"id": format!("d{n}"), "k": "text", "p": {"text": "More"}})));
	far.push(field("b", 1));
	let mut pane = phone(KEYS, "dock", form(1, &far), "a");
	assert!(!shows(&mut pane, "b"));
	pane.frame(json!([["focus", "b"]]));
	pane.sync();
	assert!(shows(&mut pane, "b"), "the next field stayed under the fold");
}

#[test]
fn a_field_that_grows_or_turns_with_the_phone_stays_in_sight() {
	let mut pane = phone(KEYS, "dock", form(20, &[field("f", 1)]), "f");
	pane.frame(json!([["set", "f", {"text": "typed\ntyped\ntyped\ntyped", "cursor": 23}]]));
	pane.sync();
	assert!(shows(&mut pane, "f"), "it grew under the fold");
	let mut pane = phone(OPEN, "dock", form(12, &[field("f", 1)]), "f");
	assert!(!overflows(&pane));
	resize(&mut pane, (OPEN.1, OPEN.0));
	assert!(overflows(&pane) && shows(&mut pane, "f"), "turning the phone hid it");
}

#[test]
fn a_field_with_just_enough_room_shows_whole() {
	let mut pane = phone(OPEN, "dock", form(10, &[field("f", 1)]), "f");
	let mut tight = 0;
	for h in (140..300).step_by(2) {
		resize(&mut pane, OPEN);
		resize(&mut pane, (320.0, h as f32));
		let (el, view) = (pane.el("f").expect("drawn"), list(&pane));
		let spare = rect(&mut pane, view).h - rect(&mut pane, el).h;
		if spare >= 0.0 {
			assert!(shows(&mut pane, "f"), "{h}px: the field is cut with {spare}px to spare");
			tight += usize::from(spare < 6.0);
		}
	}
	assert!(tight > 0, "no window left just enough room");
}

#[test]
fn a_field_taller_than_its_room_shows_the_line_typed_in() {
	let mut pane = phone(OPEN, "dock", form(2, &[field("f", 24)]), "f");
	// On its side over its keyboard, a phone leaves a line or two.
	resize(&mut pane, (844.0, 200.0));
	let (el, view) = (pane.el("f").expect("drawn"), list(&pane));
	assert!(rect(&mut pane, el).h > rect(&mut pane, view).h);
	let caret = pane.app.ui.query_all(".sf-caret").expect("selector")[0];
	let (caret, view) = (rect(&mut pane, caret), rect(&mut pane, view));
	assert!(
		caret.y >= view.y - 0.5 && caret.bottom() <= view.bottom() + 0.5,
		"the caret at {caret:?} is outside the form's view at {view:?}"
	);
}

/// What a program may set on a field nobody types in.
const UPDATES: [&str; 3] =
	[r#"{"placeholder": "Or paste a link"}"#, r#"{"ghost": " more"}"#, r#"{"sendable": false}"#];

#[test]
fn an_update_that_is_no_typing_leaves_the_users_scrolling() {
	for update in UPDATES {
		let set: Value = serde_json::from_str(update).expect("props");
		let mut pane = phone(KEYS, "dock", form(40, &[field("f", 1)]), "f");
		let view = list(&pane);
		pane
			.app
			.ui
			.scroll_to(view, 0.0, 0.0, ScrollBehavior::Instant);
		pane.sync();
		pane.frame(json!([["set", "f", set]]));
		pane.sync();
		assert_eq!(scrolled(&pane), 0.0, "{update} pulled the form back");
		pane.frame(json!([["set", "f", {"cursor": 2}]]));
		pane.sync();
		assert!(shows(&mut pane, "f"), "moving the caret brings its field back");

		let mut pane =
			page(60, json!({"id": "f", "k": "input", "p": {"text": "typed", "cursor": 5}}));
		page_frame(&mut pane, &json!([["focus", "f"]]));
		let away = put_in_page(&mut pane, 900.0);
		page_frame(&mut pane, &json!([["set", "f", set]]));
		let el = pane.el("f").expect("drawn");
		assert!((rect(&mut pane, el).y - away.y).abs() < 1.0, "{update} pulled the page back");
	}
}

/// The user scrolls up from the field while lines stream in over it.
#[test]
fn a_reply_streaming_in_over_the_field_leaves_the_users_scrolling() {
	let mut pane = page(60, json!({"id": "f", "k": "input", "p": {"text": "typed", "cursor": 5}}));
	page_frame(&mut pane, &json!([["focus", "f"]]));
	put_in_page(&mut pane, 780.0);
	assert!(page_shows(&mut pane));
	let main = pane.region();
	for n in 0..8 {
		let up = pane.app.ui.node(main).scroll.y - 12.0;
		pane
			.app
			.ui
			.scroll_to(main, 0.0, up, ScrollBehavior::Instant);
		page_frame(
			&mut pane,
			&json!([["add", format!("s{n}"), "main", "f", {"id": format!("s{n}"), "k": "text", "p": {"text": "Reply"}}]]),
		);
		assert!(
			(pane.app.ui.node(main).scroll.y - up).abs() < 1.0,
			"line {n} pulled the page back to {}, from {up}",
			pane.app.ui.node(main).scroll.y
		);
	}
	assert!(!page_shows(&mut pane));
}

#[test]
fn the_users_scrolling_stays_until_they_type() {
	let mut pane = phone(KEYS, "dock", form(40, &[field("f", 1)]), "f");
	assert!(shows(&mut pane, "f"));
	let view = list(&pane);
	pane
		.app
		.ui
		.scroll_to(view, 0.0, 0.0, ScrollBehavior::Instant);
	pane.sync();
	// The rest of the ask redraws, the keyboard closes and opens again.
	pane.frame(json!([["set", "submit", {"text": "Send"}]]));
	pane.sync();
	resize(&mut pane, OPEN);
	resize(&mut pane, KEYS);
	assert_eq!(scrolled(&pane), 0.0, "the form was pulled back");
	pane.frame(json!([["set", "f", {"text": "typed!", "cursor": 6}]]));
	pane.sync();
	assert!(shows(&mut pane, "f"), "typing brings its field back");
}

#[test]
fn a_room_that_shrinks_as_the_user_scrolls_leaves_them_there() {
	let mut pane = phone(KEYS, "dock", form(40, &[field("f", 1)]), "f");
	resize(&mut pane, OPEN);
	assert!(overflows(&pane) && shows(&mut pane, "f"));
	let view = list(&pane);
	pane
		.app
		.ui
		.scroll_to(view, 0.0, 0.0, ScrollBehavior::Instant);
	resize(&mut pane, KEYS);
	assert_eq!(scrolled(&pane), 0.0, "the form was pulled back");

	// Cut by the page's top.
	let mut pane = page(60, json!({"id": "f", "k": "input", "p": {"text": "typed", "cursor": 5}}));
	page_frame(&mut pane, &json!([["focus", "f"]]));
	put_in_page(&mut pane, 8.0);
	let main = pane.region();
	let to = pane.app.ui.node(main).scroll.y + 20.0;
	pane
		.app
		.ui
		.scroll_to(main, 0.0, to, ScrollBehavior::Instant);
	resize(&mut pane, KEYS);
	let at = pane.app.ui.node(main).scroll.y;
	assert!((at - to).abs() < 1.0, "the page was pulled back to {at}, from {to}");
}

#[test]
fn the_inline_asks_next_field_asks_the_host_to_show_it() {
	let card = json!({"id": "card", "k": "col", "p": {"role": "omp.ask.card"}, "c": [
		field("a", 1), field("b", 1),
	]});
	let mut pane = phone(KEYS, "main", card, "a");
	pane.frame(json!([["focus", "b"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), ["b"]);
}

/// The nodes the host was asked to show since the last take.
fn revealed(pane: &mut Pane) -> Vec<String> {
	pane
		.view
		.take()
		.into_iter()
		.filter_map(|out| match out {
			Output::Reveal { id, .. } => Some(id),
			_ => None,
		})
		.collect()
}

/// The top bar over a phone's pane, and the key row under it (px).
const BAR: f32 = 52.0;
const KEY_ROW: f32 = 48.0;

/// An inline ask in a pane as the phone shell lays it out: under the top bar,
/// its transcript scrolling, `docked` px of dock at its foot.
fn inline(docked: f32) -> Pane {
	inline_with(docked, json!({"id": "f", "k": "input", "p": {"text": "typed", "cursor": 5}}))
}

/// [`inline`] with `field`, whose id is `f`.
fn inline_with(docked: f32, field: Value) -> Pane {
	let lines = |id: &str| -> Vec<Value> {
		(0..60)
			.map(|n| json!({"id": format!("{id}{n}"), "k": "text", "p": {"text": "Context"}}))
			.collect()
	};
	let mut kids = lines("over");
	kids.push(field);
	kids.extend(lines("under"));
	let card = json!({"id": "card", "k": "col", "p": {"role": "omp.ask.card"}, "c": kids});
	let mut pane = phone(OPEN, "main", card, "f");
	let dock =
		json!({"id": "dock", "k": "col", "c": [{"id": "foot", "k": "text", "p": {"text": "Ask"}}]});
	pane.frame(json!([["add", "dock", "s1", null, dock]]));
	pane.sync();
	lay_out(&mut pane, 0.0, docked);
	pane
}

/// Ends the pane `keys` px over the window's foot, its dock `docked` px tall.
fn lay_out(pane: &mut Pane, keys: f32, docked: f32) {
	let foot = pane.el("foot").expect("drawn");
	let (main, body) = (pane.host, pane.app.ui.body());
	let dock = pane
		.app
		.ui
		.ancestors(foot)
		.take_while(|&at| at != body)
		.last()
		.expect("the dock's host");
	let ui = &mut pane.app.ui;
	ui.set_style(
		body,
		format!(
			"position:absolute;top:{BAR}px;left:0;right:0;height:calc(100vh - \
			 {}px);margin:0;overflow:clip",
			BAR + keys
		),
	);
	ui.set_style(main, "position:absolute;inset:0;overflow-y:auto");
	ui.set_style(
		dock,
		format!("position:absolute;left:0;right:0;bottom:0;height:{docked}px;overflow:hidden"),
	);
	let region = ui.children(dock)[0];
	ui.set_style(region, format!("height:{docked}px"));
	pane.sync();
	let (body, dock) = (rect(pane, body), rect(pane, dock));
	assert_eq!((body.bottom(), dock.bottom(), dock.h), (OPEN.1 - keys, OPEN.1 - keys, docked));
}

/// Scrolls the transcript until the field's top is at window `y`.
fn put_field(pane: &mut Pane, y: f32) -> Rect {
	let el = pane.el("f").expect("drawn");
	let top = pane.scroll_top() + rect(pane, el).y - y;
	pane.scroll_to(top);
	pane.sync();
	let at = rect(pane, el);
	assert!((at.y - y).abs() < 1.0, "the field is at {at:?}, not {y}");
	pane.view.take();
	at
}

#[test]
fn an_inline_field_scrolled_behind_the_top_bar_is_left_there() {
	let mut pane = inline(60.0);
	let at = put_field(&mut pane, 5.0);
	assert!(at.bottom() < BAR, "the bar covers all of {at:?}");
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back");
	// One that shows is kept in sight.
	resize(&mut pane, OPEN);
	put_field(&mut pane, 500.0);
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), ["f"]);
}

#[test]
fn an_inline_field_the_key_row_lifts_the_dock_over_comes_back() {
	let mut pane = inline(60.0);
	// All of it within the key row's height over the dock.
	let at = put_field(&mut pane, OPEN.1 - 60.0 - 40.0);
	assert!(at.h <= 40.0, "{at:?} shows whole over the dock");
	lay_out(&mut pane, KEY_ROW, 60.0);
	assert_eq!(revealed(&mut pane), ["f"], "the dock rose over the field");
	// The keyboard then shrinks the window before the host scrolled.
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), ["f"], "the keyboard covers the field");
}

/// The window y of the field's top.
fn field_top(pane: &mut Pane) -> f32 {
	let el = pane.el("f").expect("drawn");
	rect(pane, el).y
}

/// The phone's drawer, `out` of the way in (0 to 1): the shell slides the pane
/// aside and scales it down (tern view/phone.rs `follow_drag`).
fn drawer(pane: &mut Pane, out: f32) {
	let ui = &mut pane.app.ui;
	let body = ui.body();
	ui.style(body).set(Property::Transform, [
		Transform::translate_x(out * 320.0),
		Transform::scale(1.0 - 0.1 * out),
	]);
	pane.sync();
}

#[test]
fn the_drawer_leaves_a_half_hidden_field_where_the_user_scrolled_it() {
	// Half behind the top bar, and half under the dock.
	for y in [BAR - 10.0, OPEN.1 - 60.0 - 10.0] {
		let mut pane = inline(60.0);
		let at = put_field(&mut pane, y);
		assert!(at.bottom() > BAR && at.y < OPEN.1 - 60.0, "{at:?} shows in part");
		for out in [0.05, 0.5, 1.0, 0.5, 0.05, 0.0] {
			drawer(&mut pane, out);
			assert_eq!(
				revealed(&mut pane),
				[""; 0],
				"pulled back with the drawer {out} out, from {y}"
			);
		}
		assert!((field_top(&mut pane) - at.y).abs() < 0.5);
	}
	// The keyboard still brings back a field it covers, drawer used or not.
	let mut pane = inline(60.0);
	put_field(&mut pane, OPEN.1 - 60.0 - 40.0);
	drawer(&mut pane, 1.0);
	drawer(&mut pane, 0.0);
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), ["f"], "the keyboard covers the field");
}

#[test]
fn the_keyboard_leaves_a_field_it_does_not_cover_where_the_user_scrolled_it() {
	let mut pane = inline(60.0);
	put_field(&mut pane, BAR - 10.0);
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back");
}

#[test]
fn a_dock_that_grows_shows_only_a_field_it_covers() {
	let mut pane = inline(60.0);
	put_field(&mut pane, OPEN.1 - 60.0 - 40.0);
	lay_out(&mut pane, 0.0, 120.0);
	assert_eq!(revealed(&mut pane), ["f"], "the dock grew over the field");
	// Cut by the top bar where the user left it: a taller dock hides no more.
	lay_out(&mut pane, 0.0, 60.0);
	let at = put_field(&mut pane, BAR - 10.0);
	assert!(at.bottom() > BAR);
	lay_out(&mut pane, 0.0, 120.0);
	assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back");
}

/// Scrolls the transcript `by` px, unseen by the view until its next frame.
fn drag(pane: &mut Pane, by: f32) {
	let to = pane.scroll_top() + by;
	pane.scroll_to(to);
}

#[test]
fn a_dock_that_grows_as_the_user_scrolls_leaves_the_transcript_there() {
	// The top bar cuts the field, then hides it whole.
	for by in [20.0, 60.0] {
		let mut pane = inline(60.0);
		put_field(&mut pane, BAR + 8.0);
		for docked in [84.0, 96.0, 108.0] {
			drag(&mut pane, by);
			lay_out(&mut pane, 0.0, docked);
			assert_eq!(revealed(&mut pane), [""; 0], "pulled back from {by} at a dock of {docked}");
		}
		// Nor does the keyboard bring it back.
		drag(&mut pane, by);
		resize(&mut pane, KEYS);
		assert_eq!(revealed(&mut pane), [""; 0], "the keyboard pulled it back from {by}");
	}
	// Scrolled a little and then covered by the dock: that comes back.
	let mut pane = inline(60.0);
	put_field(&mut pane, OPEN.1 - 60.0 - 40.0);
	drag(&mut pane, 4.0);
	lay_out(&mut pane, 0.0, 120.0);
	assert_eq!(revealed(&mut pane), ["f"], "the dock grew over the field");
}

#[test]
fn a_field_shown_again_and_then_scrolled_away_is_left_there() {
	let mut pane = inline(60.0);
	put_field(&mut pane, OPEN.1 - 60.0 - 40.0);
	lay_out(&mut pane, 0.0, 120.0);
	answer(&mut pane, 120.0);
	lay_out(&mut pane, 0.0, 180.0);
	// The host shows it; before the next frame the user drags it out of sight.
	let outs = pane.view.take();
	assert!(outs.iter().any(|out| matches!(out, Output::Reveal { .. })));
	drag(&mut pane, 700.0);
	lay_out(&mut pane, 0.0, 200.0);
	assert_eq!(revealed(&mut pane), [""; 0], "pulled back as the dock grew");
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), [""; 0], "pulled back as the keyboard opened");
}

/// [`inline`] with few enough lines under the field for it and the transcript's
/// end to show, at that end.
fn inline_at_end() -> Pane {
	let mut pane = inline(60.0);
	pane.frame(json!(
		(12..60)
			.map(|n| json!(["del", format!("under{n}")]))
			.collect::<Vec<_>>()
	));
	pane.sync();
	to_end(&mut pane, 60.0);
	pane.sync();
	pane.view.take();
	pane
}

/// Puts the transcript's end over a dock `docked` px tall, as the host does.
fn to_end(pane: &mut Pane, docked: f32) {
	let (host, region) = (pane.host, pane.region());
	let foot = rect(pane, host).bottom() - docked;
	let by = rect(pane, region).bottom() - foot;
	let ui = &mut pane.app.ui;
	// The host's own room for its dock, which the harness has not.
	ui.set_style(host, format!("position:absolute;inset:0 0 {docked}px;overflow-y:auto"));
	ui.update(pane.now);
	let to = ui.node(host).scroll.y + by;
	ui.scroll_to(host, 0.0, to, ScrollBehavior::Instant);
	ui.update(pane.now);
}

/// At the transcript's end the host keeps the end over the keyboard, which
/// lifts what is over it out of the top.
#[test]
fn a_field_the_transcripts_end_lifts_out_of_sight_comes_back() {
	let mut pane = inline_at_end();
	let at = field_top(&mut pane);
	assert!(at > BAR && at < OPEN.1 - 60.0, "the field shows over the end: {at}");
	pane.app.ui.set_viewport(KEYS.0, at - BAR, 1.0);
	pane.app.ui.update(pane.now);
	to_end(&mut pane, 60.0);
	assert!(field_top(&mut pane) < BAR, "the end lifted it out of the top");
	pane.sync();
	assert_eq!(revealed(&mut pane), ["f"], "the field typed in went out of sight");
}

/// Scrolled to the end, the user left the field cut by the top bar: the end
/// going further up is no reason to undo that.
#[test]
fn a_field_the_user_cut_at_the_transcripts_end_is_left_there() {
	let mut pane = inline_at_end();
	let el = pane.el("f").expect("drawn");
	let at = rect(&mut pane, el);
	// The window is as short as cuts the field by half at the end.
	let short = OPEN.1 - (at.y + at.h / 2.0 - BAR);
	pane.app.ui.set_viewport(OPEN.0, short, 1.0);
	pane.app.ui.update(pane.now);
	pane.sync();
	// They look at the field, then drag down to the end.
	drag(&mut pane, -40.0);
	pane.sync();
	to_end(&mut pane, 60.0);
	pane.sync();
	pane.view.take();
	let cut = rect(&mut pane, el);
	assert!(cut.y < BAR && cut.bottom() > BAR, "{cut:?} is not cut by the top bar");
	pane.app.ui.set_viewport(OPEN.0, short - 8.0, 1.0);
	pane.app.ui.update(pane.now);
	to_end(&mut pane, 60.0);
	pane.sync();
	assert!(rect(&mut pane, el).y < cut.y - 4.0, "the end went up");
	assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back");
}

/// Text typed over a selection is edited here: no key goes through the host,
/// which would show the field.
#[test]
fn typing_brings_an_inline_field_scrolled_away_back() {
	let mut pane = inline(60.0);
	put_field(&mut pane, 300.0);
	drag(&mut pane, 700.0);
	pane.sync();
	assert_eq!(revealed(&mut pane), [""; 0], "scrolled away, it stays there");
	pane.frame(json!([["set", "f", {"placeholder": "Notes"}]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), [""; 0], "nobody typed");
	pane.frame(json!([["set", "f", {"text": "typed over", "cursor": 10}]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), ["f"], "typed in out of sight");
}

/// Of a field that fits the pane, scrolled partly behind the top bar, it is
/// the line typed in that has to show.
#[test]
fn typing_brings_an_inline_fields_hidden_line_back() {
	// Over a word of the first line, which the bar hides, and of the last,
	// which shows.
	for (text, cursor, back) in
		[("over\ntyped\ntyped\ntyped", 4, vec!["f"]), ("typed\ntyped\ntyped\nover", 22, vec![])]
	{
		let mut pane = inline_with(60.0, field("f", 4));
		let at = put_field(&mut pane, 300.0);
		let cut = put_field(&mut pane, BAR - at.h * 0.6);
		assert!(cut.y < BAR && cut.bottom() > BAR, "{cut:?} shows in part");
		pane.sync();
		assert_eq!(revealed(&mut pane), [""; 0], "scrolled away, it stays there");
		pane.frame(json!([["set", "f", {"text": text, "cursor": cursor}]]));
		pane.sync();
		assert_eq!(revealed(&mut pane), back, "typed at {cursor} in {cut:?}");
	}
}

/// An inline ask nothing of which is focused, its field at window `y`.
fn unfocused(y: f32) -> (Pane, Rect) {
	let mut pane = inline(60.0);
	pane.frame(json!([["focus", null]]));
	pane.sync();
	let at = put_field(&mut pane, y);
	(pane, at)
}

#[test]
fn an_inline_field_focused_after_the_keyboard_opened_shows_when_it_was_tapped() {
	// The keyboard answers the tap at once, the program over a slow link later.
	let (mut pane, at) = unfocused(500.0);
	pane.tap_at(at.center());
	assert!(
		pane
			.events()
			.iter()
			.any(|ev| ev["ev"] == "focus" && ev["id"] == "f"),
		"the tap asks for the focus"
	);
	resize(&mut pane, KEYS);
	pane.frame(json!([["focus", "f"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), ["f"], "the keyboard covers the field tapped");

	// Both in one frame.
	let (mut pane, at) = unfocused(500.0);
	pane.tap_at(at.center());
	pane.app.ui.set_viewport(KEYS.0, KEYS.1, 1.0);
	pane.frame(json!([["focus", "f"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), ["f"], "the keyboard came with the focus");

	// Over the keyboard, or cut by the top bar before it opened: left alone.
	for y in [200.0, BAR - 10.0] {
		let (mut pane, at) = unfocused(y);
		pane.tap_at(Vec2::new(at.center().x, at.bottom() - 4.0));
		resize(&mut pane, KEYS);
		pane.frame(json!([["focus", "f"]]));
		pane.sync();
		assert_eq!(revealed(&mut pane), [""; 0], "pulled from {y}");
	}

	// Scrolled away since the tap: the user's to bring back.
	let (mut pane, at) = unfocused(500.0);
	pane.tap_at(at.center());
	put_field(&mut pane, 5.0);
	resize(&mut pane, KEYS);
	pane.frame(json!([["focus", "f"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back");

	// Tapped from another field the keyboard covers: only the tapped one shows.
	let mut kids: Vec<Value> = (0..15)
		.map(|n| json!({"id": format!("c{n}"), "k": "text", "p": {"text": "Context"}}))
		.collect();
	kids.extend([field("a", 1), field("b", 1)]);
	let card = json!({"id": "card", "k": "col", "p": {"role": "omp.ask.card"}, "c": kids});
	let mut pane = phone(OPEN, "main", card, "a");
	let el = pane.el("b").expect("drawn");
	let at = rect(&mut pane, el);
	assert!(at.y > KEYS.1 && at.bottom() < OPEN.1, "{at:?} is under the keyboard to come");
	pane.tap_at(at.center());
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), ["b"], "the field left was shown");

	// A field the user did not tap does not move what they read.
	let (mut pane, _) = unfocused(500.0);
	resize(&mut pane, KEYS);
	pane.frame(json!([["focus", "f"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), [""; 0], "the program pulled the transcript");
}

/// A long inline ask of two fields, `a` focused and `f`, its top at window
/// `y`, under it: both show.
fn two_fields(y: f32) -> (Pane, Rect) {
	let lines = |id: &str, n: usize| -> Vec<Value> {
		(0..n)
			.map(|n| json!({"id": format!("{id}{n}"), "k": "text", "p": {"text": "Context"}}))
			.collect()
	};
	let mut kids = lines("over", 60);
	kids.push(field("a", 1));
	kids.extend(lines("between", 12));
	kids.push(json!({"id": "f", "k": "input", "p": {"text": "typed", "cursor": 5}}));
	kids.extend(lines("under", 60));
	let card = json!({"id": "card", "k": "col", "p": {"role": "omp.ask.card"}, "c": kids});
	let mut pane = phone(OPEN, "main", card, "a");
	let dock =
		json!({"id": "dock", "k": "col", "c": [{"id": "foot", "k": "text", "p": {"text": "Ask"}}]});
	pane.frame(json!([["add", "dock", "s1", null, dock]]));
	pane.sync();
	lay_out(&mut pane, 0.0, 60.0);
	let at = put_field(&mut pane, y);
	assert_a_shows(&mut pane);
	(pane, at)
}

fn assert_a_shows(pane: &mut Pane) {
	let el = pane.el("a").expect("drawn");
	let a = rect(pane, el);
	assert!(a.y >= BAR && a.bottom() <= OPEN.1 - 60.0, "the field left is out of sight: {a:?}");
}

#[test]
fn a_tapped_field_scrolled_away_before_its_focus_comes_is_left_there() {
	let foot = OPEN.1 - 60.0;
	// Out of sight, and cut by the dock.
	for y in [foot + 40.0, foot - 10.0] {
		let (mut pane, at) = two_fields(620.0);
		pane.tap_at(at.center());
		put_field(&mut pane, y);
		assert_a_shows(&mut pane);
		pane.frame(json!([["focus", "f"]]));
		pane.sync();
		assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back from {y}");
	}

	// Cut by the dock as it was tapped, and not scrolled since: shown whole.
	let (mut pane, at) = two_fields(foot - 20.0);
	pane.tap_at(Vec2::new(at.center().x, at.y + 8.0));
	pane.view.take();
	pane.frame(json!([["focus", "f"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), ["f"], "the field tapped stays cut");

	// The program moves on to it without a tap.
	let (mut pane, _) = two_fields(foot + 40.0);
	pane.frame(json!([["focus", "f"]]));
	pane.sync();
	assert_eq!(revealed(&mut pane), ["f"], "the next field stays hidden");
}

/// The smallest interface font size Settings takes, and the design's own.
const SMALL_FONTS: [f32; 2] = [8.0, 13.0];
/// A finger's 44px, less what laying it out in zoomed px rounds away.
const FINGER: f32 = 43.99;

/// Later (omp's Hide) never lies over the sheet's text or answers, in any
/// chat style, with a question to share its line or, in a form of one
/// question, without, also with the smallest interface font.
#[test]
fn later_has_its_own_room_in_every_window() {
	let button = |id: &str, text: &str| json!({"id": id, "k": "button", "p": {"role": "omp.btn", "text": text, "actions": {"click": id}}});
	let sizes = [OPEN, (375.0, 400.0), (320.0, 312.0), (590.0, 320.0)];
	let chats = [Chat::Reader, Chat::Spine, Chat::Console];
	for (chat, font) in chats
		.into_iter()
		.flat_map(|chat| SMALL_FONTS.map(|font| (chat, font)))
	{
		for (size, asks) in sizes.into_iter().flat_map(|s| [(s, false), (s, true)]) {
			let mut ask = form(24, &[field("f", 1)]);
			let kids = ask["c"].as_array_mut().expect("the ask's nodes");
			kids[1]["c"] =
				json!([button("hide", "Hide"), button("skip", "Skip"), button("submit", "Submit")]);
			if asks {
				kids.insert(
					0,
					json!({"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": "Which one?"}}),
				);
			}
			let mut pane = phone(size, "dock", ask, "f");
			pane.chat = chat;
			pane.ui_font = font;
			pane.sync();
			// The sheet's own motion is over.
			pane.pass(2000.0);
			let mut at = |id: &str| {
				let el = pane.el(id).expect("drawn");
				rect(&mut pane, el)
			};
			let (sheet, later) = (at("ask"), at("hide"));
			assert!(
				later.w >= FINGER
					&& later.h >= FINGER
					&& later.y >= sheet.y
					&& later.bottom() <= sheet.bottom(),
				"{chat:?}, font {font}, {size:?}: Later at {later:?} is small or cut by the sheet at \
				 {sheet:?}"
			);
			let others = ["form", "skip", "submit"]
				.into_iter()
				.chain(asks.then_some("q"));
			for id in others {
				let other = at(id);
				assert!(
					later.x >= other.right() - 0.5
						|| later.right() <= other.x + 0.5
						|| later.y >= other.bottom() - 0.5
						|| later.bottom() <= other.y + 0.5,
					"{chat:?}, font {font}, {size:?}, question {asks}: Later at {later:?} lies over \
					 {id} at {other:?}"
				);
			}
		}
	}
}

#[test]
fn every_action_of_an_ask_fits_a_small_phone() {
	let button = |id: &str, text: &str| json!({"id": id, "k": "button", "p": {"role": "omp.btn", "text": text, "actions": {"click": id}}});
	let buttons = [
		button("hide", "Hide"),
		button("skip", "Skip"),
		button("stop", "Stop turn"),
		button("next", "Next"),
		button("submit", "Submit"),
	];
	// The composer the ask replaces had drawn its model and effort, which the
	// ask's footer takes over where there is room.
	let composer = json!({"id": "composer", "k": "col", "p": {"role": "omp.editor"}, "c": [
		{"id": "line", "k": "row", "p": {"role": "omp.composer.line"}, "c": [
			{"id": "draft", "k": "editor", "p": {"text": ""}},
		]},
		{"id": "bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
			{"id": "model", "k": "text", "p": {"role": "omp.composer.model", "text": "Opus 5.5"}},
			{"id": "effort", "k": "text", "p": {"role": "omp.composer.effort", "text": "high"}},
		]},
	]});
	for (region, role) in [("main", "omp.ask.card"), ("dock", "omp.editor.ask")] {
		let ask = json!({"id": "ask", "k": "col", "p": {"role": role}, "c": [
			// Only an ask of several questions has Next, and those have tabs.
			{"id": "head", "k": "row", "p": {"role": "omp.ask.head"}, "c": []},
			{"id": "actions", "k": "row", "p": {"role": "omp.actions"}, "c": buttons},
		]});
		let mut pane = phone((320.0, 312.0), "dock", composer.clone(), "draft");
		pane.frame(if region == "dock" {
			json!([["del", "composer"], ["add", "ask", "dock", null, ask]])
		} else {
			json!([["add", "main", "s1", null, {"id": "main", "k": "col", "c": [ask]}]])
		});
		pane.sync();
		let el = pane.el("ask").expect("drawn");
		let ask = rect(&mut pane, el);
		let mut tops = Vec::new();
		for id in ["hide", "skip", "stop", "next", "submit"] {
			let el = pane.el(id).expect("drawn");
			let r = rect(&mut pane, el);
			assert!(
				r.x >= ask.x
					&& r.right() <= ask.right()
					&& r.bottom() <= ask.bottom()
					&& r.w >= 44.0
					&& r.h >= 44.0,
				"{role}: {id} at {r:?} is small or cut by the ask at {ask:?}"
			);
			tops.push(r.y);
		}
		if region == "dock" {
			assert!(
				tops.iter().all(|&y| (y - tops[0]).abs() < 0.5),
				"one line over the keyboard: {tops:?}"
			);
		}
	}
}

/// The shortest labels omp draws: a question's number on its tab, a letter as
/// an answer, `OK` in a footer, a sign on the card deck's round buttons. A
/// small interface font shrinks the text, not what a finger has to hit.
#[test]
fn a_short_label_leaves_its_button_a_fingers_width() {
	let button = |id: &str, role: &str, text: &str| json!({"id": id, "k": "button", "p": {"role": role, "text": text, "actions": {"click": id}}});
	let actions = |id: &str| {
		json!({"id": format!("{id}/row"), "k": "row", "p": {"role": "omp.actions"}, "c": [
			button(id, "omp.btn", "OK"),
		]})
	};
	let sheet = json!({"id": "sheet", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
		{"id": "head", "k": "row", "p": {"role": "omp.ask.head"}, "c": [
			{"id": "tabs", "k": "tabs", "p": {"role": "omp.ask.questions", "active": "1",
				"items": [{"id": "1", "label": "1"}, {"id": "2", "label": "2"}]}},
		]},
		{"id": "answers", "k": "list", "p": {"role": "omp.ask.options"}, "c": [
			{"id": "a", "k": "item", "p": {"label": "A", "role": "omp.ask.option"}},
		]},
		actions("in-sheet"),
	]});
	let parked = json!({"id": "parked", "k": "col", "p": {"role": "omp.editor.ask.hidden"}, "c": [
		actions("in-bar"),
	]});
	let card = json!({"id": "card", "k": "col", "p": {"role": "omp.ask.card"}, "c": [
		{"id": "pills", "k": "row", "p": {"role": "omp.ask.pills"}, "c": [
			button("pill", "omp.ask.pill", "A"),
		]},
		{"id": "deck", "k": "row", "p": {"role": "omp.swipe.buttons"}, "c": [
			button("deck/undo", "omp.btn", "↺"),
			button("deck/no", "omp.btn", "✕"),
		]},
		actions("in-card"),
	]});
	for (region, node, ids) in [
		("dock", sheet, vec!["in-sheet"]),
		("dock", parked, vec!["in-bar"]),
		("main", card, vec!["pill", "deck/undo", "deck/no", "in-card"]),
	] {
		for (size, font) in [OPEN, (320.0, 312.0)]
			.into_iter()
			.flat_map(|size| SMALL_FONTS.map(|font| (size, font)))
		{
			let mut pane = phone(size, region, node.clone(), "none");
			pane.ui_font = font;
			pane.sync();
			pane.pass(2000.0);
			let mut els: Vec<NodeId> = ids.iter().map(|id| pane.el(id).expect("drawn")).collect();
			els.extend(
				pane
					.app
					.ui
					.query_all(".sf-tab, .sf-item")
					.expect("selector"),
			);
			assert_eq!(els.len(), if ids == ["in-sheet"] { 4 } else { ids.len() });
			for el in els {
				let r = rect(&mut pane, el);
				assert!(
					r.w >= FINGER && r.h >= FINGER,
					"{size:?}, font {font}, {ids:?}: a button is {r:?}"
				);
			}
		}
	}
}

/// A field of 30 lines that grows with its text, its caret at `cursor`.
/// With `native`, a tap moves the caret; else it stays the program's.
fn tall_field(cursor: usize, native: bool) -> Value {
	let text = vec!["typed"; 30].join("\n");
	let mut field = json!({"id": "f", "k": "editor", "p": {"text": text, "cursor": cursor}});
	if !native {
		field["p"]["mode"] = "insert".into();
	}
	field
}

/// Scrolls the transcript as the host answers what it was asked to show
/// (termview's `Grid::reveal`), over a dock `docked` px tall.
fn answer(pane: &mut Pane, docked: f32) {
	let outs = pane.view.take();
	for out in outs {
		let Output::Reveal { id, span, .. } = out else {
			continue;
		};
		let el = pane.el(&id).expect("drawn");
		let node = rect(pane, el);
		let body = pane.app.ui.body();
		let view = rect(pane, body);
		let (at, h) = span.unwrap_or((0.0, node.h));
		let (top, room) = (node.y + at - view.y, view.h - docked);
		let by = if top >= 0.0 && top + h <= room {
			0.0
		} else if top < 0.0 {
			top
		} else {
			top + h - room
		};
		let to = pane.scroll_top() + by;
		pane.scroll_to(to);
	}
	pane.sync();
}

#[test]
fn a_tall_inline_field_keeps_the_line_tapped_in_sight() {
	const DOCK: f32 = 60.0;
	for native in [true, false] {
		// Over the keyboard to come, and under it.
		for y in [110.0, 640.0] {
			let mut pane = inline_with(DOCK, tall_field(0, native));
			pane.frame(json!([["focus", null]]));
			pane.sync();
			let at = put_field(&mut pane, 100.0);
			assert!(at.h > KEYS.1 - BAR - DOCK && at.bottom() < OPEN.1 - DOCK, "{at:?}");
			let was = pane.scroll_top();
			pane.tap_at(Vec2::new(60.0, y));
			resize(&mut pane, KEYS);
			answer(&mut pane, DOCK);
			let shows = |pane: &Pane, when: &str| {
				let line = y + was - pane.scroll_top();
				assert!(
					line > BAR && line < KEYS.1 - DOCK,
					"native {native}, {when}: the line tapped at {y} is at {line}"
				);
			};
			shows(&pane, "over the keyboard");
			pane.frame(json!([["focus", "f"]]));
			pane.sync();
			answer(&mut pane, DOCK);
			shows(&pane, "focused");
			// The keyboard's own bar comes after it.
			resize(&mut pane, (KEYS.0, KEYS.1 - 40.0));
			answer(&mut pane, DOCK);
			let line = y + was - pane.scroll_top();
			assert!(line > BAR && line < KEYS.1 - 40.0 - DOCK, "then at {line}");
		}
	}
}

#[test]
fn a_tall_inline_field_keeps_the_line_typed_in_in_sight() {
	const DOCK: f32 = 60.0;
	let end = 30 * "typed\n".len() - 1;
	for cursor in [0, end] {
		let mut pane = inline_with(DOCK, tall_field(cursor, true));
		put_field(&mut pane, 100.0);
		let was = pane.scroll_top();
		resize(&mut pane, KEYS);
		answer(&mut pane, DOCK);
		let caret = pane.app.ui.query_all(".sf-caret").expect("selector")[0];
		let caret = rect(&mut pane, caret);
		assert!(
			caret.y >= BAR && caret.bottom() <= KEYS.1 - DOCK + 0.5,
			"the caret at {cursor} is at {caret:?}"
		);
		assert_eq!(cursor == 0, pane.scroll_top() == was, "moved only to show the caret");
	}
	// The line typed in scrolled away, the rest of the field in sight.
	let mut pane = inline_with(DOCK, tall_field(0, true));
	let at = put_field(&mut pane, -60.0);
	assert!(at.bottom() > KEYS.1, "the keyboard covers its foot: {at:?}");
	resize(&mut pane, KEYS);
	assert_eq!(revealed(&mut pane), [""; 0], "the transcript was pulled back");
}

/// A page over the pane (a screen surface), its own `main` scrolling, with
/// `field` under `over` lines; nothing focused.
fn page(over: usize, field: Value) -> Pane {
	let mut pane = Pane::new();
	pane.phone = true;
	let (root, host) = (pane.app.ui.root(), pane.host);
	pane.app.ui.add_class(root, "tn-phone");
	pane.app.ui.add_class(host, "tv-cover");
	pane
		.app
		.ui
		.set_style(host, "position:absolute;inset:0;display:flex;flex-direction:column");
	pane.app.ui.set_viewport(OPEN.0, OPEN.1, 1.0);
	let mut kids: Vec<Value> = (0..over)
		.map(|n| json!({"id": format!("c{n}"), "k": "text", "p": {"text": "Context"}}))
		.collect();
	kids.push(field);
	kids.extend(
		(0..60).map(|n| json!({"id": format!("u{n}"), "k": "text", "p": {"text": "Context"}})),
	);
	pane
		.screen
		.feed(&apc("o", &json!({"id": "s2", "mode": "screen", "role": "acme.dash"})));
	page_frame(
		&mut pane,
		&json!([["add", "main", "s2", null, {"id": "main", "k": "col", "c": kids}]]),
	);
	pane
}

fn page_frame(pane: &mut Pane, ops: &Value) {
	pane.seq += 1;
	let seq = pane.seq;
	pane
		.screen
		.feed(&apc("f", &json!({"sf": "s2", "s": seq, "ops": ops})));
	pane.sync();
}

/// Whether all of the page's field shows in its `main`.
fn page_shows(pane: &mut Pane) -> bool {
	let (field, main) = (pane.el("f").expect("drawn"), pane.region());
	let (field, main) = (rect(pane, field), rect(pane, main));
	assert!(main.h <= pane.app.ui.viewport.h, "main scrolls itself: {main:?}");
	field.y >= main.y - 0.5 && field.bottom() <= main.bottom() + 0.5
}

/// `f` in the page, its top at window `y`.
fn put_in_page(pane: &mut Pane, y: f32) -> Rect {
	let (el, main) = (pane.el("f").expect("drawn"), pane.region());
	let to = pane.app.ui.node(main).scroll.y + rect(pane, el).y - y;
	pane
		.app
		.ui
		.scroll_to(main, 0.0, to, ScrollBehavior::Instant);
	pane.sync();
	let at = rect(pane, el);
	assert!((at.y - y).abs() < 1.0, "the field is at {at:?}, not {y}");
	at
}

#[test]
fn a_pages_field_stays_in_sight_as_the_keyboard_opens() {
	let input = || json!({"id": "f", "k": "input", "p": {"text": "typed", "cursor": 5}});
	// Focused before the keyboard.
	let mut pane = page(60, input());
	page_frame(&mut pane, &json!([["focus", "f"]]));
	put_in_page(&mut pane, 600.0);
	resize(&mut pane, KEYS);
	assert!(page_shows(&mut pane), "the keyboard covers the field typed in");

	// Tapped, the program's focus still on its way.
	let mut pane = page(60, input());
	let at = put_in_page(&mut pane, 600.0);
	pane.tap_at(at.center());
	resize(&mut pane, KEYS);
	assert!(page_shows(&mut pane), "the keyboard covers the field tapped");
	page_frame(&mut pane, &json!([["focus", "f"]]));
	assert!(page_shows(&mut pane));

	// Scrolled away: left there until the next key.
	let mut pane = page(60, input());
	page_frame(&mut pane, &json!([["focus", "f"]]));
	let away = put_in_page(&mut pane, 900.0);
	resize(&mut pane, KEYS);
	let el = pane.el("f").expect("drawn");
	assert!((rect(&mut pane, el).y - away.y).abs() < 1.0, "the page was pulled back");
	page_frame(&mut pane, &json!([["set", "f", {"text": "typed!", "cursor": 6}]]));
	assert!(page_shows(&mut pane), "typing brings its field back");
}

#[test]
fn a_pages_tall_field_keeps_the_line_tapped_in_sight() {
	for native in [true, false] {
		for from_foot in [false, true] {
			let mut pane = page(60, tall_field(0, native));
			let at = put_in_page(&mut pane, 100.0);
			assert!(at.h > KEYS.1, "taller than the room over the keyboard: {at:?}");
			let y = if from_foot {
				at.bottom() - 20.0
			} else {
				at.y + 10.0
			};
			assert_eq!(from_foot, y > KEYS.1, "the keyboard comes over the line at {y}");
			pane.tap_at(Vec2::new(60.0, y));
			resize(&mut pane, KEYS);
			page_frame(&mut pane, &json!([["focus", "f"]]));
			let el = pane.el("f").expect("drawn");
			let line = y - at.y + rect(&mut pane, el).y;
			assert!(
				line > 0.0 && line < KEYS.1,
				"native {native}: the line tapped at {y} is at {line}"
			);
		}
	}
}

/// A question of `lines` lines over `answers` one-line answers.
fn question(lines: usize, answers: usize) -> Value {
	let text = vec!["A line of the question."; lines].join("  \n");
	let button = |id: &str, text: &str| json!({"id": id, "k": "button", "p": {"role": "omp.btn", "text": text, "actions": {"click": id}}});
	let answers: Vec<Value> = (0..answers)
		.map(|n| json!({"id": format!("a{n}"), "k": "item", "p": {"label": "An answer"}}))
		.collect();
	json!({"id": "ask", "k": "col", "p": {"role": "omp.editor.ask"}, "c": [
		{"id": "q", "k": "md", "p": {"role": "omp.ask.question", "text": text}},
		{"id": "form", "k": "list", "p": {"role": "omp.ask.options"}, "c": answers},
		{"id": "actions", "k": "row", "p": {"role": "omp.actions"}, "c": [
			button("hide", "Hide"), button("skip", "Skip"), button("submit", "Submit"),
		]},
	]})
}

/// Under the tabs of several questions it keeps a few lines too, and one only
/// where the window has room for no more.
#[test]
fn a_question_under_tabs_keeps_its_lines_while_there_is_height() {
	for (size, least) in [((375.0, 400.0), 66.0), ((320.0, 360.0), 44.0), ((320.0, 312.0), 32.0)] {
		let mut ask = question(12, 20);
		let kids = ask["c"].as_array_mut().expect("the ask's nodes");
		kids.insert(
			0,
			json!({"id": "head", "k": "row", "p": {"role": "omp.ask.head"}, "c": [
				{"id": "tabs", "k": "tabs", "p": {"role": "omp.ask.questions", "active": "one", "items": [
					{"id": "one", "label": "One"}, {"id": "two", "label": "Two"},
				]}},
			]}),
		);
		let mut pane = phone(size, "dock", ask, "none");
		pane.pass(2000.0);
		let mut at = |id: &str| {
			let el = pane.el(id).expect("drawn");
			rect(&mut pane, el)
		};
		let (sheet, tabs, q, form, submit) =
			(at("ask"), at("tabs"), at("q"), at("form"), at("submit"));
		assert!(tabs.h >= 44.0, "{size:?}: the tabs at {tabs:?}");
		assert!(q.h >= least - 0.5, "{size:?}: {q:?} keeps too little of the question");
		assert!(form.h >= 44.0, "{size:?}: the answers get {form:?}");
		assert!(submit.bottom() <= sheet.bottom() + 0.5, "{size:?}: {sheet:?} cuts {submit:?}");
	}
}

/// The question scrolls only where the sheet has no height left for it, and
/// then keeps a few lines.
#[test]
fn a_question_reads_whole_while_the_sheet_has_room() {
	for (size, lines, answers, whole) in [
		(OPEN, 12, 2, true),
		(OPEN, 1, 2, true),
		((375.0, 400.0), 5, 1, true),
		(OPEN, 60, 2, false),
		(OPEN, 12, 20, false),
		(KEYS, 12, 20, false),
		((320.0, 312.0), 12, 20, false),
		// Short ones keep their lines whatever the answers.
		(OPEN, 2, 20, true),
		(KEYS, 2, 20, true),
	] {
		let mut pane = phone(size, "dock", question(lines, answers), "none");
		pane.pass(2000.0);
		let mut at = |id: &str| {
			let el = pane.el(id).expect("drawn");
			rect(&mut pane, el)
		};
		let (sheet, q, submit) = (at("ask"), at("q"), at("submit"));
		let (el, view) = (pane.el("q").expect("drawn"), list(&pane));
		let hidden = pane.app.ui.max_scroll(el)[1];
		let when = format!("{size:?}, {lines} lines, {answers} answers: {q:?} in {sheet:?}");
		assert_eq!(hidden <= 0.5, whole, "{when} hides {hidden}px");
		assert!(submit.bottom() <= sheet.bottom() + 0.5, "{when} cuts {submit:?}");
		if whole && answers < 20 {
			assert!(!overflows(&pane), "{when}: the answers scroll");
			// It is no taller than its text asks for.
			let text = pane.app.ui.children(el)[0];
			let spare = q.h - rect(&mut pane, text).h;
			assert!(spare.abs() < 1.0, "{when} leaves {spare}px empty");
		} else if !whole {
			assert!(q.h >= 50.0, "{when} keeps too little of the question");
			let left = rect(&mut pane, view).h;
			assert!(left >= 44.0, "{when} leaves the answers {left}px");
		}
	}
	// It gives the height back when its text gets shorter.
	let mut pane = phone(OPEN, "dock", question(12, 20), "none");
	pane.pass(2000.0);
	pane.frame(json!([["set", "q", {"text": "Which one?"}]]));
	pane.pass(2000.0);
	let el = pane.el("q").expect("drawn");
	let h = rect(&mut pane, el).h;
	assert!(h < 44.0, "one line takes {h}px");
}
