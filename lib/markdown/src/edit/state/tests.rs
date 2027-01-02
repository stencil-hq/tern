//! Tests ported from `prosemirror-state/test/test-selection.ts`, plus gap
//! cursors, transactions and the state's clear-document and input-rule rules.

use std::sync::Arc;

use super::{
	EditorState, RuleUndo, Selection, Transaction, find_gap_cursor_from, gap_cursor_valid,
};
use crate::edit::{
	builder::{
		Built, a, blockquote, br, doc_, em, h1, hr, html_block, img, li, p, pre, strong, table, td,
		tr, ul,
	},
	model::{Attrs, Fragment, Mark, MarkSet, MarkType, Node, NodeType},
	transform::Transform,
};

/// A test state (PM's `TestState`).
struct TestState {
	state: EditorState,
}

impl TestState {
	fn new(doc: &Built) -> Self {
		Self { state: EditorState::with_selection(doc.node().clone(), sel_for(doc)) }
	}

	fn apply(&mut self, tr: Transaction) {
		self.state = self.state.apply(tr);
	}

	fn tr(&self) -> Transaction {
		self.state.tr()
	}

	fn doc(&self) -> &Node {
		&self.state.doc
	}

	fn sel(&self) -> Selection {
		self.state.selection
	}

	fn text_sel(&mut self, anchor: usize, head: usize) {
		let mut tr = self.tr();
		tr.set_selection(Selection::text(anchor, head));
		self.apply(tr);
	}

	fn node_sel(&mut self, pos: usize) {
		let mut tr = self.tr();
		let sel = Selection::node(tr.doc(), pos);
		tr.set_selection(sel);
		self.apply(tr);
	}

	fn delete_selection(&mut self) {
		let mut tr = self.tr();
		tr.delete_selection();
		self.apply(tr);
	}

	fn insert_text(&mut self, text: &str, range: Option<(usize, usize)>) {
		let mut tr = self.tr();
		tr.insert_text(text, range);
		self.apply(tr);
	}

	fn replace_with(&mut self, node: Node) {
		let mut tr = self.tr();
		tr.replace_selection_with(node, true);
		self.apply(tr);
	}
}

/// PM's `selFor`: `<a>`/`<b>` as a text selection in inline content, else
/// a node selection; the document start without tags.
fn sel_for(doc: &Built) -> Selection {
	let d = doc.node();
	match doc.try_tag("a") {
		Some(a) if d.resolve(a).parent().inline_content() => {
			Selection::text(a, doc.try_tag("b").unwrap_or(a))
		},
		Some(a) => Selection::node(d, a),
		None => Selection::at_start(d),
	}
}

fn leaf(kind: NodeType) -> Node {
	kind.create(None, Fragment::empty(), MarkSet::none())
}

fn text(s: &str) -> Node {
	Node::text_node(s, MarkSet::none())
}

// ---- test-selection.ts: Selection ----

#[test]
fn follows_changes() {
	let mut s = TestState::new(&doc_![p!["hi"]]);
	s.insert_text("xy", Some((1, 1)));
	assert_eq!((s.sel().head(), s.sel().anchor()), (3, 3));
	s.insert_text("zq", Some((1, 1)));
	assert_eq!((s.sel().head(), s.sel().anchor()), (5, 5));
	s.insert_text("uv", Some((7, 7)));
	assert_eq!((s.sel().head(), s.sel().anchor()), (5, 5));
}

#[test]
fn moves_after_inserted_content() {
	let mut s = TestState::new(&doc_![p!["hi"]]);
	s.text_sel(2, 3);
	s.insert_text("o", None);
	assert_eq!((s.sel().head(), s.sel().anchor()), (3, 3));
}

