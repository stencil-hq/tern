//! The kit-drawn node views on a headless document with real layout: every
//! piece has the DOM kit's read-only renderer gives the same Markdown,
//! atoms are single caret stops whose positions round-trip, late images
//! and highlighting draw their nodes again.

use std::{sync::Arc, time::Duration};

use stencil_markdown::edit::{Node, NodeType, source::parse, view::DocView};
use stencil_markdown_view::{Hooks, MarkdownView, Picture};
use stencil_thread::Wake;
use stencil_ui::{Document, Handle as _, NodeId, NodeKind, Tag, gfx};

use super::KitViews;

/// A document with every kit-drawn node.
const DOC: &str = r#"$$
x^2 + y^2
$$

Inline $a+b$ math, ![pic](pic.png) and ![gone](gone.png).

```mermaid
graph TD
A-->B
```

```svg
<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10"/></svg>
```

```math
a^2 + b^2
```

```latex
d(x,x) = 0 \\
d(x,y) = d(y,x)
```

```tikz
\draw[->] (0,0) -- (1,0) node[right] {$x$};
```

```obj
v 0 0 0
v 1 0 0
v 0 1 0
f 1 2 3
```

```rust
fn main() {
    let x = "one";
}
```

```
plain
```

> [!NOTE]
> Note.

> [!TIP]
> Tip.

> [!IMPORTANT]
> Important.

> [!WARNING]
> Warning.

> [!CAUTION]
> Caution.

- [x] done
- [ ] open
"#;

/// A 40×30 PNG.
fn png() -> Arc<[u8]> {
	let mut bytes = Vec::new();
	let pixel = stencil_color::Rgba8::new(255, 0, 0, 255);
	stencil_image::encode_png(40, 30, &[pixel; 1200], &mut bytes).expect("encodes");
	Arc::from(bytes)
}

/// A document with the editor's sheets on a tall viewport (every block of
/// [`DOC`] laid out).
fn doc() -> Document {
	let mut ui = Document::new();
	stencil_kit::install(&mut ui, &[&stencil_theme_geist::GEIST]);
	stencil_kit::add_sheets(&mut ui, stencil_markdown_view::SHEETS);
	<stencil_markdown_view::Markdown as stencil_ui::Plugin>::register();
	<stencil_model::Models as stencil_ui::Plugin>::register();
	<stencil_model::Models as stencil_ui::Plugin>::install(&mut ui);
	stencil_kit::add_sheets(&mut ui, crate::SHEETS);
	ui.set_viewport(1280.0, 4000.0, 1.0);
	ui
}

/// The host's hooks: kit's defaults.
fn hooks() -> Hooks {
	Hooks::default()
}

/// The editor's view of `src` with kit's views, mounted in a 4000 px tall
/// scroller.
fn editor(ui: &mut Document, src: &str) -> (DocView, KitViews, Node) {
	let body = ui.body();
	let scroll = ui.create(Tag::Div);
	ui.set_style(scroll, "width:700px;height:4000px;overflow-y:auto");
	ui.append(body, scroll);
	let mut view = DocView::mount(ui, scroll);
	let mut views = KitViews::new(scroll, Wake::Noop, &mut ui.fonts);
	let doc = parse(src).doc;
	view.update(ui, &doc, &mut views.views(&hooks()));
	ui.update(0.0);
	(view, views, doc)
}

/// Runs frames until the views and kit's highlight fills have nothing on
/// their way.
fn settle(ui: &mut Document, view: &mut DocView, views: &mut KitViews) {
	for _ in 0..2000 {
		let fills = stencil_highlight::settle();
		ui.update(0.0);
		ui.run_callbacks();
		let busy = views.tick(ui, view, &hooks());
		if !busy && !fills {
			break;
		}
		std::thread::sleep(Duration::from_millis(2));
	}
	ui.update(0.0);
}

/// Every element under `id` (itself included) with `class`, in document
/// order.
fn with_class(ui: &Document, id: NodeId, class: &str) -> Vec<NodeId> {
	let mut out = Vec::new();
	if ui.has_class(id, class) {
		out.push(id);
	}
	for &c in ui.children(id) {
		out.extend(with_class(ui, c, class));
	}
	out
}

