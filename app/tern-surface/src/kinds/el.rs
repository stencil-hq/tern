//! Generic elements (`docs/src/elements/el.md`): a fixed subset of HTML the
//! program styles.
//!
//! The program's own stylesheets (the view's program sheets) style an `el`,
//! and the engine owns editing and composition inside its text inputs and
//! textareas. Checkboxes and radios remain pointer controls until the program
//! sets their state.
//!
//! DOM: `<tag>.sf.sf-el` with the program's classes and allowed attributes,
//! its `text` as a text node before the children's elements (`place` leaves
//! text nodes alone); `form` and unknown tags draw as `div`. A control is a
//! `span.sf.sf-el[role=checkbox|radio]` with `aria-checked`, attribute
//! `checked` while checked and `disabled` while disabled: no `tabindex`, so a
//! click never takes the keys from the program. A `label` gets an `id` its
//! controls name themselves by (`aria-labelledby`) when they have no `aria`.
//!
//! Local state: a click flips a control at once
//! ([`Local::checks`](crate::view::Local::checks) by sibling-scoped `key`, else
//! id, as [`Local::collapsed`](crate::view::Local::collapsed)); the next sync
//! reports it ([`changed`]), unchecking its radio group. A change of the
//! control's `checked` prop drops its local state (a radio set to `true`: its
//! group's), so a program that mirrors `change` into `checked` stays the
//! state's owner.

use serde_json::{Map, Value, json};
use stencil_kit::{CheckAction, Checkbox, CheckboxHandle, CheckboxSkin};
use stencil_term::{Document, Kind, Node, surface::EpochId};
use stencil_ui::{Document as UiDoc, Event, EventKind, NodeId, SCOPE_ATTR, Tag};

use crate::{
	kinds::Children,
	props::Props,
	view::{Cx, LocalKey, Mounted, Pass, State, local_key},
};

/// The tags a program may name (`form` and `input` resolve specially).
const TAGS: &[&str] = &[
	"div",
	"span",
	"p",
	"section",
	"header",
	"footer",
	"nav",
	"aside",
	"main",
	"article",
	"figure",
	"blockquote",
	"ul",
	"ol",
	"li",
	"dl",
	"dt",
	"dd",
	"h1",
	"h2",
	"h3",
	"h4",
	"pre",
	"code",
	"kbd",
	"strong",
	"em",
	"b",
	"i",
	"del",
	"mark",
	"hr",
	"table",
	"thead",
	"tbody",
	"tr",
	"th",
	"td",
	"label",
	"button",
	"form",
	"input",
	"textarea",
];

/// Attributes the view owns on every node's element, which `attrs` never set.
const OWNED: &[&str] = &[
	"data-id",
	"data-role",
	"data-chat-part",
	"data-live",
	"data-tone",
	"data-mark",
	"data-href",
	SCOPE_ATTR,
	"aria-label",
	"aria-checked",
];

/// A control's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
	/// `type: "checkbox"`.
	Box,
	/// `type: "radio"`.
	Radio,
}

/// A control node's props.
pub struct Control<'a> {
	/// Checkbox or radio.
	pub check:    Check,
	/// Its sibling-scoped local-state identity.
	pub key:      LocalKey<'a>,
	/// `name` (none when absent or empty).
	pub name:     Option<&'a str>,
	/// `value` (`"on"` when absent).
	pub value:    &'a str,
	/// The program's `checked`.
	pub checked:  bool,
	/// `disabled`.
	pub disabled: bool,
}

/// A drawn control, as its click handler reads it.
struct Drawn {
	/// Checkbox or radio.
	check:    Check,
	/// Its local state's key.
	key:      LocalKey<'static>,
	/// Drawn disabled.
	disabled: bool,
	/// The program's `checked` when drawn.
	checked:  bool,
}

/// What an `el` drew, to diff the next props against.
#[derive(Default)]
struct El {
	/// The program's classes on the element.
	classes:  Vec<String>,
	/// The attributes `attrs` set.
	attrs:    Vec<String>,
	/// The `text` node, while there is text.
	text:     Option<NodeId>,
	/// The node version an unknown tag was reported at.
	reported: Option<EpochId>,
	/// The control, when the element is one.
	control:  Option<Drawn>,
}

/// The `tag` prop (`div` when absent).
fn name(p: Props<'_>) -> &str {
	p.str("tag").unwrap_or("div")
}

