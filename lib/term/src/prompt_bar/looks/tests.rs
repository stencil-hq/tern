//! The parts of a design, each changing its own aspect of the bar, and the
//! presets as bundles of them.

use crate::{
	cell::Color,
	prompt_bar::{
		BarLook, PromptBar, PromptShape, PromptStyle, StyledText,
		design::{
			Clock, DirFormat, Fill, Frame, Gap, GitFormat, Palette, Parts, PromptChar, Role,
			Separator, TermColors, colors, tern_tinted,
		},
		model::{Layout, PromptConfig, ShellState, Values, sample},
	},
};

/// `parts` over `style`.
fn config(style: PromptStyle, parts: Parts) -> PromptConfig {
	PromptConfig { style, parts }
}

/// What `config` draws for `state` and `values` on a dark background.
fn draw(config: &PromptConfig, state: &ShellState, values: &Values) -> PromptBar {
	config.render(state, values, &values.cwd)
}

/// What `config` draws for the sample prompt.
fn sample_bar(config: &PromptConfig) -> PromptBar {
	let (state, values) = sample();
	draw(config, &state, &values)
}

/// Parts showing only `elements`, as plain text without icons, so each
/// segment reads as its format makes it.
fn only(elements: &[&str]) -> Parts {
	Parts {
		fill: Some(Fill::Text),
		icons: Some(false),
		separator: Some(Separator::Space),
		layout: Some(Layout {
			left:  elements.iter().map(|&e| e.to_owned()).collect(),
			right: Vec::new(),
		}),
		..Parts::default()
	}
}

/// The segments' texts of a bar, left then right: a styled bar's without
/// their separators' leading space, a shaped bar's without their padding.
fn texts(bar: &PromptBar) -> Vec<String> {
	match &bar.look {
		BarLook::Styled(b) => b
			.left
			.iter()
			.chain(&b.right)
			.map(|t| t.plain().trim_start().to_owned())
			.collect(),
		BarLook::Shaped(b) => b
			.left
			.iter()
			.chain(&b.right)
			.map(|b| b.text.plain().trim().to_owned())
			.collect(),
		BarLook::Native { .. } => panic!("Tern draws no native bars"),
	}
}

/// The one segment `element` reads as in the sample, with `parts` over
/// [`only`].
fn reads(element: &str, parts: impl FnOnce(Parts) -> Parts) -> String {
	let bar = sample_bar(&config(PromptStyle::Lean, parts(only(&[element]))));
	texts(&bar).join(" ")
}

/// The columns `text` takes.
fn width(text: &str) -> usize {
	text
		.chars()
		.map(|c| usize::from(crate::width::char_width(c)))
		.sum()
}

/// Whether `text` has a nerd-font glyph (the private use area).
fn has_glyph(text: &str) -> bool {
	text
		.chars()
		.any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c) || c >= '\u{f0000}')
}

#[test]
fn presets_resolve_to_their_bundles_and_picks_override_them() {
	let tern = PromptStyle::Tern.parts();
	assert_eq!(
		(tern.fill, tern.shape, tern.palette, tern.frame, tern.char.clone()),
		(Fill::Blocks, PromptShape::Chips, Palette::Tern, Frame::None, PromptChar::Chevron)
	);
	assert_eq!(
		(tern.git, tern.dir, tern.icons, tern.spaced),
		(GitFormat::Counts, DirFormat::Short, true, false)
	);
	assert!(
		PromptStyle::ALL
			.into_iter()
			.filter(|&style| style != PromptStyle::Imported)
			.all(|style| {
				let layout = style.default_layout();
				layout
					.left
					.iter()
					.chain(&layout.right)
					.any(|segment| segment == "virtualenv")
			}),
		"every native prompt preset shows the active Python environment"
	);
	let classic = PromptStyle::Classic.parts();
	assert_eq!((classic.frame, classic.line_end, classic.gap), (Frame::Rounded, true, Gap::Line));
	let lean = PromptStyle::Lean.parts();
	assert_eq!((lean.fill, lean.palette, lean.dir), (Fill::Text, Palette::Lean, DirFormat::Full));
	assert_eq!(PromptStyle::Tokyonight.parts().shape, PromptShape::Fade);
	assert_eq!(PromptStyle::Robbyrussell.parts().git, GitFormat::Robby);
	for style in PromptStyle::ALL {
		let parts = style.parts();
		assert_ne!(parts.shape, PromptShape::Auto, "{style:?}");
		assert_eq!(parts.layout, style.default_layout());
		// Nothing picked: the preset as it comes.
		assert_eq!(config(style, Parts::default()).resolve(), parts, "{style:?}");
	}
	// A pick replaces the preset's choice of that part alone.
	let picked = config(PromptStyle::Classic, Parts {
		palette: Some(Palette::Nord),
		shape: PromptShape::Slanted,
		..Parts::default()
	})
	.resolve();
	assert_eq!((picked.palette, picked.shape), (Palette::Nord, PromptShape::Slanted));
	assert_eq!(picked.frame, Frame::Rounded);
	assert_eq!(PromptStyle::Imported.default_layout(), Layout::default());
	assert!(
		config(PromptStyle::Imported, Parts::default())
			.elements()
			.is_empty()
	);
}