/// Element `id`'s tag, sorted classes and element children, as a string:
/// an `svg` keeps its classes only (icons and formulas draw alike), a
/// diagram host (`.mmd`) too (its content arrives asynchronously).
fn shape(ui: &Document, id: NodeId) -> String {
	let node = ui.node(id);
	let NodeKind::Element(tag) = &node.kind else {
		return String::new();
	};
	let mut classes: Vec<String> = node.classes.iter().map(|c| c.text().to_string()).collect();
	classes.sort();
	let mut out = format!("{}.{}", tag.name(), classes.join("."));
	if tag.name() == "svg" || classes.iter().any(|c| c == "mmd") {
		return out;
	}
	let children: Vec<String> = ui
		.children(id)
		.iter()
		.filter(|&&c| ui.node(c).pseudo.is_none() && matches!(ui.node(c).kind, NodeKind::Element(_)))
		.map(|&c| shape(ui, c))
		.collect();
	if !children.is_empty() {
		out.push('[');
		out.push_str(&children.join(","));
		out.push(']');
	}
	out
}

/// The `(class, text)` of every highlighted run under `id`.
fn runs(ui: &Document, id: NodeId) -> Vec<(String, String)> {
	let mut out = Vec::new();
	let node = ui.node(id);
	if let Some(class) = node
		.classes
		.iter()
		.map(|c| c.text().to_string())
		.find(|c| c.starts_with("tk-"))
	{
		out.push((class, ui.text_content(id)));
		return out;
	}
	for &c in ui.children(id) {
		out.extend(runs(ui, c));
	}
	out
}

/// Kit's read-only rendering of `src` (images: `pic.png` ready, the rest
/// missing; task boxes toggles), its root.
fn kit(ui: &mut Document, src: &str) -> NodeId {
	let body = ui.body();
	let key = ui.add_image_for(body, gfx::ImageData {
		width:  2,
		height: 2,
		format: gfx::ImageFormat::Rgba8Premul,
		bytes:  vec![255; 16],
	});
	let view = MarkdownView::default()
		.source(src)
		.on_image(move |_, src| {
			if src == "pic.png" {
				Picture::Ready { key, size: gfx::Size::new(2.0, 2.0) }.into()
			} else {
				Picture::Missing.into()
			}
		})
		.on_task(|_, _| {});
	let root = view.mount(ui, body).root();
	ui.update(0.0);
	root
}

/// The editor's [`DOC`] with its images answered and everything landed.
fn shown() -> (Document, DocView, KitViews, Node) {
	let mut ui = doc();
	let (mut view, mut views, doc) = editor(&mut ui, DOC);
	assert_eq!(views.take_requests(), ["pic.png", "gone.png"]);
	assert!(views.take_requests().is_empty(), "asked once");
	views.asset("pic.png", Ok(png()));
	views.asset("gone.png", Err(String::from("no such file")));
	settle(&mut ui, &mut view, &mut views);
	(ui, view, views, doc)
}

