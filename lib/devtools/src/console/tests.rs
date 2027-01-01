//! Console behavior through the real agent and front-end.

use stencil_ui::{NodeId, Tag};
use stencil_window::Driver as _;

use super::{Entry, Kind, Request, ValueKind};
use crate::{Level, Request as R, Tab, testing::Pair};

/// `body > div#app.card > ul > (li.a "one", li.b "two")`; returns `#app`
/// and the two items.
fn page(p: &mut Pair) -> (NodeId, NodeId, NodeId) {
	let doc = p.target.document();
	let body = doc.body();
	let app = doc.create(Tag::Div);
	doc.set_attr(app, "id", "app");
	doc.add_class(app, "card");
	doc.append(body, app);
	let list = doc.create(Tag::Ul);
	doc.append(app, list);
	let mut item = |class: &str, text: &str| {
		let li = doc.create(Tag::Li);
		doc.add_class(li, class);
		doc.append_text(li, text);
		doc.append(list, li);
		li
	};
	let a = item("a", "one");
	let b = item("b", "two");
	(app, a, b)
}

/// Runs `code` and settles.
fn eval(p: &mut Pair, code: &str) {
	p.send(R::Console(Request::Eval(code.to_owned())));
	p.settle();
}

/// The console's entries.
fn entries(p: &Pair) -> Vec<Entry> {
	p.front.model().console.entries.iter().cloned().collect()
}

/// The newest entry.
fn last(p: &Pair) -> Entry {
	entries(p).pop().expect("an entry")
}

/// The text of the newest entry's first value.
fn result(p: &Pair) -> String {
	let entry = last(p);
	assert_eq!(entry.kind, Kind::Result, "{entry:?}");
	entry.values[0].text.clone()
}