#[test]
fn moves_after_an_inserted_leaf_node() {
	let mut s = TestState::new(&doc_![p!["foobar"]]);
	s.text_sel(4, 4);
	s.replace_with(leaf(NodeType::HorizontalRule));
	assert_eq!(s.doc(), doc_![p!["foo"], hr(), p!["bar"]].node());
	assert_eq!(s.sel().head(), 7);
	s.text_sel(10, 10);
	s.replace_with(leaf(NodeType::HorizontalRule));
	assert_eq!(s.doc(), doc_![p!["foo"], hr(), p!["bar"], hr()].node());
	assert_eq!(s.sel().from(), 11);
}

#[test]
fn allows_typing_over_a_leaf_node() {
	let mut s = TestState::new(&doc_![p!["a"], "<a>", hr(), p!["b"]]);
	s.node_sel(3);
	s.replace_with(text("x"));
	assert_eq!(s.doc(), doc_![p!["a"], p!["x"], p!["b"]].node());
	assert_eq!((s.sel().head(), s.sel().anchor()), (5, 5));
}

#[test]
fn allows_deleting_a_selected_block() {
	let mut s =
		TestState::new(&doc_![p!["foo"], ul![li![p!["bar"]], li![p!["baz"]], li![p!["quux"]]]]);
	s.node_sel(0);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![ul![li![p!["bar"]], li![p!["baz"]], li![p!["quux"]]]].node());
	assert_eq!(s.sel().head(), 3);
	s.node_sel(2);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![ul![li![p!["baz"]], li![p!["quux"]]]].node());
	assert_eq!(s.sel().head(), 3);
	s.node_sel(9);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![ul![li![p!["baz"]]]].node());
	assert_eq!(s.sel().head(), 6);
	s.node_sel(0);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![p![]].node());
}

#[test]
fn preserves_the_marks_of_a_deleted_selection() {
	let mut s = TestState::new(&doc_![p!["foo", em!["<a>bar<b>"], "baz"]]);
	s.delete_selection();
	assert_eq!(s.state.stored_marks.as_ref().map(MarkSet::len), Some(1));
}

#[test]
fn does_not_preserve_non_inclusive_marks_of_a_deleted_selection() {
	let mut s = TestState::new(&doc_![p!["foo", a!("x"; em!["<a>bar<b>"]), "baz"]]);
	s.delete_selection();
	assert_eq!(s.state.stored_marks.as_ref().map(MarkSet::len), Some(1));
}

#[test]
fn does_not_preserve_marks_deleting_to_the_end_of_a_block() {
	let mut s = TestState::new(&doc_![p!["foo", em!["bar<a>"]], p!["b<b>az"]]);
	s.delete_selection();
	assert!(s.state.stored_marks.is_none());
}

#[test]
fn drops_non_inclusive_marks_at_the_end_of_a_deleted_span() {
	let mut s = TestState::new(&doc_![p!["foo", a!("x"; "ba", em!["<a>r<b>"]), "baz"]]);
	s.delete_selection();
	let marks = s.state.stored_marks.clone().expect("stored marks");
	assert_eq!(marks.iter().map(|m| m.kind).collect::<Vec<_>>(), [MarkType::Em]);
}

#[test]
fn keeps_non_inclusive_marks_when_still_inside_them() {
	let mut s = TestState::new(&doc_![p!["foo", a!("x"; "b", em!["<a>a<b>"], "r"), "baz"]]);
	s.delete_selection();
	assert_eq!(s.state.stored_marks.as_ref().map(MarkSet::len), Some(2));
}

#[test]
fn preserves_marks_when_typing_over_marked_text() {
	let mut s = TestState::new(&doc_![p!["foo ", em!["<a>bar<b>"], " baz"]]);
	s.insert_text("quux", None);
	assert_eq!(s.doc(), doc_![p!["foo ", em!["quux"], " baz"]].node());
	s.insert_text("bar", Some((5, 9)));
	assert_eq!(s.doc(), doc_![p!["foo ", em!["bar"], " baz"]].node());
}

#[test]
fn allows_deleting_a_leaf() {
	let mut s = TestState::new(&doc_![p!["a"], hr(), hr(), p!["b"]]);
	s.node_sel(3);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![p!["a"], hr(), p!["b"]].node());
	assert_eq!(s.sel().from(), 3);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![p!["a"], p!["b"]].node());
	assert_eq!(s.sel().head(), 4);
}

