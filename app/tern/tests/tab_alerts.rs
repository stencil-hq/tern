//! A muted tab says so and can be let through again: from its menu, from the
//! phone's tab sheet, and at once with Undo.

use serde_json::Value;
use stencil_harness::{Session, Viewport};
use stencil_i18n::{Locale, with_locale};
use tern::view::Tern;

const PHONE: Viewport = Viewport { width: 393.0, height: 852.0, scale: 1.0 };
const DESKTOP: Viewport = Viewport { width: 1000.0, height: 700.0, scale: 1.0 };
const ALERT: &str = r#"alert failed "Tests failed in the parser""#;
const SWITCH: &str = ".ps-row[data-key=alerts]";

fn boot(dir: &tempfile::TempDir, viewport: Viewport) -> Session<Tern> {
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	session
		.open("tab-alerts", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	if viewport == PHONE {
		run(&mut session, "phone");
	}
	run(&mut session, "ready");
	session
}

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Value> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

fn count(session: &mut Session<Tern>, selector: &str) -> usize {
	let ui = &session.app().ui;
	ui.query_all(selector).expect("selector").len()
}

/// The middle of the `nth` node matching `selector`.
fn middle(session: &mut Session<Tern>, selector: &str, nth: usize) -> (f32, f32) {
	let ui = &session.app().ui;
	let nodes = ui.query_all(selector).expect("selector");
	let node = *nodes
		.get(nth)
		.unwrap_or_else(|| panic!("no {selector} number {nth}"));
	let r = ui.rect_now(node).raw();
	(r.x + r.w / 2.0, r.y + r.h / 2.0)
}

/// What the inbox lists, newest first.
fn listed(session: &mut Session<Tern>) -> Vec<(u64, String)> {
	let inbox = &session.app().session.inbox;
	inbox
		.entries()
		.iter()
		.map(|e| (e.pane, e.detail.clone()))
		.collect()
}

/// Mutes the tab from its banner's menu: a long press, then its second row.
fn mute_from_banner(session: &mut Session<Tern>) {
	run(session, ALERT);
	run(session, "wait 900");
	let (x, y) = middle(session, ".tn-bn-card", 0);
	run(session, &format!("touch down 1 {x} {y}"));
	run(session, "wait 700");
	run(session, &format!("touch up 1 {x} {y}"));
	run(session, "wait 400");
	let (x, y) = middle(session, ".mi", 1);
	run(session, &format!("click {x} {y}"));
	run(session, "wait 400");
	assert!(listed(session).is_empty(), "muting takes the tab's alerts out");
}

/// Drags the open sheet's top edge to `to`.
fn drag_sheet(session: &mut Session<Tern>, to: f32) {
	let (x, y) = middle(session, ".ps-grab", 0);
	run(session, &format!("touch down 1 {x} {y}"));
	run(session, &format!("touch move 1 {x} {to} steps 8"));
	run(session, "wait 100");
	run(session, &format!("touch up 1 {x} {to}"));
	run(session, "wait 900");
}

/// Opens the tab's ⋯ sheet, pulled up to its full height, with its Alerts
/// switch in sight.
fn open_sheet(session: &mut Session<Tern>) {
	run(session, r##"click "#tn-ph-more""##);
	run(session, "wait 900");
	drag_sheet(session, 60.0);
	run(session, &format!("a11y scroll-into-view \"{SWITCH}\""));
	run(session, "wait 400");
}

/// Asserts that the open menu's labeled rows, controls and items alike, share
/// one label edge and one icon column, with `controls` control rows among
/// them.
fn assert_aligned(session: &mut Session<Tern>, controls: usize) {
	let ui = &session.app().ui;
	let rows = |selector: &str| {
		let rows = ui.query_all(selector).expect("selector");
		rows
			.into_iter()
			.filter_map(|row| {
				let text = *ui.children(row).iter().find(|&&n| ui.node(n).is_text())?;
				let icon = ui
					.query_all(".ico")
					.expect("selector")
					.into_iter()
					.find(|&icon| {
						std::iter::successors(ui.parent(icon), |&n| ui.parent(n)).any(|n| n == row)
							&& ui.rect_now(icon).raw().right() <= ui.rect_now(text).raw().x
							&& !ui.has_class(ui.parent(icon).expect("a slot"), "mi-ck")
					})
					.map(|icon| ui.rect_now(icon).raw().center().x);
				Some((ui.text_content(row), ui.rect_now(text).raw().x, icon))
			})
			.collect::<Vec<_>>()
	};
	let items = rows("body > .pop > .mi");
	let (_, label, icon) = items
		.iter()
		.find(|(_, _, icon)| icon.is_some())
		.expect("an item with an icon");
	let labeled = rows("body > .pop > .mi-row:not(.bare)");
	assert_eq!(labeled.len(), controls, "{labeled:?}");
	for (name, x, at) in items.iter().chain(&labeled) {
		assert!((x - label).abs() < 0.5, "{name}'s label is at {x}, the others' at {label}");
		if let (Some(at), Some(icon)) = (at, icon) {
			assert!((at - icon).abs() < 0.5, "{name}'s icon is at {at}, the others' at {icon}");
		}
	}
}

fn checked(session: &mut Session<Tern>, selector: &str) -> bool {
	count(session, &format!("{selector}[aria-checked=true]")) == 1
}

#[test]
fn a_tab_muted_from_a_banner_is_let_through_again_from_its_sheet() {
	let dir = tempfile::tempdir().expect("a directory");
	let mut session = boot(&dir, PHONE);
	mute_from_banner(&mut session);
	run(&mut session, "wait 20000");
	assert_eq!(count(&mut session, ".ps-undo"), 0, "Undo is gone");
	run(&mut session, ALERT);
	assert!(listed(&mut session).is_empty(), "still muted");

	open_sheet(&mut session);
	assert_eq!(count(&mut session, SWITCH), 1);
	assert!(!checked(&mut session, SWITCH), "the switch shows the mute");
	run(&mut session, &format!("click \"{SWITCH}\""));
	run(&mut session, "wait 400");
	assert!(checked(&mut session, SWITCH));
	run(&mut session, ALERT);
	assert_eq!(listed(&mut session).len(), 1, "a new alert is recorded again");
}

#[test]
fn undo_after_muting_from_a_banner_restores_what_it_took() {
	let dir = tempfile::tempdir().expect("a directory");
	let mut session = boot(&dir, PHONE);
	run(&mut session, "alert bell");
	run(&mut session, ALERT);
	let before = listed(&mut session);
	assert_eq!(before.len(), 2);
	mute_from_banner(&mut session);
	run(&mut session, r#"click ".ps-undo .toast-act""#);
	run(&mut session, "wait 400");
	let after = listed(&mut session);
	assert!(before.iter().all(|e| after.contains(e)), "{before:?} came back in {after:?}");
	let session = &session.app().session;
	let tab = session.tab().expect("a tab").id;
	assert!(!session.inbox.muted(tab), "and the tab is heard");
}

#[test]
fn undo_puts_the_open_sheets_switch_back_on() {
	let dir = tempfile::tempdir().expect("a directory");
	let mut session = boot(&dir, PHONE);
	open_sheet(&mut session);
	assert!(checked(&mut session, SWITCH));
	run(&mut session, &format!("click \"{SWITCH}\""));
	run(&mut session, "wait 400");
	assert!(!checked(&mut session, SWITCH));
	// Undo waits behind the tall sheet until there is room above it.
	drag_sheet(&mut session, 400.0);
	run(&mut session, r#"click ".ps-undo .toast-act""#);
	run(&mut session, "wait 400");
	assert!(checked(&mut session, SWITCH), "the switch follows Undo");
	run(&mut session, ALERT);
	assert_eq!(listed(&mut session).len(), 1);
}

/// Holds the drawer's first tab until its menu opens.
fn open_drawer_menu(session: &mut Session<Tern>) {
	let (x, y) = middle(session, ".dw-tab", 0);
	run(session, &format!("touch down 1 {x} {y}"));
	run(session, "wait 700");
	run(session, &format!("touch up 1 {x} {y}"));
	run(session, "wait 600");
}

/// The open menu's swatches: each one's width and its distance from the one
/// before it.
fn swatches(session: &mut Session<Tern>) -> Vec<(f32, f32)> {
	let ui = &session.app().ui;
	let rects: Vec<_> = ui
		.query_all("body > .pop .tn-tc-sw")
		.expect("selector")
		.into_iter()
		.map(|n| ui.rect_now(n).raw())
		.collect();
	rects
		.iter()
		.zip(&rects[1..])
		.map(|(a, b)| (b.w, b.x - a.x))
		.collect()
}

#[test]
fn a_phone_tabs_menu_keeps_its_controls_in_line_with_its_other_rows() {
	let dir = tempfile::tempdir().expect("a directory");
	let mut session = boot(&dir, PHONE);
	run(&mut session, "click .ph-menu");
	run(&mut session, "wait 600");
	let mut wide = None;
	// The widest translations of Color (fr) and of a limit's Off (es).
	for (width, locale) in [(393.0_f32, "en"), (320.0, "en"), (320.0, "fr"), (320.0, "es")] {
		run(&mut session, &format!("size {width} 693"));
		run(&mut session, "wait 600");
		let locale = Locale::parse(locale).expect("a locale");
		with_locale(locale.clone(), || open_drawer_menu(&mut session));
		assert_aligned(&mut session, 3);
		let sizes = swatches(&mut session);
		assert_eq!(sizes.len(), 7);
		assert_eq!(&sizes, wide.get_or_insert_with(|| sizes.clone()), "as easy to tap at {width}");
		let ui = &session.app().ui;
		let menu = ui
			.rect_now(ui.query_all("body > .pop").expect("selector")[0])
			.raw();
		assert!(menu.x >= 0.0 && menu.right() <= width, "{menu:?} on a {width} px screen");
		for row in ui
			.query_all("body > .pop > .mi-row:not(.bare)")
			.expect("selector")
		{
			let edge = ui.rect_now(row).raw();
			let name = ui.text_content(row);
			for part in ui
				.query_all(".tn-tc-sw, .sld-track, .sld-v")
				.expect("selector")
			{
				if !std::iter::successors(ui.parent(part), |&n| ui.parent(n)).any(|n| n == row) {
					continue;
				}
				let slider = ui.has_class(part, "sld-track");
				assert!(!slider || edge.h < 40.0, "{name}'s slider left its label's line");
				let part = ui.rect_now(part).raw();
				assert!(
					part.right() <= edge.right() && part.y >= edge.y && part.bottom() <= edge.bottom(),
					"{} at {width}: {part:?} leaves {name} {edge:?}",
					locale.tag()
				);
			}
		}
		run(&mut session, "key Escape");
		run(&mut session, "wait 400");
	}
}

/// Drags the open menu's last slider from its first step to its last and
/// back, asserting that its row and track hold still and its text stays in
/// the row; the texts it went through on the way up.
fn drag_last_slider(session: &mut Session<Tern>, locale: &str) -> Vec<String> {
	let place = |session: &mut Session<Tern>| {
		let ui = &session.app().ui;
		let last = |selector: &str| {
			*ui.query_all(selector)
				.expect("selector")
				.last()
				.expect("a slider")
		};
		let track = last("body > .pop > .mi-row .sld-track");
		let text = last("body > .pop > .mi-row .sld-v");
		let row = ui.rect_now(ui.closest(track, ".mi-row").expect("its row"));
		let (row, edge) = (row.raw(), ui.rect_now(text).raw());
		assert!(
			edge.right() <= row.right() && edge.bottom() <= row.bottom(),
			"{locale}: {edge:?} leaves {row:?}"
		);
		((ui.rect_now(track).raw(), row), ui.text_content(text))
	};
	let (at, first) = place(session);
	let (track, _) = at;
	// The bar's ends are 7px in from the track's.
	let (start, length) = (track.x + 7.0, track.w - 14.0);
	let y = track.y + track.h / 2.0;
	run(session, &format!("touch down 1 {start} {y}"));
	let mut texts = vec![first];
	for step in 1_u8..=10 {
		let x = start + length * f32::from(step) / 10.0;
		run(session, &format!("touch move 1 {x} {y}"));
		run(session, "wait 50");
		let (now, text) = place(session);
		assert_eq!(now, at, "{locale}: the slider moved at {text}");
		texts.push(text);
	}
	run(session, &format!("touch move 1 {start} {y}"));
	run(session, &format!("touch up 1 {start} {y}"));
	run(session, "wait 400");
	texts.dedup();
	texts
}

#[test]
fn a_phone_menus_slider_holds_still_while_its_text_changes() {
	let dir = tempfile::tempdir().expect("a directory");
	let mut session = boot(&dir, PHONE);
	run(&mut session, "size 320 693");
	// Bitrate: No cap is far wider than the rates in de and ru, and cs has
	// the longest label.
	run(&mut session, "screen open");
	for tag in ["de", "ru", "cs", "en"] {
		let locale = Locale::parse(tag).expect("a locale");
		with_locale(locale, || run(&mut session, "click .sc-q"));
		run(&mut session, "wait 600");
		let texts = drag_last_slider(&mut session, tag);
		assert_eq!(texts.len(), 11, "the finger went through every step: {texts:?}");
		run(&mut session, "key Escape");
		run(&mut session, "wait 400");
	}
	// RAM, whose Off is widest in es.
	run(&mut session, "click .ph-menu");
	run(&mut session, "wait 600");
	let es = Locale::parse("es").expect("a locale");
	with_locale(es, || open_drawer_menu(&mut session));
	assert!(drag_last_slider(&mut session, "es").len() > 1);
}

#[test]
fn a_desktop_tabs_menu_mutes_it_marks_it_and_lets_it_through_again() {
	const ROW: &str = ".mi[role=menuitemcheckbox]";
	let dir = tempfile::tempdir().expect("a directory");
	let mut session = boot(&dir, DESKTOP);
	for (was, now) in [(true, false), (false, true)] {
		let (x, y) = middle(&mut session, ".tt", 0);
		run(&mut session, &format!("click {x} {y} right"));
		run(&mut session, "wait 400");
		assert_eq!(count(&mut session, ROW), 1);
		assert_eq!(checked(&mut session, ROW), was);
		// Color, vCPU and RAM.
		assert_aligned(&mut session, 3);
		run(&mut session, &format!("click \"{ROW}\""));
		run(&mut session, "wait 400");
		assert_eq!(count(&mut session, ".tt .tn-muted"), usize::from(!now), "the crossed bell");
		run(&mut session, ALERT);
		assert_eq!(listed(&mut session).is_empty(), !now);
	}
}