#[test]
fn nodes_draw_as_kits_renderer_draws_them() {
	let (mut ui, view, _views, _) = shown();
	let ed = view.root();
	let ro = kit(&mut ui, DOC);
	{
		let fills = stencil_highlight::settle();
		ui.update(0.0);
		ui.run_callbacks();
		assert!(fills || !stencil_highlight::settle());
	}
	let ui = &ui;
	let same = |class: &str, count: usize| {
		let ours = with_class(ui, ed, class);
		let theirs = with_class(ui, ro, class);
		assert_eq!(ours.len(), count, "{class}: drawn");
		assert_eq!(theirs.len(), count, "{class}: kit draws");
		for (o, t) in ours.iter().zip(&theirs) {
			assert_eq!(shape(ui, *o), shape(ui, *t), "{class}");
		}
	};
	same("math-display", 3);
	same("math", 1);
	same("mfig", 4);
	same("md-img", 2);
	same("cb", 2);
	// Callouts: the kit's shape, less the title line it opens the body with —
	// the editor's body is the callout's editable text (its view strips
	// strays), so the kind shows by its icon alone.
	let ours = with_class(ui, ed, "callout");
	let theirs = with_class(ui, ro, "callout");
	assert_eq!(ours.len(), 5, "callout: drawn");
	assert_eq!(theirs.len(), 5, "callout: kit draws");
	for (o, t) in ours.iter().zip(&theirs) {
		let kit = shape(ui, *t);
		assert!(kit.contains("div.co-body[div.co-title,"), "{kit}");
		assert_eq!(shape(ui, *o), kit.replace("div.co-title,", ""), "callout");
	}
	for class in ["sfig", "m3d", "mmd", "framed", "missing", "co-ic"] {
		assert_eq!(with_class(ui, ed, class).len(), with_class(ui, ro, class).len(), "{class}");
	}
	// Every callout kind, with its own icon.
	for kind in ["note", "tip", "important", "warning", "caution"] {
		let callout = with_class(ui, ed, kind)[0];
		assert!(ui.has_class(callout, "callout"));
		assert_eq!(ui.node(ui.children(callout)[0]).tag(), Some(Tag::Svg), "{kind}: icon first");
	}

	// Code: the same labels and the same highlighted runs.
	let ours = with_class(ui, ed, "code");
	let theirs = with_class(ui, ro, "code");
	assert_eq!(ours.len(), 2);
	assert_eq!(theirs.len(), 2);
	for (o, t) in ours.iter().zip(&theirs) {
		let label =
			|code: NodeId| ui.text_content(ui.children(with_class(ui, code, "code-head")[0])[0]);
		assert_eq!(label(*o), label(*t));
		let pre = |code: NodeId| ui.children(code)[1];
		assert_eq!(runs(ui, pre(*o)), runs(ui, pre(*t)));
	}
	let rust = runs(ui, ours[0]);
	assert!(rust.contains(&(String::from("tk-keyword"), String::from("fn"))), "{rust:?}");
	assert!(runs(ui, ours[1]).is_empty(), "no language, no grammar");
	assert_eq!(ui.text_content(ui.children(with_class(ui, ours[1], "code-head")[0])[0]), "text");
}

/// The positions of the nodes of `doc` that are kit-drawn units.
fn units(doc: &Node) -> Vec<(usize, Node)> {
	let mut out = Vec::new();
	doc.descendants(&mut |node, pos, _, _| {
		let unit =
			matches!(node.kind(), NodeType::MathBlock | NodeType::InlineMath | NodeType::Image)
				|| super::figure_of(node).is_some();
		if unit {
			out.push((pos, node.clone()));
		}
		!unit
	});
	out
}

#[test]
fn atoms_are_one_caret_stop_and_positions_round_trip_around_them() {
	let (ui, view, _views, doc) = shown();
	let units = units(&doc);
	let kinds: Vec<NodeType> = units.iter().map(|(_, n)| n.kind()).collect();
	assert_eq!(kinds, [
		NodeType::MathBlock,
		NodeType::InlineMath,
		NodeType::Image,
		NodeType::Image,
		NodeType::CodeBlock,
		NodeType::CodeBlock,
		NodeType::CodeBlock,
		NodeType::CodeBlock,
		NodeType::CodeBlock,
		NodeType::CodeBlock,
	]);
	for (pos, node) in &units {
		let (pos, end) = (*pos, pos + node.node_size());
		assert!(view.is_unit(pos), "{pos} {:?}: one caret stop", node.kind());
		let dom = view.node_dom(pos).expect("drawn");
		assert_eq!(view.node_from_dom(&ui, dom), Some(pos));
		// A click on it is in it, at one of its edges.
		let r = ui.rect_now(dom).raw();
		assert!(r.w > 0.0 && r.h > 0.0, "{pos}: laid out {r:?}");
		let hit = view
			.pos_at_coords(&ui, r.x + r.w / 2.0, r.y + r.h / 2.0)
			.expect("a position");
		assert_eq!(hit.inside, Some(pos), "{pos} {:?}", node.kind());
		assert!(hit.pos == pos || hit.pos == end, "{pos}: {hit:?}");
		// The carets at its edges map back to those edges.
		if node.is_inline() {
			for (at, side) in [(pos, 1), (end, -1)] {
				let c = view.coords_at_pos(&ui, at, side).expect("laid out");
				assert!(c.h > 5.0, "{at}: {c:?}");
				let back = view
					.pos_at_coords(&ui, c.x, c.y + c.h / 2.0)
					.expect("a position")
					.pos;
				assert_eq!(back, at, "{at} ({side}) at {c:?}");
			}
		} else {
			let before = view.coords_at_pos(&ui, pos, 1).expect("laid out");
			let after = view.coords_at_pos(&ui, end, -1).expect("laid out");
			assert!(
				before.y <= r.y + 1.0 && after.y >= r.bottom() - 1.0,
				"{before:?} {r:?} {after:?}"
			);
		}
	}
	// Every position in the paragraph holding the inline atoms round-trips.
	let (para, _) = units[1];
	let block = doc.resolve(para).start(1);
	let size = doc.node_at(block - 1).expect("paragraph").content().size();
	for pos in block..=block + size {
		if units
			.iter()
			.any(|(p, n)| pos > *p && pos < p + n.node_size())
		{
			continue;
		}
		let c = view.coords_at_pos(&ui, pos, 1).expect("laid out");
		let back = view
			.pos_at_coords(&ui, c.x, c.y + c.h / 2.0)
			.expect("a position")
			.pos;
		assert_eq!(back, pos, "{c:?}");
	}
}