#[test]
fn properly_handles_deleting_the_selection() {
	let mut s = TestState::new(&doc_![p!["foo", img(), "bar"], blockquote![p!["hi"]], p!["ay"]]);
	s.node_sel(4);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![p!["foobar"], blockquote![p!["hi"]], p!["ay"]].node());
	assert_eq!(s.sel().head(), 4);
	s.node_sel(9);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![p!["foobar"], p!["ay"]].node());
	assert_eq!(s.sel().from(), 9);
	s.node_sel(8);
	s.delete_selection();
	assert_eq!(s.doc(), doc_![p!["foobar"]].node());
	assert_eq!(s.sel().from(), 7);
}

#[test]
fn can_replace_inline_selections() {
	let mut s = TestState::new(&doc_![p!["foo", img(), "bar", img(), "baz"]]);
	s.node_sel(4);
	s.replace_with(leaf(NodeType::HardBreak));
	assert_eq!(s.doc(), doc_![p!["foo", br(), "bar", img(), "baz"]].node());
	assert_eq!(s.sel().head(), 5);
	assert!(s.sel().empty());
	s.node_sel(8);
	s.insert_text("abc", None);
	assert_eq!(s.doc(), doc_![p!["foo", br(), "barabcbaz"]].node());
	assert_eq!(s.sel().head(), 11);
	assert!(s.sel().empty());
	s.node_sel(0);
	s.insert_text("xyz", None);
	assert_eq!(s.doc(), doc_![p!["xyz"]].node());
}

#[test]
fn can_replace_a_block_selection() {
	let mut s = TestState::new(&doc_![p!["abc"], hr(), hr(), blockquote![p!["ow"]]]);
	s.node_sel(5);
	s.replace_with(NodeType::CodeBlock.create(None, Fragment::empty(), MarkSet::none()));
	assert_eq!(s.doc(), doc_![p!["abc"], pre![], hr(), blockquote![p!["ow"]]].node());
	assert_eq!(s.sel().from(), 7);
	s.node_sel(8);
	s.replace_with(leaf(NodeType::Paragraph));
	assert_eq!(s.doc(), doc_![p!["abc"], pre![], hr(), p![]].node());
	assert_eq!(s.sel().from(), 9);
}

#[test]
fn puts_the_cursor_after_an_inserted_list_item() {
	let mut s = TestState::new(&doc_![p!["<a>abc"]]);
	let source = doc_![ul![li![p!["<a>def<b>"]]]];
	let slice = source.node().slice(source.tag("a"), source.tag("b"), true);
	let mut tr = s.tr();
	tr.replace_selection(&slice);
	s.apply(tr);
	assert_eq!(s.sel().from(), 6);
}

// ---- test-selection.ts: TextSelection.between ----

#[test]
fn between_uses_arguments_when_possible() {
	let d = doc_![p!["f<a>o<b>o"]];
	let s = Selection::between(d.node(), d.tag("b"), d.tag("a"), None);
	assert_eq!((s.anchor(), s.head()), (d.tag("b"), d.tag("a")));
}

#[test]
fn between_adjusts_when_necessary() {
	let d = doc_!["<a>", p!["foo"]];
	let s = Selection::between(d.node(), d.tag("a"), d.tag("a"), None);
	assert_eq!(s.anchor(), 1);
}

#[test]
fn between_uses_bias_when_adjusting() {
	let d = doc_![p!["foo"], "<a>", p!["bar"]];
	let at = d.tag("a");
	assert_eq!(Selection::between(d.node(), at, at, Some(-1)).anchor(), 4);
	assert_eq!(Selection::between(d.node(), at, at, Some(1)).anchor(), 6);
}

#[test]
fn between_falls_back_to_a_node_selection() {
	let d = doc_![hr(), "<a>"];
	let s = Selection::between(d.node(), d.tag("a"), d.tag("a"), None);
	assert_eq!(s.selected_node(d.node()).as_ref(), d.node().first_child());
}