/// `node` as a control, `None` for anything else.
pub fn control(node: &Node) -> Option<Control<'_>> {
	if node.kind() != Kind::El {
		return None;
	}
	let p = Props(node.props());
	if name(p) != "input" {
		return None;
	}
	let check = match p.str("type") {
		Some("checkbox") => Check::Box,
		Some("radio") => Check::Radio,
		_ => return None,
	};
	Some(Control {
		check,
		key: local_key(node),
		name: p.str("name").filter(|n| !n.is_empty()),
		value: p.str("value").unwrap_or("on"),
		checked: p.flag("checked"),
		disabled: p.flag("disabled"),
	})
}

/// Whether `node` is an `el` form.
fn is_form(node: &Node) -> bool {
	node.kind() == Kind::El && Props(node.props()).str("tag") == Some("form")
}

/// The element an `el` node gets.
pub fn tag(node: &Node) -> Tag {
	let p = Props(node.props());
	match name(p) {
		"form" => Tag::Div,
		"input" if control(node).is_some() => Tag::Span,
		"input" if matches!(p.str("type"), None | Some("text" | "search" | "password")) => Tag::Input,
		name if TAGS.contains(&name) && name != "input" => Tag::from_name(name).unwrap_or(Tag::Div),
		_ => Tag::Div,
	}
}

/// How an `el` node draws its children: none for `input` and `hr`.
pub fn children(node: &Node) -> Children {
	match name(Props(node.props())) {
		"input" | "textarea" | "hr" => Children::None,
		_ => Children::Slot,
	}
}

/// The `id` of label node `id`'s element, which its controls name
/// themselves by.
fn label_ref(scope: &str, id: &str) -> String {
	format!("{scope}-{id}")
}

/// Whether the `attrs` prop may set attribute `name`; a control's
/// `role` is the view's.
fn allowed(name: &str, control: bool) -> bool {
	if OWNED.contains(&name) {
		return false;
	}
	let custom = |prefix: &str| {
		name.strip_prefix(prefix).is_some_and(|rest| {
			!rest.is_empty()
				&& rest
					.bytes()
					.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
		})
	};
	match name {
		"role" => !control,
		"colspan" | "rowspan" => true,
		"aria-labelledby" => !control,
		_ => custom("data-") || custom("aria-"),
	}
}

/// An `attrs` value as attribute text; `None` for other JSON.
fn attr_text(value: &Value) -> Option<String> {
	match value {
		Value::String(s) => Some(s.clone()),
		Value::Number(n) => Some(n.to_string()),
		Value::Bool(b) => Some(b.to_string()),
		_ => None,
	}
}