#[test]
fn a_late_image_draws_its_node_again() {
	let mut ui = doc();
	let (mut view, mut views, doc) = editor(&mut ui, "Look: ![pic](pic.png)\n");
	let (pos, _) = units(&doc)[0];
	let before = view.node_dom(pos).expect("drawn");
	assert!(ui.has_class(before, "loading"), "{}", shape(&ui, before));
	assert!(!views.tick(&mut ui, &mut view, &hooks()), "nothing on its way before the host answers");
	assert_eq!(views.take_requests(), ["pic.png"]);
	views.asset("pic.png", Ok(png()));
	settle(&mut ui, &mut view, &mut views);
	let after = view.node_dom(pos).expect("drawn");
	assert_ne!(after, before, "drawn again");
	assert!(!ui.contains(before));
	assert_eq!(shape(&ui, after), "span.framed.md-img[img.md-img-frame]");
	assert!(view.is_unit(pos));
	views.release(&mut ui);
}

#[test]
fn typed_code_keeps_the_colors_of_untouched_lines_until_its_own_land() {
	let mut ui = doc();
	let one = "```rust\nfn main() {}\nlet x = 1;\n```\n";
	let (mut view, mut views, _) = editor(&mut ui, one);
	let code = |ui: &Document, view: &DocView| with_class(ui, view.root(), "code")[0];
	assert!(runs(&ui, code(&ui, &view)).is_empty(), "plain until highlighted");
	settle(&mut ui, &mut view, &mut views);
	let lit = runs(&ui, code(&ui, &view));
	assert!(lit.contains(&(String::from("tk-keyword"), String::from("fn"))), "{lit:?}");
	assert!(lit.contains(&(String::from("tk-keyword"), String::from("let"))), "{lit:?}");

	// A keystroke on the second line: the first keeps its colors at once.
	let two = parse("```rust\nfn main() {}\nlet xy = 1;\n```\n").doc;
	view.update(&mut ui, &two, &mut views.views(&hooks()));
	let now = runs(&ui, code(&ui, &view));
	assert!(now.contains(&(String::from("tk-keyword"), String::from("fn"))), "{now:?}");
	assert!(!now.iter().any(|(_, t)| t == "let"), "the typed line waits: {now:?}");
	settle(&mut ui, &mut view, &mut views);
	let now = runs(&ui, code(&ui, &view));
	assert!(now.contains(&(String::from("tk-keyword"), String::from("let"))), "{now:?}");
	assert_eq!(views.code.blocks.len(), 1, "the text typed over is dropped");
}