#[test]
fn between_collapses_towards_the_other_argument() {
	let d = doc_!["<a>", p!["foo"], "<b>"];
	let s = Selection::between(d.node(), d.tag("a"), d.tag("b"), None);
	assert_eq!((s.anchor(), s.head()), (1, 4));
	let s = Selection::between(d.node(), d.tag("b"), d.tag("a"), None);
	assert_eq!((s.anchor(), s.head()), (4, 1));
}

// ---- finding selections ----

#[test]
fn at_start_and_at_end_find_carets_and_leaves() {
	let d = doc_![p!["ab"], blockquote![p!["c"]]];
	assert_eq!(Selection::at_start(d.node()), Selection::cursor_at(1));
	assert_eq!(Selection::at_end(d.node()), Selection::cursor_at(7));
	let d = doc_![hr(), p!["a"], hr()];
	assert_eq!(Selection::at_start(d.node()), Selection::Node { from: 0, to: 1 });
	assert_eq!(Selection::at_end(d.node()), Selection::Node { from: 4, to: 5 });
}

#[test]
fn find_from_skips_unselectable_leaves_for_text() {
	let d = doc_![p!["a"], hr(), p!["b"]];
	let rp = d.node().resolve(3);
	assert_eq!(Selection::find_from(&rp, 1, false), Some(Selection::Node { from: 3, to: 4 }));
	assert_eq!(Selection::find_from(&rp, 1, true), Some(Selection::cursor_at(5)));
	assert_eq!(Selection::find_from(&rp, -1, true), Some(Selection::cursor_at(2)));
}

// ---- mapping ----

#[test]
fn node_selection_degrades_when_its_node_is_deleted() {
	let d = doc_![p!["a"], hr(), p!["b"]];
	let mut s = TestState::new(&d);
	s.node_sel(3);
	let mut tr = s.tr();
	tr.delete(3, 4).expect("deletes");
	assert_eq!(tr.selection(), Selection::cursor_at(4));
}

#[test]
fn text_selection_maps_into_the_nearest_textblock() {
	let mut s = TestState::new(&doc_![p!["ab"], p!["c<a>d"]]);
	let mut tr = s.tr();
	tr.delete(4, 8).expect("deletes");
	assert_eq!(tr.doc(), doc_![p!["ab"]].node());
	assert_eq!(tr.selection(), Selection::cursor_at(3));
	s.apply(tr);
	assert_eq!(s.sel(), Selection::cursor_at(3));
}

#[test]
fn all_selection_maps_to_the_new_document() {
	let d = doc_![p!["ab"]];
	let mut tr = EditorState::with_selection(d.node().clone(), Selection::all(d.node())).tr();
	tr.insert_text("xyz", Some((1, 1)));
	assert_eq!(tr.selection(), Selection::All { size: 7 });
}

// ---- gap cursor ----

#[test]
fn gap_cursor_is_valid_between_leaf_blocks_only() {
	let d = doc_![hr(), hr(), p!["a"]];
	assert!(gap_cursor_valid(&d.node().resolve(0)));
	assert!(gap_cursor_valid(&d.node().resolve(1)));
	assert!(!gap_cursor_valid(&d.node().resolve(2)));
	let t = doc_![table![tr![td!["a"]]], p!["b"]];
	assert!(gap_cursor_valid(&t.node().resolve(0)));
	assert!(!gap_cursor_valid(&t.node().resolve(7)));
}

