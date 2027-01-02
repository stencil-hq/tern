//! The grid's mark groups under an omp theme keep the three hues they have
//! without one (`termview.css`): `--tv-m2` the theme's accent, `--tv-m3` its
//! live color, so groups 2 and 3 never read as one.

use stencil_ui::{
	Document, Tag,
	css::{Property, PseudoElement},
	sheet,
};
use tern::themes::Themes;

#[test]
fn themed_mark_groups_take_the_accent_and_the_live_color() {
	let mut ui = Document::new();
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
	stencil_kit::add_sheets(&mut ui, &[stencil_termview::SHEET, sheet!("../styles/themes.css")]);
	let root = ui.root();
	ui.add_class(root, "tn-themed");
	for theme in &Themes::builtin() {
		for (name, value) in theme.variant.tokens() {
			ui.style(root)
				.var(name, stencil_ui::color::Rgba::from(value));
		}
		ui.update(0.0);
		let style = &ui.node(root).style().computed;
		let rgb = |name: &str| {
			let [r, g, b, _] = style
				.var_color(name)
				.unwrap_or_else(|| panic!("{}: {name}", theme.name))
				.0;
			[r, g, b]
		};
		let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);
		assert!(near(rgb("--tv-m2"), rgb("--accent")), "{}: mark 2 is the accent", theme.name);
		assert!(near(rgb("--tv-m3"), rgb("--live")), "{}: mark 3 is the live color", theme.name);
	}
}

/// The circle beside an answer holds a character in the theme's ink, or
/// Antigravity's symbol, a picture in the same ink.
#[test]
fn antigravitys_symbol_has_the_ink_of_the_other_agents_signs() {
	let mut ui = Document::new();
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST, &stencil_theme_geist::PRODUCT]);
	stencil_kit::add_sheets(&mut ui, &[sheet!("../styles/themes.css")]);
	let root = ui.root();
	ui.add_class(root, "tn-themed");
	let [chat, answer, text] = std::array::from_fn(|_| ui.create(Tag::Div));
	for class in ["sf-chat-spine", "sf-main"] {
		ui.add_class(chat, class);
	}
	ui.set_attr(chat, "data-app", "agy".to_owned());
	ui.set_attr(answer, "data-role", "omp.assistant".to_owned());
	ui.add_class(text, "sf-md");
	ui.append(root, chat);
	ui.append(chat, answer);
	ui.append(answer, text);
	for theme in &Themes::builtin() {
		let mut style = ui.style(root);
		for (name, value) in theme.variant.tokens() {
			style.var(name, stencil_ui::color::Rgba::from(value));
		}
		for (name, mark) in theme.variant.marks() {
			style.var(name, &mark);
		}
		drop(style);
		ui.update(0.0);
		let circle = ui
			.children(text)
			.iter()
			.copied()
			.find(|&n| ui.node(n).pseudo == Some(PseudoElement::Before))
			.expect("the circle");
		let style = &ui.node(circle).style().computed;
		let [r, g, b] = style.color(Property::Color).to_rgba8().rgb().0;
		let image = format!("{:?}", style.get(Property::BackgroundImage));
		let ink = format!("fill='%23{r:02x}{g:02x}{b:02x}'");
		assert!(image.contains(&ink), "{}: {ink} in {image}", theme.name);
	}
}