/// Builds or patches an `el` (see the module docs).
pub fn render(cx: &mut Cx<'_>, node: &Node, m: &mut Mounted, pass: Pass) {
	let p = Props(node.props());
	let ctl = control(node);
	let el = m.el;
	if pass.first {
		if ctl.is_some() {
			// The kit checkbox's own click flips it (and queues the change);
			// this only keeps a click on the control from also reaching a
			// `label` around it.
			cx.on(el, EventKind::Click, |_: &mut State, _ui, ev| ev.stop());
		} else if matches!(tag(node), Tag::Input | Tag::Textarea) {
			for kind in [EventKind::Input, EventKind::Blur] {
				let id = node.id().to_owned();
				cx.on(el,kind,move |st,ui,_| {
					if st.host.listens {
						let field=ui.node(el).input();
						st.event(json!({"ev":"change","id":id,"value":field.value(),"caret":field.caret(),"anchor":field.anchor()}));
					}
				});
			}
			let id = node.id().to_owned();
			cx.on(el, EventKind::Focus, move |st, _, _| {
				if st.host.listens {
					st.event(json!({"ev":"focus","id":id}));
				}
			});
			let id = node.id().to_owned();
			cx.on(el, EventKind::KeyDown, move |st, ui, ev| {
				if !st.host.listens || ui.node(el).input().preedit().is_some() {
					return;
				}
				let action = match ev.key {
					Some(stencil_ui::Key::Enter)
						if ui.node(el).tag() == Some(Tag::Input)
							|| ev.mods.primary
							|| ev.mods.secondary =>
					{
						"submit"
					},
					Some(stencil_ui::Key::Escape) => "escape",
					_ => return,
				};
				st.event(json!({"ev":"action","id":id,"act":action,"value":ui.input_value(el)}));
				ev.prevent();
				ev.stop();
			});
		} else if name(p) == "label" {
			let id = label_ref(&cx.st.scope, node.id());
			cx.ui.set_attr(el, "id", id);
			cx.on(el, EventKind::Click, move |st, ui, ev| click_label(st, ui, el, ev));
		}
	}
	let version = cx.doc().node_epoch(node);
	let tag = name(p);
	let native_field = matches!(self::tag(node), Tag::Input | Tag::Textarea);
	let known = TAGS.contains(&tag) && (tag != "input" || ctl.is_some() || native_field);
	let drawn = m.state::<El>();
	if !known && drawn.reported != Some(version) {
		drawn.reported = Some(version);
		let what = match p.str("type") {
			Some(t) if tag == "input" => format!("input type {t}"),
			_ => tag.to_owned(),
		};
		cx.event(json!({ "ev": "error", "id": node.id(), "msg": format!("unknown el tag {what}") }));
	}
	let ui = &mut *cx.ui;
	if native_field {
		let value = p.str("value").unwrap_or("");
		let remote_edit = ui.input_value(el) != value;
		ui.sync_input_value(el, Some(node.id()), value);
		if remote_edit
			&& ui.input_value(el) == value
			&& let Some(byte) = node
				.props()
				.get("caret")
				.and_then(Value::as_u64)
				.and_then(|byte| usize::try_from(byte).ok())
			&& let Some(prefix) = value.get(..byte)
		{
			let chars = prefix.chars().count();
			ui.select_input_range(el, chars, chars);
		}
		for (attr, value) in [("placeholder", p.str("placeholder")), ("type", p.str("type"))] {
			if let Some(value) = value {
				ui.set_attr(el, attr, value.to_owned());
			} else {
				ui.remove_attr(el, attr);
			}
		}
		if p.flag("disabled") {
			ui.set_attr(el, "disabled", true);
		} else {
			ui.remove_attr(el, "disabled");
		}
	}
	// Classes: the view's own (`sf`, `sf-*`) stay the view's.
	let classes: Vec<String> = p
		.str("class")
		.unwrap_or_default()
		.split_whitespace()
		.filter(|c| *c != "sf" && !c.starts_with("sf-"))
		.map(str::to_owned)
		.collect();
	for old in &drawn.classes {
		if !classes.contains(old) {
			ui.remove_class(el, old);
		}
	}
	for class in &classes {
		ui.add_class(el, class);
	}
	drawn.classes = classes;
	let attrs: Vec<(&str, String)> = p.obj("attrs").map_or_default(|a| {
		a.0.iter()
			.filter(|(k, _)| allowed(k, ctl.is_some()))
			.filter_map(|(k, v)| Some((k.as_str(), attr_text(v)?)))
			.collect()
	});
	for old in &drawn.attrs {
		if !attrs.iter().any(|(k, _)| k == old) {
			ui.remove_attr(el, old);
		}
	}
	for (k, v) in &attrs {
		ui.set_attr(el, k, v.clone());
	}
	drawn.attrs = attrs.into_iter().map(|(k, _)| k.to_owned()).collect();
	if children(node) == Children::Slot {
		let text = node.text();
		match drawn.text {
			Some(t) if text.is_empty() => {
				ui.remove(t);
				drawn.text = None;
			},
			Some(t) => {
				if ui.text_content(t) != text {
					ui.set_text(t, text);
				}
			},
			None if text.is_empty() => {},
			None => {
				let t = ui.create_text(text);
				let first = ui.children(el).first().copied();
				ui.insert_before(el, t, first);
				drawn.text = Some(t);
			},
		}
	}
	let Some(c) = ctl else {
		drawn.control = None;
		return;
	};
	let was = drawn.control.as_ref().map(|d| d.checked);
	drawn.control = Some(Drawn {
		check:    c.check,
		key:      c.key.clone().into_owned(),
		disabled: c.disabled,
		checked:  c.checked,
	});
	// The program's change of `checked` wins over the user's flips.
	if was.is_some_and(|was| was != c.checked) {
		cx.st.local.checks.remove(&c.key);
		if c.check == Check::Radio && c.checked {
			let doc = cx.doc();
			for peer in group(doc, node, &c) {
				if let Some(pc) = control(peer) {
					cx.st.local.checks.remove(&pc.key);
					if let Some(pm) = cx.st.nodes.get(peer.id())
						&& cx.ui.contains(pm.el)
					{
						draw_checked(cx.ui, pm.el, pc.checked);
					}
				}
			}
		}
	}
	let on = cx.st.local.checks.get(&c.key).copied().unwrap_or(c.checked);
	let id = node.id().to_owned();
	// The kit checkbox carries the role, `aria-checked`, the state classes
	// and pointer-only focus; surface keeps the `checked` attribute its glyph
	// reads, radio grouping and the form values. Radio grouping stays here.
	// The kit's render writes `aria-label` and `title` from its props (and
	// removes them without), so it carries what the common props drew.
	let text = |name: &str| {
		cx.ui
			.attr(el, name)
			.and_then(|v| v.text())
			.map(|t| t.into_owned())
	};
	let (aria, title) = (text("aria-label"), text("title"));
	let props = || {
		let mut cb = Checkbox::<()>::default();
		if let Some(aria) = &aria {
			cb = cb.aria_label(aria.clone());
		}
		if let Some(title) = &title {
			cb = cb.title(title.clone());
		}
		cb.decorative(false)
			.pointer_only(true)
			.skin(CheckboxSkin {
				root:  String::new(),
				mark:  String::new(),
				dash:  String::new(),
				label: String::new(),
			})
			.checked(on)
			.disabled(c.disabled)
	};
	if pass.first {
		props().mount_into(cx.ui, el);
		cx.on_action::<CheckAction>(el, move |st, ui, act| {
			let CheckAction::Changed(next) = *act;
			let Some((key, disabled, radio)) = st
				.nodes
				.get(&id)
				.and_then(|m| m.get::<El>())
				.and_then(|d| d.control.as_ref())
				.map(|c| (c.key.clone(), c.disabled, c.check == Check::Radio))
			else {
				return false;
			};
			// The kit flipped itself: an inert or disabled control, or a
			// checked radio (which stays checked), shows what it showed. Its
			// props are unchanged, so no sync redraws it.
			if !st.host.listens || disabled || (radio && !next) {
				let was = ui.attr(el, "checked").is_some();
				CheckboxHandle { root: el }.set_state(ui, was);
				return true;
			}
			// The glyph reads `checked`, which the kit does not set.
			draw_checked(ui, el, next);
			st.local.checks.insert(key, next);
			st.flipped(&id);
			st.dirty = true;
			true
		});
	} else {
		cx.ui.patch_component::<Checkbox<()>>(el, props());
	}
	let ui = &mut *cx.ui;
	ui.set_attr(
		el,
		"role",
		if c.check == Check::Radio {
			"radio"
		} else {
			"checkbox"
		},
	);
	ui.set_attr(el, "checked", on);
	ui.set_attr(el, "disabled", c.disabled);
	ui.set_attr(el, "aria-disabled", if c.disabled { "true" } else { "false" });
	// Named by `aria` (a common prop), else by its label's content.
	let label = (p.str("aria").is_none())
		.then(|| label_of(cx.doc(), node))
		.flatten()
		.map(|l| label_ref(&cx.st.scope, l.id()));
	match label {
		Some(id) => cx.ui.set_attr(el, "aria-labelledby", id),
		None => cx.ui.remove_attr(el, "aria-labelledby"),
	}
}

