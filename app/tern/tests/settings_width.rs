//! Settings pages keep their controls inside their cards, and a page's name
//! off its Back button, where there is little width: small phones, narrow
//! windows and a large interface font, with German's long words and the
//! languages whose button labels are wider than a whole row. A tablet's pages,
//! which have the width, keep their touch sizes.

use stencil_harness::{Session, Viewport};
use stencil_ui::{css::Property, gfx};
use tern::view::{Tern, prefs::Page};

/// What a page shows in a row besides a setting's label and hint.
const CONTROLS: &str = ".pf-rows :is(button, input, textarea, .btn, .sel-btn, .pf-seg, .pf-step, \
                        .pf-sw, .tn-ps-h > *, .tn-sd-c .nm, .pf-status > *, .pf-dl > *)";

fn run(session: &mut Session<Tern>, line: &str) {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"));
}

/// Every control past its card's sides, and a page name over Back's.
fn misplaced(session: &mut Session<Tern>, page: &str) -> Vec<String> {
	let ui = &session.app().ui;
	let mut out = Vec::new();
	let controls = ui.query_all(CONTROLS).expect("selector");
	for control in controls {
		let r = ui.rect_now(control).raw();
		if r.w <= 0.0 || r.h <= 0.0 {
			continue;
		}
		let card = ui.closest(control, ".pf-rows").expect("a row's card");
		let card = ui.rect_now(card).raw();
		if r.x < card.x - 1.0 || r.right() > card.right() + 1.0 {
			let text = ui.text_content(control);
			out.push(format!("{page}: {text:?} at {r:?} leaves its card {card:?}"));
		}
	}
	let part = |selector| {
		let node = ui.query_all(selector).expect("selector")[0];
		ui.rect_now(node).raw()
	};
	let (back, label) = (part(".pf-back"), part(".pf-back-l"));
	let (glyph, name) = (part(".pf-back .ico"), part(".pf-name"));
	let shown = if label.y < back.bottom() {
		label
	} else {
		glyph
	};
	if back.w > 0.0 && name.x < shown.right() {
		out.push(format!("{page}: its name at {name:?} covers Back's {shown:?}"));
	}
	out
}