#[test]
fn front_matter_is_the_properties_card_highlighted_as_yaml() {
	let mut ui = doc();
	let (mut view, mut views, _) = editor(&mut ui, "---\ntitle: Notes\n---\n\nText.\n");
	settle(&mut ui, &mut view, &mut views);
	let card = with_class(&ui, view.root(), "mde-meta");
	assert_eq!(card.len(), 1);
	assert!(ui.has_class(card[0], "code"));
	assert!(!runs(&ui, card[0]).is_empty(), "highlighted");
}

#[test]
fn a_long_property_scrolls_with_its_scrollbar_below_the_last_line() {
	let mut ui = doc();
	// The editor's sheet is scoped to its own root.
	ui.add_class(ui.body(), "mde");
	let src = format!("---\ntitle: Notes\ndescription: {}\n---\n\nText.\n", "word ".repeat(60));
	let (mut view, mut views, _) = editor(&mut ui, &src);
	settle(&mut ui, &mut view, &mut views);
	let card = with_class(&ui, view.root(), "mde-meta")[0];
	let &scroller = ui.children(card).last().expect("the card's pre");
	let lines = ui.children(scroller)[0];
	assert!(ui.user_scrollable(scroller)[0], "the line overflows");
	let (text, pre) = (ui.rect(lines).raw(), ui.rect(scroller).raw());
	assert!(
		text.bottom() + ui.scrollbar_reach() <= pre.bottom(),
		"the bar's band is clear of the text: {text:?} in {pre:?}"
	);
	assert!(pre.bottom() <= ui.rect(card).raw().bottom(), "and inside the card");
}

#[test]
fn an_svg_fence_that_does_not_parse_is_its_editable_code_block() {
	let mut ui = doc();
	let (mut view, mut views, doc) = editor(&mut ui, "```svg\n<svg oops\n```\n");
	settle(&mut ui, &mut view, &mut views);
	assert!(!view.is_unit(0), "edited in place");
	let dom = view.node_dom(0).expect("drawn");
	assert!(ui.has_class(dom, "code"));
	assert!(with_class(&ui, view.root(), "mfig").is_empty());
	assert_eq!(ui.text_content(ui.children(dom)[1]), "<svg oops");

	// Fixed, it is the figure.
	let fixed = parse(
		"```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"></svg>\n```\n",
	)
	.doc;
	assert_ne!(fixed, doc);
	view.update(&mut ui, &fixed, &mut views.views(&hooks()));
	assert!(view.is_unit(0));
	assert_eq!(with_class(&ui, view.root(), "sfig").len(), 1);
}

#[test]
fn math_that_does_not_typeset_and_latex_that_is_not_math_are_editable_code() {
	let mut ui = doc();
	let (mut view, mut views, _) = editor(&mut ui, "```math\n\\frac{1}\n```\n");
	settle(&mut ui, &mut view, &mut views);
	assert!(!view.is_unit(0), "edited in place");
	assert!(ui.has_class(view.node_dom(0).expect("drawn"), "code"));

	// Fixed, it is the formula.
	let fixed = parse("```math\n\\frac{1}{2}\n```\n").doc;
	view.update(&mut ui, &fixed, &mut views.views(&hooks()));
	assert!(view.is_unit(0));
	assert_eq!(with_class(&ui, view.root(), "math-display").len(), 1);

	let (view, ..) = editor(&mut ui, "```latex\n\\section{Intro}\nSome text.\n```\n");
	assert!(!view.is_unit(0), "a LaTeX document is code");
}

#[test]
fn toggled_task_boxes_are_drawn_again_with_their_check() {
	let mut ui = doc();
	let (mut view, mut views, _) = editor(&mut ui, "- [ ] open\n");
	let cb = with_class(&ui, view.root(), "cb")[0];
	assert_eq!(shape(&ui, cb), "span.cb.toggle");
	let label = ui
		.attr(cb, "aria-label")
		.and_then(|v| v.text().map(|t| t.into_owned()));
	assert_eq!(label.as_deref(), Some("open"));
	assert_eq!(view.node_from_dom(&ui, cb), Some(1), "the item's position");
	let done = parse("- [x] open\n").doc;
	view.update(&mut ui, &done, &mut views.views(&hooks()));
	let cb = with_class(&ui, view.root(), "cb")[0];
	assert_eq!(shape(&ui, cb), "span.cb.on.toggle[svg.ico]");
}