/// Draws control element `el` checked or not.
fn draw_checked(ui: &mut UiDoc, el: NodeId, on: bool) {
	CheckboxHandle { root: el }.set_state(ui, on);
	ui.set_attr(el, "checked", on);
}

/// The nearest `label` el around `node`.
fn label_of<'d>(doc: &'d Document, node: &Node) -> Option<&'d Node> {
	let mut at = node.parent().and_then(|p| doc.get(p));
	while let Some(n) = at {
		if n.kind() == Kind::El && Props(n.props()).str("tag") == Some("label") {
			return Some(n);
		}
		at = n.parent().and_then(|p| doc.get(p));
	}
	None
}

/// The nearest `el` form holding `node` (itself included).
pub fn form_of<'d>(doc: &'d Document, node: &Node) -> Option<&'d Node> {
	let mut at = doc.get(node.id());
	while let Some(n) = at {
		if is_form(n) {
			return Some(n);
		}
		at = n.parent().and_then(|p| doc.get(p));
	}
	None
}

/// The controls of form (or document root) `scope` in document order,
/// leaving out those of forms inside it.
fn controls<'d>(doc: &'d Document, scope: &'d Node) -> Vec<&'d Node> {
	let mut out = Vec::new();
	let mut stack = vec![scope];
	while let Some(n) = stack.pop() {
		if n.id() != scope.id() && is_form(n) {
			continue;
		}
		if control(n).is_some() {
			out.push(n);
		}
		let at = stack.len();
		stack.extend(doc.children(n));
		stack[at..].reverse();
	}
	out
}

/// The other radios of radio `node`'s group: those sharing its `name` in its
/// form, or outside every form when it has none. A radio without a name has
/// no group.
fn group<'d>(doc: &'d Document, node: &Node, c: &Control<'_>) -> Vec<&'d Node> {
	if c.check != Check::Radio || c.name.is_none() {
		return Vec::new();
	}
	let scope = form_of(doc, node).unwrap_or_else(|| doc.root());
	controls(doc, scope)
		.into_iter()
		.filter(|peer| {
			peer.id() != node.id()
				&& control(peer).is_some_and(|pc| pc.check == Check::Radio && pc.name == c.name)
		})
		.collect()
}