#[test]
fn the_prompt_columns_are_the_frames_start_the_character_and_a_space() {
	let columns = |style, parts| config(style, parts).prompt_columns();
	assert_eq!(columns(PromptStyle::Tern, Parts::default()), 2);
	assert_eq!(columns(PromptStyle::Classic, Parts::default()), 4);
	assert_eq!(columns(PromptStyle::Imported, Parts::default()), 0);
	let custom = PromptChar::custom("λ>").expect("two columns");
	assert_eq!(columns(PromptStyle::Lean, Parts { char: Some(custom), ..Parts::default() }), 3);
	let square =
		Parts { frame: Some(Frame::Square), char: Some(PromptChar::Arrow), ..Parts::default() };
	assert_eq!(columns(PromptStyle::Lean, square), 4);
	assert_eq!(PromptChar::custom("界"), Some(PromptChar::Custom("界".into())));
	assert_eq!(PromptChar::custom("abc"), None, "three columns");
	assert_eq!(PromptChar::custom(""), None);
	assert_eq!(PromptChar::custom("\t"), None);
	// What the shell prints is what the prompt drawn over it takes.
	for style in PromptStyle::ALL
		.into_iter()
		.filter(|&s| s != PromptStyle::Imported)
	{
		let c = config(style, Parts::default());
		let prefix = sample_bar(&c).prefix.plain();
		assert_eq!(width(&prefix), usize::from(c.prompt_columns()), "{style:?}");
	}
}

#[test]
fn the_palette_colors_every_role_in_its_light_or_dark_variant() {
	let (state, values) = sample();
	let blocks = |palette, dark| {
		let c = config(PromptStyle::Classic, Parts { palette: Some(palette), ..Parts::default() });
		let BarLook::Shaped(bar) = c.render_on(&state, &values, &values.cwd, dark, None).look else {
			panic!("blocks")
		};
		bar.left.iter().map(|b| b.bg).collect::<Vec<_>>()
	};
	// Classic's left: the system, the directory, git (dirty).
	let roles = [Role::Os, Role::Dir, Role::VcsDirty];
	for palette in [Palette::Classic, Palette::Nord, Palette::Catppuccin] {
		for dark in [true, false] {
			let want: Vec<Color> = roles
				.iter()
				.map(|&r| colors(palette, r, dark).block)
				.collect();
			assert_eq!(blocks(palette, dark), want, "{palette:?} dark {dark}");
		}
	}
	assert_ne!(blocks(Palette::Classic, true), blocks(Palette::Nord, true));
	assert_ne!(blocks(Palette::Catppuccin, true), blocks(Palette::Catppuccin, false));
	// Text takes the role's text color.
	let c = config(PromptStyle::Lean, only(&["dir"]));
	let BarLook::Styled(bar) = sample_bar(&c).look else {
		panic!("text")
	};
	assert_eq!(bar.left[0].0[0].fg, colors(Palette::Lean, Role::Dir, true).text);
	// The tern palette tints its blocks from the terminal's colors.
	let term = TermColors { fg: [220; 3], bg: [20; 3], ..TermColors::default() };
	let c = config(PromptStyle::Tern, Parts::default());
	let BarLook::Shaped(bar) = c
		.render_on(&state, &values, &values.cwd, true, Some(term))
		.look
	else {
		panic!("blocks")
	};
	assert_eq!(bar.left[0].bg, tern_tinted(Role::Dir, &term).block);
}