/// Tern at `width` × `height`, after the control lines of `setup`.
fn booted(
	name: &str,
	width: f32,
	height: f32,
	setup: &[&str],
) -> (Session<Tern>, tempfile::TempDir) {
	let dir = tempfile::tempdir().expect("shots");
	let args = vec![String::from("--dir"), dir.path().to_string_lossy().into_owned()];
	let mut session = Session::<Tern>::new(args).expect("a GPU and a boot");
	let viewport = Viewport { width, height, scale: 1.0 };
	session
		.open(name, dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	for line in setup {
		run(&mut session, line);
	}
	(session, dir)
}

/// The boxes of the elements `selector` matches, in document order.
fn boxes(session: &mut Session<Tern>, selector: &str) -> Vec<gfx::Rect> {
	let ui = &session.app().ui;
	let nodes = ui.query_all(selector).expect("selector");
	nodes.into_iter().map(|n| ui.rect_now(n).raw()).collect()
}

fn check(name: &str, width: f32, height: f32, setup: &[&str]) {
	let (mut session, _dir) = booted(name, width, height, setup);
	let mut out = Vec::new();
	for page in Page::ALL {
		let page = format!("{page:?}").to_lowercase();
		run(&mut session, &format!("prefs {page}"));
		run(&mut session, "wait 600");
		out.extend(misplaced(&mut session, &page));
	}
	assert!(out.is_empty(), "{}", out.join("\n"));
}

#[test]
fn a_small_phone_keeps_settings_inside_their_cards() {
	check("settings-phone", 320.0, 568.0, &["phone", "ready", "locale de"]);
}

#[test]
fn a_narrow_window_keeps_settings_inside_their_cards() {
	check("settings-narrow", 440.0, 560.0, &["ready", "locale de"]);
}

#[test]
fn a_large_font_keeps_settings_inside_their_cards() {
	check("settings-font", 640.0, 640.0, &["ready", "ui-font-size 20", "locale de"]);
}

/// Padding's hint says "across, then down": its steppers stay side by side
/// where a phone has the room, also while one's number is typed.
#[test]
fn a_phone_keeps_the_padding_steppers_on_one_line() {
	for width in [430.0, 400.0, 390.0, 375.0] {
		let (mut session, _dir) = booted("settings-pair", width, 844.0, &["phone", "ready"]);
		run(&mut session, "prefs appearance");
		run(&mut session, "wait 600");
		for typing in [false, true] {
			if typing {
				run(&mut session, "click .pf-ctl.pair .pf-step .v");
				run(&mut session, "wait 100");
				assert_eq!(
					boxes(&mut session, ".pf-ctl.pair .pf-step-in").len(),
					1,
					"a number is typed"
				);
			}
			let steppers = boxes(&mut session, ".pf-ctl.pair .pf-step");
			let [across, down] = steppers[..] else {
				panic!("two steppers, not {steppers:?}");
			};
			assert!(
				(across.y - down.y).abs() < 0.5 && across.right() <= down.x,
				"{width}px, typing {typing}: {across:?} and {down:?} are not side by side"
			);
			let card = boxes(&mut session, ".pf-rows:has(.pf-ctl.pair)")[0];
			assert!(down.right() <= card.right(), "{width}px: {down:?} leaves its card {card:?}");
		}
	}
}

#[test]
fn the_prompt_segments_sides_stay_equal() {
	let (mut session, _dir) = booted("settings-sides", 1280.0, 800.0, &["ready"]);
	run(&mut session, "prefs terminal");
	run(&mut session, "wait 600");
	let sides = boxes(&mut session, ".tn-sd-to > button");
	let [left, right] = sides[..] else {
		panic!("Left and Right, not {sides:?}");
	};
	assert!(left.w > 0.0 && (left.w - right.w).abs() < 0.5, "{left:?} and {right:?} differ");
}

#[test]
fn a_large_font_in_a_narrow_window_keeps_settings_inside_their_cards() {
	check("settings-narrow-font", 440.0, 560.0, &["ready", "ui-font-size 20"]);
	check("settings-narrow-font-de", 440.0, 560.0, &["ready", "ui-font-size 20", "locale de"]);
}

/// Italian's update check is wider than a small phone's whole row.
#[test]
fn a_button_wider_than_a_small_phone_stays_inside_its_card() {
	check("settings-phone-it", 320.0, 568.0, &["phone", "ready", "locale it"]);
}

/// A button wider than its row neither leaves the card nor takes the shorter
/// one beside it along.
#[test]
fn a_button_wider_than_a_narrow_window_stays_inside_its_card() {
	for locale in ["it", "fr"] {
		let name = format!("settings-narrow-font-{locale}");
		let locale = format!("locale {locale}");
		check(&name, 440.0, 560.0, &["ready", "ui-font-size 20", &locale]);
	}
}

/// The Git page's rows for the focused repository are there only beside one.
#[test]
fn a_repositorys_git_settings_stay_inside_their_cards() {
	for locale in ["en", "de", "th", "pl", "lt", "el"] {
		let name = format!("settings-repository-{locale}");
		let locale = format!("locale {locale}");
		let setup =
			["ready", "ui-font-size 20", &locale, "git open fixture", "git wait", "prefs git"];
		let (mut session, _dir) = booted(&name, 440.0, 560.0, &setup);
		for _ in 0..50 {
			run(&mut session, "wait 100");
			if !boxes(&mut session, ".pf-inline").is_empty() {
				break;
			}
		}
		for shown in [".pf-inline .btn", ".pf-status code + .icon-btn"] {
			assert_eq!(boxes(&mut session, shown).len(), 1, "{locale}: {shown}");
		}
		let out = misplaced(&mut session, "git");
		assert!(out.is_empty(), "{locale}: {}", out.join("\n"));
	}
}

/// An update's status is longer than its line in a small window or with a large
/// font: it wraps beside its icon, also within a path, and a download's meter
/// stays after it.
#[test]
fn a_long_update_status_wraps_beside_its_icon() {
	let failed = "update failed \"The downloaded build could not be verified, so Tern kept the \
	              version you have now\"";
	let path = "update failed \
	            /home/can/.local/share/tern/updates/20260930-120000-abcdef0/tern-linux-x64.tar.zst";
	for (width, height, setup) in [
		(440.0, 560.0, &["ready"][..]),
		(390.0, 844.0, &["phone", "ready"]),
		(320.0, 568.0, &["phone", "ready", "locale de"]),
		(1280.0, 800.0, &["ready", "ui-font-size 20"]),
	] {
		let (mut session, _dir) = booted("settings-update", width, height, setup);
		for (status, part) in [
			(failed, ".tn-up-line > .tn-up-say"),
			(path, ".tn-up-line > .tn-up-say"),
			("update downloading 40", ".tn-up-line > .tn-up-say"),
			("update downloading 40", ".tn-up-line > .kit-meter"),
		] {
			run(&mut session, status);
			run(&mut session, "prefs general");
			run(&mut session, "wait 600");
			let icon = boxes(&mut session, ".tn-up-line > .ico")[0];
			let after = boxes(&mut session, part)[0];
			assert!(
				after.x >= icon.right() && after.y < icon.bottom() && icon.y < after.bottom(),
				"{width}px, {status}: {part} at {after:?} is not beside the icon at {icon:?}"
			);
			let ui = &session.app().ui;
			let words = ui.query_all(".tn-up-line > .tn-up-say").expect("selector")[0];
			let (text, room) = (ui.scroll_size(words).w, ui.client_size(words).w);
			assert!(text <= room + 1.0, "{width}px, {status}: {text}px of words in {room}px");
			let out = misplaced(&mut session, "general");
			assert!(out.is_empty(), "{width}px, {status}: {}", out.join("\n"));
		}
	}
}

/// A host's row has buttons only while there is something to do about it.
#[test]
fn a_hosts_buttons_stay_inside_their_card() {
	for (locale, font) in [("en", 20), ("de", 20), ("it", 20), ("it", 13)] {
		let setup = [
			"ready",
			&format!("ui-font-size {font}"),
			&format!("locale {locale}"),
			"remote loopback can@devbox",
			"remote service devbox 0.4.5",
			"remote loopback ops@build-01",
			"remote state build-01 verify SHA256:Vn8Rt2Lw5Kq1Xz7Mp3Hs9Bd4Fj6Gc0Ya2Ue8Ti1Ro5",
			"remote loopback can@gpu-box",
			"remote state gpu-box failed Timed out after 30 s",
			"remote shares devbox me@studio",
			"prefs hosts",
			"wait 600",
		];
		let name = format!("settings-hosts-{locale}-{font}");
		let (mut session, _dir) = booted(&name, 440.0, 560.0, &setup);
		let acts = boxes(&mut session, ".tn-ph-acts .btn");
		assert!(acts.len() >= 4, "Update, Trust key, Retry and Connect, not {acts:?}");
		let out = misplaced(&mut session, "hosts");
		assert!(out.is_empty(), "{locale} at {font}: {}", out.join("\n"));
	}
}

/// A popup choice ends where its row's other controls do, also when its value
/// is longer than the button may be.
#[test]
fn a_popup_choice_stays_at_its_rows_end() {
	for (width, height, setup) in [
		(1280.0, 800.0, &["ready", "locale de"][..]),
		(390.0, 844.0, &["phone", "ready", "locale de"]),
		(320.0, 568.0, &["phone", "ready", "locale de"]),
		(440.0, 560.0, &["ready", "ui-font-size 20"]),
	] {
		let (mut session, _dir) = booted("settings-popup", width, height, setup);
		run(&mut session, "prefs databases");
		run(&mut session, "wait 600");
		let popups = boxes(&mut session, ".pf-ctl > .pf-pick");
		let controls = boxes(&mut session, ".pf-ctl:has(> .pf-pick)");
		assert!(!popups.is_empty(), "{width}px: the page has popup choices");
		for (popup, control) in popups.iter().zip(&controls) {
			assert!(
				(popup.right() - control.right()).abs() < 0.5,
				"{width}px: {popup:?} is off the end of its control {control:?}"
			);
		}
	}
}

/// A host's buttons go below its name only where they do not fit beside it:
/// an idle host's show on hover, so a line of their own would be a blank one.
#[test]
fn a_hosts_buttons_stay_beside_a_name_that_fits() {
	let setup = [
		"ready",
		"remote loopback can@devbox",
		"remote loopback me@studio",
		"remote shares devbox me@studio",
		"prefs hosts",
		"wait 600",
	];
	let attention = [
		"remote service devbox 0.4.5",
		"remote loopback ops@build-01",
		"remote state build-01 verify SHA256:Vn8Rt2Lw5Kq1Xz7Mp3Hs9Bd4Fj6Gc0Ya2Ue8Ti1Ro5",
		"prefs hosts",
		"wait 600",
	];
	for (width, lines, remotes) in [(420.0, &[][..], 2), (760.0, &attention, 3)] {
		let (mut session, _dir) = booted("settings-hosts-beside", width, 700.0, &setup);
		for line in lines {
			run(&mut session, line);
		}
		let names = boxes(&mut session, ".tn-ph-who:has(+ .tn-ph-acts button)");
		let acts = boxes(&mut session, ".tn-ph-acts:has(button)");
		assert_eq!((names.len(), acts.len()), (remotes, remotes), "{width}px: remote hosts");
		for (name, acts) in names.iter().zip(&acts) {
			assert!(
				acts.y < name.bottom() && name.right() <= acts.x,
				"{width}px: the buttons at {acts:?} are not beside the name at {name:?}"
			);
		}
	}
}

/// A host's icon buttons are transparent until a hover beside its name. Below
/// it they show at rest, on one line: transparent ones would be a gap. Tab goes
/// through a row's buttons as they are read, and shows the one it is on.
#[test]
fn a_hosts_hidden_buttons_leave_no_blank_line() {
	for (font, locale) in [(20, "en"), (20, "de"), (20, "it"), (13, "it")] {
		let setup = [
			"ready",
			&format!("ui-font-size {font}"),
			&format!("locale {locale}"),
			"remote loopback can@devbox",
			"remote service devbox 0.4.5",
			"remote loopback ops@build-01",
			"remote state build-01 verify SHA256:Vn8Rt2Lw5Kq1Xz7Mp3Hs9Bd4Fj6Gc0Ya2Ue8Ti1Ro5",
			"remote loopback can@gpu-box",
			"remote state gpu-box failed Timed out after 30 s",
			"prefs hosts",
		];
		let (mut session, _dir) = booted("settings-hosts-blank", 1280.0, 1600.0, &setup);
		// The rows follow the window both ways while the page is open.
		for width in [1280, 680, 600, 520, 440, 1280] {
			run(&mut session, &format!("size {width} 1600"));
			run(&mut session, "wait 600");
			let at = format!("{locale}, {width}px at {font}");
			let ui = &session.app().ui;
			let rows = ui.query_all(".tn-ph:has(.icon-btn)").expect("selector");
			assert_eq!(rows.len(), 3, "{at}: remote hosts");
			for row in rows {
				let part = |selector| {
					let mut nodes = ui.query_all(selector).expect("selector");
					nodes.retain(|&n| ui.closest(n, ".tn-ph") == Some(row));
					nodes
				};
				let who = ui.rect_now(part(".tn-ph-who")[0]).raw();
				let icons = part(".tn-ph-acts .icon-btn");
				let line = ui.rect_now(icons[0]).raw();
				let beside = line.y < who.bottom();
				for icon in icons {
					let r = ui.rect_now(icon).raw();
					assert!((r.y - line.y).abs() < 0.5, "{at}: {r:?} is off the icons' line {line:?}");
					let opacity = ui.node(icon).style().computed.number(Property::Opacity);
					assert_eq!(
						opacity,
						Some(if beside { 0.0 } else { 1.0 }),
						"{at}: the button at {r:?}, the name at {who:?}"
					);
				}
			}
			let out = misplaced(&mut session, "hosts");
			assert!(out.is_empty(), "{at}: {}", out.join("\n"));
			assert_tab_order(&mut session, &at);
		}
	}
}

/// Tab from the first button of each remote host's row meets the rest from left
/// to right, line by line.
fn assert_tab_order(session: &mut Session<Tern>, at: &str) {
	let rows = {
		let ui = &session.app().ui;
		ui.query_all(".tn-ph:has(.icon-btn)").expect("selector")
	};
	for row in rows {
		let ui = &mut session.app().ui;
		let mut buttons = ui.query_all(".tn-ph-acts button").expect("selector");
		buttons.retain(|&n| ui.closest(n, ".tn-ph") == Some(row));
		ui.focus(buttons[0]);
		let mut last = ui.rect_now(buttons[0]).raw();
		for _ in 1..buttons.len() {
			run(session, "key Tab");
			run(session, "wait 200");
			let ui = &session.app().ui;
			let on = ui.focused_within(row).expect("Tab stays in the row");
			let next = ui.rect_now(on).raw();
			assert!(
				next.y >= last.bottom() || (next.x >= last.right() && next.bottom() > last.y),
				"{at}: Tab goes from {last:?} back to {next:?}"
			);
			let opacity = ui.node(on).style().computed.number(Property::Opacity);
			assert_eq!(opacity, Some(1.0), "{at}: the focused button at {next:?}");
			last = next;
		}
	}
	session.app().ui.blur();
}

/// A tablet shows the desktop's sheet, its buttons at a finger's size.
#[test]
fn a_tablets_buttons_keep_their_touch_height() {
	let setup = [
		"phone",
		"ready",
		"remote loopback can@devbox",
		"remote service devbox 0.4.5",
		"remote loopback ops@build-01",
		"remote state build-01 verify SHA256:Vn8Rt2Lw5Kq1Xz7Mp3Hs9Bd4Fj6Gc0Ya2Ue8Ti1Ro5",
	];
	let (mut session, _dir) = booted("settings-tablet", 1280.0, 800.0, &setup);
	for page in ["general", "plugins", "git", "agents", "hosts"] {
		run(&mut session, &format!("prefs {page}"));
		run(&mut session, "wait 600");
		assert!(boxes(&mut session, ".pf.stack").is_empty(), "{page}: the unstacked sheet");
		let mut buttons = boxes(&mut session, ".pf-ctl.acts .btn, .tn-ph-acts .btn");
		buttons.retain(|r| r.w > 0.0);
		assert!(!buttons.is_empty(), "{page} has buttons");
		for button in buttons {
			assert!((button.h - 32.0).abs() < 0.5, "{page}: {button:?} is not 32px tall");
		}
	}
}

/// A name longer than the room its host's buttons leave does not run under
/// them.
#[test]
fn a_hosts_buttons_stay_off_a_long_name() {
	let setup = [
		"ready",
		"remote loopback can@averyverylongproductionbuildservername",
		"prefs hosts",
		"wait 600",
	];
	let (mut session, _dir) = booted("settings-hosts-long", 420.0, 700.0, &setup);
	let name = boxes(&mut session, ".tn-ph:has(.tn-ph-acts button) .nm")[0];
	let acts = boxes(&mut session, ".tn-ph-acts:has(button)")[0];
	assert!(
		name.right() <= acts.x || name.bottom() <= acts.y,
		"the buttons at {acts:?} cover the name at {name:?}"
	);
}

/// Back drops its label only where it would touch the page's name: the empty
/// end of the button does not count.
#[test]
fn back_keeps_its_label_where_the_name_leaves_it_room() {
	for (width, locale, page, kept) in [
		(320.0, "en", "files", true),
		(390.0, "de", "databases", true),
		(390.0, "de", "disassembler", true),
		(375.0, "fr", "disassembler", true),
		(390.0, "fr", "lenses", true),
		(375.0, "fr", "databases", false),
	] {
		let locale = format!("locale {locale}");
		let (mut session, _dir) = booted("settings-back", width, 844.0, &["phone", "ready", &locale]);
		run(&mut session, &format!("prefs {page}"));
		run(&mut session, "wait 600");
		let back = boxes(&mut session, ".pf-back")[0];
		let label = boxes(&mut session, ".pf-back-l")[0];
		let name = boxes(&mut session, ".pf-name")[0];
		assert_eq!(
			label.y < back.bottom(),
			kept,
			"{page} in {locale} at {width}px: the label at {label:?}, Back {back:?}, the name \
			 {name:?}"
		);
		assert!(!kept || label.right() <= name.x, "{page}: {label:?} touches {name:?}");
	}
}