/// The `values` of the form `node` sits in (`docs/src/protocol/input.md`).
///
/// With the user's flips ([`Local::checks`](crate::view::Local::checks)): each
/// enabled, named control's group by name in document order. `None` outside
/// every form.
pub fn values(doc: &Document, node: &Node, st: &State) -> Option<Value> {
	/// A group's controls: type, value and checked state.
	type Group<'a> = Vec<(Check, &'a str, bool)>;
	let form = form_of(doc, node)?;
	let mut groups: Vec<(&str, Group<'_>)> = Vec::new();
	for n in controls(doc, form) {
		let Some(c) = control(n).filter(|c| !c.disabled) else {
			continue;
		};
		let Some(name) = c.name else {
			continue;
		};
		let on = st.local.checks.get(&c.key).copied().unwrap_or(c.checked);
		let member = (c.check, c.value, on);
		match groups.iter_mut().find(|(g, _)| *g == name) {
			Some((_, members)) => members.push(member),
			None => groups.push((name, vec![member])),
		}
	}
	let mut out = Map::new();
	for (name, members) in groups {
		let value = if members.iter().any(|m| m.0 == Check::Radio) {
			members
				.iter()
				.find(|m| m.0 == Check::Radio && m.2)
				.map_or(Value::Null, |m| Value::String(m.1.to_owned()))
		} else if let [only] = members.as_slice() {
			Value::Bool(only.2)
		} else {
			members
				.iter()
				.filter(|m| m.2)
				.map(|m| Value::String(m.1.to_owned()))
				.collect()
		};
		out.insert(name.to_owned(), value);
	}
	Some(Value::Object(out))
}

/// Flips control `id` as a click on it does, when its surface listens and
/// it is enabled: its element at once, its local state, and a `change`
/// queued for the next sync ([`changed`]). A checked radio stays checked.
/// Returns whether the control took the click (flipped, or a checked radio).
fn flip(st: &mut State, ui: &mut UiDoc, id: &str) -> bool {
	if !st.host.listens {
		return false;
	}
	let Some(m) = st.nodes.get(id) else {
		return false;
	};
	let Some(c) = m.get::<El>().and_then(|d| d.control.as_ref()) else {
		return false;
	};
	if c.disabled {
		return false;
	}
	let el = m.el;
	let on = ui.attr(el, "checked").is_some();
	if c.check == Check::Radio && on {
		return true;
	}
	let key = c.key.clone();
	draw_checked(ui, el, !on);
	st.local.checks.insert(key, !on);
	st.flipped(id);
	true
}

/// A click on label element `label`: flips the first control drawn inside
/// it (a click on a control is the control's, which stops it).
fn click_label(st: &mut State, ui: &mut UiDoc, label: NodeId, ev: &mut Event) {
	let mut stack = vec![label];
	while let Some(n) = stack.pop() {
		let id = (n != label)
			.then(|| ui.attr(n, "data-id").and_then(|v| v.text()))
			.flatten()
			.map(|id| id.into_owned());
		if let Some(id) = id
			&& st
				.nodes
				.get(&id)
				.and_then(|m| m.get::<El>())
				.is_some_and(|d| d.control.is_some())
		{
			if flip(st, ui, &id) {
				ev.stop();
			}
			return;
		}
		stack.extend(ui.children(n).iter().rev().copied());
	}
}

/// Reports control `node`'s flip (resolved on the sync after the click):
/// a checked radio unchecks its group, then `change` with the form's values.
pub fn changed(cx: &mut Cx<'_>, node: &Node) {
	let Some(c) = control(node) else {
		return;
	};
	let doc = cx.doc();
	let on = cx.st.local.checks.get(&c.key).copied().unwrap_or(c.checked);
	if on {
		for peer in group(doc, node, &c) {
			let Some(pc) = control(peer) else {
				continue;
			};
			cx.st.local.checks.insert(pc.key.into_owned(), false);
			if let Some(m) = cx.st.nodes.get(peer.id())
				&& cx.ui.contains(m.el)
			{
				draw_checked(cx.ui, m.el, false);
			}
		}
	}
	let mut ev = json!({ "ev": "change", "id": node.id(), "value": c.value, "checked": on });
	if let Some(name) = c.name {
		ev["name"] = Value::String(name.to_owned());
	}
	if let Some(values) = values(doc, node, cx.st) {
		ev["values"] = values;
	}
	cx.event(ev);
}