#[test]
fn the_fill_makes_blocks_in_the_shape_or_colored_text() {
	let blocks = sample_bar(&config(PromptStyle::Lean, Parts {
		fill: Some(Fill::Blocks),
		shape: PromptShape::Pill,
		..Parts::default()
	}));
	let BarLook::Shaped(bar) = &blocks.look else {
		panic!("blocks")
	};
	assert_eq!(bar.form, PromptShape::Pill.form());
	assert!(
		bar.left
			.iter()
			.all(|b| b.text.0.iter().all(|r| r.bg == Color::Default))
	);
	// Every preset's blocks carry its shape.
	for style in PromptStyle::ALL {
		if let BarLook::Shaped(bar) = sample_bar(&config(style, Parts::default())).look {
			assert_eq!(bar.form, style.parts().shape.form(), "{style:?}");
		}
	}
	let text = sample_bar(&config(PromptStyle::Classic, Parts {
		fill: Some(Fill::Text),
		..Parts::default()
	}));
	assert!(matches!(text.look, BarLook::Styled(_)));
	assert_eq!(texts(&blocks), texts(&text), "the same segments either way");
}

#[test]
fn the_frame_its_line_ends_and_the_gap_are_the_bars_ends_and_filler() {
	let pieces = |parts: Parts| {
		let bar = sample_bar(&config(PromptStyle::Classic, parts));
		let BarLook::Shaped(b) = &bar.look else {
			panic!("blocks")
		};
		(
			b.prefix.plain(),
			b.suffix.plain(),
			b.end.plain(),
			b.gap.as_ref().map(StyledText::plain),
			bar.prefix.plain(),
			bar.transient.as_ref().map(StyledText::plain),
		)
	};
	let some = |s: &str| Some(String::from(s));
	assert_eq!(
		pieces(Parts::default()),
		("╭─".into(), "─╮".into(), "─╯".into(), some("─"), "╰─❯ ".into(), some("❯ "))
	);
	let open = pieces(Parts { line_end: Some(false), gap: Some(Gap::Dots), ..Parts::default() });
	assert_eq!((open.1.as_str(), open.2.as_str(), open.3), ("", "", some("·")));
	let square = pieces(Parts { frame: Some(Frame::Square), ..Parts::default() });
	assert_eq!((square.0.as_str(), square.4.as_str()), ("┌─", "└─❯ "));
	// No frame: no line ends either, whatever they say.
	let none = pieces(Parts {
		frame: Some(Frame::None),
		line_end: Some(true),
		gap: Some(Gap::None),
		..Parts::default()
	});
	assert_eq!(none, (String::new(), String::new(), String::new(), None, "❯ ".into(), some("❯ ")));
	// A text bar's frame leaves a column before its segments.
	let bar = sample_bar(&config(PromptStyle::Classic, Parts {
		fill: Some(Fill::Text),
		..Parts::default()
	}));
	let BarLook::Styled(b) = &bar.look else {
		panic!("text")
	};
	assert_eq!((b.prefix.plain().as_str(), b.suffix.plain().as_str()), ("╭─ ", " ─╮"));
	// Spacing.
	assert!(sample_bar(&config(PromptStyle::Classic, Parts::default())).spaced);
	assert!(
		!sample_bar(&config(PromptStyle::Classic, Parts { spaced: Some(false), ..Parts::default() }))
			.spaced
	);
}

#[test]
fn the_prompt_character_follows_the_status_and_vi() {
	let (mut state, values) = sample();
	let c = config(PromptStyle::Lean, Parts::default());
	let char = |state: &ShellState, c: &PromptConfig| draw(c, state, &values).prefix.0[0].clone();
	// The sample failed.
	let failed = char(&state, &c);
	assert_eq!(
		(failed.text.as_str(), failed.fg, failed.bold),
		("❯", colors(Palette::Lean, Role::CharErr, true).text, true)
	);
	state.status = 0;
	assert_eq!(char(&state, &c).fg, colors(Palette::Lean, Role::CharOk, true).text);
	for (vi, glyph) in [("insert", "❯"), ("normal", "❮"), ("visual", "V"), ("overtype", "▶")] {
		state.vi = vi.into();
		assert_eq!(char(&state, &c).text, glyph, "{vi}");
	}
	state.vi.clear();
	for (pick, glyph) in [
		(PromptChar::Arrow, "➜"),
		(PromptChar::Lambda, "λ"),
		(PromptChar::Dollar, "$"),
		(PromptChar::Custom("%".into()), "%"),
	] {
		let c = config(PromptStyle::Lean, Parts { char: Some(pick), ..Parts::default() });
		assert_eq!(char(&state, &c).text, glyph);
		assert_eq!(
			draw(&c, &state, &values)
				.transient
				.expect("transient")
				.plain(),
			format!("{glyph} ")
		);
	}
}