#[test]
fn gap_cursor_is_valid_beside_a_code_block_at_its_parents_edge() {
	// Before the first code or HTML block and after the last; not between
	// one and a paragraph.
	for d in [doc_![pre!["a"], p!["b"], pre!["c"]], doc_![html_block("a"), p!["b"], html_block("c")]]
	{
		assert!(gap_cursor_valid(&d.node().resolve(0)));
		assert!(!gap_cursor_valid(&d.node().resolve(3)));
		assert!(!gap_cursor_valid(&d.node().resolve(6)));
		assert!(gap_cursor_valid(&d.node().resolve(9)));
	}
	// The same at a quote's edges.
	let q = doc_![p!["x"], blockquote![pre!["a"]]];
	assert!(gap_cursor_valid(&q.node().resolve(4)));
	assert!(gap_cursor_valid(&q.node().resolve(7)));
}

#[test]
fn no_gap_cursor_follows_html_left_open() {
	// Text after it would read back as part of it.
	for (html, closed) in [
		("<!-- a", false),
		("<!-- a\n-->", true),
		("<script>\na", false),
		("<script>\na</script>", true),
		("<?a", false),
		("<![CDATA[a", false),
		// A blank line ends these.
		("<div>\na", true),
		("<b>", true),
	] {
		let d = doc_![html_block(html)];
		let end = d.node().content().size();
		assert!(gap_cursor_valid(&d.node().resolve(0)), "before {html:?}");
		assert_eq!(gap_cursor_valid(&d.node().resolve(end)), closed, "after {html:?}");
	}
}

#[test]
fn gap_cursor_search_moves_past_blocks() {
	// Between two rules is a gap; a selectable rule itself stops the search
	// (the arrow node-selects it instead).
	let d = doc_![p!["a"], hr(), hr()];
	assert_eq!(find_gap_cursor_from(&d.node().resolve(4), 1, false), Some(4));
	assert_eq!(find_gap_cursor_from(&d.node().resolve(3), 1, false), None);
	assert_eq!(find_gap_cursor_from(&d.node().resolve(4), 1, true), None);
	// Past the end of a paragraph into a table: the gap before the table
	// only from outside it; nothing inside rows.
	let t = doc_![table![tr![td!["b"]]], p!["c"]];
	assert_eq!(find_gap_cursor_from(&t.node().resolve(0), 1, false), Some(0));
	assert_eq!(find_gap_cursor_from(&t.node().resolve(7), -1, false), None);
}

#[test]
fn gap_cursor_maps_or_falls_back() {
	let d = doc_![hr(), hr(), p!["a"]];
	let state = EditorState::with_selection(d.node().clone(), Selection::gap(1));
	let mut tr = state.tr();
	tr.delete(1, 2).expect("deletes");
	assert_eq!(tr.selection(), Selection::cursor_at(2));
	let mut tr = state.tr();
	tr.insert_text("x", Some((3, 3)));
	assert_eq!(tr.selection(), Selection::gap(1));
}

// ---- transactions ----

#[test]
fn steps_clear_stored_marks() {
	let s = TestState::new(&doc_![p!["a<a>b"]]);
	let mut tr = s.tr();
	tr.add_stored_mark(&Mark::new(MarkType::Strong));
	assert!(tr.stored_marks_set());
	assert_eq!(tr.stored_marks().map(MarkSet::len), Some(1));
	tr.insert_text("x", None);
	assert!(tr.stored_marks().is_none());
	assert!(!tr.stored_marks_set());
}

#[test]
fn stored_marks_apply_to_typed_text() {
	let mut s = TestState::new(&doc_![p!["a<a>b"]]);
	let mut tr = s.tr();
	tr.add_stored_mark(&Mark::new(MarkType::Strong));
	s.apply(tr);
	assert!(s.state.stored_marks.is_some());
	s.insert_text("x", None);
	assert_eq!(s.doc(), doc_![p!["a", strong!["x"], "b"]].node());
	assert!(s.state.stored_marks.is_none());
}

#[test]
fn rollback_restores_steps_selection_and_marks() {
	let s = TestState::new(&doc_![p!["a<a>b"]]);
	let mut tr = s.tr();
	let cp = tr.checkpoint();
	tr.insert_text("xyz", None);
	tr.set_stored_marks(Some(MarkSet::one(Mark::new(MarkType::Em))));
	tr.meta.close_history = true;
	tr.scroll_into_view();
	tr.rollback(cp);
	assert!(!tr.doc_changed());
	assert_eq!(tr.selection(), Selection::cursor_at(2));
	assert!(tr.stored_marks().is_none());
	assert!(!tr.meta.close_history);
	assert!(!tr.scrolled_into_view());
}

