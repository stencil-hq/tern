use super::*;

#[test]
fn mode_control_follows_kind_and_mode() {
	// Another kind's options never linger: an image offers none, a
	// Markdown file its own, and hex steps the control aside.
	assert!(chrome(Kind::Image, Mode::Image, true).modes.is_empty());
	assert!(chrome(Kind::Image, Mode::Image, true).tools);
	assert_eq!(chrome(Kind::Markdown, Mode::Rendered, true).modes, &[Mode::Rendered, Mode::Source]);
	assert!(!chrome(Kind::Markdown, Mode::Rendered, true).tools);
	assert_eq!(chrome(Kind::Vector, Mode::Source, true).modes, &[Mode::Image, Mode::Source]);
	assert!(!chrome(Kind::Vector, Mode::Source, true).tools);
	assert!(chrome(Kind::Markdown, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Code, Mode::Text, true).modes.is_empty());
	assert!(chrome(Kind::Pdf, Mode::Pdf, true).modes.is_empty());
	assert!(chrome(Kind::Pdf, Mode::Pdf, true).tools);
	assert_eq!(chrome(Kind::Markup, Mode::Rendered, true).modes, &[Mode::Rendered, Mode::Source]);
	assert_eq!(chrome(Kind::Markup, Mode::Source, false).modes, &[Mode::Source, Mode::Rendered]);
	assert!(!chrome(Kind::Markup, Mode::Rendered, true).tools);
	assert!(chrome(Kind::Markup, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Archive, Mode::Archive, true).modes.is_empty());
	assert!(!chrome(Kind::Archive, Mode::Archive, true).tools);
	assert_eq!(chrome(Kind::Diagram, Mode::Diagram, true).modes, &[Mode::Diagram, Mode::Source]);
	assert_eq!(chrome(Kind::Diagram, Mode::Source, false).modes, &[Mode::Diagram, Mode::Source]);
	assert!(!chrome(Kind::Diagram, Mode::Diagram, true).tools);
	assert!(chrome(Kind::Diagram, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Slides, Mode::Slides, true).modes.is_empty());
	assert!(chrome(Kind::Slides, Mode::Slides, true).tools);
	assert!(chrome(Kind::Slides, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Font, Mode::Font, true).modes.is_empty());
	assert!(!chrome(Kind::Font, Mode::Font, true).tools);
	assert!(chrome(Kind::Font, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Audio, Mode::Audio, true).modes.is_empty());
	assert!(!chrome(Kind::Audio, Mode::Audio, true).tools);
	assert!(chrome(Kind::Audio, Mode::Hex, true).modes.is_empty());
	assert!(chrome(Kind::Video, Mode::Video, true).modes.is_empty());
	assert!(!chrome(Kind::Video, Mode::Video, true).tools);
	assert!(chrome(Kind::Video, Mode::Hex, true).modes.is_empty());
}

#[test]
fn data_kinds_offer_their_views() {
	// The structured view leads; Source stays one click away; hex steps
	// the control aside.
	let both = &[Mode::Outline, Mode::Source];
	assert_eq!(chrome(Kind::Data, Mode::Source, false).modes, both);
	assert_eq!(chrome(Kind::Data, Mode::Outline, false).modes, both);
	assert!(chrome(Kind::Data, Mode::Hex, false).modes.is_empty());
	let manifest = &[Mode::Form, Mode::Outline, Mode::Source];
	assert_eq!(chrome(Kind::Manifest, Mode::Form, false).modes, manifest);
	assert_eq!(chrome(Kind::Manifest, Mode::Outline, false).modes, manifest);
	assert_eq!(chrome(Kind::Lockfile, Mode::Packages, false).modes, &[Mode::Packages, Mode::Source]);
	// Ignore and attributes files lead with their rules; hex is a `⋯` row.
	assert_eq!(chrome(Kind::Rules, Mode::Rules, false).modes, &[Mode::Rules, Mode::Source]);
	assert_eq!(chrome(Kind::Rules, Mode::Source, false).modes, &[Mode::Rules, Mode::Source]);
	assert!(chrome(Kind::Rules, Mode::Hex, false).modes.is_empty());
	// A justfile's Form is its recipes.
	assert_eq!(chrome(Kind::Tasks, Mode::Form, false).modes, &[Mode::Form, Mode::Source]);
	assert_eq!(mode_label(Kind::Tasks, Mode::Form), "Recipes");
	assert_eq!(mode_label(Kind::Manifest, Mode::Form), "Form");
	// Binary data has one everyday view: no control at all.
	assert!(
		chrome(Kind::BinaryData, Mode::Outline, false)
			.modes
			.is_empty()
	);
	assert!(chrome(Kind::BinaryData, Mode::Hex, false).modes.is_empty());
	for kind in
		[Kind::Data, Kind::Manifest, Kind::Lockfile, Kind::BinaryData, Kind::Tasks, Kind::Rules]
	{
		assert!(!chrome(kind, kind.default_mode(false), false).tools);
	}
}