#[test]
fn separators_go_between_text_segments() {
	let elements = ["dir", "vcs", "node_version", "command_execution_time", "time"];
	let line = |separator| {
		let parts = Parts { separator: Some(separator), ..only(&elements) };
		let BarLook::Styled(bar) = sample_bar(&config(PromptStyle::Lean, parts)).look else {
			panic!("text")
		};
		bar.left.iter().map(StyledText::plain).collect::<String>()
	};
	assert_eq!(
		line(Separator::Words),
		"~/work/stencil/crates/termview on main ⇡2 !2 ?1 via 22.11.0 took 2s at 10:42:31"
	);
	assert_eq!(
		line(Separator::Space),
		"~/work/stencil/crates/termview main ⇡2 !2 ?1 22.11.0 2s 10:42:31"
	);
	assert_eq!(
		line(Separator::Dot),
		"~/work/stencil/crates/termview · main ⇡2 !2 ?1 · 22.11.0 · 2s · 10:42:31"
	);
	assert_eq!(
		line(Separator::Bar),
		"~/work/stencil/crates/termview | main ⇡2 !2 ?1 | 22.11.0 | 2s | 10:42:31"
	);
}

#[test]
fn git_directory_and_clock_formats() {
	let git = |format| reads("vcs", |p| Parts { git: Some(format), ..p });
	assert_eq!(git(GitFormat::Counts), "main ⇡2 !2 ?1");
	assert_eq!(git(GitFormat::Symbols), "main [!?⇡]");
	assert_eq!(git(GitFormat::Compact), "main ✗");
	assert_eq!(git(GitFormat::Branch), "main");
	assert_eq!(git(GitFormat::Robby), "git:(main) ✗");
	let dir = |format| reads("dir", |p| Parts { dir: Some(format), ..p });
	assert_eq!(dir(DirFormat::Full), "~/work/stencil/crates/termview");
	assert_eq!(dir(DirFormat::Repo), "stencil/crates/termview");
	assert_eq!(dir(DirFormat::Short), "…/stencil/crates/termview");
	assert_eq!(dir(DirFormat::Last), "termview");
	let clock = |format| reads("time", |p| Parts { clock: Some(format), ..p });
	assert_eq!(clock(Clock::H24), "10:42");
	assert_eq!(clock(Clock::H24Seconds), "10:42:31");
	assert_eq!(clock(Clock::H12), "10:42 AM");
	// The directory's anchors stand out in their role.
	let BarLook::Styled(bar) = sample_bar(&config(PromptStyle::Lean, only(&["dir"]))).look else {
		panic!("text")
	};
	let anchors: Vec<&str> = bar.left[0]
		.0
		.iter()
		.filter(|r| r.bold)
		.map(|r| r.text.as_str())
		.collect();
	assert_eq!(anchors, ["stencil", "termview"]);
	// A dirty repository, detached at a tag, behind and ahead, in a merge.
	let (state, mut values) = sample();
	let vcs = values.core.vcs.as_mut().expect("git");
	vcs.branch.clear();
	vcs.tag = "v1.2.0".into();
	vcs.behind = 1;
	vcs.stashes = 1;
	vcs.conflicted = 1;
	vcs.action = "merge".into();
	let read = |format| {
		let c = config(PromptStyle::Lean, Parts { git: Some(format), ..only(&["vcs"]) });
		texts(&draw(&c, &state, &values)).join(" ")
	};
	assert_eq!(read(GitFormat::Counts), "v1.2.0 merge ⇣1 ⇡2 *1 ~1 !2 ?1");
	assert_eq!(read(GitFormat::Symbols), "v1.2.0 (merge) [=$!?⇕]");
	// An afternoon in 12 hours.
	values.core.time = "15:05:09".into();
	let c = config(PromptStyle::Lean, Parts { clock: Some(Clock::H12), ..only(&["time"]) });
	assert_eq!(texts(&draw(&c, &state, &values)), ["3:05 PM"]);
}