#[test]
fn expressions_statements_and_errors() {
	let mut p = Pair::default();
	eval(&mut p, "1 + 2");
	let input = &entries(&p)[0];
	assert_eq!((input.kind, input.text.as_str()), (Kind::Input, "1 + 2"));
	assert_eq!(result(&p), "3");
	assert_eq!(last(&p).values[0].kind, ValueKind::Number);

	eval(&mut p, "x = 41");
	assert_eq!(last(&p).kind, Kind::Input, "a statement has no result");
	eval(&mut p, "x + 1");
	assert_eq!(result(&p), "42");
	eval(&mut p, "$_ * 2");
	assert_eq!(result(&p), "84", "$_ is the last result");
	eval(&mut p, r#"{name = "a", list = {1, 2}}"#);
	let table = &last(&p).values[0];
	assert_eq!(table.kind, ValueKind::Table);
	assert_eq!(table.text, r#"{list = {…}, name = "a"}"#);

	eval(&mut p, "error('boom')");
	let error = last(&p);
	assert_eq!((error.kind, error.level), (Kind::Log, Level::Error));
	assert!(error.text.contains("boom"), "{error:?}");

	eval(&mut p, "local = 1");
	let error = last(&p);
	assert_eq!(error.level, Level::Error, "a syntax error: {error:?}");

	eval(&mut p, "$9.tag");
	assert!(last(&p).text.contains("attempt to index nil"), "unset $-variables are nil");

	eval(&mut p, "string.rep('x', 2^28)");
	assert!(last(&p).text.contains("memory"), "{:?}", last(&p));
	assert_eq!(p.front.model().console.errors, 4);
}

#[test]
fn a_runaway_loop_times_out_and_the_vm_goes_on() {
	let mut p = Pair::default();
	eval(&mut p, "while true do end");
	let error = last(&p);
	assert_eq!(error.level, Level::Error);
	assert!(error.text.contains("timed out"), "{error:?}");
	eval(&mut p, "pcall(function() while true do end end) return 1");
	assert!(last(&p).text.contains("timed out"), "pcall cannot swallow the timeout");
	eval(&mut p, "1");
	assert_eq!(result(&p), "1");
}

#[test]
fn dollar_names_and_element_methods_reach_the_document() {
	let mut p = Pair::default();
	let (app, a, b) = page(&mut p);
	p.send(R::Select(Some(app)));
	p.settle();

	eval(&mut p, "$0.id");
	assert_eq!(result(&p), "\"app\"");
	eval(&mut p, "$(\"#app\")");
	let element = &last(&p).values[0];
	assert_eq!(
		(element.kind, element.node, element.text.as_str()),
		(ValueKind::Element, Some(app), "div#app.card")
	);
	eval(&mut p, "#$$(\"li\")");
	assert_eq!(result(&p), "2");
	eval(&mut p, "$(\"li\").classes[1] .. $(\"li.b\").parent.tag");
	assert_eq!(result(&p), "\"aul\"");

	eval(&mut p, "$0:set_attr('data-x', 'on'); $0:add_class('wide'); $0:toggle_class('card')");
	eval(&mut p, "$(\"li.b\").text = 'changed'");
	eval(&mut p, "$(\"li.a\"):remove()");
	eval(&mut p, "$0:set_style('opacity', '0.5')");
	let doc = p.target.document();
	assert_eq!(doc.attr(app, "data-x").and_then(|v| v.text()).as_deref(), Some("on"));
	assert!(doc.has_class(app, "wide") && !doc.has_class(app, "card"));
	assert_eq!(doc.text_content(b), "changed");
	assert!(!doc.contains(a));

	eval(&mut p, "$0:style('opacity')");
	assert_eq!(result(&p), "\"0.5\"");
	eval(&mut p, "$0:matches('div.wide') and $(\"li\"):closest('#app') == $0");
	assert_eq!(result(&p), "true");
	eval(&mut p, "$('[')");
	assert!(last(&p).text.contains("not a valid selector"), "{:?}", last(&p));

	eval(&mut p, "copy($0)");
	assert!(
		p.target
			.copied
			.as_deref()
			.is_some_and(|t| t.starts_with("<div class=\"wide\""))
	);
	eval(&mut p, "state().open");
	assert_eq!(result(&p), "true");
	eval(&mut p, "run('click #app')");
	assert_eq!(p.target.ran, ["click #app"]);
}

#[test]
fn inspect_selects_and_reveals_in_elements() {
	let mut p = Pair::default();
	let (app, ..) = page(&mut p);
	p.front.show(Tab::Console);
	eval(&mut p, "inspect($(\"#app\"))");
	p.settle();
	assert_eq!(p.front.model().selected, Some(app));
	assert_eq!(p.front.view().tab, Tab::Elements);
}

#[test]
fn store_puts_an_element_in_the_next_temp_variable() {
	let mut p = Pair::default();
	let (app, ..) = page(&mut p);
	p.send(R::Console(Request::Store(app)));
	p.settle();
	let all = entries(&p);
	assert_eq!(all[0].text, "$temp1");
	assert_eq!(all[1].values[0].node, Some(app));
	eval(&mut p, "$temp1.id");
	assert_eq!(result(&p), "\"app\"");
}

#[test]
fn tab_completes_globals_methods_and_keys() {
	let mut p = Pair::default();
	let (app, ..) = page(&mut p);
	p.send(R::Select(Some(app)));
	eval(&mut p, "settings = {width = 1, wrap = true, name = 'x'}");
	let complete = |p: &mut Pair, text: &str| {
		p.send(R::Console(Request::Complete(text.to_owned())));
		p.settle();
		let model = p.front.model();
		assert_eq!(model.console.completion.input, text);
		model.console.completion.items.clone()
	};
	assert_eq!(complete(&mut p, "sett"), ["settings"]);
	assert_eq!(complete(&mut p, "settings.w"), ["width", "wrap"]);
	assert_eq!(complete(&mut p, "x = document:query"), ["query", "query_all"]);
	assert_eq!(complete(&mut p, "$0.ta"), ["tag"]);
	assert_eq!(complete(&mut p, "$(\"li\"):add"), ["add_class"]);
	assert!(complete(&mut p, "$").contains(&"$0".to_owned()));
	assert!(complete(&mut p, "str").contains(&"string".to_owned()));
	assert!(complete(&mut p, "print(\"sett").is_empty(), "nothing inside a string");
	assert_eq!(p.front.model().console.completion.start, "print(\"sett".len());
}

#[test]
fn repeats_group_and_warnings_count() {
	let mut p = Pair::default();
	p.target.document().add_sheet("t.css", "div { color: red }");
	eval(&mut p, "for i = 1, 3 do print('same') end print('other')");
	let logs: Vec<_> = entries(&p)
		.into_iter()
		.filter(|e| e.kind == Kind::Log)
		.collect();
	assert_eq!(logs.len(), 2);
	assert_eq!((logs[0].values[0].text.as_str(), logs[0].count), ("same", 3));
	assert_eq!((logs[1].values[0].text.as_str(), logs[1].count), ("other", 1));

	eval(&mut p, "document:sheet('t.css'):replace('div { color: ; } p { width: }')");
	let model = p.front.model();
	assert!(model.console.warnings >= 1, "parse errors are warnings");
	let warning = model
		.console
		.entries
		.iter()
		.find(|e| e.level == Level::Warn);
	assert_eq!(warning.map(|w| w.source.as_str()), Some("t.css"));
}

#[test]
fn the_list_appends_rows_and_clear_empties_it() {
	let mut p = Pair::default();
	p.front.show(Tab::Console);
	eval(&mut p, "1");
	let rows = |p: &Pair| p.front.ui.query_all(".dc-row").expect("selector");
	let first = rows(&p);
	assert_eq!(first.len(), 2, "echo and result");
	eval(&mut p, "print('a') print('a')");
	let after = rows(&p);
	assert_eq!(after.len(), 4, "echo and one grouped print");
	assert_eq!(after[..2], first[..], "existing rows stay");

	eval(&mut p, "clear()");
	assert!(rows(&p).is_empty());
	p.send(R::Console(Request::Preserve(true)));
	eval(&mut p, "clear()");
	assert!(last(&p).text.contains("prevented"));
	p.send(R::Console(Request::Clear));
	p.settle();
	assert!(rows(&p).is_empty(), "the Clear button still clears");
}

#[test]
fn expanding_a_value_publishes_its_children() {
	let mut p = Pair::default();
	eval(&mut p, "{1, 'two', {three = 3}}");
	let id = last(&p).values[0].id.expect("a table expands");
	p.send(R::Console(Request::Expand(id)));
	p.settle();
	let model = p.front.model();
	let props = &model.console.props[&id];
	let shown: Vec<_> = props
		.iter()
		.map(|p| (p.key.as_str(), p.value.text.as_str()))
		.collect();
	assert_eq!(shown, [("1", "1"), ("2", "\"two\""), ("3", "{three = 3}")]);
	assert!(props[2].value.id.is_some(), "nested tables expand too");
}

#[test]
fn copy_bounds_dag_fanout_and_deep_tables() {
	let mut p = Pair::default();
	eval(&mut p, "copy({a = 1, b = {2, 3}})");
	assert_eq!(p.target.copied.as_deref(), Some("{a = 1, b = {2, 3}}"));

	// 3-level fan-out DAG (200^3 * 100B ≈ 800 MiB unbounded, <25 KiB in Luau).
	p.target.copied = None;
	eval(
		&mut p,
		"local leaf = {} for i = 1, 200 do leaf[i] = string.rep('x', 100) end local mid = {} for i \
		 = 1, 200 do mid[i] = leaf end local root = {} for i = 1, 200 do root[i] = mid end \
		 copy(root)",
	);
	let copied = p.target.copied.as_deref().expect("fan-out DAG copied");
	assert!(copied.len() <= (1 << 20) + 64, "copied {} bytes", copied.len());
	assert!(copied.contains('…'), "expected truncation marker");

	// 35-level binary DAG reproducer from #1336.
	p.target.copied = None;
	eval(
		&mut p,
		"local t = { 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' } for i = 1, 35 do t = { t, t } end copy(t)",
	);
	let deep_dag = p.target.copied.as_deref().expect("deep DAG copied");
	assert!(deep_dag.len() <= 1024, "copied {} bytes", deep_dag.len());
	assert!(deep_dag.contains("{…}"), "expected depth cap marker: {deep_dag}");

	// Ordinary 10,000-element flat array copies whole without hitting the node
	// cap.
	p.target.copied = None;
	eval(&mut p, "local t = {} for i = 1, 10000 do t[i] = i end copy(t)");
	let flat = p.target.copied.as_deref().expect("flat array copied");
	assert!(
		flat.ends_with("9999, 10000}"),
		"flat array was truncated: {}",
		&flat[flat.len().saturating_sub(32)..]
	);
	assert!(!flat.contains('…'), "flat array should not truncate");

	// Few nodes with long strings hits COPY_MAX_BYTES (1 MiB) directly.
	p.target.copied = None;
	eval(&mut p, "local t = {} for i = 1, 50 do t[i] = string.rep('x', 100000) end copy(t)");
	let long_strings = p.target.copied.as_deref().expect("long strings copied");
	assert!(
		long_strings.len() >= (1 << 20),
		"expected byte cap to be reached, got {} bytes",
		long_strings.len()
	);
	assert!(long_strings.len() <= (1 << 20) + 64, "copied {} bytes", long_strings.len());
	assert!(long_strings.contains('…'), "expected truncation marker");
}