#[test]
fn positions_split_off_paths() {
	assert_eq!(split_position("src/a.rs"), ("src/a.rs", None, None));
	assert_eq!(split_position("src/a.rs:12"), ("src/a.rs", Some(12), None));
	assert_eq!(split_position("src/a.rs:12:4"), ("src/a.rs", Some(12), Some(4)));
	assert_eq!(split_position(":120"), ("", Some(120), None));
	assert_eq!(split_position(":120:8"), ("", Some(120), Some(8)));
	// A Windows drive or a URL-ish colon stays in the path.
	assert_eq!(split_position("C:/x"), ("C:/x", None, None));
	// A range names its first line; a half range is no position.
	assert_eq!(split_position("src/a.rs:10-20"), ("src/a.rs", Some(10), None));
	assert_eq!(split_position("src/a.rs:10-"), ("src/a.rs:10-", None, None));
}

#[test]
fn links_without_a_scheme_are_paths() {
	assert!(has_scheme("https://stencil.so"));
	assert!(has_scheme("mailto:a@b.c"));
	assert!(has_scheme("file:///a"));
	assert!(!has_scheme("C:/x"));
	assert!(!has_scheme("C:\\x\\y.md"));
	assert!(!has_scheme("./a.md"));
	assert!(!has_scheme("docs/x.md:12"));
	assert!(!has_scheme("~/x"));
	assert!(!has_scheme("a.md#L3"));
	// A file name with a position is a path, not a `notes.md:` scheme.
	assert!(!has_scheme("notes.md:3"));
	assert!(!has_scheme("a.rs:10:5"));
	assert!(!has_scheme("a.rs:10-20"));
	assert!(!has_scheme("a.rs:7#L9"));
	// Schemes with numbers or a dotted name with more than a position stay.
	assert!(has_scheme("tel:5551234"));
	assert!(has_scheme("com.example.app:open"));
	assert!(has_scheme("x.y:1/2"));
}

#[test]
fn path_links_carry_positions_and_escapes() {
	let link = |s| path_link(s);
	assert_eq!(link("./a.md"), ("./a.md".into(), None, None));
	assert_eq!(link("../b.md#L3"), ("../b.md".into(), Some(3), None));
	assert_eq!(link("b.md#L3C4"), ("b.md".into(), Some(3), Some(4)));
	assert_eq!(link("docs/x.md:12"), ("docs/x.md".into(), Some(12), None));
	assert_eq!(link("docs/x.md:12:5"), ("docs/x.md".into(), Some(12), Some(5)));
	assert_eq!(link("my%20docs/a%2Bb.md"), ("my docs/a+b.md".into(), None, None));
	assert_eq!(link("C:/x/y.md:7"), ("C:/x/y.md".into(), Some(7), None));
	assert_eq!(link("C:\\x\\y.md"), ("C:\\x\\y.md".into(), None, None));
	// A heading slug is not a position.
	assert_eq!(link("a.md#install"), ("a.md".into(), None, None));
	// The suffix wins over the fragment.
	assert_eq!(link("a.md:2#L9"), ("a.md".into(), Some(2), None));
	// Ranges open at their first line.
	assert_eq!(link("a.rs#L10-L20"), ("a.rs".into(), Some(10), None));
	assert_eq!(link("a.rs#L10-20"), ("a.rs".into(), Some(10), None));
	assert_eq!(link("a.rs:10-20"), ("a.rs".into(), Some(10), None));
}

#[test]
fn file_url_drive_paths_lose_the_leading_slash() {
	assert_eq!(drive_path("/C:/Users/me"), "C:/Users/me");
	assert_eq!(drive_path("/c:"), "c:");
	assert_eq!(drive_path("/usr/bin"), "/usr/bin");
	assert_eq!(drive_path("/C:foo"), "/C:foo");
	assert_eq!(drive_path(r"/C:\Users\me"), r"C:\Users\me");
}

#[test]
fn sizes_read_like_finder() {
	assert_eq!(human_size(812), "812 B");
	assert_eq!(human_size(2_400), "2.4 KB");
	assert_eq!(human_size(18_000_000), "18 MB");
	assert_eq!(human_size(1_200_000_000), "1.2 GB");
}