#[test]
fn icons_off_draws_no_glyphs() {
	for style in PromptStyle::ALL
		.into_iter()
		.filter(|&s| s != PromptStyle::Imported)
	{
		let on = sample_bar(&config(style, Parts { icons: Some(true), ..Parts::default() }));
		assert!(texts(&on).iter().any(|t| has_glyph(t)), "{style:?} has icons");
		let off = sample_bar(&config(style, Parts { icons: Some(false), ..Parts::default() }));
		assert!(!texts(&off).iter().any(|t| has_glyph(t)), "{style:?}: {:?}", texts(&off));
	}
	// The system's logo is an icon alone: gone with them.
	let c =
		|icons| config(PromptStyle::Lean, Parts { icons: Some(icons), ..only(&["os_icon", "dir"]) });
	assert_eq!(texts(&sample_bar(&c(true))).len(), 2);
	assert_eq!(texts(&sample_bar(&c(false))).len(), 1);
}

#[test]
fn catalog_segments_take_their_familys_role() {
	let (state, mut values) = sample();
	let generic = |content: &str| {
		vec![crate::prompt_bar::model::Generic { content: content.into(), ..Default::default() }]
	};
	values.extra.insert("aws".into(), generic("prod"));
	values.extra.insert("load".into(), generic("0.42"));
	values.extra.insert("java_version".into(), generic("21"));
	values.extra.insert("nix_shell".into(), generic("impure"));
	let parts = Parts {
		fill: Some(Fill::Blocks),
		palette: Some(Palette::Rainbow),
		..only(&["aws", "load", "java_version", "nix_shell", "unset_element"])
	};
	let BarLook::Shaped(bar) = draw(&config(PromptStyle::Lean, parts), &state, &values).look else {
		panic!("blocks")
	};
	let want: Vec<Color> = [Role::Cloud, Role::System, Role::Lang, Role::Env]
		.iter()
		.map(|&r| colors(Palette::Rainbow, r, true).block)
		.collect();
	assert_eq!(bar.left.iter().map(|b| b.bg).collect::<Vec<_>>(), want);
	assert_eq!(bar.left.iter().map(|b| b.text.plain()).collect::<Vec<_>>(), [
		" prod ", " 0.42 ", " 21 ", " impure "
	]);
}

#[test]
fn parts_are_stored_by_name_and_unknown_ones_read_as_the_presets() {
	let c = config(PromptStyle::Gruvbox, Parts {
		palette: Some(Palette::TokyoNight),
		fill: Some(Fill::Text),
		shape: PromptShape::Fade,
		char: PromptChar::custom("λ"),
		git: Some(GitFormat::Robby),
		icons: Some(false),
		collapse: false,
		layout: Some(Layout { left: vec!["dir".into()], right: vec![] }),
		..Parts::default()
	});
	let json = serde_json::to_value(&c).expect("serializes");
	assert_eq!(json["parts"]["palette"], "tokyonight");
	assert_eq!(json["parts"]["char"], "custom:λ");
	assert_eq!(json["style"], "gruvbox");
	assert_eq!(serde_json::from_value::<PromptConfig>(json).expect("reads"), c);
	// A newer peer's names and fields.
	let newer = serde_json::json!({
		"style": "gruvbox",
		"parts": { "palette": "solarized", "fill": 3, "frame": "square", "char": "custom:toolong",
			"git": null, "icons": "yes", "layout": 7, "flourish": true },
		"extra": 1,
	});
	let read: PromptConfig = serde_json::from_value(newer).expect("reads");
	assert_eq!(
		read,
		config(PromptStyle::Gruvbox, Parts { frame: Some(Frame::Square), ..Parts::default() })
	);
	assert_eq!(serde_json::from_str::<PromptConfig>("{}").expect("reads"), PromptConfig::default());
	assert!(Parts::default().is_preset());
	assert!(Parts { collapse: false, ..Parts::default() }.is_preset());
	assert!(!Parts { icons: Some(true), ..Parts::default() }.is_preset());
	// Every option's name reads back as it.
	for &p in Palette::ALL {
		assert_eq!(Palette::parse(p.name()), Some(p));
	}
	for p in PromptChar::ALL {
		assert_eq!(PromptChar::parse(&p.name()), Some(p.clone()));
	}
	assert_eq!(Palette::TokyoNight.title(), "Tokyo Night");
}