#[test]
fn insert_text_over_a_range_moves_a_selection_ending_there() {
	let s = TestState::new(&doc_![p!["<a>ab<b>"]]);
	let mut tr = s.tr();
	tr.insert_text("cd", Some((3, 3)));
	assert_eq!(tr.doc(), doc_![p!["abcd"]].node());
	// The selection grew to end where the text did, so it collapses there.
	assert_eq!(tr.selection(), Selection::cursor_at(5));
}

// ---- the state ----

fn rule_undo() -> Arc<RuleUndo> {
	Arc::new(RuleUndo {
		transform: Transform::new(doc_![p![]].node().clone()),
		from:      1,
		to:        1,
		text:      String::new(),
	})
}

#[test]
fn rule_undo_survives_only_unchanged_states() {
	let s = TestState::new(&doc_![p!["ab"]]);
	let mut tr = s.tr();
	tr.meta.input_rule = Some(rule_undo());
	let state = s.state.apply(tr);
	assert!(state.rule_undo.is_some());
	// A transaction changing nothing keeps it.
	let kept = state.apply(state.tr());
	assert!(kept.rule_undo.is_some());
	// A selection change drops it.
	let mut tr = kept.tr();
	tr.set_selection(Selection::cursor_at(2));
	assert!(kept.apply(tr).rule_undo.is_none());
	// A doc change drops it.
	let mut tr = kept.tr();
	tr.insert_text("x", None);
	assert!(kept.apply(tr).rule_undo.is_none());
}

#[test]
fn stored_marks_survive_only_at_a_caret() {
	let s = TestState::new(&doc_![p!["a<a>b"]]);
	let mut tr = s.tr();
	tr.set_stored_marks(Some(MarkSet::one(Mark::new(MarkType::Em))));
	tr.set_selection(Selection::text(1, 3));
	tr.set_stored_marks(Some(MarkSet::one(Mark::new(MarkType::Em))));
	assert!(s.state.apply(tr).stored_marks.is_none());
}

#[test]
fn clearing_a_fully_selected_document_leaves_a_paragraph() {
	let d = doc_![h1!["Title"], blockquote![p!["quote"]]];
	let state = EditorState::with_selection(d.node().clone(), Selection::text(1, 14));
	let mut tr = state.tr();
	tr.delete_selection();
	let (next, trs) = state.apply_transaction(tr);
	assert_eq!(next.doc, *doc_![p![]].node());
	assert_eq!(trs.len(), 2, "the clear-document hook appended a transaction");
	assert!(trs[1].meta.appended);
	assert_eq!(next.selection, Selection::cursor_at(1));
}

#[test]
fn clear_document_respects_prevent_clear_document() {
	let d = doc_![h1!["Title"]];
	let state = EditorState::with_selection(d.node().clone(), Selection::text(1, 6));
	let mut tr = state.tr();
	tr.delete_selection();
	tr.meta.prevent_clear_document = true;
	let (next, trs) = state.apply_transaction(tr);
	assert_eq!(trs.len(), 1);
	assert_eq!(next.doc.child(0).kind(), NodeType::Heading);
	assert_eq!(next.doc.child(0).attrs(), &Attrs::Heading { level: 1, setext: false });
}

#[test]
fn partial_deletes_keep_block_types() {
	let d = doc_![h1!["Ti<a>tle"], p!["x<b>"]];
	let state = EditorState::with_selection(d.node().clone(), sel_for(&d));
	let mut tr = state.tr();
	tr.delete_selection();
	let (next, trs) = state.apply_transaction(tr);
	assert_eq!(trs.len(), 1);
	assert_eq!(next.doc, *doc_![h1!["Ti"]].node());
}