#[test]
fn python_chip_renders_once_and_emits_its_anchor() {
	use std::cell::RefCell;

	use stencil_icons::{Icon, IconHandle};
	use stencil_ui::Tag;

	let mut doc = stencil_ui::Document::new();
	doc.set_viewport(900.0, 600.0, 1.0);
	let body = doc.body();
	let source: EditorSource = Rc::new(RefCell::new(None));
	let file = FileView::mount(&mut doc, body, Kind::Code, Mode::Text, false, source);
	let actions = Rc::new(RefCell::new(Vec::new()));
	let log = Rc::clone(&actions);
	doc.on_action::<EditorAction>(file.root(), move |_, action| {
		log.borrow_mut().push(action.clone());
		true
	});
	let mut status = Status { path: "/work/main.py".into(), ..Status::default() };
	status.python = Some(PythonStatus {
		label:     "Python 3.12".into(),
		path:      "/usr/bin/python3".into(),
		automatic: true,
	});
	let chips = |doc: &stencil_ui::Document| {
		let head = &file.view(doc).expect("file view").head;
		doc.children(head.language).to_vec()
	};
	file.with_view(&mut doc, |ui, view| view.status(ui, &status, 0.0));
	let shown = chips(&doc);
	let python = *shown
		.iter()
		.find(|&&node| doc.has_class(node, "python"))
		.expect("python chip");
	assert_eq!(doc.node(python).tag(), Some(Tag::Button));
	assert!(doc.has_class(python, "ed-lang"));
	assert_eq!(
		doc.attr(python, "aria-haspopup")
			.and_then(|v| v.text())
			.as_deref(),
		Some("dialog")
	);
	let title = doc
		.attr(python, "title")
		.and_then(|v| v.text())
		.unwrap_or_default();
	assert!(title.contains("Python 3.12"), "{title}");
	assert!(title.contains("/usr/bin/python3"), "{title}");
	assert_eq!(title.lines().count(), 2, "{title}");
	let view = file.view(&doc).expect("file view");
	let menu = doc.children(view.head.menu).to_vec();
	assert_eq!(menu.first().copied(), Some(view.head.language));
	assert!(doc.has_class(view.head.language, "ed-chips"));
	assert!(
		menu
			.iter()
			.flat_map(|&node| doc.children(node).iter().copied())
			.any(|node| doc.has_class(node, "ed-more")),
		"the more button shares the menu slot with the Python chip"
	);
	let icons: Vec<NodeId> = doc
		.children(python)
		.iter()
		.copied()
		.filter(|&node| doc.node(node).tag() == Some(Tag::Svg))
		.collect();
	let icon = icons
		.iter()
		.copied()
		.find(|&node| IconHandle { root: node }.current(&doc) == Some(Icon::MiPython.any()))
		.expect("python icon");
	assert_eq!(IconHandle { root: icon }.current(&doc), Some(Icon::MiPython.any()));
	assert!(
		icons
			.iter()
			.any(|&node| IconHandle { root: node }.current(&doc) == Some(Icon::Chev.any())),
		"the button carries the dropdown chevron"
	);
	assert_eq!(
		shown
			.iter()
			.filter(|&&node| doc.has_class(node, "python"))
			.count(),
		1
	);
	assert!(doc.click(python));
	assert_eq!(*actions.borrow(), [EditorAction::Python(python)]);

	// A label change updates the same chip; an unrelated status update does
	// not duplicate it.
	status.python.as_mut().expect("python").label = "Python 3.13".into();
	status.updated = true;
	file.with_view(&mut doc, |ui, view| view.status(ui, &status, 0.0));
	let shown = chips(&doc);
	let python_now: Vec<NodeId> = shown
		.iter()
		.copied()
		.filter(|&node| doc.has_class(node, "python"))
		.collect();
	assert_eq!(python_now, [python]);
	let title = doc
		.attr(python, "title")
		.and_then(|v| v.text())
		.unwrap_or_default();
	assert!(title.contains("Python 3.13"), "{title}");

	// The LSP status joins the same button; a non-Python source gets its own
	// LSP button.
	status.lsp = Some(LspStatus { label: "ty".into(), state: "Ready".into() });
	file.with_view(&mut doc, |ui, view| view.status(ui, &status, 0.0));
	let title = doc
		.attr(python, "title")
		.and_then(|v| v.text())
		.unwrap_or_default();
	assert!(title.contains("ty · Ready"), "{title}");
	assert!(
		!doc
			.children(python)
			.iter()
			.any(|&node| doc.has_class(node, "ed-chip-dot"))
	);
	status.python = None;
	file.with_view(&mut doc, |ui, view| view.status(ui, &status, 0.0));
	let shown = chips(&doc);
	let lsp = *shown
		.iter()
		.find(|&&node| doc.has_class(node, "lsp"))
		.expect("lsp chip");
	assert_eq!(doc.node(lsp).tag(), Some(Tag::Button));
	assert!(doc.has_class(lsp, "ed-lang"));
	let title = doc
		.attr(lsp, "title")
		.and_then(|v| v.text())
		.unwrap_or_default();
	assert_eq!(title, "ty · Ready");
	assert!(doc.click(lsp));
	assert_eq!(actions.borrow().last(), Some(&EditorAction::Lsp(lsp)));
}
